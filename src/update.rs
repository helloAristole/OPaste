//! 只从本仓库的 GitHub Release 更新两个程序文件。下载前核对地址，替换前先退出当前进程。
use std::cell::RefCell;
use std::fs;
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::Mutex;

use opaste::wide;
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const FOUND: u32 = WM_APP + 5;
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://github.com/helloAristole/OPaste/releases/latest";

fn latest_url() -> String {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_secs())
        .unwrap_or(0);
    format!("{LATEST}?t={stamp}")
}
const MAX_PACKAGE: usize = 32 * 1024 * 1024;

static OFFER: Mutex<Option<Offer>> = Mutex::new(None);

#[derive(Clone, PartialEq, Eq)]
pub struct Offer {
    pub version: String,
    pub url: String,
}

pub fn check_later(hwnd: HWND) {
    let hwnd = hwnd as isize;
    std::thread::Builder::new()
        .name("opaste-update".into())
        .spawn(move || {
            if let Ok(Some(offer)) = available() {
                if OFFER.lock().is_ok_and(|mut slot| {
                    *slot = Some(offer);
                    true
                }) {
                    unsafe { PostMessageW(hwnd as HWND, FOUND, 0, 0) };
                }
            }
        })
        .ok();
}

pub fn take() -> Option<Offer> {
    OFFER.lock().ok().and_then(|mut slot| slot.take())
}

pub fn available() -> Result<Option<Offer>, String> {
    // 发布页的跳转地址里就有版本号。不走 GitHub API，避免和同一网络里的其他请求共用每小时 60 次的限额。
    // 地址每次不同，避免系统一直返回程序启动时缓存的“最新版本”。
    let (code, landed) = locate(&latest_url())?;
    if code == 403 || code == 429 {
        return Err("GitHub 暂时限制了查询，请过一会儿再试".into());
    }
    if code != 200 {
        return Err(format!("更新服务器返回 {code}"));
    }
    let Some(tag) = tag_from_url(&landed) else {
        return Err("无法识别发布版本".into());
    };
    Ok(offer_from_tag(tag, CURRENT))
}

/// 下载完成后启动替换脚本，调用方再正常退出，避免覆盖正在运行的程序。
pub fn stage(offer: &Offer) -> Result<(), String> {
    if !allowed_download(&offer.url, &format!("v{}", offer.version)) {
        return Err("更新地址不属于 OPaste 的发布页".into());
    }
    let progress = Progress::open(&offer.version);
    let bytes = match fetch(&offer.url, MAX_PACKAGE, |read, total| {
        progress.download(read, total);
    }) {
        Ok(bytes) => bytes,
        Err(error) => return Err(error),
    };
    progress.install();
    if bytes.len() < 2 || &bytes[..2] != b"MZ" {
        return Err("下载到的不是可执行程序".into());
    }
    let root = std::env::temp_dir().join("opaste-update");
    if root.exists() {
        fs::remove_dir_all(&root).map_err(|e| e.to_string())?;
    }
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let package = root.join("opaste.exe");
    fs::write(&package, &bytes).map_err(|e| e.to_string())?;
    let destination = std::env::current_exe().map_err(|e| e.to_string())?;
    let script = root.join("apply.ps1");
    fs::write(
        &script,
        script_text(&package, &destination, std::process::id()),
    )
    .map_err(|e| e.to_string())?;
    std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("无法启动更新：{e}"))?;
    // 窗口留到进程退出，替换期间仍能看到“正在重新打开”。
    std::mem::forget(progress);
    Ok(())
}

fn script_text(package: &Path, destination: &Path, pid: u32) -> String {
    // 不用 Get-Process -Id：进程退出后它会直接报错，更新就停在半路，窗口也不会再打开。
    format!(
        "$ErrorActionPreference = 'Continue'\n\
         while (Get-Process -ErrorAction SilentlyContinue | Where-Object {{ $_.Id -eq {pid} }}) {{\n\
           Start-Sleep -Milliseconds 300\n\
         }}\n\
         $copied = $false\n\
         for ($i = 0; $i -lt 40; $i++) {{\n\
           try {{\n\
             Copy-Item -LiteralPath {package} -Destination {destination} -Force -ErrorAction Stop\n\
             $copied = $true\n\
             break\n\
           }} catch {{ Start-Sleep -Milliseconds 250 }}\n\
         }}\n\
         if ($copied) {{\n\
           Start-Process -FilePath {destination}\n\
         }} elseif (Test-Path -LiteralPath {destination}) {{\n\
           Start-Process -FilePath {destination}\n\
           '无法替换正在使用的程序' | Out-File -FilePath (Join-Path $env:TEMP 'opaste-update.log')\n\
         }}\n",
        pid = pid,
        package = ps_literal(package),
        destination = ps_literal(destination),
    )
}

