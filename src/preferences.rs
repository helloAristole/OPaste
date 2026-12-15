//! 设置窗口采用左侧导航、右侧分行的布局，只在打开时占用一个窗口。
use crate::settings::{parse_excluded, Settings, MIB};
use opaste::{icon::AppIcon, wide, Limits};
use std::cell::Cell;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::core::w;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
    Graphics::{Dwm::*, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Controls::{
            CheckDlgButton, IsDlgButtonChecked, BST_CHECKED, DRAWITEMSTRUCT, EM_SETLIMITTEXT,
            EM_SETSEL, ODS_SELECTED,
        },
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{GetFocus, SetFocus},
        WindowsAndMessaging::*,
    },
};

const STATUS: i32 = 100;
const TOGGLE: i32 = 101;
const STARTUP: i32 = 102;
const HISTORY_KEY: i32 = 110;
const CAPTURE_KEY: i32 = 111;
const PIN_KEY: i32 = 112;
const KEYS: [i32; 3] = [HISTORY_KEY, CAPTURE_KEY, PIN_KEY];
const LENS: i32 = 120;
const WINDOWS_ONLY: i32 = 121;
const PIN_OCR: i32 = 122;
const DARK_MODE: i32 = 123;
const CHECKBOXES: [i32; 5] = [STARTUP, LENS, WINDOWS_ONLY, PIN_OCR, DARK_MODE];
const TEXT_DAYS: i32 = 130;
const IMAGE_DAYS: i32 = 131;
const FILE_DAYS: i32 = 132;
const PER_KIND: i32 = 133;
const TOTAL_MIB: i32 = 134;
const EXCLUDED: i32 = 140;
const DEFAULTS: i32 = 150;
const CLOSE: i32 = 160;
const REQUEST: u32 = WM_APP + 40;
fn ui() -> opaste::Palette {
    #[cfg(test)]
    {
        opaste::LIGHT
    }
    #[cfg(not(test))]
    {
        opaste::palette()
    }
}
const SIDE: i32 = 208;

pub enum Action {
    Handled,
    Close,
    Toggle,
    Save,
}

pub struct Window {
    hwnd: HWND,
    class: Vec<u16>,
    pub startup_command: Option<Vec<u16>>,
}

struct Chrome {
    heading: HFONT,
    title: HFONT,
    symbols: HFONT,
    body: HFONT,
    small: HFONT,
    white: HBRUSH,
    logo: AppIcon,
    dpi: i32,
    section: Cell<i32>,
}

struct Row {
    id: i32,
    area: RECT,
    control: RECT,
    title: &'static str,
    detail: &'static str,
    wide: bool,
}

struct Form {
    size: (i32, i32),
    nav: [RECT; 5],
    card: RECT,
    title: RECT,
    close: RECT,
    defaults: RECT,
    cancel: RECT,
    save: RECT,
    rows: Vec<Row>,
}

impl Window {
    pub fn hidden(config: &Settings, recording: bool) -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let class = wide(&format!(
            "OPaste.Settings.{}",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        unsafe {
            let instance = GetModuleHandleW(null());
            // 数值是图标资源编号，不是指针。
            #[allow(clippy::manual_dangling_ptr)]
            let icon = 1usize as *const u16;
            let atom = RegisterClassW(&WNDCLASSW {
                style: CS_DROPSHADOW,
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                lpfnWndProc: Some(window_proc),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hIcon: LoadIconW(instance, icon),
                ..Default::default()
            });
            if atom == 0 {
                return Err(format!(
                    "无法注册设置窗口：{}",
                    std::io::Error::last_os_error()
                ));
            }
            let hwnd = CreateWindowExW(
                WS_EX_APPWINDOW,
                class.as_ptr(),
                w!("OPaste 设置"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                UnregisterClassW(class.as_ptr(), instance);
                return Err(format!(
                    "无法创建设置窗口：{}",
                    std::io::Error::last_os_error()
                ));
            }
            let round = DWMWCP_ROUND;
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                std::ptr::from_ref(&round).cast(),
                size_of::<i32>() as u32,
            );
            let window = Self {
                hwnd,
                class,
                startup_command: None,
            };
            // 先让 Window 接管句柄，字体或图标创建失败时也会销毁窗口并注销窗口类。
            let dpi = fitted_dpi(GetDpiForWindow(hwnd).max(96) as i32, work_area(hwnd));
            let chrome = Box::new(Chrome::new(dpi, 0)?);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(chrome) as isize);
            window.controls()?;
            window.arrange(true);
            window.set_recording(recording);
            window.populate(config);
            if window.read()? != *config {
                return Err("设置窗口未能完整加载当前配置".into());
            }
            Ok(window)
        }
    }

    pub fn activate(&self) {
        unsafe {
            ShowWindow(self.hwnd, SW_SHOW);
            SetForegroundWindow(self.hwnd);
        }
    }

    pub fn handle(&self, msg: &MSG) -> Option<Action> {
        // 单字母编辑框点击后直接替换，避免光标落在字母后面时输入无效。
        if msg.message == WM_LBUTTONDOWN
            && !msg.hwnd.is_null()
            && KEYS
                .iter()
                .any(|&id| unsafe { GetDlgItem(self.hwnd, id) } == msg.hwnd)
        {
            unsafe {
                SetFocus(msg.hwnd);
                SendMessageW(msg.hwnd, EM_SETSEL, 0, -1);
            }
            return Some(Action::Handled);
        }
        if msg.hwnd == self.hwnd && msg.message == REQUEST {
            return Some(match msg.wParam as i32 {
                IDOK => Action::Save,
                IDCANCEL => Action::Close,
                TOGGLE => Action::Toggle,
                DEFAULTS => {
                    self.populate(&Settings::default());
                    Action::Handled
                }
                _ => Action::Handled,
            });
        }
        if unsafe { IsDialogMessageW(self.hwnd, msg) } != 0 {
            return Some(Action::Handled);
        }
        None
    }

