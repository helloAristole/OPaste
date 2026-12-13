//! 文字只保存在只读 EDIT 中；复制和菜单统一交给贴图窗口。
use std::cell::Cell;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use windows_sys::core::w;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::{
    Controls::*,
    HiDpi::GetDpiForWindow,
    Input::KeyboardAndMouse::*,
    Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
    WindowsAndMessaging::*,
};

pub(super) struct Note {
    initial: Cell<Option<Vec<u16>>>,
    edit: Rc<Edit>,
}

#[derive(Default)]
struct Edit {
    hwnd: Cell<HWND>,
    font: Cell<HFONT>,
    height: Cell<i32>,
    resizing: Cell<bool>,
}

impl Drop for Edit {
    fn drop(&mut self) {
        if !self.font.get().is_null() {
            unsafe { DeleteObject(self.font.get()) };
        }
    }
}

impl Note {
    pub fn new(text: String) -> Self {
        // 原生多行 EDIT 使用 CRLF；已有的 CRLF 不再补回车。
        let mut initial = Vec::with_capacity(text.len() + 1);
        for unit in text.encode_utf16() {
            if unit == 10 && initial.last() != Some(&13) {
                initial.push(13);
            }
            initial.push(unit);
        }
        initial.push(0);
        Self {
            initial: Cell::new(Some(initial)),
            edit: Rc::default(),
        }
    }

