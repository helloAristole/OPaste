//! 只从本仓库的 GitHub Release 更新两个程序文件。下载前核对地址，替换前先退出当前进程。
use std::fs;
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::Mutex;

use opaste::wide;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const FOUND: u32 = WM_APP + 5;
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const API: &str = "https://api.github.com/repos/helloAristole/OPaste/releases/latest";
const MAX_CATALOG: usize = 1024 * 1024;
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
    let body = fetch(API, MAX_CATALOG)?;
    let text = String::from_utf8(body).map_err(|_| "无法读取版本信息".to_string())?;
    Ok(release_from_body(&text, CURRENT))
}

/// 下载完成后启动替换脚本，调用方再正常退出，避免覆盖正在运行的程序。
pub fn stage(offer: &Offer) -> Result<(), String> {
    if !allowed_download(&offer.url, &format!("v{}", offer.version)) {
        return Err("更新地址不属于 OPaste 的发布页".into());
    }
    let bytes = fetch(&offer.url, MAX_PACKAGE)?;
    if bytes.len() < 4 || bytes[..4] != *b"PK\x03\x04" {
        return Err("下载到的不是压缩包".into());
    }
    let root = std::env::temp_dir().join("opaste-update");
    if root.exists() {
        fs::remove_dir_all(&root).map_err(|e| e.to_string())?;
    }
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let package = root.join("package.zip");
    fs::write(&package, &bytes).map_err(|e| e.to_string())?;
    let install = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .ok_or("无法确定程序所在目录")?
        .to_owned();
    let script = root.join("apply.ps1");
    fs::write(&script, script_text(&package, &root.join("files"), &install, std::process::id()))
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
    Ok(())
}

fn script_text(package: &Path, stage: &Path, install: &Path, pid: u32) -> String {
    // 只按压缩包根目录里的两个固定文件名解压，忽略其余路径。
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         try {{\n\
           while (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ Start-Sleep -Milliseconds 300 }}\n\
           Add-Type -AssemblyName System.IO.Compression.FileSystem\n\
           $dest = {install}\n\
           $stage = {stage}\n\
           New-Item -ItemType Directory -Path $stage | Out-Null\n\
           $zip = [System.IO.Compression.ZipFile]::OpenRead({package})\n\
           try {{\n\
             foreach ($name in 'opaste.exe','opaste-ocr.exe') {{\n\
               $entry = $zip.Entries | Where-Object {{ $_.FullName -eq $name }} | Select-Object -First 1\n\
               if (-not $entry) {{ throw \"missing $name\" }}\n\
               [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $stage $name), $true)\n\
               Copy-Item -LiteralPath (Join-Path $stage $name) -Destination (Join-Path $dest $name) -Force\n\
             }}\n\
           }} finally {{ $zip.Dispose() }}\n\
           Start-Process -FilePath (Join-Path $dest 'opaste.exe')\n\
         }} catch {{\n\
           $_ | Out-File -FilePath (Join-Path $env:TEMP 'opaste-update.log')\n\
         }}\n",
        pid = pid,
        install = ps_literal(install),
        stage = ps_literal(stage),
        package = ps_literal(package),
    )
}

fn ps_literal(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

fn fetch(url: &str, limit: usize) -> Result<Vec<u8>, String> {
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
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err(http_error("无法发起更新请求"));
        }
        let headers = wide("User-Agent: OPaste\r\nAccept: application/vnd.github+json\r\n");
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
            || code != 200
        {
            return Err(format!("更新服务器返回 {code}"));
        }
        let mut body = Vec::new();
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
        }
        Ok(body)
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

fn release_from_body(body: &str, current: &str) -> Option<Offer> {
    let tag = json_values(body, "tag_name").into_iter().next()?;
    if !newer(&tag, current) {
        return None;
    }
    let url = json_values(body, "browser_download_url")
        .into_iter()
        .find(|url| allowed_download(url, &tag))?;
    Some(Offer {
        version: tag.trim_start_matches('v').to_string(),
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
    found == tag
        && !rest[found.len() + 1..].contains('/')
        && name.starts_with("OPaste-")
        && name.ends_with("-win-x64.zip")
        && !name.contains("..")
        && !name.contains('\\')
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

fn json_values(body: &str, key: &str) -> Vec<String> {
    let marker = format!("\"{key}\":\"");
    let mut values = Vec::new();
    let mut rest = body;
    while let Some(found) = rest.find(&marker) {
        let value = &rest[found + marker.len()..];
        let mut index = 0;
        let bytes = value.as_bytes();
        while index < bytes.len() {
            if bytes[index] == b'\\' {
                index += 2;
                continue;
            }
            if bytes[index] == b'"' {
                values.push(value[..index].replace("\\/", "/"));
                rest = &value[index + 1..];
                break;
            }
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_newer_official_package_is_offered() {
        let body = r#"{"tag_name":"v0.5.2","assets":[
            {"name":"notes.txt","browser_download_url":"https://example.com/OPaste-0.5.2-win-x64.zip"},
            {"name":"OPaste-0.5.2-win-x64.zip","browser_download_url":"https://github.com/helloAristole/OPaste/releases/download/v0.5.2/OPaste-0.5.2-win-x64.zip"}
        ]}"#;
        let offer = release_from_body(body, "0.5.1").unwrap();
        assert_eq!(offer.version, "0.5.2");
        assert!(offer.url.contains("/v0.5.2/OPaste-0.5.2-win-x64.zip"));
        assert!(release_from_body(body, "0.5.2").is_none());
        assert!(release_from_body(body, "0.6.0").is_none());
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