    fn controls(&self) -> Result<(), String> {
        self.child(w!("STATIC"), "", 0, STATUS)?;
        let edits = [
            (KEYS[0], ES_CENTER | ES_UPPERCASE | ES_AUTOHSCROLL),
            (KEYS[1], ES_CENTER | ES_UPPERCASE | ES_AUTOHSCROLL),
            (KEYS[2], ES_CENTER | ES_UPPERCASE | ES_AUTOHSCROLL),
            (TEXT_DAYS, ES_CENTER | ES_NUMBER | ES_AUTOHSCROLL),
            (IMAGE_DAYS, ES_CENTER | ES_NUMBER | ES_AUTOHSCROLL),
            (FILE_DAYS, ES_CENTER | ES_NUMBER | ES_AUTOHSCROLL),
            (PER_KIND, ES_CENTER | ES_NUMBER | ES_AUTOHSCROLL),
            (TOTAL_MIB, ES_CENTER | ES_NUMBER | ES_AUTOHSCROLL),
            (EXCLUDED, ES_AUTOHSCROLL),
        ];
        for (id, style) in edits {
            self.child(w!("EDIT"), "", style as u32, id)?;
        }
        for id in CHECKBOXES {
            self.child(w!("BUTTON"), "", BS_AUTOCHECKBOX as u32, id)?;
        }
        for (id, text) in [
            (TOGGLE, "暂停记录"),
            (DEFAULTS, "恢复默认"),
            (IDCANCEL, "取消"),
            (IDOK, "保存"),
            (CLOSE, "×"),
        ] {
            self.child(w!("BUTTON"), text, BS_OWNERDRAW as u32, id)?;
        }
        unsafe {
            for id in KEYS {
                SendDlgItemMessageW(self.hwnd, id, EM_SETLIMITTEXT, 1, 0);
            }
        }
        Ok(())
    }

    fn child(&self, class: *const u16, text: &str, style: u32, id: i32) -> Result<(), String> {
        let chrome = chrome(self.hwnd);
        let font = if KEYS.contains(&id) || id == CLOSE {
            chrome.title
        } else {
            chrome.body
        };
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class,
                wide(text).as_ptr(),
                WS_CHILD
                    | if id == STATUS {
                        0
                    } else {
                        WS_VISIBLE | WS_TABSTOP
                    }
                    | style,
                0,
                0,
                1,
                1,
                self.hwnd,
                id as HMENU,
                GetModuleHandleW(null()),
                null(),
            )
        };
        if hwnd.is_null() {
            return Err(format!(
                "无法创建设置控件：{}",
                std::io::Error::last_os_error()
            ));
        }
        unsafe { SendMessageW(hwnd, WM_SETFONT, font as usize, 0) };
        Ok(())
    }

    fn arrange(&self, center: bool) {
        unsafe { layout_window(self.hwnd, center) };
    }

    fn set_text(&self, id: i32, value: &str) {
        unsafe { SetDlgItemTextW(self.hwnd, id, wide(value).as_ptr()) };
    }

    fn text(&self, id: i32) -> Result<String, String> {
        unsafe {
            let field = GetDlgItem(self.hwnd, id);
            let len = GetWindowTextLengthW(field);
            let mut buffer = vec![0; len as usize + 1];
            if field.is_null() || GetWindowTextW(field, buffer.as_mut_ptr(), len + 1) != len {
                return Err("无法读取设置项".into());
            }
            String::from_utf16(&buffer[..len as usize]).map_err(|_| "输入包含无效字符".into())
        }
    }

    pub fn set_recording(&self, enabled: bool) {
        if enabled {
            self.set_text(STATUS, "正在记录");
            self.set_text(TOGGLE, "暂停记录");
        } else {
            self.set_text(STATUS, "已暂停");
            self.set_text(TOGGLE, "开启记录");
        }
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
    }

    pub fn load_startup(&mut self, command: Option<Vec<u16>>) {
        unsafe { CheckDlgButton(self.hwnd, STARTUP, u32::from(command.is_some())) };
        self.startup_command = command;
    }

    pub fn startup_enabled(&self) -> bool {
        unsafe { IsDlgButtonChecked(self.hwnd, STARTUP) == BST_CHECKED }
    }

    fn populate(&self, config: &Settings) {
        for (id, key) in KEYS.into_iter().zip(config.keys) {
            self.set_text(id, &char::from(key).to_string());
        }
        for (id, enabled) in [
            (STARTUP, false),
            (LENS, config.show_lens),
            (WINDOWS_ONLY, config.windows_only),
            (PIN_OCR, config.pin_ocr),
            (DARK_MODE, config.dark_mode),
        ] {
            unsafe { CheckDlgButton(self.hwnd, id, u32::from(enabled)) };
        }
        let limits = config.limits;
        self.set_text(TEXT_DAYS, &limits.text_days.to_string());
        self.set_text(IMAGE_DAYS, &limits.image_days.to_string());
        self.set_text(FILE_DAYS, &limits.file_days.to_string());
        self.set_text(PER_KIND, &limits.per_kind.to_string());
        self.set_text(TOTAL_MIB, &(limits.bytes / MIB).to_string());
        self.set_text(EXCLUDED, &config.excluded.join(", "));
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
    }

    pub fn read(&self) -> Result<Settings, String> {
        let mut keys = [0; 3];
        for (index, id) in KEYS.into_iter().enumerate() {
            let input = self.text(id)?;
            if input.len() != 1 || !input.as_bytes()[0].is_ascii_alphabetic() {
                return Err("每个快捷键请填写一个 A 到 Z 的英文字母。".into());
            }
            let key = input.as_bytes()[0].to_ascii_uppercase();
            if keys.contains(&key) {
                return Err(format!(
                    "快捷键 Alt + {} 重复，请换一个字母。",
                    char::from(key)
                ));
            }
            keys[index] = key;
        }
        let count = |id, label: &str| {
            self.text(id)?
                .parse::<u32>()
                .map_err(|_| format!("{label}应为 0 至 4294967295 之间的整数。"))
        };
        let bytes = self
            .text(TOTAL_MIB)?
            .parse::<u64>()
            .ok()
            .and_then(|n| n.checked_mul(MIB))
            .ok_or("请填写有效的总容量（MiB）。")?;
        let limits = Limits {
            text_days: count(TEXT_DAYS, "文本保留天数")?,
            image_days: count(IMAGE_DAYS, "图片保留天数")?,
            file_days: count(FILE_DAYS, "文件保留天数")?,
            per_kind: count(PER_KIND, "每类条数")?,
            bytes,
        };
        let checked = |id| unsafe { IsDlgButtonChecked(self.hwnd, id) == BST_CHECKED };
        Ok(Settings {
            keys,
            limits,
            excluded: parse_excluded(self.text(EXCLUDED)?.trim())?,
            show_lens: checked(LENS),
            windows_only: checked(WINDOWS_ONLY),
            pin_ocr: checked(PIN_OCR),
            dark_mode: checked(DARK_MODE),
        })
    }

    pub fn confirm_changes(&self, old: &Settings, new: &Settings) -> bool {
        let mut warnings = Vec::new();
        let before = old.limits;
        let after = new.limits;
        // 0 表示不限。只放宽上限时不会因为本次修改而删除历史。
        let tighter = |old: u32, new: u32| new > 0 && (old == 0 || new < old);
        if tighter(before.text_days, after.text_days)
            || tighter(before.image_days, after.image_days)
            || tighter(before.file_days, after.file_days)
            || tighter(before.per_kind, after.per_kind)
            || (after.bytes > 0 && (before.bytes == 0 || after.bytes < before.bytes))
        {
            warnings.push("新的历史限制可能在下次写入或清理时永久删除超限的普通记录。");
        }
        if old
            .excluded
            .iter()
            .any(|app| !new.excluded.iter().any(|n| n.eq_ignore_ascii_case(app)))
        {
            warnings.push("移出排除列表的程序，其复制内容可能会被记录。");
        }
        if warnings.is_empty() {
            return true;
        }
        warnings.push("确认保存这些更改吗？");
        unsafe {
            MessageBoxW(
                self.hwnd,
                wide(&warnings.join("\n\n")).as_ptr(),
                w!("OPaste 设置"),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            ) == IDYES
        }
    }

    pub fn error(&self, error: &str) {
        unsafe {
            MessageBoxW(
                self.hwnd,
                wide(error).as_ptr(),
                w!("OPaste 设置"),
                MB_ICONWARNING,
            );
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.hwnd);
            UnregisterClassW(self.class.as_ptr(), GetModuleHandleW(null()));
        }
    }
}

