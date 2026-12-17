//! 仅由外层在用户授权读取或主动复制、粘贴时调用。这里不监听、不重试。
#[path = "clipboard/formats.rs"]
pub(crate) mod formats;

use opaste::{wide, Bitmap, Clip};
use std::mem::size_of;
use std::ptr;
use windows_sys::Win32::Foundation::{CloseHandle, GlobalFree, HGLOBAL, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows_sys::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, SetForegroundWindow,
    ShowWindowAsync, SW_RESTORE,
};

struct Clipboard;

impl Clipboard {
    fn open(hwnd: HWND) -> Result<Self, String> {
        if unsafe { OpenClipboard(hwnd) } == 0 {
            return Err("剪贴板正忙".into());
        }
        Ok(Self)
    }

    // 只在锁定期间借用系统内存；解码结果必须独立于这段内存。
    fn decode<T>(
        &self,
        format: u32,
        parse: impl FnOnce(&[u8]) -> Result<T, String>,
    ) -> Result<T, String> {
        let handle = unsafe { GetClipboardData(format) };
        if handle.is_null() {
            return Err("无法获取剪贴板格式".into());
        }
        let len = unsafe { GlobalSize(handle) };
        if len == 0 || len > isize::MAX as usize {
            return Err("剪贴板数据长度无效".into());
        }
        let data = unsafe { GlobalLock(handle) };
        if data.is_null() {
            return Err("无法锁定剪贴板数据".into());
        }
        let _lock = Locked(handle);
        parse(unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) })
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}

struct Locked(HGLOBAL);

impl Drop for Locked {
    fn drop(&mut self) {
        unsafe { GlobalUnlock(self.0) };
    }
}

fn register(name: &str) -> Result<u32, String> {
    let id = unsafe { RegisterClipboardFormatW(wide(name).as_ptr()) };
    if id == 0 {
        return Err("无法注册剪贴板格式".into());
    }
    Ok(id)
}

fn available(format: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(format) != 0 }
}

fn owner_path(owner: HWND) -> Option<String> {
    let mut pid = 0;
    if unsafe { GetWindowThreadProcessId(owner, &mut pid) } == 0 {
        return None;
    }
    let mut path = vec![0u16; 32_768];
    let mut len = path.len() as u32;
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let ok = unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) };
    unsafe { CloseHandle(process) };
    if ok == 0 {
        return None;
    }
    String::from_utf16(&path[..len as usize]).ok()
}

// None 表示禁止读取；空串表示允许读取但来源未知，或主动贴图不需要来源。
pub(crate) fn allowed_source(
    hwnd: HWND,
    owner: HWND,
    excluded: &[String],
    with_source: bool,
    lookup: impl FnOnce(HWND) -> Option<String>,
) -> Option<String> {
    if hwnd == owner {
        return None;
    }
    if excluded.is_empty() {
        if !with_source || owner.is_null() {
            return Some(String::new());
        }
        return Some(lookup(owner).unwrap_or_default());
    }
    // 有排除规则时，无法确认来源就不读取。
    if owner.is_null() {
        return None;
    }
    let path = lookup(owner)?;
    let name = path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    if name.is_empty() || excluded.iter().any(|exe| exe.trim().to_lowercase() == name) {
        return None;
    }
    Some(path)
}

pub(crate) fn allows_history(exclude: bool, permission: impl FnOnce() -> Option<u32>) -> bool {
    !exclude && matches!(permission(), None | Some(1))
}

pub fn read(hwnd: HWND, excluded: &[String]) -> Result<Option<Clip>, String> {
    Ok(read_impl(hwnd, excluded, false)?.map(|(clip, _)| clip))
}

/// 路径仅供关闭剪贴板后的写入线程提取图标，不能作为历史来源名持久化。
pub fn read_with_source(hwnd: HWND, excluded: &[String]) -> Result<Option<(Clip, String)>, String> {
    read_impl(hwnd, excluded, true)
}