fn ps_literal(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

fn locate(url: &str) -> Result<(u32, String), String> {
    let (code, landed, _) = exchange(url, false, 0, |_, _| {})?;
    Ok((code, landed))
}

fn fetch(
    url: &str,
    limit: usize,
    progress: impl FnMut(usize, Option<u64>),
) -> Result<Vec<u8>, String> {
    let (code, _, body) = exchange(url, true, limit, progress)?;
    if code == 403 || code == 429 {
        return Err("GitHub 暂时限制了下载，请过一会儿再试".into());
    }
    if code != 200 {
        return Err(format!("更新服务器返回 {code}"));
    }
    Ok(body)
}

fn exchange(
    url: &str,
    read_body: bool,
    limit: usize,
    mut progress: impl FnMut(usize, Option<u64>),
) -> Result<(u32, String, Vec<u8>), String> {
    let target = https_target(url)?;
    unsafe {
        let session = Handle(WinHttpOpen(
            wide("OPaste").as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ));
        if session.0.is_null() {
            return Err(http_error("无法连接更新服务器"));
        }
        WinHttpSetTimeouts(session.0, 5000, 5000, 15000, 60000);
        let redirects = 5u32;
        WinHttpSetOption(
            session.0,
            WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS,
            &redirects as *const u32 as *const _,
            4,
        );
        let host = wide(&target.host);
        let connection = Handle(WinHttpConnect(
            session.0,
            host.as_ptr(),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ));
        if connection.0.is_null() {
            return Err(http_error("无法连接更新服务器"));
        }
        let path = wide(&target.path);
        let request = Handle(WinHttpOpenRequest(
            connection.0,
            wide("GET").as_ptr(),
            path.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE | WINHTTP_FLAG_REFRESH,
        ));
        if request.0.is_null() {
            return Err(http_error("无法发起更新请求"));
        }
        let headers = wide("User-Agent: OPaste\r\nCache-Control: no-cache\r\nPragma: no-cache\r\n");
        if WinHttpSendRequest(
            request.0,
            headers.as_ptr(),
            headers.len() as u32 - 1,
            null(),
            0,
            0,
            0,
        ) == 0
            || WinHttpReceiveResponse(request.0, null_mut()) == 0
        {
            return Err(http_error("更新服务器没有响应"));
        }
        let landed = final_url(request.0)?;
        if !allowed_host(&landed) {
            return Err("更新下载被转到了未知地址".into());
        }
        let mut code = 0u32;
        let mut len = size_of::<u32>() as u32;
        let mut index = 0u32;
        if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            &mut code as *mut u32 as *mut _,
            &mut len,
            &mut index,
        ) == 0
        {
            return Err(http_error("无法读取更新服务器状态"));
        }
        let mut body = Vec::new();
        if !read_body {
            return Ok((code, landed, body));
        }
        let total = content_length(request.0);
        progress(0, total);
        loop {
            let mut chunk = [0u8; 8192];
            let mut read = 0u32;
            if WinHttpReadData(
                request.0,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut read,
            ) == 0
            {
                return Err(http_error("读取更新内容失败"));
            }
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() > limit {
                return Err("更新内容超出预期大小".into());
            }
            progress(body.len(), total);
        }
        Ok((code, landed, body))
    }
}

unsafe fn final_url(request: *mut core::ffi::c_void) -> Result<String, String> {
    let mut bytes = 0u32;
    WinHttpQueryOption(request, WINHTTP_OPTION_URL, null_mut(), &mut bytes);
    if bytes < 2 || bytes > 4096 {
        return Err("无法确认更新地址".into());
    }
    let mut buffer = vec![0u16; bytes as usize / 2];
    if WinHttpQueryOption(
        request,
        WINHTTP_OPTION_URL,
        buffer.as_mut_ptr().cast(),
        &mut bytes,
    ) == 0
    {
        return Err(http_error("无法确认更新地址"));
    }
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    Ok(String::from_utf16_lossy(&buffer[..end]))
}

fn https_target(url: &str) -> Result<Target, String> {
    let rest = url.strip_prefix("https://").ok_or("只接受加密连接")?;
    let (host, path) = rest.split_once('/').ok_or("更新地址无效")?;
    if host.is_empty() || host.contains([':', '@', '\\']) || path.contains('\\') {
        return Err("更新地址无效".into());
    }
    Ok(Target {
        host: host.to_string(),
        path: format!("/{path}"),
    })
}