impl Chrome {
    fn new(dpi: i32, section: i32) -> Result<Self, String> {
        let font = |size, weight, family: &str| unsafe {
            CreateFontW(
                -px(dpi, size),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                CLEARTYPE_QUALITY as u32,
                0,
                wide(family).as_ptr(),
            )
        };
        let family = "Microsoft YaHei UI";
        let look = Self {
            logo: AppIcon::logo(px(dpi, 32))?,
            heading: font(23, FW_SEMIBOLD as i32, family),
            title: font(16, FW_SEMIBOLD as i32, family),
            symbols: font(17, FW_NORMAL as i32, "Segoe MDL2 Assets"),
            body: font(14, FW_NORMAL as i32, family),
            small: font(13, FW_NORMAL as i32, family),
            white: unsafe { CreateSolidBrush(bgr(ui().page)) },
            dpi,
            section: Cell::new(section),
        };
        if look.fonts().iter().any(|font| font.is_null()) || look.white.is_null() {
            return Err("无法创建设置界面字体".into());
        }
        Ok(look)
    }

    fn fonts(&self) -> [HFONT; 5] {
        [
            self.heading,
            self.title,
            self.symbols,
            self.body,
            self.small,
        ]
    }
}

impl Drop for Chrome {
    fn drop(&mut self) {
        unsafe {
            for font in self.fonts() {
                DeleteObject(font);
            }
            DeleteObject(self.white);
        }
    }
}

fn px(dpi: i32, value: i32) -> i32 {
    (value * dpi + 48) / 96
}

fn bgr(color: u32) -> u32 {
    ((color & 0xff) << 16) | (color & 0xff00) | ((color >> 16) & 0xff)
}

fn rect(x: i32, y: i32, width: i32, height: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    }
}

fn inset(r: RECT, n: i32) -> RECT {
    RECT {
        left: r.left + n,
        top: r.top + n,
        right: r.right - n,
        bottom: r.bottom - n,
    }
}

// 导航名称、系统图标与页首说明按同一顺序排列。
const NAV: [(&str, &str, &str); 5] = [
    ("常规", "\u{e77f}", "设置登录时的启动方式和剪贴板记录状态。"),
    (
        "快捷键",
        "\u{e765}",
        "点击右侧字母键，输入 A 到 Z 中的一个字母。组合键不能重复。",
    ),
    ("截图", "\u{e722}", "设置截图时的放大镜和窗口定位方式。"),
    ("贴图", "\u{e718}", "设置图片贴到桌面后的文字识别方式。"),
    (
        "历史与隐私",
        "\u{e81c}",
        "设置保留期限、存储上限和排除程序。数值为 0 表示不限制。",
    ),
];
impl Row {
    fn key_badge(&self, dpi: i32) -> Option<(RECT, &'static str, u32, u32)> {
        let (icon, ink, fill) = match self.id {
            HISTORY_KEY => (NAV[0].1, ui().blue, 0xeaf2ff),
            CAPTURE_KEY => (NAV[2].1, 0x00846f, 0xe5f7f3),
            PIN_KEY => (NAV[3].1, 0x7653d5, 0xf1edff),
            _ => return None,
        };
        let size = px(dpi, 40);
        let top = (self.area.top + self.area.bottom - size) / 2;
        Some((
            rect(self.area.left + px(dpi, 20), top, size, size),
            icon,
            ink,
            fill,
        ))
    }
}