fn read_impl(
    hwnd: HWND,
    excluded: &[String],
    with_source: bool,
) -> Result<Option<(Clip, String)>, String> {
    let clipboard = Clipboard::open(hwnd)?;
    let owner = unsafe { GetClipboardOwner() };
    let Some(path) = allowed_source(hwnd, owner, excluded, with_source, owner_path) else {
        return Ok(None);
    };

    // 除了权限标记本身，所有内容获取都在隐私检查通过后进行。
    let exclude = register("ExcludeClipboardContentFromMonitorProcessing")?;
    let history = register("CanIncludeInClipboardHistory")?;
    let allowed = allows_history(available(exclude), || {
        if !available(history) {
            return None;
        }
        let permission = clipboard.decode(history, |data| {
            let bytes = data.get(..4).ok_or("历史权限标记不完整")?;
            Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
        });
        Some(permission.unwrap_or(0))
    });
    if !allowed {
        return Ok(None);
    }
    Ok(read_content(&clipboard)?.map(|clip| (clip, path)))
}

fn read_content(clipboard: &Clipboard) -> Result<Option<Clip>, String> {
    if available(CF_HDROP.into()) {
        let paths = clipboard.decode(CF_HDROP.into(), formats::decode_files)?;
        return Ok(Some(Clip::Files(paths)));
    }
    let text = if available(CF_UNICODETEXT.into()) {
        clipboard.decode(CF_UNICODETEXT.into(), formats::decode_text)?
    } else {
        String::new()
    };
    // 企微截图带系统位图。别的工具常常只放 PNG，或再附一个文件名、HTML 外壳。
    if formats::text_is_image_label(&text) {
        if let Some(bitmap) = read_bitmap(clipboard)? {
            return Ok(Some(Clip::Image(bitmap)));
        }
    }
    if !text.is_empty() {
        let format = register("HTML Format")?;
        if available(format) {
            // HTML 是可选附加格式。损坏、超限或只是纯文本外壳时，保留纯文本。
            if let Ok(Some(html)) =
                clipboard.decode(format, |data| formats::formatted_html(data, &text))
            {
                return Ok(Some(Clip::Rich { text, html }));
            }
        }
        return Ok(Some(Clip::Text(text)));
    }
    if let Some(bitmap) = read_bitmap(clipboard)? {
        return Ok(Some(Clip::Image(bitmap)));
    }
    Ok(None)
}

fn read_bitmap(clipboard: &Clipboard) -> Result<Option<Bitmap>, String> {
    const DIB_V5: u32 = 17;
    for format in [CF_DIB as u32, DIB_V5] {
        if available(format) {
            return Ok(Some(clipboard.decode(format, formats::decode_dib)?));
        }
    }
    for name in ["PNG", "image/png"] {
        let format = register(name)?;
        if available(format) {
            return Ok(Some(clipboard.decode(format, formats::decode_png)?));
        }
    }
    Ok(None)
}

// SetClipboardData 成功前，内存始终由当前进程负责释放。
struct PendingFormat {
    format: u32,
    handle: HGLOBAL,
}

impl PendingFormat {
    fn new(format: u32, bytes: &[u8]) -> Result<Self, String> {
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()) };
        if handle.is_null() {
            return Err("无法分配剪贴板内存".into());
        }
        let pending = Self { format, handle };
        let data = unsafe { GlobalLock(handle) };
        if data.is_null() {
            return Err("无法锁定剪贴板内存".into());
        }
        let _lock = Locked(handle);
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len()) };
        Ok(pending)
    }

    fn publish(mut self) -> Result<(), String> {
        if unsafe { SetClipboardData(self.format, self.handle) }.is_null() {
            return Err("写入剪贴板失败".into());
        }
        self.handle = ptr::null_mut();
        Ok(())
    }
}

impl Drop for PendingFormat {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { GlobalFree(self.handle) };
        }
    }
}