    pub unsafe fn attach(&self, parent: HWND) -> Result<(), String> {
        let Some(text) = self.initial.take() else {
            return Err("便签已初始化".into());
        };
        // 先隐藏并填充文本，安装子类后才允许交互。不设水平滚动，按宽度折行。
        let hwnd = CreateWindowExW(
            0,
            w!("EDIT"),
            null(),
            WS_CHILD
                | WS_VSCROLL
                | (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY | ES_NOHIDESEL) as u32,
            0,
            0,
            420,
            280,
            parent,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if hwnd.is_null() {
            return Err(format!("创建便签失败：{}", std::io::Error::last_os_error()));
        }
        SendMessageW(hwnd, EM_SETLIMITTEXT, i32::MAX as usize, 0);
        if SetWindowTextW(hwnd, text.as_ptr()) == 0
            || SendMessageW(hwnd, WM_GETTEXTLENGTH, 0, 0) as usize != text.len() - 1
        {
            DestroyWindow(hwnd);
            return Err("无法完整载入便签文字".into());
        }
        drop(text);

        // 子控件独立持有引用，父窗口同步关闭时仍可安全完成消息分派。
        let raw = Rc::into_raw(self.edit.clone());
        if SetWindowSubclass(hwnd, Some(edit_proc), 1, raw as usize) == 0 {
            drop(Rc::from_raw(raw));
            DestroyWindow(hwnd);
            return Err("无法接管便签消息".into());
        }
        self.edit.hwnd.set(hwnd);
        ShowWindow(hwnd, SW_SHOWNA);
        Ok(())
    }

    pub unsafe fn layout(&self, parent: HWND, zoom: f64) {
        let edit = &self.edit;
        let hwnd = edit.hwnd.get();
        let mut area = RECT::default();
        if hwnd.is_null() || GetClientRect(parent, &mut area) == 0 || edit.resizing.replace(true) {
            return;
        }
        // 折行后行号会变，按原首行的字符位置定位；不重设文本和选区。
        let top = SendMessageW(hwnd, EM_GETFIRSTVISIBLELINE, 0, 0);
        let anchor = SendMessageW(hwnd, EM_LINEINDEX, top as usize, 0);
        let scale = GetDpiForWindow(parent) as f64 / 96.0;
        let pad = (12.0 * scale).round() as i32;
        SetWindowPos(
            hwnd,
            null_mut(),
            pad,
            pad,
            (area.right - 2 * pad).max(1),
            (area.bottom - 2 * pad).max(1),
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
        let height = (16.0 * scale * zoom).round().max(1.0) as i32;
        if edit.hwnd.get() == hwnd && edit.height.get() != height {
            let font = CreateFontW(
                -height,
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                CLEARTYPE_QUALITY as u32,
                0,
                w!("Microsoft YaHei UI"),
            );
            if !font.is_null() {
                let old = edit.font.replace(font);
                edit.height.set(height);
                SendMessageW(hwnd, WM_SETFONT, font as usize, 1);
                if !old.is_null() {
                    DeleteObject(old);
                }
            }
        }
        if edit.hwnd.get() == hwnd && anchor >= 0 {
            let line = SendMessageW(hwnd, EM_LINEFROMCHAR, anchor as usize, 0);
            let current = SendMessageW(hwnd, EM_GETFIRSTVISIBLELINE, 0, 0);
            if line >= 0 && line != current {
                self.scroll((line - current) as i32);
            }
        }
        edit.resizing.set(false);
    }

    pub unsafe fn selected_or_all(&self) -> String {
        let hwnd = self.edit.hwnd.get();
        if hwnd.is_null() {
            return String::new();
        }
        // EM_GETSEL 的返回值只打包两个 16 位偏移，长文本必须读两个 DWORD。
        let mut start = 0u32;
        let mut end = 0u32;
        SendMessageW(
            hwnd,
            EM_GETSEL,
            &mut start as *mut _ as usize,
            &mut end as *mut _ as isize,
        );
        let len = SendMessageW(hwnd, WM_GETTEXTLENGTH, 0, 0);
        if len <= 0 {
            return String::new();
        }
        let mut text = vec![0u16; len as usize + 1];
        let copied = SendMessageW(hwnd, WM_GETTEXT, text.len(), text.as_mut_ptr() as isize);
        if copied != len {
            return String::new();
        }
        text.truncate(copied as usize);
        if start == end {
            return String::from_utf16_lossy(&text);
        }
        let selected = text.get(start as usize..end as usize).unwrap_or_default();
        String::from_utf16_lossy(selected)
    }

    pub unsafe fn select_all(&self) {
        let hwnd = self.edit.hwnd.get();
        if !hwnd.is_null() {
            SendMessageW(hwnd, EM_SETSEL, 0, -1);
        }
    }

    pub unsafe fn scroll(&self, lines: i32) {
        let hwnd = self.edit.hwnd.get();
        if !hwnd.is_null() {
            SendMessageW(hwnd, EM_LINESCROLL, 0, lines as isize);
        }
    }

    pub unsafe fn focus(&self) {
        let hwnd = self.edit.hwnd.get();
        if !hwnd.is_null() {
            SetFocus(hwnd);
        }
    }
}

fn parent_key(key: u16, ctrl: bool, shift: bool) -> bool {
    match key {
        VK_ESCAPE | VK_PRIOR | VK_NEXT => true,
        VK_A => ctrl,
        VK_C => ctrl || shift,
        _ => false,
    }
}

unsafe extern "system" fn edit_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    match msg {
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(edit_proc), id);
            let edit = Rc::from_raw(data as *const Edit);
            edit.hwnd.set(null_mut());
            return DefSubclassProc(hwnd, msg, wp, lp);
        }
        WM_KEYDOWN => {
            let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
            let shift = GetKeyState(VK_SHIFT as i32) < 0;
            if parent_key(wp as u16, ctrl, shift) {
                return SendMessageW(GetParent(hwnd), msg, wp, lp);
            }
            if ctrl && wp as u16 == VK_INSERT {
                return SendMessageW(GetParent(hwnd), WM_COPY, 0, 0);
            }
        }
        WM_COPY | WM_CONTEXTMENU | WM_MOUSEWHEEL => {
            return SendMessageW(GetParent(hwnd), msg, wp, lp);
        }
        WM_LBUTTONDOWN if GetKeyState(VK_MENU as i32) < 0 => {
            return SendMessageW(
                GetParent(hwnd),
                WM_NCLBUTTONDOWN,
                HTCAPTION as usize,
                GetMessagePos() as isize,
            );
        }
        // TranslateMessage 还会为 Ctrl+C 投递 WM_CHAR，不能让 EDIT 再复制一次。
        WM_CHAR | WM_CUT | WM_PASTE | WM_CLEAR | WM_UNDO | WM_SETTEXT | EM_UNDO | EM_REPLACESEL
        | EM_SETREADONLY | EM_SETHANDLE => return 0,
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::Controls::EM_GETLINECOUNT;