struct Target {
    host: String,
    path: String,
}

struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn http_error(action: &str) -> String {
    format!("{action}（{}）", std::io::Error::last_os_error())
}

fn allowed_host(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '@']).next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    matches!(
        host,
        "api.github.com"
            | "github.com"
            | "release-assets.githubusercontent.com"
            | "objects.githubusercontent.com"
    )
}

fn tag_from_url(url: &str) -> Option<&str> {
    let rest = url.split_once("https://github.com/helloAristole/OPaste/releases/tag/")?.1;
    let tag = rest.split(['?', '#', '/']).next()?;
    version_parts(tag)?;
    Some(tag)
}

fn offer_from_tag(tag: &str, current: &str) -> Option<Offer> {
    if !newer(tag, current) {
        return None;
    }
    let version = tag.trim_start_matches('v');
    let url = format!(
        "https://github.com/helloAristole/OPaste/releases/download/{tag}/opaste.exe"
    );
    allowed_download(&url, tag).then_some(Offer {
        version: version.to_string(),
        url,
    })
}

fn allowed_download(url: &str, tag: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://github.com/helloAristole/OPaste/releases/download/")
    else {
        return false;
    };
    let Some((found, name)) = rest.split_once('/') else {
        return false;
    };
    found == tag && name == "opaste.exe"
}

fn newer(latest: &str, current: &str) -> bool {
    match (version_parts(latest), version_parts(current)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

fn version_parts(text: &str) -> Option<[u32; 3]> {
    let text = text.trim().trim_start_matches('v');
    let mut parts = text.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some([major, minor, patch])
}

fn content_length(request: *mut core::ffi::c_void) -> Option<u64> {
    unsafe {
        let mut buffer = [0u16; 32];
        let mut len = (buffer.len() * 2) as u32;
        let mut index = 0u32;
        if WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_CONTENT_LENGTH,
            null(),
            buffer.as_mut_ptr().cast(),
            &mut len,
            &mut index,
        ) == 0
        {
            return None;
        }
        let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..end]).trim().parse().ok()
    }
}

struct View {
    title: String,
    detail: String,
    percent: Option<u8>,
}

struct Progress {
    hwnd: HWND,
    view: Rc<RefCell<View>>,
}

impl Progress {
    fn open(version: &str) -> Self {
        let view = Rc::new(RefCell::new(View {
            title: format!("正在更新到 v{version}"),
            detail: format!("正在连接，准备下载 v{version}"),
            percent: None,
        }));
        let hwnd = unsafe { open_progress(Rc::as_ptr(&view)) };
        let progress = Self { hwnd, view };
        progress.paint();
        progress
    }

    fn download(&self, read: usize, total: Option<u64>) {
        let percent = total.and_then(|total| {
            if total == 0 {
                None
            } else {
                Some(((read as u64 * 100) / total).min(100) as u8)
            }
        });
        let detail = match (percent, total) {
            (Some(percent), _) => format!("正在下载  {percent}%"),
            (None, _) => format!("正在下载  {}", size_text(read)),
        };
        self.set(detail, percent);
    }

    fn install(&self) {
        self.set("下载完成，正在替换并重新打开".to_string(), Some(100));
    }

    fn set(&self, detail: String, percent: Option<u8>) {
        {
            let mut view = self.view.borrow_mut();
            if view.detail == detail && view.percent == percent {
                return;
            }
            view.detail = detail;
            view.percent = percent;
        }
        self.paint();
    }

    fn paint(&self) {
        if self.hwnd.is_null() {
            return;
        }
        unsafe {
            InvalidateRect(self.hwnd, null(), 0);
            UpdateWindow(self.hwnd);
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if !self.hwnd.is_null() {
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
        }
    }
}

fn size_text(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", (bytes / 1024).max(1))
    }
}

unsafe fn open_progress(view: *const RefCell<View>) -> HWND {
    let class = wide("OPaste.Update");
    let instance = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null());
    let wc = WNDCLASSW {
        lpfnWndProc: Some(progress_proc),
        hInstance: instance,
        hCursor: LoadCursorW(null_mut(), IDC_ARROW),
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return null_mut();
    }
    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        class.as_ptr(),
        wide("正在更新").as_ptr(),
        WS_POPUP,
        0,
        0,
        360,
        118,
        null_mut(),
        null_mut(),
        instance,
        null(),
    );
    if hwnd.is_null() {
        return null_mut();
    }
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, view as isize);
    let dpi = GetDpiForWindow(hwnd).max(96) as i32;
    let width = 360 * dpi / 96;
    let height = 118 * dpi / 96;
    let mut cursor = POINT::default();
    GetCursorPos(&mut cursor);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let work = if GetMonitorInfoW(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST), &mut info) != 0
    {
        info.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        }
    };
    SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        work.left + (work.right - work.left - width) / 2,
        work.top + (work.bottom - work.top - height) / 2,
        width,
        height,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
    hwnd
}

