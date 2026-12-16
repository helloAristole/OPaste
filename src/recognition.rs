//! 窗口只负责轮询。传图、读取结果和超时控制互不阻塞。
use opaste::{Bitmap, OcrWord};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::ptr::null;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::Builder;
use std::time::Duration;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PIXEL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_RESULT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_WORDS: usize = 65_536;
const MAX_WORD_BYTES: usize = 4096;

pub struct Recognition {
    events: Sender<Event>,
    result: Option<Receiver<Result<Output, String>>>,
}

enum Output {
    Text(String),
    Layout(Vec<OcrWord>),
}

enum Event {
    Cancel,
    Finished(Result<Vec<u8>, String>),
}

impl Recognition {
    pub fn start(image: Bitmap) -> Result<Self, String> {
        let path = ocr_program()?;
        Self::start_with(image, TIMEOUT, move || ocr_command(path).spawn())
    }

    pub fn start_layout(image: Arc<Bitmap>) -> Result<Self, String> {
        Self::start_layout_at(image, ocr_program()?)
    }

    pub(super) fn start_layout_at(image: Arc<Bitmap>, path: PathBuf) -> Result<Self, String> {
        let (width, height) = (image.width, image.height);
        Self::launch(
            image,
            TIMEOUT,
            move || ocr_command(path).arg("--layout").spawn(),
            move |bytes| parse_layout(&bytes, width, height).map(Output::Layout),
        )
    }

    pub(super) fn start_with(
        image: Bitmap,
        timeout: Duration,
        spawn: impl FnOnce() -> io::Result<Child> + Send + 'static,
    ) -> Result<Self, String> {
        Self::launch(Arc::new(image), timeout, spawn, |bytes| {
            String::from_utf8(bytes)
                .map(Output::Text)
                .map_err(|_| "识别结果不是有效的 UTF-8".into())
        })
    }

    fn launch(
        image: Arc<Bitmap>,
        timeout: Duration,
        spawn: impl FnOnce() -> io::Result<Child> + Send + 'static,
        decode: impl FnOnce(Vec<u8>) -> Result<Output, String> + Send + 'static,
    ) -> Result<Self, String> {
        let count = u64::from(image.width) * u64::from(image.height);
        if count == 0 || count > MAX_PIXEL_BYTES / 4 || count * 4 != image.pixels.len() as u64 {
            return Err("图片尺寸或像素数据无效，最大支持 64 MiB".into());
        }

        let (events, inbox) = mpsc::channel();
        let finished = events.clone();
        let (send, result) = mpsc::channel();
        Builder::new()
            .spawn(move || {
                let outcome = supervise(image, timeout, spawn, finished, inbox).and_then(decode);
                let _ = send.send(outcome);
            })
            .map_err(|_| "无法启动识别线程")?;
        Ok(Self {
            events,
            result: Some(result),
        })
    }

    /// 结果只取一次。取消或关闭窗口时直接丢弃任务。
    pub fn poll(&mut self) -> Option<Result<String, String>> {
        Some(self.poll_result()?.and_then(|output| match output {
            Output::Text(text) => Ok(text),
            Output::Layout(_) => Err("识别结果不是纯文本".into()),
        }))
    }

    pub fn poll_layout(&mut self) -> Option<Result<Vec<OcrWord>, String>> {
        Some(self.poll_result()?.and_then(|output| match output {
            Output::Layout(words) => Ok(words),
            Output::Text(_) => Err("识别结果不是词框".into()),
        }))
    }

    fn poll_result(&mut self) -> Option<Result<Output, String>> {
        let result = match self.result.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("识别线程异常退出".into()),
        };
        self.result = None;
        Some(result)
    }
}

/// 开发构建使用旁边的识别程序。发给别人的单个 exe 末尾带有同一份程序，第一次识别时写到旁边。
fn ocr_program() -> Result<PathBuf, String> {
    let host = std::env::current_exe().map_err(|_| "无法定位主程序")?;
    let beside = host.with_file_name("opaste-ocr.exe");
    let bytes = std::fs::read(&host).map_err(|error| error.to_string())?;
    let Some(embedded) = embedded_ocr(&bytes) else {
        if beside.is_file() {
            return Ok(beside);
        }
        return Err("找不到文字识别组件".into());
    };
    let digest = Sha256::digest(embedded);
    if file_digest(&beside).as_deref() == Some(digest.as_slice()) {
        return Ok(beside);
    }
    if std::fs::write(&beside, embedded).is_ok() {
        return Ok(beside);
    }
    let fallback = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .ok_or("找不到本地应用数据目录")?
        .join("OPaste")
        .join("opaste-ocr.exe");
    if let Some(parent) = fallback.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    if file_digest(&fallback).as_deref() != Some(digest.as_slice()) {
        std::fs::write(&fallback, embedded).map_err(|error| error.to_string())?;
    }
    Ok(fallback)
}

fn embedded_ocr(exe: &[u8]) -> Option<&[u8]> {
    if exe.len() < 17 || &exe[exe.len() - 9..] != b"OPASTEOCR" {
        return None;
    }
    let len_at = exe.len() - 17;
    let len = usize::try_from(u64::from_le_bytes(exe[len_at..len_at + 8].try_into().ok()?)).ok()?;
    let start = len_at.checked_sub(len)?;
    Some(&exe[start..len_at])
}

fn file_digest(path: &std::path::Path) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    Some(Sha256::digest(bytes).to_vec())
}

