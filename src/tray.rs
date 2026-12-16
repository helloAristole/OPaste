use opaste::{icon::AppIcon, wide};
use std::mem::size_of;
use std::ptr::{null, null_mut};
use windows_sys::core::w;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const HISTORY: usize = 1;
pub const CAPTURE: usize = 2;
pub const STICK: usize = 3;
pub const TOGGLE: usize = 4;
pub const CLEAR: usize = 5;
pub const SETTINGS: usize = 6;
pub const EXIT: usize = 7;
pub const CANCEL_OCR: usize = 8;
pub const MENU: usize = 9;
pub const UPDATE: usize = 10;
pub const EVENT: u32 = WM_APP + 1;
pub const WRITE_FAILED: u32 = WM_APP + 2;
const TRAY: u32 = WM_APP + 3;
pub const SAVED: u32 = WM_APP + 4;

pub fn message(text: &str, style: MESSAGEBOX_STYLE) -> i32 {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(text).as_ptr(),
            w!("OPaste"),
            style | MB_SETFOREGROUND,
        )
    }
}

pub fn confirm(text: &str) -> bool {
    message(text, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) == IDYES
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    // 不在窗口过程里打开模态面板，避免嵌套派发时重入应用状态。
    match msg {
        TRAY => {
            match lp as u32 {
                WM_LBUTTONUP => {
                    PostMessageW(hwnd, EVENT, HISTORY, 0);
                }
                WM_RBUTTONUP => {
                    PostMessageW(hwnd, EVENT, MENU, 0);
                }
                _ => {}
            }
            0
        }
        WM_CLOSE | WM_ENDSESSION if msg == WM_CLOSE || wp != 0 => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub struct Tray {
    pub hwnd: HWND,
    pub restored: u32,
    data: NOTIFYICONDATAW,
    listening: bool,
    keys: [u8; 3],
    registered: [bool; 3],
}

impl Tray {
    pub fn create(keys: [u8; 3]) -> Result<Self, String> {
        unsafe {
            let instance = GetModuleHandleW(null());
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance,
                lpszClassName: w!("OPaste.Tray"),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err("无法注册托盘窗口".into());
            }
            // 隐藏顶层窗口可接收资源管理器重启时的 TaskbarCreated 广播。
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.lpszClassName,
                w!("OPaste"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                return Err("无法创建托盘窗口".into());
            }
            let data = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: TRAY,
                ..Default::default()
            };
            Ok(Self {
                hwnd,
                keys,
                data,
                listening: false,
                registered: [false; 3],
                restored: RegisterWindowMessageW(w!("TaskbarCreated")),
            })
        }
    }

    pub fn register_keys(&mut self) {
        let mut failed = Vec::new();
        for (i, key) in self.keys.iter().enumerate() {
            self.registered[i] = unsafe {
                RegisterHotKey(self.hwnd, *key as i32, MOD_ALT | MOD_NOREPEAT, *key as u32) != 0
            };
            if !self.registered[i] {
                failed.push(format!("Alt+{}", char::from(*key)));
            }
        }
        if !failed.is_empty() {
            message(
                &format!(
                    "快捷键 {} 已被占用或不可用。可从托盘操作，或在设置中更换快捷键。",
                    failed.join("、")
                ),
                MB_ICONWARNING,
            );
        }
    }

    // 注册编号跟随字母，互换动作时不需要先释放已占用的组合键。
    pub fn hotkey_command(&self, id: usize) -> Option<usize> {
        let index = self.keys.iter().position(|&key| key as usize == id)?;
        self.registered[index].then_some([HISTORY, CAPTURE, STICK][index])
    }

    pub fn update_keys(
        &mut self,
        keys: [u8; 3],
        save: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        if self.keys == keys {
            return save();
        }
        // 先申请新增热键。申请冲突或保存失败时只释放本次申请的热键。
        let mut added = Vec::new();
        let result = (|| {
            for key in keys {
                if self.hotkey_command(key as usize).is_some() {
                    continue;
                }
                let ok = unsafe {
                    RegisterHotKey(self.hwnd, key as i32, MOD_ALT | MOD_NOREPEAT, key as u32)
                };
                if ok == 0 {
                    return Err(format!(
                        "Alt + {} 已被占用或不可用，请换一个字母。",
                        char::from(key)
                    ));
                }
                added.push(key);
            }
            save()
        })();
        if let Err(error) = result {
            for key in added {
                unsafe {
                    UnregisterHotKey(self.hwnd, key as i32);
                }
            }
            return Err(error);
        }
        for (index, key) in self.keys.into_iter().enumerate() {
            if self.registered[index] && !keys.contains(&key) {
                unsafe {
                    UnregisterHotKey(self.hwnd, key as i32);
                }
            }
        }
        self.keys = keys;
        self.registered = [true; 3];
        Ok(())
    }

    pub fn listen(&mut self, enabled: bool) -> Result<(), String> {
        if enabled == self.listening {
            return Ok(());
        }
        unsafe {
            if enabled {
                if AddClipboardFormatListener(self.hwnd) == 0 {
                    return Err("无法启用剪贴板通知".into());
                }
            } else {
                RemoveClipboardFormatListener(self.hwnd);
            }
        }
        self.listening = enabled;
        Ok(())
    }

    pub fn display(&mut self, add: bool) -> Result<(), String> {
        let text = if self.listening {
            "OPaste · 正在记录"
        } else {
            "OPaste · 已暂停"
        };
        let tip = wide(text);
        self.data.szTip[..tip.len()].copy_from_slice(&tip);
        let icon = AppIcon::tray(self.listening)?;
        self.data.hIcon = icon.handle();
        let operation = if add { NIM_ADD } else { NIM_MODIFY };
        let ok = unsafe { Shell_NotifyIconW(operation, &self.data) };
        self.data.hIcon = null_mut();
        if ok == 0 {
            return Err("无法显示 OPaste 托盘图标".into());
        }
        Ok(())
    }

    pub fn notify(&self, text: &str) {
        let mut data = self.data;
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_INFO;
        data.szInfoTitle[..6].copy_from_slice(&wide("OPaste")[..6]);
        for (slot, unit) in data.szInfo.iter_mut().take(255).zip(text.encode_utf16()) {
            *slot = unit;
        }
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    pub fn menu(&self, recognizing: bool, update: Option<&str>) -> usize {
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return 0;
            }
            let item = |id, title: &str| {
                AppendMenuW(menu, MF_STRING, id, wide(title).as_ptr());
            };
            for (i, name) in ["剪贴板历史", "截图与识别", "贴图 / 便签"]
                .iter()
                .enumerate()
            {
                item(i + 1, &format!("{name}\tAlt+{}", char::from(self.keys[i])));
            }
            if recognizing {
                item(CANCEL_OCR, "取消文字识别");
            }
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            item(
                TOGGLE,
                if self.listening {
                    "暂停记录"
                } else {
                    "开启记录"
                },
            );
            item(CLEAR, "清空未收藏、未置顶的历史…");
            item(SETTINGS, "设置…");
            item(
                UPDATE,
                match update {
                    Some(version) => format!("更新到 {version}"),
                    None => "检查更新".to_string(),
                }
                .as_str(),
            );
            item(EXIT, "退出 OPaste");
            let mut p = POINT::default();
            GetCursorPos(&mut p);
            SetForegroundWindow(self.hwnd);
            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                p.x,
                p.y,
                0,
                self.hwnd,
                null(),
            );
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            command as usize
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let _ = self.listen(false);
        unsafe {
            for (index, registered) in self.registered.iter().enumerate() {
                if *registered {
                    UnregisterHotKey(self.hwnd, self.keys[index] as i32);
                }
            }
            Shell_NotifyIconW(NIM_DELETE, &self.data);
            DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swapping_keys_only_changes_dispatch_after_save() {
        let mut tray = Tray::create(*b"VSP").unwrap();
        // 模拟已占用的三个字母，不实际注册桌面全局快捷键。
        tray.registered = [true; 3];
        assert!(tray
            .update_keys(*b"SVP", || Err("保存失败".into()))
            .is_err());
        assert_eq!(tray.hotkey_command(b'V' as usize), Some(HISTORY));
        assert_eq!(tray.hotkey_command(b'S' as usize), Some(CAPTURE));
        tray.update_keys(*b"SVP", || Ok(())).unwrap();
        assert_eq!(tray.hotkey_command(b'S' as usize), Some(HISTORY));
        assert_eq!(tray.hotkey_command(b'V' as usize), Some(CAPTURE));
        assert_eq!(tray.hotkey_command(b'P' as usize), Some(STICK));
        assert_eq!(tray.hotkey_command(b'X' as usize), None);
        tray.registered = [false; 3];
    }
}