unsafe extern "system" fn progress_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return 1;
    }
    if msg != WM_PAINT {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let view = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<View>;
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(hwnd, &mut ps);
    if let Some(view) = view.as_ref().and_then(|view| view.try_borrow().ok()) {
        paint_progress(dc, hwnd, &view);
    }
    EndPaint(hwnd, &ps);
    0
}

unsafe fn paint_progress(dc: HDC, hwnd: HWND, view: &View) {
    let mut area = RECT::default();
    GetClientRect(hwnd, &mut area);
    let dpi = GetDpiForWindow(hwnd).max(96) as i32;
    let px = |n: i32| n * dpi / 96;
    let saved = SaveDC(dc);
    SetDCBrushColor(dc, 0xf4f1ee);
    FillRect(dc, &area, GetStockObject(DC_BRUSH));
    let font = CreateFontW(
        -px(16),
        0,
        0,
        0,
        600,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        0,
        0,
        CLEARTYPE_QUALITY as u32,
        0,
        wide("Microsoft YaHei UI").as_ptr(),
    );
    if !font.is_null() {
        SelectObject(dc, font);
    }
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, 0x30241c);
    let mut title = RECT {
        left: px(22),
        top: px(18),
        right: area.right - px(22),
        bottom: px(44),
    };
    DrawTextW(
        dc,
        wide(&view.title).as_ptr(),
        -1,
        &mut title,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
    );
    if !font.is_null() {
        DeleteObject(font);
    }
    let detail_font = CreateFontW(
        -px(13),
        0,
        0,
        0,
        400,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        0,
        0,
        CLEARTYPE_QUALITY as u32,
        0,
        wide("Microsoft YaHei UI").as_ptr(),
    );
    if !detail_font.is_null() {
        SelectObject(dc, detail_font);
    }
    SetTextColor(dc, 0x6b645f);
    let mut detail = RECT {
        left: px(22),
        top: px(46),
        right: area.right - px(22),
        bottom: px(70),
    };
    DrawTextW(
        dc,
        wide(&view.detail).as_ptr(),
        -1,
        &mut detail,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
    );
    let bar = RECT {
        left: px(22),
        top: px(82),
        right: area.right - px(22),
        bottom: px(90),
    };
    SetDCBrushColor(dc, 0xe4ddd6);
    FillRect(dc, &bar, GetStockObject(DC_BRUSH));
    let span = (bar.right - bar.left).max(1);
    let filled = match view.percent {
        Some(percent) => span * i32::from(percent) / 100,
        None => span / 3,
    };
    if filled > 0 {
        let done = RECT {
            left: bar.left,
            top: bar.top,
            right: bar.left + filled.min(span),
            bottom: bar.bottom,
        };
        SetDCBrushColor(dc, 0x188aff);
        FillRect(dc, &done, GetStockObject(DC_BRUSH));
    }
    if !detail_font.is_null() {
        DeleteObject(detail_font);
    }
    if saved != 0 {
        RestoreDC(dc, saved);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_newer_official_package_is_offered() {
        let offer = offer_from_tag("v0.5.2", "0.5.1").unwrap();
        assert_eq!(offer.version, "0.5.2");
        assert!(offer.url.ends_with("/v0.5.2/opaste.exe"));
        assert!(offer_from_tag("v0.5.2", "0.5.2").is_none());
        assert!(offer_from_tag("v0.5.2", "0.6.0").is_none());
        assert_eq!(
            tag_from_url("https://github.com/helloAristole/OPaste/releases/tag/v0.5.2"),
            Some("v0.5.2")
        );
        assert!(tag_from_url("https://github.com/helloAristole/OPaste/releases/latest").is_none());
        assert!(!allowed_download(
            "https://github.com/helloAristole/OPaste/releases/download/v0.5.2/../secret.zip",
            "v0.5.2"
        ));
        assert!(!allowed_host("http://github.com/helloAristole/OPaste"));
        assert!(allowed_host(
            "https://release-assets.githubusercontent.com/github-production-release-asset/"
        ));
    }
}