fn ocr_command(path: PathBuf) -> Command {
    let mut command = Command::new(path);
    command
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

impl Drop for Recognition {
    fn drop(&mut self) {
        let _ = self.events.send(Event::Cancel);
    }
}

fn supervise(
    image: Arc<Bitmap>,
    timeout: Duration,
    spawn: impl FnOnce() -> io::Result<Child>,
    finished: Sender<Event>,
    inbox: Receiver<Event>,
) -> Result<Vec<u8>, String> {
    let job = create_job()?;
    let mut child = spawn().map_err(|_| "无法启动同目录的 opaste-ocr.exe")?;
    // 在发送任何像素之前绑定作业。监控线程返回或主进程退出都会关闭唯一句柄。
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
        let _ = child.kill();
        let _ = child.wait();
        return Err("无法管理识别进程".into());
    }

    Builder::new()
        .spawn(move || {
            let _ = finished.send(Event::Finished(exchange(child, image)));
        })
        .map_err(|_| "无法启动识别通信线程")?;

    match inbox.recv_timeout(timeout) {
        Ok(Event::Finished(result)) => result,
        Ok(Event::Cancel) => Err("已取消识别".into()),
        Err(RecvTimeoutError::Timeout) => Err("文字识别超时".into()),
        Err(RecvTimeoutError::Disconnected) => Err("识别通信中断".into()),
    }
}

fn exchange(mut child: Child, image: Arc<Bitmap>) -> Result<Vec<u8>, String> {
    let mut input = child.stdin.take().ok_or("无法打开识别输入管道")?;
    let output = child.stdout.take().ok_or("无法打开识别输出管道")?;
    // 只借用共享像素，写完即释放引用并关闭输入端。
    let writer = Builder::new()
        .spawn(move || {
            input.write_all(&image.width.to_le_bytes())?;
            input.write_all(&image.height.to_le_bytes())?;
            input.write_all(&image.pixels)
        })
        .map_err(|_| "无法启动传图线程")?;

    let mut bytes = Vec::new();
    output
        .take(MAX_RESULT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "读取识别结果失败")?;
    if bytes.len() as u64 > MAX_RESULT_BYTES {
        return Err("识别结果过大".into());
    }
    let status = child.wait().map_err(|_| "等待识别进程失败")?;
    if !status.success() {
        return Err("文字识别失败，请检查系统 OCR 语言包".into());
    }
    if !matches!(writer.join(), Ok(Ok(()))) {
        return Err("发送识别图片失败".into());
    }
    Ok(bytes)
}

pub(super) fn parse_layout(bytes: &[u8], width: u32, height: u32) -> Result<Vec<OcrWord>, String> {
    const INVALID: &str = "识别词框数据无效";
    fn read_u32(input: &mut &[u8]) -> Result<u32, &'static str> {
        let mut bytes = [0; 4];
        input.read_exact(&mut bytes).map_err(|_| INVALID)?;
        Ok(u32::from_le_bytes(bytes))
    }

    // OPL1 所有整数均为小端 u32。先校验条数和最小包长，再按需分配。
    let mut input = bytes.strip_prefix(b"OPL1").ok_or(INVALID)?;
    let count = read_u32(&mut input)? as usize;
    if count > MAX_WORDS || count > input.len() / 25 {
        return Err(INVALID.into());
    }
    let mut words = Vec::with_capacity(count);
    let mut previous_line = 0;
    for index in 0..count {
        let line = read_u32(&mut input)?;
        let left = read_u32(&mut input)?;
        let top = read_u32(&mut input)?;
        let right = read_u32(&mut input)?;
        let bottom = read_u32(&mut input)?;
        let length = read_u32(&mut input)? as usize;
        if (index == 0 && line != 0) || line < previous_line || line > previous_line + 1 {
            return Err(INVALID.into());
        }
        if left >= right || right > width || top >= bottom || bottom > height {
            return Err(INVALID.into());
        }
        if length == 0 || length > MAX_WORD_BYTES || length > input.len() {
            return Err(INVALID.into());
        }
        let (text, rest) = input.split_at(length);
        let text = std::str::from_utf8(text).map_err(|_| INVALID)?;
        if text.trim().is_empty() || text.contains(char::is_control) {
            return Err(INVALID.into());
        }
        // 输入图片限 64 MiB，已通过边界校验的坐标一定可用 i32 表示。
        words.push(OcrWord {
            line,
            left: left as i32,
            top: top as i32,
            right: right as i32,
            bottom: bottom as i32,
            text: text.to_owned(),
        });
        previous_line = line;
        input = rest;
    }
    if !input.is_empty() {
        return Err(INVALID.into());
    }
    Ok(words)
}

fn create_job() -> Result<OwnedHandle, String> {
    let handle = unsafe { CreateJobObjectW(null(), null()) };
    if handle.is_null() {
        return Err("无法创建识别进程作业".into());
    }
    // 匿名、不可继承，子进程不会持有作业句柄。
    let job = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let ok = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if ok == 0 {
        return Err("无法设置识别进程退出策略".into());
    }
    Ok(job)
}

#[cfg(test)]
mod tests {
    use super::embedded_ocr;

    #[test]
    fn single_file_trailer_points_at_the_ocr_bytes() {
        let mut bytes = b"MZ-host".to_vec();
        bytes.extend_from_slice(b"ocr-bytes");
        bytes.extend_from_slice(&9u64.to_le_bytes());
        bytes.extend_from_slice(b"OPASTEOCR");
        assert_eq!(embedded_ocr(&bytes), Some(&b"ocr-bytes"[..]));
        assert_eq!(embedded_ocr(b"MZ-host"), None);
    }
}