pub fn write_image(hwnd: HWND, bitmap: &opaste::Bitmap) -> Result<(), String> {
    if hwnd.is_null() {
        return Err("剪贴板所有者窗口无效".into());
    }
    let dib = PendingFormat::new(CF_DIB.into(), &formats::encode_dib(bitmap)?)?;
    // CodeBuddy 这类程序只认 PNG。只有系统位图时，它会存成打不开的 image.png。
    let png = PendingFormat::new(register("PNG")?, &formats::encode_png(bitmap)?)?;
    publish(hwnd, [dib, png])
}

pub fn write(hwnd: HWND, clip: &Clip) -> Result<(), String> {
    if hwnd.is_null() {
        return Err("剪贴板所有者窗口无效".into());
    }
    // 原内容清空前完成全部校验、编码与分配，富文本优先提供给支持它的应用。
    let mut pending = Vec::with_capacity(2);
    match clip {
        Clip::Text(text) => {
            pending.push(PendingFormat::new(
                CF_UNICODETEXT.into(),
                &formats::encode_text(text)?,
            )?);
        }
        Clip::Rich { text, html } => {
            let html = formats::normalize_html(html, text)?;
            if opaste::html_has_formatting(&html) {
                pending.push(PendingFormat::new(register("HTML Format")?, &html)?);
            }
            pending.push(PendingFormat::new(
                CF_UNICODETEXT.into(),
                &formats::encode_text(text)?,
            )?);
        }
        Clip::Files(paths) => {
            pending.push(PendingFormat::new(
                CF_HDROP.into(),
                &formats::encode_files(paths)?,
            )?);
        }
        Clip::Image(bitmap) => return write_image(hwnd, bitmap),
    }
    publish(hwnd, pending)
}

fn publish(hwnd: HWND, pending: impl IntoIterator<Item = PendingFormat>) -> Result<(), String> {
    let _clipboard = Clipboard::open(hwnd)?;
    if unsafe { EmptyClipboard() } == 0 {
        return Err("无法清空剪贴板".into());
    }
    for entry in pending {
        entry.publish()?;
    }
    Ok(())
}

pub(crate) fn can_paste(target: HWND, foreground: HWND, pressed: impl Fn(u16) -> bool) -> bool {
    if target.is_null() || target != foreground {
        return false;
    }
    ![VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN, VK_V]
        .into_iter()
        .any(pressed)
}

/// 用户已选择粘贴且内容已写入剪贴板。无法安全恢复目标时保留手动粘贴。
pub fn paste(target: HWND) -> Result<(), String> {
    const COPY_ONLY: &str = "仅复制到剪贴板，请手动粘贴";
    if target.is_null() || unsafe { IsWindow(target) } == 0 {
        return Err(COPY_ONLY.into());
    }
    if unsafe { IsIconic(target) } != 0 {
        unsafe { ShowWindowAsync(target, SW_RESTORE) };
    }
    if unsafe { GetForegroundWindow() } != target {
        unsafe { SetForegroundWindow(target) };
    }
    let key = |code, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: code,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let events = [
        key(VK_CONTROL, 0),
        key(VK_V, 0),
        key(VK_V, KEYEVENTF_KEYUP),
        key(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    let pressed = |code: u16| unsafe { GetAsyncKeyState(code.into()) < 0 };
    if !can_paste(target, unsafe { GetForegroundWindow() }, pressed)
        || unsafe { IsIconic(target) != 0 || GetForegroundWindow() != target }
    {
        return Err(COPY_ONLY.into());
    }
    let event_size = size_of::<INPUT>() as i32;
    let sent = unsafe { SendInput(4, events.as_ptr(), event_size) };
    if sent == 4 {
        return Ok(());
    }
    // 部分发送时只补齐尚未释放的键，绝不再次发起粘贴。
    if sent > 0 {
        let releases = if sent == 2 {
            &events[2..]
        } else {
            &events[3..]
        };
        unsafe { SendInput(releases.len() as u32, releases.as_ptr(), event_size) };
        return Err("按键发送不完整，请检查粘贴结果".into());
    }
    Err(COPY_ONLY.into())
}