    // 父窗口始终隐藏，测试只向本线程创建的控件发消息。
    unsafe fn hidden_parent() -> HWND {
        let parent = CreateWindowExW(
            0,
            w!("STATIC"),
            null(),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            420,
            280,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        assert!(!parent.is_null());
        parent
    }

    #[test]
    fn copies_full_text_or_a_long_utf16_selection() {
        unsafe {
            let parent = hidden_parent();
            let prefix = "0123456789\n".repeat(6000);
            let note = Note::new(format!("{prefix}甲🙂乙\r\n末行\n"));
            note.attach(parent).unwrap();
            note.layout(parent, 1.0);
            let edit = GetWindow(parent, GW_CHILD);
            let expected = format!("{}甲🙂乙\r\n末行\r\n", "0123456789\r\n".repeat(6000));
            assert_eq!(note.selected_or_all(), expected);
            SendMessageW(edit, EM_SETSEL, 72001, 72003);
            assert_eq!(note.selected_or_all(), "🙂");
            note.select_all();
            assert_eq!(note.selected_or_all(), expected);
            DestroyWindow(parent);
            assert!(note.selected_or_all().is_empty());
        }
    }

    #[test]
    fn wraps_read_only_text_and_keeps_position_on_zoom() {
        unsafe {
            let parent = hidden_parent();
            let note = Note::new("测试文本 ".repeat(500));
            note.attach(parent).unwrap();
            note.layout(parent, 1.0);
            let edit = GetWindow(parent, GW_CHILD);
            assert_ne!(GetWindowLongW(edit, GWL_STYLE) & ES_READONLY, 0);
            assert!(SendMessageW(edit, EM_GETLINECOUNT, 0, 0) > 10);
            let mut rect = RECT::default();
            GetWindowRect(edit, &mut rect);
            let padding = (12.0 * GetDpiForWindow(parent) as f64 / 96.0).round() as i32;
            assert_eq!(rect.right - rect.left, 420 - 2 * padding);
            SendMessageW(edit, EM_SETSEL, 0, 2);
            SendMessageW(edit, WM_CHAR, b'x' as usize, 0);
            note.scroll(6);
            let anchor = SendMessageW(edit, EM_LINEINDEX, 6, 0);
            note.layout(parent, 1.5);
            let first = SendMessageW(edit, EM_GETFIRSTVISIBLELINE, 0, 0);
            assert!(first > 0);
            assert_eq!(
                first,
                SendMessageW(edit, EM_LINEFROMCHAR, anchor as usize, 0)
            );
            assert_eq!(note.selected_or_all(), "测试");
            DestroyWindow(parent);
        }
    }

    #[test]
    fn routes_shortcuts_without_stealing_selection_keys() {
        assert!(parent_key(VK_C, true, false));
        assert!(parent_key(VK_C, false, true));
        assert!(parent_key(VK_A, true, false));
        assert!(parent_key(VK_ESCAPE, false, false));
        assert!(parent_key(VK_PRIOR, false, false));
        assert!(parent_key(VK_NEXT, false, false));
        assert!(!parent_key(VK_C, false, false));
        assert!(!parent_key(VK_LEFT, false, true));
    }

    unsafe extern "system" fn parent_proc(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        id: usize,
        _: usize,
    ) -> LRESULT {
        match msg {
            WM_MOUSEWHEEL | WM_COPY | WM_CONTEXTMENU => return 42,
            WM_KEYDOWN if wp == VK_ESCAPE as usize => {
                DestroyWindow(hwnd);
                return 43;
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(parent_proc), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }

    #[test]
    fn forwards_to_parent_even_if_it_destroys_the_note() {
        unsafe {
            let parent = hidden_parent();
            assert_ne!(SetWindowSubclass(parent, Some(parent_proc), 1, 0), 0);
            let note = Note::new(String::new());
            note.attach(parent).unwrap();
            let edit = GetWindow(parent, GW_CHILD);
            for msg in [WM_COPY, WM_CONTEXTMENU, WM_MOUSEWHEEL] {
                assert_eq!(SendMessageW(edit, msg, 0, 0), 42);
            }
            assert_eq!(SendMessageW(edit, WM_KEYDOWN, VK_ESCAPE as usize, 0), 43);
            assert_eq!(IsWindow(edit), 0);
            assert!(note.selected_or_all().is_empty());
        }
    }
}