fn form(dpi: i32, page: i32) -> Form {
    let p = |n| px(dpi, n);
    let mut nav = [RECT::default(); 5];
    for (index, item) in nav.iter_mut().enumerate() {
        *item = rect(p(14), p(98 + index as i32 * 48), p(SIDE - 28), p(40));
    }
    let specs: &[(&str, &str, i32, bool)] = match page {
        0 => &[
            (
                "开机自启",
                "登录 Windows 后自动启动 OPaste 并在系统托盘运行。",
                STARTUP,
                false,
            ),
            (
                "剪贴板历史",
                "仅保存在本机，未加密。记录开关立即生效。",
                TOGGLE,
                false,
            ),
            (
                "黑夜模式",
                "关闭时使用白天模式。保存后，剪贴板、截图和设置一起切换。",
                DARK_MODE,
                false,
            ),
        ],
        1 => &[
            (
                "剪贴板历史",
                "查看、搜索并粘贴之前复制的内容",
                KEYS[0],
                false,
            ),
            ("屏幕截图", "框选区域或捕捉整个窗口", KEYS[1], false),
            ("置顶贴图", "将剪贴板内容贴到桌面上", KEYS[2], false),
        ],
        2 => &[
            (
                "像素放大镜",
                "框选时显示鼠标下的原始像素和颜色",
                LENS,
                false,
            ),
            (
                "仅定位窗口",
                "默认不选中窗口内部的子控件",
                WINDOWS_ONLY,
                false,
            ),
        ],
        3 => &[(
            "自动识别文字",
            "图片贴出后在本机识别，不写入剪贴板。关闭后仍可按 Shift + C。",
            PIN_OCR,
            false,
        )],
        _ => &[
            (
                "文本保留",
                "普通文本超过天数后删除。0 表示不限。",
                TEXT_DAYS,
                false,
            ),
            (
                "图片保留",
                "普通图片超过天数后删除。0 表示不限。",
                IMAGE_DAYS,
                false,
            ),
            (
                "文件保留",
                "文件路径超过天数后删除。0 表示不限。",
                FILE_DAYS,
                false,
            ),
            (
                "每类条数",
                "每一类历史的数量上限。0 表示不限。",
                PER_KIND,
                false,
            ),
            (
                "总容量",
                "按原始内容计算，单位是 MiB。0 表示不限。",
                TOTAL_MIB,
                false,
            ),
            (
                "排除程序",
                "填写 .exe 文件名，多个用英文逗号分隔。",
                EXCLUDED,
                true,
            ),
        ],
    };
    let card_x = p(SIDE + 32);
    let mut y = p(100);
    let card_w = p(868) - card_x;
    let mut rows = Vec::new();
    for (title, detail, id, wide) in specs.iter().copied() {
        let height = if wide {
            p(104)
        } else if page == 4 {
            p(64)
        } else {
            p(88)
        };
        let area = rect(card_x, y, card_w, height);
        let center = area.top + height / 2;
        let control = if wide {
            rect(
                area.left + p(20),
                area.bottom - p(46),
                card_w - p(40),
                p(32),
            )
        } else if id == TOGGLE {
            rect(area.right - p(128), center - p(17), p(104), p(34))
        } else if CHECKBOXES.contains(&id) {
            rect(area.right - p(46), center - p(11), p(22), p(22))
        } else if KEYS.contains(&id) {
            rect(area.right - p(68), center - p(18), p(44), p(36))
        } else {
            rect(area.right - p(132), center - p(16), p(108), p(32))
        };
        rows.push(Row {
            id,
            area,
            control,
            title,
            detail,
            wide,
        });
        y += height;
    }
    Form {
        size: (p(900), p(620)),
        nav,
        card: rect(card_x, p(100), card_w, y - p(100)),
        title: rect(card_x, p(24), card_w - p(40), p(34)),
        close: rect(p(856), p(20), p(24), p(24)),
        defaults: rect(p(20), p(566), p(140), p(36)),
        cancel: rect(p(674), p(566), p(86), p(36)),
        save: rect(p(772), p(566), p(96), p(36)),
        rows,
    }
}

fn is_edit(id: i32) -> bool {
    KEYS.contains(&id)
        || matches!(
            id,
            TEXT_DAYS | IMAGE_DAYS | FILE_DAYS | PER_KIND | TOTAL_MIB | EXCLUDED
        )
}

unsafe fn work_area(hwnd: HWND) -> RECT {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info);
    info.rcWork
}

fn fitted_dpi(dpi: i32, work: RECT) -> i32 {
    let width = work.right - work.left;
    let height = work.bottom - work.top;
    if width <= 0 || height <= 0 {
        return dpi;
    }
    // 高缩放笔记本上按工作区收紧整套布局，避免底部的保存按钮落在任务栏下方。
    dpi.min((width - 24) * 96 / 900)
        .min((height - 24) * 96 / 620)
        .max(1)
}

unsafe fn layout_window(hwnd: HWND, center: bool) {
    let look = chrome(hwnd);
    let dpi = look.dpi;
    let form = form(dpi, look.section.get());
    let work = work_area(hwnd);
    let (x, y) = if center {
        (
            work.left + (work.right - work.left - form.size.0) / 2,
            work.top + (work.bottom - work.top - form.size.1) / 2,
        )
    } else {
        let mut current = RECT::default();
        GetWindowRect(hwnd, &mut current);
        (
            current
                .left
                .clamp(work.left, (work.right - form.size.0).max(work.left)),
            current
                .top
                .clamp(work.top, (work.bottom - form.size.1).max(work.top)),
        )
    };
    SetWindowPos(
        hwnd,
        null_mut(),
        x,
        y,
        form.size.0,
        form.size.1,
        SWP_NOZORDER | SWP_NOACTIVATE,
    );
    let movable = [
        STARTUP,
        TOGGLE,
        KEYS[0],
        KEYS[1],
        KEYS[2],
        LENS,
        WINDOWS_ONLY,
        PIN_OCR,
        DARK_MODE,
        TEXT_DAYS,
        IMAGE_DAYS,
        FILE_DAYS,
        PER_KIND,
        TOTAL_MIB,
        EXCLUDED,
    ];
    for id in movable {
        let child = GetDlgItem(hwnd, id);
        if let Some(row) = form.rows.iter().find(|row| row.id == id) {
            let area = if is_edit(id) {
                // 原生编辑框只占文字区，避免白色矩形盖住外层圆角。
                let mut area = inset(row.control, px(dpi, 6));
                let height = px(dpi, if KEYS.contains(&id) { 22 } else { 20 });
                area.top = (row.control.top + row.control.bottom - height) / 2;
                area.bottom = area.top + height;
                area
            } else {
                row.control
            };
            ShowWindow(child, SW_SHOW);
            SetWindowPos(
                child,
                null_mut(),
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        } else {
            ShowWindow(child, SW_HIDE);
        }
    }
    for (id, area) in [
        (CLOSE, form.close),
        (DEFAULTS, form.defaults),
        (IDCANCEL, form.cancel),
        (IDOK, form.save),
    ] {
        let child = GetDlgItem(hwnd, id);
        ShowWindow(child, SW_SHOW);
        SetWindowPos(
            child,
            null_mut(),
            area.left,
            area.top,
            area.right - area.left,
            area.bottom - area.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn hit(area: RECT, x: i32, y: i32) -> bool {
    x >= area.left && y >= area.top && x < area.right && y < area.bottom
}

fn chrome(hwnd: HWND) -> &'static Chrome {
    unsafe {
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Chrome;
        pointer.as_ref().expect("设置窗口状态已释放")
    }
}

fn blend(pixel: &mut u32, color: u32, coverage: f32) {
    let a = (coverage.clamp(0.0, 1.0) * 256.0) as u32;
    let b = 256 - a;
    let rb = ((*pixel & 0xff00ff) * b + (color & 0xff00ff) * a) >> 8;
    let g = ((*pixel & 0xff00) * b + (color & 0xff00) * a) >> 8;
    *pixel = (rb & 0xff00ff) | (g & 0xff00);
}

fn round(pixels: &mut [u32], width: i32, area: RECT, radius: i32, color: u32) {
    let radius = radius
        .min((area.right - area.left) / 2)
        .min((area.bottom - area.top) / 2);
    let height = pixels.len() as i32 / width;
    for y in area.top.max(0)..area.bottom.min(height) {
        let row = &mut pixels[(y * width) as usize..(y * width + width) as usize];
        let edge = (y - area.top).min(area.bottom - 1 - y);
        let left = area.left.max(0);
        let right = area.right.min(width);
        if edge >= radius {
            row[left as usize..right as usize].fill(color);
            continue;
        }
        let dy = (radius - edge) as f32 - 0.5;
        for x in left..right.min(area.left + radius) {
            let dx = (area.left + radius - x) as f32 - 0.5;
            let coverage = radius as f32 + 0.5 - (dx * dx + dy * dy).sqrt();
            blend(&mut row[x as usize], color, coverage);
            let mirror = area.right - 1 - (x - area.left);
            if mirror < right {
                blend(&mut row[mirror as usize], color, coverage);
            }
        }
        let a = (area.left + radius).max(left);
        let b = (area.right - radius).min(right);
        if a < b {
            row[a as usize..b as usize].fill(color);
        }
    }
}

fn key_modifier(control: RECT, dpi: i32) -> RECT {
    let mut area = control;
    area.left -= px(dpi, 78);
    area.right = area.left + px(dpi, 50);
    area
}

// 页面和按钮共用同一分配路径；资源不足时释放已成功创建的部分。
unsafe fn buffer(target: HDC, width: i32, height: i32) -> Option<(HDC, HBITMAP, *mut u32)> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let mem = CreateCompatibleDC(target);
    if mem.is_null() {
        return None;
    }
    let mut bits = null_mut();
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let bitmap = CreateDIBSection(mem, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if bitmap.is_null() || bits.is_null() || SelectObject(mem, bitmap).is_null() {
        DeleteDC(mem);
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        return None;
    }
    Some((mem, bitmap, bits.cast()))
}

unsafe fn paint(hwnd: HWND, target: HDC) {
    let chrome = chrome(hwnd);
    let p = |v| px(chrome.dpi, v);
    let page = chrome.section.get();
    let form = form(chrome.dpi, page);
    let (width, height) = form.size;
    let Some((mem, bitmap, bits)) = buffer(target, width, height) else {
        FillRect(target, &rect(0, 0, width, height), chrome.white);
        return;
    };
    let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (width * height) as usize);
    pixels.fill(ui().page);
    let side = p(SIDE);
    round(pixels, width, rect(0, 0, side, height), 0, ui().sidebar);
    round(pixels, width, rect(side - 1, 0, 1, height), 0, ui().line);
    round(pixels, width, rect(side, p(548), width - side, 1), 0, ui().line);
    let status = window_text(hwnd, STATUS);
    round(
        pixels,
        width,
        rect(p(66), p(54), p(7), p(7)),
        p(4),
        if status == "正在记录" {
            0x16a278
        } else {
            ui().muted
        },
    );
    round(pixels, width, form.card, px(chrome.dpi, 14), ui().line);
    round(
        pixels,
        width,
        inset(form.card, 1),
        px(chrome.dpi, 13),
        0xffffff,
    );
    for (index, item) in form.nav.iter().enumerate() {
        if index as i32 == page {
            round(pixels, width, *item, p(9), ui().selected);
        }
    }
    let focus = GetDlgCtrlID(GetFocus());
    for row in &form.rows {
        if !is_edit(row.id) {
            continue;
        }
        if let Some((tile, _, _, fill)) = row.key_badge(chrome.dpi) {
            round(pixels, width, tile, p(11), fill);
            let alt = key_modifier(row.control, chrome.dpi);
            round(pixels, width, alt, p(8), 0xdce2ec);
            round(pixels, width, inset(alt, 1), p(7), ui().sidebar);
        }
        let color = if focus == row.id { ui().blue } else { 0xcbd4e2 };
        if focus == row.id {
            round(pixels, width, inset(row.control, -p(3)), p(11), ui().selected);
        }
        round(pixels, width, row.control, px(chrome.dpi, 8), color);
        round(
            pixels,
            width,
            inset(row.control, px(chrome.dpi, 1)),
            px(chrome.dpi, 7),
            0xffffff,
        );
    }
    for row in form.rows.iter().take(form.rows.len().saturating_sub(1)) {
        let y = row.area.bottom - 1;
        let left = row.area.left + px(chrome.dpi, 20);
        let right = row.area.right - px(chrome.dpi, 20);
        if (0..height).contains(&y) {
            pixels[(y * width + left) as usize..(y * width + right) as usize].fill(ui().line);
        }
    }
    SetBkMode(mem, TRANSPARENT as i32);
    let icon = rect(p(22), p(28), px(chrome.dpi, 32), px(chrome.dpi, 32));
    DrawIconEx(
        mem,
        icon.left,
        icon.top,
        chrome.logo.handle(),
        icon.right - icon.left,
        icon.bottom - icon.top,
        0,
        null_mut(),
        DI_NORMAL,
    );
    text(
        mem,
        chrome.title,
        ui().ink,
        rect(p(65), p(21), p(120), p(24)),
        "OPaste",
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    text(
        mem,
        chrome.small,
        ui().muted,
        rect(p(79), p(47), p(120), p(20)),
        &status,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    for (index, item) in form.nav.iter().enumerate() {
        let mut label = *item;
        label.left += p(46);
        let selected = index as i32 == page;
        let mut symbol = *item;
        symbol.right = label.left;
        text(
            mem,
            chrome.symbols,
            if selected { ui().blue } else { ui().muted },
            symbol,
            NAV[index].1,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        text(
            mem,
            chrome.body,
            if selected { ui().blue_down } else { ui().ink },
            label,
            NAV[index].0,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
    }
    text(
        mem,
        chrome.heading,
        ui().ink,
        form.title,
        NAV[page as usize].0,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    text(
        mem,
        chrome.small,
        ui().muted,
        rect(form.card.left, p(61), p(620), p(22)),
        NAV[page as usize].2,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    // 在操作旁给出直接可用的提示，避免用户在多个页面之间找说明。
    let tip = match page {
        0 if status == "正在记录" => "暂停后仍可查看已有记录，恢复时不会补录暂停期间的内容。",
        0 => "记录已暂停。截图和贴图仍可使用，已有记录不会被删除。",
        1 => "快捷键冲突时，可从系统托盘右键菜单重新打开设置。",
        2 => "框选后，按 L 截长图，按 O 识别文字，按 Ctrl + T 贴到桌面。",
        3 => "按住 Alt 拖动贴图，滚轮缩放。按 E 切换选字，选中后按 Ctrl + C 复制。",
        _ => "",
    };
    if !tip.is_empty() {
        text(
            mem,
            chrome.small,
            ui().muted,
            rect(
                form.card.left + p(2),
                form.card.bottom + p(16),
                form.card.right - form.card.left - p(4),
                p(30),
            ),
            tip,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
    }
    text(
        mem,
        chrome.small,
        ui().muted,
        rect(form.card.left, p(566), p(350), p(36)),
        concat!("OPaste  ", env!("CARGO_PKG_VERSION"), "   ·   Windows"),
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    for row in &form.rows {
        let key = KEYS.contains(&row.id);
        let left = row.area.left + p(if key { 74 } else { 20 });
        let top = if row.wide {
            row.area.top + p(8)
        } else {
            (row.area.top + row.area.bottom) / 2 - p(22)
        };
        let right = if row.wide {
            row.area.right - px(chrome.dpi, 20)
        } else if key {
            key_modifier(row.control, chrome.dpi).left - p(16)
        } else {
            row.control.left - px(chrome.dpi, 16)
        };
        text(
            mem,
            if key { chrome.title } else { chrome.body },
            ui().ink,
            rect(left, top, right - left, p(22)),
            row.title,
            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        text(
            mem,
            chrome.small,
            ui().muted,
            rect(left, top + p(25), right - left, p(20)),
            row.detail,
            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        if let Some((tile, icon, ink, _)) = row.key_badge(chrome.dpi) {
            let centered = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
            text(mem, chrome.symbols, ink, tile, icon, centered);
            let alt = key_modifier(row.control, chrome.dpi);
            text(mem, chrome.body, ui().ink, alt, "Alt", centered);
            let plus = RECT {
                left: alt.right,
                right: row.control.left,
                ..alt
            };
            text(mem, chrome.body, ui().muted, plus, "+", centered);
        }
    }
    BitBlt(target, 0, 0, width, height, mem, 0, 0, SRCCOPY);
    DeleteDC(mem);
    DeleteObject(bitmap);
}

unsafe fn text(dc: HDC, font: HFONT, color: u32, mut area: RECT, value: &str, flags: u32) {
    let old = SelectObject(dc, font);
    SetTextColor(dc, bgr(color));
    DrawTextW(dc, wide(value).as_ptr(), -1, &mut area, flags | DT_NOPREFIX);
    SelectObject(dc, old);
}

unsafe fn window_text(hwnd: HWND, id: i32) -> String {
    let field = GetDlgItem(hwnd, id);
    let len = GetWindowTextLengthW(field);
    let mut buffer = vec![0; len as usize + 1];
    let read = GetWindowTextW(field, buffer.as_mut_ptr(), buffer.len() as i32);
    String::from_utf16_lossy(&buffer[..read.max(0) as usize])
}

unsafe fn paint_button(hwnd: HWND, item: &DRAWITEMSTRUCT) {
    let chrome = chrome(hwnd);
    let id = item.CtlID as i32;
    let area = RECT {
        left: 0,
        top: 0,
        right: item.rcItem.right - item.rcItem.left,
        bottom: item.rcItem.bottom - item.rcItem.top,
    };
    let pressed = item.itemState & ODS_SELECTED != 0;
    let Some((mem, bitmap, bits)) = buffer(item.hDC, area.right, area.bottom) else {
        return;
    };
    let pixels =
        std::slice::from_raw_parts_mut(bits.cast::<u32>(), (area.right * area.bottom) as usize);
    let backdrop = if id == DEFAULTS { ui().sidebar } else { ui().page };
    pixels.fill(backdrop);
    let (fill, label, solid) = if id == IDOK {
        (if pressed { ui().blue_down } else { ui().blue }, 0xffffff, true)
    } else if id == DEFAULTS {
        (if pressed { 0xffe7e7 } else { ui().sidebar }, 0xb7464c, true)
    } else if id == CLOSE {
        (backdrop, ui().muted, false)
    } else {
        (if pressed { 0xeef1f5 } else { 0xffffff }, ui().ink, false)
    };
    if id != CLOSE {
        round(
            pixels,
            area.right,
            area,
            px(chrome.dpi, 8),
            if solid { fill } else { ui().line },
        );
        if !solid {
            round(pixels, area.right, inset(area, 1), px(chrome.dpi, 7), fill);
        }
    }
    SetBkMode(mem, TRANSPARENT as i32);
    let font = if id == CLOSE {
        chrome.title
    } else {
        chrome.body
    };
    let mut label_area = area;
    if id == DEFAULTS {
        let mut icon = area;
        icon.right = px(chrome.dpi, 34);
        text(
            mem,
            chrome.symbols,
            label,
            icon,
            "\u{e72c}",
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        label_area.left = icon.right;
    }
    let align = if id == DEFAULTS { DT_LEFT } else { DT_CENTER };
    text(
        mem,
        font,
        label,
        label_area,
        &window_text(hwnd, id),
        align | DT_VCENTER | DT_SINGLELINE,
    );
    BitBlt(
        item.hDC,
        item.rcItem.left,
        item.rcItem.top,
        area.right,
        area.bottom,
        mem,
        0,
        0,
        SRCCOPY,
    );
    DeleteDC(mem);
    DeleteObject(bitmap);
}

unsafe fn composite(hwnd: HWND, dc: HDC) {
    paint(hwnd, dc);
    let mut child = GetWindow(hwnd, GW_CHILD);
    while !child.is_null() {
        if GetWindowLongW(child, GWL_STYLE) as u32 & WS_VISIBLE == 0 {
            child = GetWindow(child, GW_HWNDNEXT);
            continue;
        }
        let mut origin = POINT::default();
        ClientToScreen(hwnd, &mut origin);
        let mut window = RECT::default();
        GetWindowRect(child, &mut window);
        let saved = SaveDC(dc);
        SetViewportOrgEx(
            dc,
            window.left - origin.x,
            window.top - origin.y,
            null_mut(),
        );
        SendMessageW(
            child,
            WM_PRINT,
            dc as usize,
            (PRF_CLIENT | PRF_NONCLIENT) as isize,
        );
        RestoreDC(dc, saved);
        child = GetWindow(child, GW_HWNDNEXT);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match msg {
        WM_NCDESTROY => {
            let state = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Chrome;
            if !state.is_null() {
                drop(Box::from_raw(state));
            }
            return 0;
        }
        WM_ERASEBKGND => return 1,
        WM_PRINT => {
            composite(hwnd, wp as HDC);
            return 0;
        }
        // 复选框只向父窗口要自己后面的背景，不能在这里再打印子控件。
        WM_PRINTCLIENT => {
            paint(hwnd, wp as HDC);
            return 0;
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            paint(hwnd, dc);
            EndPaint(hwnd, &ps);
            return 0;
        }
        WM_DRAWITEM => {
            paint_button(hwnd, &*(lp as *const DRAWITEMSTRUCT));
            return 1;
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let chrome = chrome(hwnd);
            SetTextColor(wp as HDC, bgr(ui().ink));
            SetBkColor(wp as HDC, bgr(0xffffff));
            return chrome.white as isize;
        }
        WM_COMMAND if wp >> 16 == EN_SETFOCUS as usize || wp >> 16 == EN_KILLFOCUS as usize => {
            InvalidateRect(hwnd, null(), 0);
            return 0;
        }
        WM_CLOSE => {
            PostMessageW(hwnd, REQUEST, IDCANCEL as usize, 0);
            return 0;
        }
        WM_COMMAND if wp >> 16 == 0 => {
            let mut command = (wp & 0xffff) as i32;
            if command == CLOSE {
                command = IDCANCEL;
            }
            if matches!(command, IDOK | IDCANCEL | TOGGLE | DEFAULTS) {
                PostMessageW(hwnd, REQUEST, command as usize, 0);
            }
            return 0;
        }
        WM_LBUTTONDOWN => {
            let x = lp as i16 as i32;
            let y = (lp >> 16) as i16 as i32;
            let look = chrome(hwnd);
            let form = form(look.dpi, look.section.get());
            if let Some(index) = form.nav.iter().position(|area| hit(*area, x, y)) {
                look.section.set(index as i32);
                layout_window(hwnd, false);
                InvalidateRect(hwnd, null(), 0);
                return 0;
            }
            if let Some(row) = form
                .rows
                .iter()
                .find(|row| is_edit(row.id) && hit(row.control, x, y))
            {
                let edit = GetDlgItem(hwnd, row.id);
                SetFocus(edit);
                SendMessageW(edit, EM_SETSEL, 0, -1);
                return 0;
            }
            if let Some(row) = form
                .rows
                .iter()
                .find(|row| CHECKBOXES.contains(&row.id) && hit(row.area, x, y))
            {
                SendMessageW(GetDlgItem(hwnd, row.id), BM_CLICK, 0, 0);
                return 0;
            }
            if x < px(look.dpi, SIDE) || y < px(look.dpi, 64) {
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as usize, 0);
            }
            return 0;
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            let dpi = if msg == WM_DPICHANGED {
                (wp & 0xffff) as i32
            } else {
                GetDpiForWindow(hwnd).max(96) as i32
            };
            let next = fitted_dpi(dpi, work_area(hwnd));
            let section = chrome(hwnd).section.get();
            if let Ok(fresh) = Chrome::new(next, section) {
                let old =
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(Box::new(fresh)) as isize)
                        as *mut Chrome;
                let look = chrome(hwnd);
                let mut child = GetWindow(hwnd, GW_CHILD);
                while !child.is_null() {
                    let font =
                        if KEYS.contains(&GetDlgCtrlID(child)) || GetDlgCtrlID(child) == CLOSE {
                            look.title
                        } else {
                            look.body
                        };
                    SendMessageW(child, WM_SETFONT, font as usize, 1);
                    child = GetWindow(child, GW_HWNDNEXT);
                }
                // 所有子控件切换到新字体后才能释放旧字体。
                if !old.is_null() {
                    drop(Box::from_raw(old));
                }
            }
            layout_window(hwnd, false);
            InvalidateRect(hwnd, null(), 0);
            return 0;
        }
        // IsDialogMessage 用它决定按 Enter 时点击“保存”。
        WM_USER => return (0x534b << 16) | IDOK as isize,
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_fit_high_dpi_laptops_and_negative_monitors() {
        for (width, height, dpi) in [
            (1366, 728, 144),
            (1920, 1032, 192),
            (1024, 560, 96),
            (2560, 1392, 144),
        ] {
            let work = rect(-width, -80, width, height);
            let scale = fitted_dpi(dpi, work);
            let layout = form(scale, 4);
            assert!(layout.size.0 <= width && layout.size.1 <= height);
            assert!(layout.card.bottom < layout.save.top && layout.save.bottom < height);
            assert!(scale <= dpi);
        }
    }

    #[test]
    fn settings_controls_stay_inside_rows_at_common_scales() {
        for dpi in [96, 120, 144, 168, 192] {
            for page in 0..NAV.len() {
                let layout = form(dpi, page as i32);
                assert!(layout.card.bottom < px(dpi, 548));
                assert!(layout.save.bottom < layout.size.1);
                for row in layout.rows {
                    assert!(row.control.top > row.area.top);
                    assert!(row.control.bottom < row.area.bottom);
                    assert!(row.control.right < row.area.right);
                    if let Some((badge, ..)) = row.key_badge(dpi) {
                        let alt = key_modifier(row.control, dpi);
                        assert!(badge.right < alt.left && alt.right < row.control.left);
                    }
                }
            }
        }
    }

    #[test]
    fn switching_pages_keeps_draft_and_recording_status() {
        let window = Window::hidden(&Settings::default(), true).unwrap();
        let hwnd = window.hwnd;
        window.set_text(CAPTURE_KEY, "Q");
        window.set_recording(false);
        let layout = form(chrome(hwnd).dpi, 0);
        for index in [1, 4, 2, 3, 0, 1] {
            let nav = layout.nav[index];
            let point = |r: RECT| ((r.top + 1) << 16 | (r.left + 1)) as isize;
            unsafe { SendMessageW(hwnd, WM_LBUTTONDOWN, 0, point(nav)) };
            assert_eq!(chrome(hwnd).section.get(), index as i32);
            if index == 1 {
                let control = form(chrome(hwnd).dpi, 1).rows[1].control;
                unsafe { SendMessageW(hwnd, WM_LBUTTONDOWN, 0, point(control)) };
            }
            assert_eq!(window.text(STATUS).unwrap(), "已暂停");
            assert_eq!(window.read().unwrap().keys[1], b'Q');
        }
    }

    #[test]
    fn render_settings_preview() {
        if std::env::var_os("OPASTE_RENDER_PREVIEW").is_none() {
            return;
        }
        let window = Window::hidden(&Settings::default(), true).unwrap();
        for page in 0..5 {
            chrome(window.hwnd).section.set(page);
            unsafe { layout_window(window.hwnd, false) };
            save_preview(&window, page);
        }
    }

    fn save_preview(window: &Window, page: i32) {
        let form = form(chrome(window.hwnd).dpi, page);
        unsafe {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: form.size.0,
                    biHeight: -form.size.1,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(null_mut());
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!dc.is_null() && !bitmap.is_null());
            SelectObject(dc, bitmap);
            composite(window.hwnd, dc);
            GdiFlush();
            let size = (form.size.0 * form.size.1 * 4) as usize;
            let mut rgba = std::slice::from_raw_parts(bits.cast::<u8>(), size).to_vec();
            DeleteDC(dc);
            DeleteObject(bitmap);
            for pixel in rgba.chunks_exact_mut(4) {
                pixel.swap(0, 2);
                pixel[3] = 255;
            }
            let file = std::fs::File::create(format!("target/opaste-settings-{page}.png")).unwrap();
            let mut png = png::Encoder::new(file, form.size.0 as u32, form.size.1 as u32);
            png.set_color(png::ColorType::Rgba);
            png.write_header().unwrap().write_image_data(&rgba).unwrap();
        }
    }

    #[test]
    fn startup_checkbox_edits_only_the_draft_and_defaults_to_off() {
        let mut window = Window::hidden(&Settings::default(), false).unwrap();
        assert!(!window.startup_enabled());
        let command = wide(r#""C:\Program Files\OPaste\opaste.exe""#);
        window.load_startup(Some(command.clone()));
        assert!(window.startup_enabled());
        let hwnd = window.hwnd;
        let row = form(chrome(hwnd).dpi, 0).rows[0].area;
        let point = ((row.top + 10) << 16 | (row.left + 10)) as isize;
        unsafe { SendMessageW(hwnd, WM_LBUTTONDOWN, 0, point) };
        assert!(!window.startup_enabled());
        unsafe { SendMessageW(hwnd, WM_LBUTTONDOWN, 0, point) };
        assert!(window.startup_enabled());
        window.set_recording(true);
        assert!(window.startup_enabled());
        window.populate(&Settings::default());
        assert!(!window.startup_enabled());
        assert_eq!(window.startup_command, Some(command));
    }

    #[test]
    fn native_dialog_round_trip_and_validation() {
        let config = Settings {
            pin_ocr: false,
            windows_only: true,
            ..Settings::default()
        };
        let window = Window::hidden(&config, false).unwrap();
        let hwnd = window.hwnd;
        assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0);
        assert_eq!(window.text(TOGGLE).unwrap(), "开启记录");
        assert_eq!(window.text(IDOK).unwrap(), "保存");
        window.set_text(KEYS[0], "s");
        assert!(window.read().is_err());
        window.set_text(KEYS[0], "z");
        window.set_text(IMAGE_DAYS, "0");
        window.set_text(EXCLUDED, "工具.exe, Editor.exe");
        window.set_recording(true);
        let draft = window.read().unwrap();
        assert_eq!(draft.keys, *b"ZSP");
        assert_eq!(draft.limits.image_days, 0);
        assert_eq!(draft.excluded, ["工具.exe", "Editor.exe"]);
        assert!(!draft.pin_ocr && draft.windows_only);
        window.set_text(EXCLUDED, "C:\\工具.exe");
        assert!(window.read().is_err());
        unsafe {
            SendMessageW(hwnd, WM_COMMAND, DEFAULTS as usize, 0);
            let mut msg = MSG::default();
            assert_ne!(PeekMessageW(&mut msg, hwnd, REQUEST, REQUEST, PM_REMOVE), 0);
            assert!(matches!(window.handle(&msg), Some(Action::Handled)));
        }
        assert_eq!(window.read().unwrap(), Settings::default());
        assert_eq!(window.text(TOGGLE).unwrap(), "暂停记录");
        drop(window);
        assert_eq!(unsafe { IsWindow(hwnd) }, 0);
    }
}
