//! 非模态历史窗口。业务操作由主消息循环执行，窗口过程只显示已完成的帧。
#[path = "panel/menu.rs"]
mod menu;
#[path = "panel/paint.rs"]
mod paint;
#[path = "panel/preview.rs"]
mod preview;
#[path = "panel/prompt.rs"]
mod prompt;
#[path = "panel/view.rs"]
mod view;

use crate::history::History;
use opaste::{wide, Filter};
use paint::{compact_cards, set_compact_cards, Paint};
pub(crate) use preview::PreviewTarget;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use view::Hit;
pub(crate) use view::View;
use windows_sys::core::w;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Controls::{EM_SETCUEBANNER, EM_SETLIMITTEXT, EM_SETSEL},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::*,
        WindowsAndMessaging::*,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Dispatch,
    Handled,
    Close,
    Settings,
    Paste(i64),
    Plain(i64),
    Pin(i64),
    Favorite(i64),
    Delete(i64),
    ConfirmedDelete(i64),
    Stick(i64),
    Copy(i64),
    Ocr(i64),
    CopySelection,
}

pub(super) const PASTE: usize = 20;
pub(super) const PLAIN: usize = 21;
pub(super) const COPY: usize = 22;
pub(super) const PIN: usize = 23;
pub(super) const FAVORITE: usize = 24;
pub(super) const STICK: usize = 25;
pub(super) const OCR: usize = 26;
pub(super) const DELETE: usize = 27;
const RESCALE: u32 = WM_APP + 10;
const ACTIVATION: u32 = WM_APP + 11;
const CLOSE: u32 = WM_APP + 12;
const SEARCH: usize = 1;
const PREVIEW: usize = 2;
const HIDE_PREVIEW: usize = 3;
const TIP_ACTION: u32 = WM_APP + 20;
const TIP_COPY_ALL: usize = 1;
const TIP_COPY_SELECTION: usize = 2;
const TIP_PASTE: usize = 3;
const TIP_EDIT: usize = 4;
const TIP_CANCEL: usize = 5;
const TIP_SAVE: usize = 6;
const TIP_SAVE_AS: usize = 7;
const TIP_COPY_EDIT: usize = 8;
const TIP_MORE: usize = 9;
const TIP_ESCAPE: usize = 10;
const TIP_BOTTOM: i32 = 12;
const TIP_NOTICE_TIMER: usize = 1;
const TIP_SUBCLASS: usize = 41;
const MOUSE_LEAVE: u32 = 0x02a3;
const DEFAULT_WIDTH: i32 = 440;
const DEFAULT_HEIGHT: i32 = 760;
const MIN_WIDTH: i32 = 304;

// 不把 App 或数据库指针交给可重入的 Win32 窗口过程。
thread_local! {
    static FRAME: RefCell<Option<Paint>> = const { RefCell::new(None) };
    static CLICK_TARGET: Cell<Option<HWND>> = const { Cell::new(None) };
    // 指向 Window 里堆上的 View。只在调节大小的模态循环里使用，那时主循环不持有借用。
    static VIEW: Cell<*mut View> = const { Cell::new(std::ptr::null_mut()) };
    static SHOWN: Cell<usize> = const { Cell::new(1) };
    static PANEL_SIZE: Cell<Option<(i32, i32, i32)>> = const { Cell::new(None) };
    static SIZE_FILE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static RESIZING: Cell<bool> = const { Cell::new(false) };
}

pub struct Window {
    hwnd: HWND,
    edit: HWND,
    class: u16,
    pub target: HWND,
    view: Box<View>,
    visible: usize,
    pending: Option<Action>,
    wheel: i32,
    last_click: Option<i64>,
    preview_id: Option<i64>,
    preview: Option<preview::Preview>,
    tip: Option<TextTip>,
    prompt: Option<prompt::Dialog>,
    bar_press: Option<(Filter, i32, i32)>,
    bar_drag: bool,
}

impl Drop for Window {
    fn drop(&mut self) {
        self.clear_preview();
        self.prompt = None;
        RESIZING.set(false);
        VIEW.set(null_mut());
        unsafe {
            if !self.hwnd.is_null() {
                DestroyWindow(self.hwnd);
            }
            UnregisterClassW(self.class as *const u16, GetModuleHandleW(null()));
        }
        FRAME.take();
        CLICK_TARGET.take();
    }
}

impl Window {
    pub fn hidden(db: &History, target: HWND) -> Result<Self, String> {
        if FRAME.with_borrow(Option::is_some) {
            return Err("历史面板已打开".into());
        }
        let mut view = Box::new(View::default());
        view.compact = compact_cards();
        let mut filter = saved_filter();
        view.load(db, "", filter, 0)?;
        if let Filter::Group(id) = filter {
            if view.group(id).is_none() {
                filter = Filter::All;
                view.load(db, "", filter, 0)?;
            }
        }
        unsafe {
            let instance = GetModuleHandleW(null());
            let class = WNDCLASSW {
                style: CS_DBLCLKS | CS_DROPSHADOW,
                hInstance: instance,
                lpszClassName: w!("OPaste.History"),
                lpfnWndProc: Some(window_proc),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                ..Default::default()
            };
            let atom = RegisterClassW(&class);
            if atom == 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let mut window = Self {
                hwnd: null_mut(),
                edit: null_mut(),
                class: atom,
                target,
                view,
                visible: 1,
                pending: None,
                wheel: 0,
                last_click: None,
                preview_id: None,
            preview: None,
            tip: None,
            prompt: None,
            bar_press: None,
            bar_drag: false,
        };
            let mut cursor = POINT::default();
            // 自检使用固定坐标，不依赖当前鼠标位置。
            if !target.is_null() {
                GetCursorPos(&mut cursor);
            }
            window.hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class.lpszClassName,
                w!("OPaste · 剪贴板历史"),
                WS_POPUP | WS_THICKFRAME | WS_CLIPCHILDREN,
                cursor.x,
                cursor.y,
                1,
                1,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            let hwnd = window.hwnd;
            if hwnd.is_null() {
                return Err("无法创建历史面板".into());
            }
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(
                MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST),
                &mut info,
            ) == 0
            {
                return Err("无法获取当前屏幕工作区".into());
            }
            let rc = placement(info.rcWork, cursor, GetDpiForWindow(hwnd) as i32);
            if !position(hwnd, rc) {
                return Err("无法放置历史面板".into());
            }
            let round = DWMWCP_ROUND;
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&round as *const i32).cast(),
                size_of::<i32>() as u32,
            );
            window.edit = CreateWindowExW(
                0,
                w!("EDIT"),
                null(),
                WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32,
                0,
                0,
                1,
                1,
                hwnd,
                SEARCH as HMENU,
                instance,
                null(),
            );
            if window.edit.is_null() {
                return Err("无法创建搜索框".into());
            }
            SendMessageW(window.edit, EM_SETLIMITTEXT, 1024, 0);
            SendMessageW(window.edit, EM_SETCUEBANNER, 1, w!("搜索剪贴板") as isize);
            window.layout()?;
            VIEW.set(std::ptr::from_mut(&mut *window.view));
            Ok(window)
        }
    }

    pub fn activate(&mut self, target: HWND) {
        CLICK_TARGET.take();
        if let Some(tip) = self.tip.as_ref().filter(|tip| tip.is_editing()) {
            tip.focus_editor();
            return;
        }
        if let Some(dialog) = &self.prompt {
            dialog.activate();
            return;
        }
        if target != self.hwnd && !target.is_null() {
            self.target = target;
        }
        unsafe {
            ShowWindow(self.hwnd, SW_SHOW);
            SetForegroundWindow(self.hwnd);
            SetFocus(self.edit);
            // 空搜索框不要整段选中，否则提示文字会铺上一块选区底色。
            if GetWindowTextLengthW(self.edit) > 0 {
                SendMessageW(self.edit, EM_SETSEL, 0, -1);
            }
        }
    }

    fn layout(&mut self) -> Result<(), String> {
        self.visible = relayout(self.hwnd, &mut self.view)?;
        Ok(())
    }

    pub(crate) fn redraw(&self) {
        FRAME.with_borrow(|frame| {
            if let Some(frame) = frame {
                SHOWN.set(frame.visible(&self.view));
                frame.render(&self.view);
            }
        });
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
    }

    pub fn refresh(&mut self, db: &History) -> Result<(), String> {
        if !self.tip.as_ref().is_some_and(TextTip::is_editing) {
            self.dismiss_preview();
        }
        let hovered = self.view.hover.row().is_some() || self.view.deleting.is_some();
        self.view.refresh(db, self.visible)?;
        self.align_rows();
        if hovered {
            self.restore_hover();
        }
        self.redraw();
        Ok(())
    }

    fn align_rows(&mut self) {
        FRAME.with_borrow(|frame| {
            if let Some(frame) = frame {
                frame.align_rows(&mut self.view);
                self.visible = frame.visible(&self.view);
                SHOWN.set(self.visible);
            }
        });
    }

    fn restore_hover(&mut self) {
        let mut point = POINT::default();
        self.view.hover = Hit::Nothing;
        if unsafe { GetCursorPos(&mut point) == 0 || ScreenToClient(self.hwnd, &mut point) == 0 } {
            return;
        }
        FRAME.with_borrow(|frame| {
            if let Some(frame) = frame {
                frame.restore_hover(&mut self.view, point.x, point.y);
            }
        });
    }

    pub fn request_delete(&mut self, id: i64) {
        if self.view.rows.get(self.view.selected).map(|row| row.id) != Some(id) {
            return;
        }
        self.dismiss_preview();
        self.pending = None;
        self.last_click = None;
        self.view.deleting = Some(id);
        self.view.delete_focused = false;
        self.view.hover = Hit::Nothing;
        unsafe { SetFocus(self.hwnd) };
        self.redraw();
    }

    fn finish_delete(&mut self, confirmed: bool) -> Action {
        let id = self.view.deleting.take();
        self.view.delete_focused = false;
        self.restore_hover();
        self.redraw();
        let selected = self.view.rows.get(self.view.selected).map(|row| row.id);
        match id {
            Some(id) if confirmed && selected == Some(id) => Action::ConfirmedDelete(id),
            _ => Action::Handled,
        }
    }

    pub fn set_recording(&mut self, enabled: bool) {
        if self.view.recording != enabled {
            self.view.recording = enabled;
            self.redraw();
        }
    }

    pub fn current_filter(&self) -> Filter {
        self.view.filter
    }

    pub fn pinned(&self) -> bool {
        // 输入期间临时保留面板，不改变用户的固定开关。
        self.view.pinned || self.prompt.is_some()
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn simulate_delete(&mut self, db: &mut History, id: i64) {
        let key = |code: u16| MSG {
            hwnd: self.hwnd,
            message: WM_KEYDOWN,
            wParam: code as usize,
            ..MSG::default()
        };
        let enter = key(VK_RETURN);
        let tab = key(VK_TAB);
        let escape = key(VK_ESCAPE);
        self.request_delete(id);
        assert_eq!(self.handle(&enter, db).unwrap(), Action::Handled);
        assert_eq!(self.view.deleting, None);
        self.request_delete(id);
        self.handle(&tab, db).unwrap();
        assert_eq!(self.handle(&escape, db).unwrap(), Action::Handled);
        assert_eq!(self.view.deleting, None);
        self.request_delete(id);
        self.handle(&tab, db).unwrap();
        assert_eq!(
            self.handle(&enter, db).unwrap(),
            Action::ConfirmedDelete(id)
        );
        self.request_delete(id);
        db.save(&opaste::Clip::Text("新记录".into())).unwrap();
        self.refresh(db).unwrap();
        assert_eq!(self.view.deleting, None);
        assert_eq!(self.finish_delete(true), Action::Handled);
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn simulate_text_edit(&mut self, db: &mut History, id: i64) {
        self.edit_text(db, id).unwrap();
        let tip = self.tip.as_ref().unwrap();
        let editor = tip._state.editor.get();
        assert_eq!(tip.edited_text(), "短文\t测试");
        let activation = MSG {
            hwnd: self.hwnd,
            message: ACTIVATION,
            wParam: WM_ACTIVATE as usize,
            lParam: WA_INACTIVE as isize,
            ..MSG::default()
        };
        assert_eq!(self.handle(&activation, db).unwrap(), Action::Handled);
        assert!(self.tip.as_ref().unwrap().is_editing());
        unsafe {
            SendMessageW(editor, EM_SETSEL, 0, -1);
            for ch in "修改后\r第二行".encode_utf16() {
                SendMessageW(editor, WM_CHAR, ch as usize, 1);
            }
        }
        db.save(&opaste::Clip::Text("新复制的内容".into())).unwrap();
        self.refresh(db).unwrap();
        self.hover(Hit::Row(0));
        let tip = self.tip.as_ref().unwrap();
        assert!(tip.dirty());
        assert_eq!(tip.id, id);
        assert_eq!(tip.edited_text(), "修改后\n第二行");
        let mut command = MSG {
            hwnd: self.hwnd,
            message: TIP_ACTION,
            wParam: TIP_SAVE,
            lParam: tip.hwnd as isize,
            ..MSG::default()
        };
        self.handle(&command, db).unwrap();
        assert!(!self.tip.as_ref().unwrap().is_editing());
        let state = &self.tip.as_ref().unwrap()._state;
        state.anchor.set(4);
        state.caret.set(7);
        command.wParam = TIP_EDIT;
        self.handle(&command, db).unwrap();
        assert!(self.tip.as_ref().unwrap().is_editing());
        assert_eq!(self.tip.as_ref().unwrap().edited_text(), "修改后\n第二行");
        let tip = self.tip.as_ref().unwrap();
        unsafe {
            SendMessageW(tip._state.editor.get(), WM_CHAR, '新' as usize, 1);
        }
        assert_eq!(tip.edited_text(), "修改后\n新");
        assert!(tip.dirty());
        unsafe { SendMessageW(tip._state.editor.get(), WM_UNDO, 0, 0) };
        assert!(!tip.dirty());
        // 撤销到原文后，Esc 应直接退出编辑。
        command.wParam = TIP_ESCAPE;
        self.handle(&command, db).unwrap();
        let tip = self.tip.as_ref().unwrap();
        assert!(!tip.is_editing());
        assert_eq!(tip.full_text(), "修改后\n第二行");
        let editor = tip._state.editor.get();
        assert!(!editor.is_null());
        command.wParam = TIP_EDIT;
        self.handle(&command, db).unwrap();
        let tip = self.tip.as_ref().unwrap();
        assert_eq!(tip._state.editor.get(), editor);
        assert_eq!(tip.edited_text(), "修改后\n第二行");
        command.wParam = TIP_CANCEL;
        self.handle(&command, db).unwrap();
        // 隐藏窗口不会自然获得焦点，模拟从编辑器切回面板时的框架消息。
        let (width, height) = self.frame_size();
        unsafe {
            assert_ne!(SendMessageW(self.hwnd, WM_NCACTIVATE, 0, 0), 0);
            SendMessageW(self.hwnd, WM_NCACTIVATE, 1, 0);
            let mut area = RECT { left: 0, top: 0, right: width, bottom: height };
            SendMessageW(self.hwnd, WM_NCCALCSIZE, 0, (&raw mut area) as isize);
            assert_eq!((area.left, area.top, area.right, area.bottom), (0, 0, width, height));
        }
        assert_eq!(self.hit_at(1, height / 2), HTLEFT as isize);
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn simulate_note_during_capture(&mut self, db: &mut History, id: i64) {
        let dialog = prompt::Dialog::hidden(self.hwnd, prompt::Purpose::Note(id), "草稿").unwrap();
        let hwnd = dialog.hwnd;
        self.prompt = Some(dialog);
        let hotkey = MSG {
            hwnd: HWND_MESSAGE,
            message: WM_HOTKEY,
            ..MSG::default()
        };
        assert!(!self.owns(&hotkey));
        let inactive = MSG {
            hwnd: self.hwnd,
            message: ACTIVATION,
            wParam: WM_ACTIVATEAPP as usize,
            ..MSG::default()
        };
        assert_ne!(self.handle(&inactive, db).unwrap(), Action::Close);
        db.save(&opaste::Clip::Text("截图识别结果".into())).unwrap();
        self.refresh(db).unwrap();
        self.view.selected = 0;
        let submit = MSG {
            hwnd,
            message: prompt::RESULT,
            wParam: IDOK as usize,
            ..MSG::default()
        };
        assert!(self.owns(&submit));
        assert_eq!(self.handle(&submit, db).unwrap(), Action::Handled);
        assert!(self.prompt.is_none());
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn frame_size(&self) -> (i32, i32) {
        FRAME.with_borrow(|frame| frame.as_ref().map(Paint::size).unwrap_or((0, 0)))
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn resize_to(&self, width: i32, height: i32) {
        unsafe {
            let mut rect = RECT {
                right: width,
                bottom: height,
                ..Default::default()
            };
            SendMessageW(
                self.hwnd,
                WM_SIZING,
                WMSZ_BOTTOMRIGHT as usize,
                (&mut rect as *mut RECT) as isize,
            );
            SetWindowPos(
                self.hwnd,
                null_mut(),
                0,
                0,
                width,
                height,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            SendMessageW(self.hwnd, WM_EXITSIZEMOVE, 0, 0);
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn hit_at(&self, x: i32, y: i32) -> isize {
        unsafe {
            let mut outer = RECT::default();
            GetWindowRect(self.hwnd, &mut outer);
            let packed = (((outer.top + y) as u16 as u32) << 16) | (outer.left + x) as u16 as u32;
            SendMessageW(self.hwnd, WM_NCHITTEST, 0, packed as isize)
        }
    }

    pub fn owns(&self, msg: &MSG) -> bool {
        msg.hwnd == self.hwnd
            || msg.hwnd == self.edit
            || self
                .prompt
                .as_ref()
                .is_some_and(|dialog| dialog.owns(msg.hwnd))
            || (msg.message == WM_RBUTTONUP
                && self.preview.as_ref().is_some_and(|p| p.hwnd == msg.hwnd))
    }

    fn search(&mut self, db: &History) -> Result<(), String> {
        unsafe { KillTimer(self.hwnd, SEARCH) };
        let mut buf = [0u16; 1025];
        let n = unsafe { GetWindowTextW(self.edit, buf.as_mut_ptr(), buf.len() as i32) };
        let query = String::from_utf16_lossy(&buf[..n as usize]);
        if query != self.view.query {
            let resize = query.is_empty() != self.view.query.is_empty();
            self.dismiss_preview();
            self.view.load(db, &query, self.view.filter, 0)?;
            if resize {
                self.layout()?;
            } else {
                self.redraw();
            }
        }
        Ok(())
    }

    fn hit(&self, lp: LPARAM) -> Hit {
        let x = lp as i16 as i32;
        let y = (lp >> 16) as i16 as i32;
        FRAME.with_borrow(|frame| {
            frame
                .as_ref()
                .map_or(Hit::Nothing, |p| p.hit(&self.view, x, y))
        })
    }

    fn hover(&mut self, hit: Hit) {
        // 编辑原文时固定当前预览，避免鼠标滑过其他记录把未保存的内容换掉。
        if self.tip.as_ref().is_some_and(|tip| tip.is_editing()) {
            return;
        }
        // 鼠标停在哪一条，哪一条就是当前记录，不必先点一下。
        let mut selected_changed = false;
        if let Some(i) = hit.row() {
            if self.view.selected != i && self.view.rows.get(i).is_some() {
                self.view.selected = i;
                selected_changed = true;
            }
        }
        if self.view.hover == hit {
            if selected_changed {
                self.redraw();
            }
            return;
        }
        if self.view.hover == Hit::Nothing {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            unsafe { TrackMouseEvent(&mut track) };
        }
        self.view.hover = hit;
        // 从记录移到阅读窗会经过按钮、列表边缘和窗口间隙。
        // 只有在另一条记录上停稳才替换原文，不因划过这些区域丢失阅读位置。
        if let Some(tip) = &self.tip {
            if self.preview_id.take().is_some() {
                unsafe { KillTimer(self.hwnd, PREVIEW) };
            }
            if let Hit::Row(i) = hit {
                let id = self.view.rows[i].id;
                if id != tip.id && unsafe { SetTimer(self.hwnd, PREVIEW, 400, None) } != 0 {
                    self.preview_id = Some(id);
                }
            }
            self.redraw();
            return;
        }
        if self.view.more_open && !self.view.more_confirm {
            let next = match hit {
                Hit::ShowHidden | Hit::Restore(_) => !self.view.hidden_filters.is_empty(),
                Hit::Nothing => self.view.show_open,
                _ => false,
            };
            self.view.show_open = next;
        }
        if let Some(preview) = &self.preview {
            if hit == Hit::Nothing
                || hit
                    .row()
                    .is_some_and(|i| self.view.rows[i].id == preview.id)
            {
                // 鼠标离开后预览留在原地，回到这张图时仍是刚才的大小。
                unsafe { KillTimer(self.hwnd, HIDE_PREVIEW) };
                self.redraw();
                return;
            }
        }
        self.dismiss_preview();
        if let Hit::Row(i) = hit {
            // 停一下再打开旁边的全文或原图，快速划过列表时不打断阅读。
            if unsafe { SetTimer(self.hwnd, PREVIEW, 400, None) } != 0 {
                self.preview_id = Some(self.view.rows[i].id);
            }
        }
        self.redraw();
    }

    fn edit_text(&mut self, db: &History, id: i64) -> Result<(), String> {
        if self.tip.as_ref().is_some_and(TextTip::is_editing) {
            return Ok(());
        }
        if self.preview_id.take().is_some() {
            unsafe { KillTimer(self.hwnd, PREVIEW) };
        }
        if self.tip.as_ref().map(|tip| tip.id) != Some(id) {
            let text = match db.get(id)? {
                opaste::Clip::Text(text) | opaste::Clip::Rich { text, .. } => text,
                _ => return Err("只能编辑文本记录".into()),
            };
            self.clear_preview();
            self.tip = Some(TextTip::show(self.hwnd, id, &text, true)?);
        }
        if let Some(tip) = &self.tip {
            tip.begin_edit()?;
        }
        Ok(())
    }

    fn tip_command(&mut self, db: &mut History, command: usize) -> Result<Action, String> {
        let Some(tip) = &self.tip else {
            return Ok(Action::Handled);
        };
        let id = tip.id;
        if command == TIP_CANCEL && !tip.is_editing() {
            self.clear_preview();
            return Ok(Action::Handled);
        }
        let state = &tip._state;
        let selected = state.anchor.get() != state.caret.get();
        let command = if command == TIP_MORE {
            state.hot.set(None);
            unsafe { InvalidateRect(tip.hwnd, null(), 0) };
            let owner = if tip.is_editing() { tip.hwnd } else { self.hwnd };
            menu::text_options(owner, tip.is_editing(), tip.dirty(), selected)?
        } else {
            command
        };
        let enabled = match command {
            TIP_COPY_ALL | TIP_PASTE => !tip.is_editing(),
            TIP_COPY_SELECTION => !tip.is_editing() && selected,
            TIP_EDIT => !tip.is_editing() && state.editable,
            TIP_SAVE_AS => tip.is_editing() && tip.dirty(),
            TIP_SAVE | TIP_COPY_EDIT | TIP_CANCEL | TIP_ESCAPE => tip.is_editing(),
            _ => false,
        };
        if !enabled {
            return Ok(Action::Handled);
        }
        // 原位再点一次即可退出编辑，未改动时不重写原文或移除富文本格式。
        if command == TIP_SAVE && !tip.dirty() {
            tip.cancel_edit();
            return Ok(Action::Handled);
        }
        let text = match command {
            TIP_COPY_ALL => tip.full_text(),
            TIP_COPY_SELECTION => tip.selected_text().unwrap_or_default(),
            TIP_PASTE => tip.selected_text().unwrap_or_else(|| tip.full_text()),
            TIP_SAVE | TIP_SAVE_AS | TIP_COPY_EDIT => tip.edited_text(),
            _ => String::new(),
        };
        match command {
            TIP_COPY_ALL | TIP_COPY_EDIT => {
                crate::clipboard::write(self.hwnd, &opaste::Clip::Text(text))?;
                if let Some(tip) = &self.tip {
                    tip.notice("已复制");
                }
            }
            TIP_COPY_SELECTION if !text.is_empty() => {
                crate::clipboard::write(self.hwnd, &opaste::Clip::Text(text))?;
                if let Some(tip) = &self.tip {
                    tip.notice("已复制");
                }
            }
            TIP_PASTE => {
                crate::clipboard::write(self.hwnd, &opaste::Clip::Text(text))?;
                crate::clipboard::paste(self.target)?;
            }
            TIP_EDIT => self.edit_text(db, id)?,
            TIP_ESCAPE | TIP_CANCEL => {
                if tip.dirty() && !ask_discard(tip.hwnd) {
                    tip.focus_editor();
                    return Ok(Action::Handled);
                }
                if let Some(tip) = &self.tip {
                    tip.cancel_edit();
                }
            }
            TIP_SAVE => {
                if matches!(db.get(id)?, opaste::Clip::Rich { .. }) && unsafe {
                    MessageBoxW(tip.hwnd, w!("保存将移除原文格式。要保留格式，请选「否」后另存。是否继续？"),
                        w!("保存为纯文本"), MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2)
                } != IDYES {
                    tip.focus_editor();
                    return Ok(Action::Handled);
                }
                db.replace_text(id, &text)?;
                if let Some(tip) = self.tip.as_mut() {
                    tip.show_saved(&text)?;
                }
                self.view.refresh(db, self.visible)?;
                self.align_rows();
                self.redraw();
            }
            TIP_SAVE_AS => {
                db.save(&opaste::Clip::Text(text))?;
                self.clear_preview();
                self.view.refresh(db, self.visible)?;
                self.align_rows();
                self.redraw();
            }
            _ => {}
        }
        Ok(Action::Handled)
    }

    fn dismiss_preview(&mut self) {
        if self.tip.as_ref().is_some_and(TextTip::is_editing) {
            return;
        }
        self.clear_preview();
    }

    fn clear_preview(&mut self) {
        if self.preview.is_some() {
            unsafe { KillTimer(self.hwnd, HIDE_PREVIEW) };
        }
        if self.preview_id.take().is_some() {
            unsafe { KillTimer(self.hwnd, PREVIEW) };
        }
        self.preview = None;
        self.tip = None;
    }

    fn show_preview(&mut self, db: &History) -> Result<(), String> {
        let Some(id) = self.preview_id.take() else {
            return Ok(());
        };
        unsafe { KillTimer(self.hwnd, PREVIEW) };
        let mut cursor = POINT::default();
        if unsafe { GetCursorPos(&mut cursor) } == 0 {
            return Ok(());
        }
        let mut point = cursor;
        if unsafe { ScreenToClient(self.hwnd, &mut point) } == 0 {
            return Ok(());
        }
        let current =
            FRAME.with_borrow(|frame| frame.as_ref().map(|p| p.hit(&self.view, point.x, point.y)));
        let Some(Hit::Row(i)) = current else {
            return Ok(());
        };
        if self.view.hover != Hit::Row(i) || self.view.rows[i].id != id {
            return Ok(());
        }
        self.tip = None;
        match db.get(id)? {
            opaste::Clip::Image(image) => {
                let card = FRAME.with_borrow(|frame| {
                    frame.as_ref().map(|p| p.card(&self.view, i - self.view.first))
                });
                if let Some(card) = card {
                    let saved = db.image_preview(id)?;
                    self.preview = Some(preview::Preview::show(
                        self.hwnd, id, card, cursor, image, saved,
                    )?);
                }
            }
            other => {
                let editable = matches!(other, opaste::Clip::Text(_) | opaste::Clip::Rich { .. });
                if let Some(text) = clip_text(other) {
                    // 短文本也在左侧展开，方便直接复制或编辑。
                    self.tip = Some(TextTip::show(self.hwnd, id, &text, editable)?);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn save_preview_layout(&self, db: &History) -> Result<(), String> {
        if let Some(preview) = &self.preview {
            if let Some(layout) = preview.take_layout() {
                db.save_image_preview(preview.id, layout)?;
            }
        }
        Ok(())
    }

    pub(crate) fn preview_request(
        &mut self,
    ) -> Option<(PreviewTarget, std::sync::Arc<opaste::Bitmap>)> {
        self.preview.as_mut()?.request()
    }

    pub(crate) fn pending_thumbnails(&mut self) -> Vec<i64> {
        std::mem::take(&mut self.view.outdated)
    }

    pub(crate) fn update_thumbnail(&mut self, id: i64, image: opaste::Bitmap) {
        // 翻页、搜索和新复制都会改变行号；按 ID 回填，不能打断正在拖选的预览。
        self.view.outdated.retain(|&pending| pending != id);
        if let Some(index) = self.view.rows.iter().position(|row| row.id == id) {
            self.view.rows[index].thumbnail = Some(image);
            if (self.view.first..self.view.first + self.visible).contains(&index) {
                self.redraw();
            }
        }
    }

    pub(crate) fn selected_text(&self) -> Option<String> {
        self.preview.as_ref()?.selected()
    }

    pub fn handle(&mut self, msg: &MSG, db: &mut History) -> Result<Action, String> {
        self.visible = SHOWN.get();
        if msg.message == TIP_ACTION && msg.hwnd == self.hwnd {
            if self.tip.as_ref().is_some_and(|tip| tip.hwnd as isize == msg.lParam) {
                return self.tip_command(db, msg.wParam);
            }
            return Ok(Action::Handled);
        }
        // 编辑器是面板自己的窗口。切换焦点、刷新和旧的悬停定时器都不能丢弃草稿。
        if let Some(tip) = self.tip.as_ref().filter(|tip| tip.is_editing()) {
            match msg.message {
                WM_CLOSE | CLOSE => {
                    if !tip.dirty() || ask_discard(tip.hwnd) {
                        self.clear_preview();
                        return Ok(Action::Close);
                    }
                    tip.focus_editor();
                }
                WM_KEYDOWN if msg.wParam == VK_ESCAPE as usize => {
                    return self.tip_command(db, TIP_ESCAPE);
                }
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_KEYDOWN => tip.focus_editor(),
                WM_TIMER if msg.wParam == SEARCH || msg.wParam == PREVIEW => {
                    unsafe { KillTimer(self.hwnd, msg.wParam) };
                }
                RESCALE => self.layout()?,
                ACTIVATION | WM_MOUSEMOVE | WM_MOUSEWHEEL | WM_LBUTTONDBLCLK | WM_CHAR => {}
                _ => return Ok(Action::Dispatch),
            }
            return Ok(Action::Handled);
        }
        if self.view.deleting.is_some() {
            match msg.message {
                WM_MOUSEMOVE if msg.hwnd == self.hwnd => {
                    let hit = self.hit(msg.lParam);
                    if matches!(hit, Hit::CancelDelete | Hit::ConfirmDelete) {
                        self.hover(hit);
                    } else {
                        self.hover(Hit::Nothing);
                    }
                    return Ok(Action::Handled);
                }
                WM_LBUTTONDOWN => {
                    let confirmed = msg.hwnd == self.hwnd
                        && self.hit(msg.lParam) == Hit::ConfirmDelete
                        && unsafe { GetForegroundWindow() == self.hwnd };
                    return Ok(self.finish_delete(confirmed));
                }
                WM_KEYDOWN if msg.hwnd == self.hwnd => {
                    match msg.wParam as u16 {
                        VK_ESCAPE => return Ok(self.finish_delete(false)),
                        VK_TAB | VK_LEFT | VK_RIGHT => {
                            self.view.hover = Hit::Nothing;
                            self.view.delete_focused = !self.view.delete_focused;
                            self.redraw();
                        }
                        VK_RETURN | VK_SPACE if msg.lParam & (1 << 30) == 0 => {
                            return Ok(self.finish_delete(self.view.delete_focused));
                        }
                        _ => {}
                    }
                    return Ok(Action::Handled);
                }
                WM_RBUTTONDOWN | WM_MOUSEWHEEL | WM_LBUTTONDBLCLK => {
                    return Ok(self.finish_delete(false));
                }
                ACTIVATION | RESCALE => {
                    self.finish_delete(false);
                }
                _ => {}
            }
        }
        if let Some(dialog) = &self.prompt {
            if dialog.owns(msg.hwnd) {
                if msg.hwnd == dialog.hwnd && msg.message == prompt::RESULT {
                    self.finish_prompt(db, msg.wParam == IDOK as usize)?;
                    return Ok(Action::Handled);
                }
                if unsafe { IsDialogMessageW(dialog.hwnd, msg) } != 0 {
                    return Ok(Action::Handled);
                }
                return Ok(Action::Dispatch);
            }
        }
        if let Some(preview) = &self.preview {
            // 悬停不会改变列表选中项，复制必须始终使用预览自己的记录 ID。
            if msg.message == WM_RBUTTONUP && msg.hwnd == preview.hwnd {
                self.pending = None;
                return self.preview_menu(preview, msg.pt);
            }
            if msg.message == WM_KEYDOWN && unsafe { GetForegroundWindow() } == self.hwnd {
                let key = msg.wParam as u16;
                if matches!(key, VK_CONTROL | VK_SHIFT) {
                    return Ok(Action::Dispatch);
                }
                if matches!(key, VK_A | VK_C)
                    && unsafe { GetKeyState(VK_CONTROL as i32) } < 0
                    && (preview.has_selection() || preview.contains(msg.pt))
                {
                    self.pending = None;
                    if key == VK_A {
                        preview.select_all();
                        return Ok(Action::Handled);
                    }
                    if preview.has_selection() {
                        return Ok(Action::CopySelection);
                    }
                    return Ok(Action::Handled);
                }
            }
        }
        if let Some(tip) = &self.tip {
            if msg.message == ACTIVATION && unsafe { GetForegroundWindow() } == self.hwnd {
                return Ok(Action::Handled);
            }
            if msg.message == WM_KEYDOWN {
                let key = msg.wParam as u16;
                if matches!(key, VK_CONTROL | VK_SHIFT) {
                    return Ok(Action::Dispatch);
                }
                let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) < 0 };
                if ctrl && key == VK_A {
                    tip.select_all();
                    return Ok(Action::Handled);
                }
                if ctrl && key == VK_C {
                    if let Some(text) = tip.selected_text() {
                        crate::clipboard::write(self.hwnd, &opaste::Clip::Text(text))?;
                    }
                    return Ok(Action::Handled);
                }
            }
            if msg.message == WM_MOUSEWHEEL && tip.contains_cursor() {
                unsafe { SendMessageW(tip.hwnd, WM_MOUSEWHEEL, msg.wParam, msg.lParam) };
                return Ok(Action::Handled);
            }
            if msg.message == WM_LBUTTONDOWN {
                self.dismiss_preview();
            }
        }
        let zoom_preview = msg.message == WM_MOUSEWHEEL && {
            let screen = POINT {
                x: msg.lParam as i16 as i32,
                y: (msg.lParam >> 16) as i16 as i32,
            };
            let mut panel = RECT::default();
            let on_panel = unsafe { GetWindowRect(self.hwnd, &mut panel) } != 0
                && screen.x >= panel.left
                && screen.x < panel.right
                && screen.y >= panel.top
                && screen.y < panel.bottom;
            !on_panel
                && self
                    .preview
                    .as_ref()
                    .is_some_and(|preview| preview.covers(screen))
        };
        if matches!(
            msg.message,
            WM_KEYDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_MOUSEWHEEL | ACTIVATION | RESCALE
        ) && !zoom_preview
        {
            let close_preview = msg.message == WM_KEYDOWN
                && msg.wParam == VK_ESCAPE as usize
                && (self.preview.is_some() || self.tip.is_some());
            self.dismiss_preview();
            if close_preview {
                return Ok(Action::Handled);
            }
        }
        if zoom_preview {
            let screen = POINT {
                x: msg.lParam as i16 as i32,
                y: (msg.lParam >> 16) as i16 as i32,
            };
            if let Some(preview) = &self.preview {
                preview.zoom((msg.wParam >> 16) as i16, screen);
            }
            return Ok(Action::Handled);
        }
        if let Some(target) = CLICK_TARGET.take() {
            if !self
                .prompt
                .as_ref()
                .is_some_and(|dialog| dialog.owns(target))
            {
                self.target = target;
            }
        }
        if matches!(msg.message, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MOUSEWHEEL) {
            self.pending = None;
        }
        match msg.message {
            WM_CLOSE | CLOSE => return Ok(Action::Close),
            ACTIVATION => {
                self.pending = None;
                if dismisses(msg.wParam as u32, msg.lParam as usize, self.pinned())
                    && unsafe { GetForegroundWindow() } != self.hwnd
                {
                    return Ok(Action::Close);
                }
            }
            RESCALE => self.layout()?,
            WM_TIMER if msg.wParam == SEARCH => self.search(db)?,
            WM_TIMER if msg.wParam == PREVIEW => self.show_preview(db)?,
            WM_TIMER if msg.wParam == HIDE_PREVIEW => {
                unsafe { KillTimer(self.hwnd, HIDE_PREVIEW) };
            }
            WM_MOUSEMOVE if msg.hwnd == self.hwnd || self.bar_press.is_some() => {
                if let Some((filter, x, y)) = self.bar_press {
                    let point = point_of(msg.lParam);
                    let moved = (point.0 - x).abs() > 6 || (point.1 - y).abs() > 6;
                    if moved {
                        self.bar_drag = true;
                    }
                    if self.bar_drag {
                        let hit = self.hit(msg.lParam);
                        let point = point_of(msg.lParam);
                        let band = FRAME.with_borrow(|frame| {
                            frame.as_ref().is_some_and(|paint| {
                                let band = paint.toolbar_band();
                                point.1 >= band.top && point.1 < band.bottom
                            })
                        });
                        self.view.drag_swap = match hit {
                            Hit::Filter(target) if target != filter && band => Some(target),
                            _ => None,
                        };
                        self.view.drag_outside = !band;
                        self.hover(hit);
                        self.redraw();
                        return Ok(Action::Handled);
                    }
                }
                self.hover(self.hit(msg.lParam));
            }
            WM_LBUTTONUP if self.bar_press.is_some() => {
                unsafe {
                    if GetCapture() == self.hwnd {
                        ReleaseCapture();
                    }
                }
                let Some((filter, _, _)) = self.bar_press.take() else {
                    return Ok(Action::Handled);
                };
                if self.bar_drag {
                    let hit = self.hit(msg.lParam);
                    let outside = self.view.drag_outside;
                    let reload = self.view.filter == filter && outside && self.view.bar.len() > 1;
                    let hidden = finish_drag(&mut self.view, filter, hit, outside);
                    self.view.undo_hide = hidden.then_some(filter);
                    if reload {
                        let filter = self.view.filter;
                        self.view
                            .load(db, &self.view.query.clone(), filter, 0)?;
                    }
                } else {
                    self.click(Hit::Filter(filter), db)?;
                }
                self.bar_drag = false;
                self.view.drag_outside = false;
                self.view.drag_swap = None;
                return Ok(Action::Handled);
            }
            MOUSE_LEAVE => self.hover(Hit::Nothing),
            WM_MOUSEWHEEL => {
                self.wheel += (msg.wParam >> 16) as i16 as i32;
                let steps = self.wheel / 120;
                self.wheel %= 120;
                if steps != 0 {
                    let edge = if steps < 0 {
                        self.view.first + self.visible - 1
                    } else {
                        self.view.first
                    };
                    self.view.selected = edge.min(self.view.rows.len().saturating_sub(1));
                    self.view.navigate(db, -steps as isize, self.visible)?;
                    self.align_rows();
                    self.redraw();
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN if msg.hwnd == self.hwnd => {
                let hit = self.hit(msg.lParam);
                let original = hit.row().map(|i| self.view.rows[i].id);
                self.search(db)?;
                let current = self.hit(msg.lParam);
                if original != current.row().map(|i| self.view.rows[i].id)
                    || current != hit
                    || unsafe { GetForegroundWindow() } != self.hwnd
                {
                    return Ok(Action::Handled);
                }
                if msg.message == WM_RBUTTONDOWN {
                    if let Hit::Filter(Filter::Group(id)) = hit {
                        self.hover(Hit::Nothing);
                        self.group_menu(db, id)?;
                        return Ok(Action::Handled);
                    }
                }
                if let Some(i) = hit.row() {
                    if self.view.selected != i {
                        self.view.selected = i;
                        self.align_rows();
                        self.redraw();
                    }
                    if msg.message == WM_RBUTTONDOWN {
                        return self.row_menu(db);
                    }
                    let id = self.view.rows[i].id;
                    if msg.message == WM_LBUTTONDBLCLK
                        && hit == Hit::Row(i)
                        && self.last_click == Some(id)
                    {
                        return Ok(Action::Paste(id));
                    }
                    self.last_click = (hit == Hit::Row(i)).then_some(id);
                }
                if msg.message == WM_LBUTTONDOWN {
                    if let Hit::Filter(filter) = hit {
                        if self.view.more_open {
                            return self.click(hit, db);
                        }
                        let (x, y) = point_of(msg.lParam);
                        self.bar_press = Some((filter, x, y));
                        self.bar_drag = false;
                        unsafe { SetCapture(self.hwnd) };
                        return Ok(Action::Handled);
                    }
                    if self.view.more_open
                        && !matches!(
                            hit,
                            Hit::More
                                | Hit::ClearRecords
                                | Hit::ConfirmClear
                                | Hit::CancelClear
                                | Hit::MenuSettings
                                | Hit::ShowHidden
                                | Hit::Restore(_)
                                | Hit::CompactCards
                                | Hit::Filter(_)
                        )
                    {
                        self.view.more_open = false;
                        self.view.more_confirm = false;
                        self.view.show_open = false;
                    }
                    if self.view.hover != hit {
                        self.dismiss_preview();
                    }
                    return self.click(hit, db);
                }
            }
            WM_KEYDOWN
                if unsafe { GetForegroundWindow() == self.hwnd && GetFocus() == msg.hwnd } =>
            {
                return self.key(msg, db)
            }
            WM_KEYUP if msg.wParam == VK_SHIFT as usize => {
                if unsafe { GetForegroundWindow() } == self.hwnd {
                    if let Some(action) = self.pending.take() {
                        return Ok(action);
                    }
                }
                return Ok(Action::Dispatch);
            }
            _ => return Ok(Action::Dispatch),
        }
        Ok(Action::Handled)
    }

    fn key(&mut self, msg: &MSG, db: &mut History) -> Result<Action, String> {
        let key = msg.wParam as u16;
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) < 0 };
        let shift = unsafe { GetKeyState(VK_SHIFT as i32) < 0 };
        if key != VK_RETURN {
            self.pending = None;
        }
        let list = msg.hwnd == self.hwnd;
        if key == VK_ESCAPE && self.bar_press.is_some() {
            unsafe {
                if GetCapture() == self.hwnd {
                    ReleaseCapture();
                }
            }
            self.bar_press = None;
            self.bar_drag = false;
            self.view.drag_outside = false;
            self.view.drag_swap = None;
            self.redraw();
            return Ok(Action::Handled);
        }
        match key {
            VK_ESCAPE if self.view.show_open => {
                self.view.show_open = false;
                self.redraw();
            }
            VK_ESCAPE if self.view.more_open => {
                self.view.more_open = false;
                self.view.more_confirm = false;
                self.view.show_open = false;
                self.redraw();
            }
            VK_ESCAPE if unsafe { GetWindowTextLengthW(self.edit) } > 0 => {
                unsafe {
                    SetWindowTextW(self.edit, w!(""));
                    SetFocus(self.edit);
                }
                self.search(db)?;
            }
            VK_ESCAPE => return Ok(Action::Close),
            VK_F if ctrl => unsafe {
                SetFocus(self.edit);
                if GetWindowTextLengthW(self.edit) > 0 {
                    SendMessageW(self.edit, EM_SETSEL, 0, -1);
                }
            },
            VK_TAB => unsafe {
                SetFocus(if msg.hwnd == self.edit {
                    self.hwnd
                } else {
                    self.edit
                });
            },
            VK_RETURN if msg.lParam & (1 << 30) != 0 => {}
            VK_RETURN => {
                self.search(db)?;
                if !shift {
                    return Ok(self.action(PASTE));
                }
                // 保留具体记录 ID，等 Shift 松开后再恢复原窗口并粘贴。
                self.pending = self.view.action(PLAIN);
            }
            VK_UP | VK_DOWN => {
                self.search(db)?;
                let step = if key == VK_UP { -1 } else { 1 };
                self.view.navigate(db, step, self.visible)?;
                self.align_rows();
                self.redraw();
            }
            VK_PRIOR | VK_NEXT => {
                self.search(db)?;
                return self.click(
                    if key == VK_PRIOR {
                        Hit::Prev
                    } else {
                        Hit::Next
                    },
                    db,
                );
            }
            VK_1..=VK_5 if ctrl => {
                self.search(db)?;
                let tabs = [
                    Filter::All,
                    Filter::Text,
                    Filter::Images,
                    Filter::Files,
                    Filter::Favorites,
                ];
                return self.click(Hit::Filter(tabs[(key - VK_1) as usize]), db);
            }
            VK_APPS | VK_F10 if key == VK_APPS || shift => {
                self.search(db)?;
                return self.row_menu(db);
            }
            VK_SPACE if list => return Ok(self.action(STICK)),
            VK_DELETE if list => return Ok(self.action(DELETE)),
            VK_C if ctrl && list => return Ok(self.action(COPY)),
            _ => return Ok(Action::Dispatch),
        }
        Ok(Action::Handled)
    }

    fn action(&self, cmd: usize) -> Action {
        self.view.action(cmd).unwrap_or(Action::Handled)
    }

    fn click(&mut self, hit: Hit, db: &mut History) -> Result<Action, String> {
        if !matches!(hit, Hit::UndoHide) {
            self.view.undo_hide = None;
        }
        match hit {
            Hit::Drag => unsafe {
                let pos = GetMessagePos();
                SendMessageW(
                    self.hwnd,
                    WM_NCLBUTTONDOWN,
                    HTCAPTION as usize,
                    pos as isize,
                );
            },
            Hit::Search => unsafe {
                SetFocus(self.edit);
            },
            Hit::ClearSearch => unsafe {
                SetWindowTextW(self.edit, w!(""));
                SetFocus(self.edit);
                self.search(db)?;
                return Ok(Action::Handled);
            },
            Hit::UndoHide => {
                if let Some(filter) = self.view.undo_hide.take() {
                    restore_filter(&mut self.view, filter);
                    save_toolbar();
                    if self.view.filter != filter {
                        self.view
                            .load(db, &self.view.query.clone(), self.view.filter, 0)?;
                    }
                }
            },
            Hit::CompactCards => {
                self.view.compact = !self.view.compact;
                set_compact_cards(self.view.compact);
                save_compact(self.view.compact);
                self.view.more_open = false;
                self.layout()?;
                return Ok(Action::Handled);
            },
            Hit::Row(i) => {
                unsafe { SetFocus(self.hwnd) };
                if self.view.rows[i].kind == Filter::Images && self.preview.is_none() {
                    self.hover(hit);
                    self.preview_id = Some(self.view.rows[i].id);
                    self.show_preview(db)?;
                }
            }
            Hit::Filter(filter) => {
                self.view.more_open = false;
                self.view.show_open = false;
                self.view.load(db, &self.view.query.clone(), filter, 0)?;
                save_filter(self.view.filter);
                unsafe { SetFocus(self.edit) };
            }
            Hit::Prev | Hit::Next => {
                let page = if hit == Hit::Prev {
                    self.view.page.saturating_sub(1)
                } else {
                    self.view.page + 1
                };
                if page != self.view.page && page < self.view.total.div_ceil(30) {
                    self.view
                        .load(db, &self.view.query.clone(), self.view.filter, page)?;
                }
            }
            Hit::PinWindow => self.view.pinned = !self.view.pinned,
            Hit::Copy(_) => return Ok(self.action(COPY)),
            Hit::Favorite(_) => return Ok(self.action(FAVORITE)),
            Hit::Pin(_) => return Ok(self.action(PIN)),
            Hit::Delete(_) => return Ok(self.action(DELETE)),
            Hit::CancelDelete | Hit::ConfirmDelete => return Ok(Action::Handled),
            Hit::AddGroup => self.new_group(false)?,
            Hit::ShowHidden => {
                self.view.show_open = !self.view.hidden_filters.is_empty();
            }
            Hit::Restore(filter) => {
                restore_filter(&mut self.view, filter);
                self.view.more_open = false;
                self.view.show_open = false;
                save_toolbar();
            }
            Hit::More => {
                self.view.more_open = !self.view.more_open;
                self.view.more_confirm = false;
                self.view.show_open = false;
            }
            Hit::ClearRecords => {
                self.view.more_confirm = true;
                self.view.show_open = false;
            }
            Hit::CancelClear => self.view.more_confirm = false,
            Hit::ConfirmClear => {
                db.clear_filter(self.view.filter)?;
                self.view.more_open = false;
                self.view.more_confirm = false;
                self.view.show_open = false;
                self.refresh(db)?;
                return Ok(Action::Handled);
            }
            Hit::MenuSettings => {
                self.view.more_open = false;
                self.view.more_confirm = false;
                self.view.show_open = false;
                self.redraw();
                return Ok(Action::Settings);
            }
            Hit::Help => self.help(),
            Hit::Nothing => {}
        }
        self.redraw();
        Ok(Action::Handled)
    }
}

pub(super) fn minimum_size(dpi: i32) -> (i32, i32) {
    let dpi = dpi.max(1);
    // 与绘制时的下限一致：放得下搜索、分类、一行记录和底栏。
    (MIN_WIDTH * dpi / 96, 360 * dpi / 96)
}

fn point_of(lp: isize) -> (i32, i32) {
    (lp as i16 as i32, (lp >> 16) as i16 as i32)
}

struct ToolbarState {
    order: Vec<Filter>,
    hidden: Vec<Filter>,
}

thread_local! {
    static TOOLBAR: RefCell<ToolbarState> = RefCell::new(ToolbarState {
        order: Vec::new(),
        hidden: Vec::new(),
    });
}

fn default_filters(groups: &[crate::history::Group]) -> Vec<Filter> {
    let mut items = vec![Filter::All, Filter::Favorites];
    items.extend(groups.iter().map(|group| Filter::Group(group.id)));
    items.extend([Filter::Text, Filter::Images, Filter::Files]);
    items
}

fn place_new_filter(order: &mut Vec<Filter>, item: Filter) {
    if matches!(item, Filter::Group(_)) {
        let at = order
            .iter()
            .position(|filter| matches!(filter, Filter::Text | Filter::Images | Filter::Files))
            .unwrap_or(order.len());
        order.insert(at, item);
    } else {
        order.push(item);
    }
}

pub(super) fn arrange_toolbar(view: &mut View) {
    let defaults = default_filters(&view.groups);
    TOOLBAR.with(|toolbar| {
        let mut toolbar = toolbar.borrow_mut();
        toolbar.order.retain(|item| defaults.contains(item));
        toolbar.hidden.retain(|item| defaults.contains(item));
        for item in defaults {
            if !toolbar.order.contains(&item) && !toolbar.hidden.contains(&item) {
                place_new_filter(&mut toolbar.order, item);
            }
        }
        if toolbar.order.is_empty() {
            toolbar.order.push(Filter::All);
            toolbar.hidden.retain(|item| *item != Filter::All);
        }
        view.bar = toolbar.order.clone();
        view.hidden_filters = toolbar.hidden.clone();
    });
}

fn save_toolbar() {
    let Some(path) = filter_file().map(|path| path.with_file_name("toolbar.txt")) else {
        return;
    };
    TOOLBAR.with(|toolbar| {
        let toolbar = toolbar.borrow();
        let mut text = String::from("order");
        for filter in &toolbar.order {
            text.push(' ');
            text.push_str(&filter_token(*filter));
        }
        text.push_str("\nhidden");
        for filter in &toolbar.hidden {
            text.push(' ');
            text.push_str(&filter_token(*filter));
        }
        text.push('\n');
        if let Err(error) = std::fs::write(path, text) {
            eprintln!("保存分类顺序失败：{error}");
        }
    });
}

fn load_toolbar_file(path: &Path) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let mut order = Vec::new();
    let mut hidden = Vec::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let Some(kind) = words.next() else { continue };
        let target = if kind == "hidden" { &mut hidden } else { &mut order };
        for word in words {
            target.push(parse_filter(word));
        }
    }
    TOOLBAR.with(|toolbar| {
        *toolbar.borrow_mut() = ToolbarState { order, hidden };
    });
}

fn filter_token(filter: Filter) -> String {
    match filter {
        Filter::All => "all".into(),
        Filter::Text => "text".into(),
        Filter::Images => "images".into(),
        Filter::Files => "files".into(),
        Filter::Favorites => "favorites".into(),
        Filter::Group(id) => format!("g{id}"),
    }
}

fn finish_drag(view: &mut View, dragged: Filter, hit: Hit, outside: bool) -> bool {
    let hide = outside && !matches!(hit, Hit::Filter(_));
    let mut hidden = false;
    TOOLBAR.with(|toolbar| {
        let mut toolbar = toolbar.borrow_mut();
        if let Hit::Filter(target) = hit {
            if target != dragged {
                let left = toolbar.order.iter().position(|item| *item == dragged);
                let right = toolbar.order.iter().position(|item| *item == target);
                if let (Some(left), Some(right)) = (left, right) {
                    toolbar.order.swap(left, right);
                }
            }
        } else if hide && toolbar.order.len() > 1 {
            toolbar.order.retain(|item| *item != dragged);
            if !toolbar.hidden.contains(&dragged) {
                toolbar.hidden.push(dragged);
                hidden = true;
            }
            if view.filter == dragged {
                view.filter = toolbar.order.first().copied().unwrap_or(Filter::All);
            }
        }
        view.bar = toolbar.order.clone();
        view.hidden_filters = toolbar.hidden.clone();
    });
    if hidden || matches!(hit, Hit::Filter(target) if target != dragged) {
        save_toolbar();
    }
    hidden
}

fn save_compact(enabled: bool) {
    let Some(path) = filter_file().map(|path| path.with_file_name("panel-compact.txt")) else {
        return;
    };
    if let Err(error) = std::fs::write(path, if enabled { "1\n" } else { "0\n" }) {
        eprintln!("保存紧凑列表失败：{error}");
    }
}

fn load_compact_file(path: &Path) {
    let enabled = std::fs::read_to_string(path)
        .ok()
        .is_some_and(|text| text.trim() == "1");
    set_compact_cards(enabled);
}

fn restore_filter(view: &mut View, filter: Filter) {
    TOOLBAR.with(|toolbar| {
        let mut toolbar = toolbar.borrow_mut();
        toolbar.hidden.retain(|item| *item != filter);
        if !toolbar.order.contains(&filter) {
            place_new_filter(&mut toolbar.order, filter);
        }
        view.bar = toolbar.order.clone();
        view.hidden_filters = toolbar.hidden.clone();
    });
}

fn filter_file() -> Option<std::path::PathBuf> {
    SIZE_FILE.with_borrow(|file| {
        file.as_ref()
            .map(|path| path.with_file_name("panel-filter.txt"))
    })
}

fn saved_filter() -> Filter {
    let Some(path) = filter_file() else {
        return Filter::All;
    };
    std::fs::read_to_string(path)
        .ok()
        .map(|text| parse_filter(text.trim()))
        .unwrap_or(Filter::All)
}

pub(super) fn save_filter(filter: Filter) {
    let Some(path) = filter_file() else {
        return;
    };
    let text = match filter {
        Filter::All => "all".to_owned(),
        Filter::Text => "text".to_owned(),
        Filter::Images => "images".to_owned(),
        Filter::Files => "files".to_owned(),
        Filter::Favorites => "favorites".to_owned(),
        Filter::Group(id) => format!("group {id}"),
    };
    if let Err(error) = std::fs::write(path, format!("{text}\n")) {
        eprintln!("保存历史面板分类失败：{error}");
    }
}

fn parse_filter(text: &str) -> Filter {
    match text {
        "text" => Filter::Text,
        "images" => Filter::Images,
        "files" => Filter::Files,
        "favorites" => Filter::Favorites,
        "all" => Filter::All,
        _ => text
            .strip_prefix('g')
            .and_then(|id| id.parse().ok())
            .map(Filter::Group)
            .or_else(|| {
                text.strip_prefix("group ")
                    .and_then(|id| id.parse().ok())
                    .map(Filter::Group)
            })
            .unwrap_or(Filter::All),
    }
}

pub(crate) fn load_panel_size(dir: &Path) {
    let path = dir.join("panel-size.txt");
    PANEL_SIZE.set(None);
    let saved = std::fs::read_to_string(&path);
    SIZE_FILE.replace(Some(path.clone()));
    load_toolbar_file(&path.with_file_name("toolbar.txt"));
    load_compact_file(&path.with_file_name("panel-compact.txt"));
    let Ok(saved) = saved else { return };
    let mut fields = saved.split_whitespace().map(str::parse::<i32>);
    if let (Some(Ok(width)), Some(Ok(height)), Some(Ok(dpi)), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    {
        remember_panel_size(width, height, dpi);
    }
}

pub(super) fn remember_panel_size(width: i32, height: i32, dpi: i32) {
    if !(96..=960).contains(&dpi) || width > 32767 || height > 32767 {
        return;
    }
    let (min_width, min_height) = minimum_size(dpi);
    if width < min_width || height < min_height {
        return;
    }
    PANEL_SIZE.set(Some((width, height, dpi)));
}

fn save_panel_size(width: i32, height: i32, dpi: i32) {
    remember_panel_size(width, height, dpi);
    if PANEL_SIZE.get() != Some((width, height, dpi)) {
        return;
    }
    SIZE_FILE.with_borrow(|file| {
        if let Some(path) = file {
            if let Err(error) = std::fs::write(path, format!("{width} {height} {dpi}\n")) {
                eprintln!("保存历史面板尺寸失败：{error}");
            }
        }
    });
}

#[cfg(test)]
#[allow(dead_code)] // 集成测试会调用；二进制的单元测试目标看不到那个引用。
pub(super) fn clear_panel_size() {
    PANEL_SIZE.set(None);
}

fn panel_size(dpi: i32) -> (i32, i32) {
    let (min_width, min_height) = minimum_size(dpi);
    PANEL_SIZE.get().map_or(
        (DEFAULT_WIDTH * dpi / 96, DEFAULT_HEIGHT * dpi / 96),
        |(width, height, old)| {
            let old = old.max(1);
            (
                (width * dpi / old).max(min_width),
                (height * dpi / old).max(min_height),
            )
        },
    )
}

pub(super) fn placement(work: RECT, cursor: POINT, dpi: i32) -> RECT {
    let (width, height) = panel_size(dpi);
    fit(
        work,
        cursor.x - width / 2,
        cursor.y - 56 * dpi / 96,
        width,
        height,
    )
}

/// 按当前客户区重建一帧。调用期间不能再进入本函数。
fn relayout(hwnd: HWND, view: &mut View) -> Result<usize, String> {
    unsafe {
        let mut client = RECT::default();
        if GetClientRect(hwnd, &mut client) == 0 || client.right < 1 || client.bottom < 1 {
            return Err("无法读取历史面板大小".into());
        }
        let dpi = (GetDpiForWindow(hwnd) as i32).max(96);
        let frame = Paint::new(client.right, client.bottom, dpi)?;
        frame.align_rows(view);
        let visible = frame.visible(view);
        let edit = GetDlgItem(hwnd, SEARCH as i32);
        if !edit.is_null() {
            let bounds = frame.edit_rect_for(view);
            SendMessageW(edit, WM_SETFONT, frame.edit_font() as usize, 0);
            MoveWindow(
                edit,
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                1,
            );
        }
        frame.render(view);
        FRAME.replace(Some(frame));
        SHOWN.set(visible);
        InvalidateRect(hwnd, null(), 0);
        Ok(visible)
    }
}

fn resize_edges(width: i32, height: i32, x: i32, y: i32, dpi: i32) -> Option<LRESULT> {
    let grip = (6 * dpi.max(1) / 96).clamp(4, 16);
    if x < 0 || y < 0 || x >= width || y >= height || width <= grip * 2 || height <= grip * 2 {
        return None;
    }
    let left = x < grip;
    let right = x >= width - grip;
    let top = y < grip;
    let bottom = y >= height - grip;
    let edge = match (left, right, top, bottom) {
        (true, _, true, _) => HTTOPLEFT,
        (_, true, true, _) => HTTOPRIGHT,
        (true, _, _, true) => HTBOTTOMLEFT,
        (_, true, _, true) => HTBOTTOMRIGHT,
        (true, _, _, _) => HTLEFT,
        (_, true, _, _) => HTRIGHT,
        (_, _, true, _) => HTTOP,
        (_, _, _, true) => HTBOTTOM,
        _ => return None,
    };
    Some(edge as LRESULT)
}

fn fit(work: RECT, x: i32, y: i32, width: i32, height: i32) -> RECT {
    let width = width.min(work.right - work.left);
    let height = height.min(work.bottom - work.top);
    let left = x.clamp(work.left, work.right - width);
    let top = y.clamp(work.top, work.bottom - height);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

unsafe fn position(hwnd: HWND, rc: RECT) -> bool {
    SetWindowPos(
        hwnd,
        null_mut(),
        rc.left,
        rc.top,
        rc.right - rc.left,
        rc.bottom - rc.top,
        SWP_NOACTIVATE | SWP_NOZORDER,
    ) != 0
}

pub(super) fn dismisses(msg: u32, wp: WPARAM, pinned: bool) -> bool {
    msg == WM_CLOSE
        || (!pinned
            && ((msg == WM_ACTIVATE && wp & 0xffff == WA_INACTIVE as usize)
                || (msg == WM_ACTIVATEAPP && wp == 0)))
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CTLCOLOREDIT => {
            let dc = wp as HDC;
            let palette = opaste::palette();
            SetTextColor(dc, opaste::colorref(palette.ink));
            SetBkColor(dc, opaste::colorref(palette.card));
            SetDCBrushColor(dc, opaste::colorref(palette.card));
            GetStockObject(DC_BRUSH) as LRESULT
        }
        WM_COMMAND if wp & 0xffff == SEARCH && wp >> 16 == EN_CHANGE as usize => {
            if SetTimer(hwnd, SEARCH, 110, None) == 0 {
                PostMessageW(hwnd, WM_TIMER, SEARCH, 0);
            }
            0
        }
        // 保留 WS_THICKFRAME 的缩放能力，但两种尺寸计算都让面板画满整个窗口。
        WM_NCCALCSIZE => 0,
        // 允许焦点正常切换，避免从编辑器返回时系统叠画一圈标准边框。
        WM_NCACTIVATE => DefWindowProcW(hwnd, msg, wp, -1),
        WM_NCPAINT => 0,
        WM_NCHITTEST => {
            let x = (lp & 0xffff) as u16 as i16 as i32;
            let y = ((lp >> 16) & 0xffff) as u16 as i16 as i32;
            let mut outer = RECT::default();
            GetWindowRect(hwnd, &mut outer);
            let dpi = (GetDpiForWindow(hwnd) as i32).max(96);
            if let Some(edge) = resize_edges(
                outer.right - outer.left,
                outer.bottom - outer.top,
                x - outer.left,
                y - outer.top,
                dpi,
            ) {
                return edge;
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_GETMINMAXINFO if lp != 0 => {
            let limit = &mut *(lp as *mut MINMAXINFO);
            let dpi = (GetDpiForWindow(hwnd) as i32).max(96);
            let (min_width, min_height) = minimum_size(dpi);
            let mut outer = RECT::default();
            GetWindowRect(hwnd, &mut outer);
            let mut monitor = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(
                MonitorFromRect(&outer, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            ) != 0
            {
                let work = monitor.rcWork;
                let max_width = (work.right - work.left).max(1);
                let max_height = (work.bottom - work.top).max(1);
                limit.ptMinTrackSize = POINT {
                    x: min_width.min(max_width),
                    y: min_height.min(max_height),
                };
                limit.ptMaxTrackSize = POINT {
                    x: max_width,
                    y: max_height,
                };
            }
            0
        }
        WM_SIZING => {
            RESIZING.set(true);
            1
        }
        WM_EXITSIZEMOVE => {
            // 移动窗口、切换 DPI 或临时适配小屏都不应覆盖用户拖出的尺寸。
            let mut bounds = RECT::default();
            if RESIZING.take() && unsafe { GetWindowRect(hwnd, &mut bounds) } != 0 {
                let dpi = unsafe { GetDpiForWindow(hwnd) as i32 }.max(96);
                save_panel_size(bounds.right - bounds.left, bounds.bottom - bounds.top, dpi);
            }
            0
        }
        WM_SIZE => {
            let ptr = VIEW.get();
            if let Some(view) = unsafe { ptr.as_mut() } {
                let _ = relayout(hwnd, view);
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            FRAME.with_borrow(|frame| {
                if !frame.as_ref().is_some_and(|frame| frame.blit(dc)) {
                    FillRect(dc, &ps.rcPaint, GetStockObject(WHITE_BRUSH));
                }
            });
            EndPaint(hwnd, &ps);
            0
        }
        WM_CLOSE => {
            PostMessageW(hwnd, CLOSE, 0, 0);
            0
        }
        WM_ACTIVATE | WM_ACTIVATEAPP => {
            // 固定面板可能已跨过多个应用。鼠标重新激活时只认刚才失去焦点的窗口。
            if msg == WM_ACTIVATE && wp & 0xffff == WA_CLICKACTIVE as usize {
                CLICK_TARGET.set(Some(lp as HWND));
            }
            PostMessageW(hwnd, ACTIVATION, msg as usize, wp as isize);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_DPICHANGED if lp != 0 => {
            let mut rc = *(lp as *const RECT);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST), &mut info) != 0 {
                let dpi = (wp & 0xffff) as i32;
                let (min_width, min_height) = minimum_size(dpi);
                rc = fit(
                    info.rcWork,
                    rc.left,
                    rc.top,
                    (rc.right - rc.left).max(min_width),
                    (rc.bottom - rc.top).max(min_height),
                );
            }
            position(hwnd, rc);
            PostMessageW(hwnd, RESCALE, 0, 0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn link_end(text: &[u16]) -> usize {
    for prefix in [b"https://".as_slice(), b"http://".as_slice()] {
        let matched = text.len() >= prefix.len()
            && text.iter().zip(prefix.iter()).all(|(ch, byte)| *ch == u16::from(*byte));
        if !matched {
            continue;
        }
        return text
            .iter()
            .skip(prefix.len())
            .position(|ch| matches!(*ch, 9 | 10 | 32))
            .map(|end| end + prefix.len())
            .unwrap_or(text.len());
    }
    0
}

fn ask_discard(owner: HWND) -> bool {
    unsafe {
        MessageBoxW(
            owner,
            wide("放弃未保存的修改？").as_ptr(),
            w!("OPaste"),
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        ) == IDYES
    }
}

fn clip_text(clip: opaste::Clip) -> Option<String> {
    match clip {
        opaste::Clip::Text(text) | opaste::Clip::Rich { text, .. } => Some(text),
        opaste::Clip::Files(files) => Some(files.join("\n")),
        opaste::Clip::Image(_) => None,
    }
}

/// 长文本停在卡片上时，在面板旁边展开原文。列表本身的高度不变。
struct TextTip {
    hwnd: HWND,
    id: i64,
    // 窗口销毁后再释放窗口过程借用的状态。
    _state: Box<TipText>,
}

struct TipText {
    surface: paint::Surface,
    body: paint::Font,
    small: paint::Font,
    text: Vec<u16>,
    original: String,
    starts: Vec<u32>,
    dpi: i32,
    editable: bool,
    count: Cell<usize>,
    first: Cell<i32>,
    wheel: Cell<i32>,
    grab: Cell<i32>,
    selecting: Cell<bool>,
    anchor: Cell<usize>,
    caret: Cell<usize>,
    editing: Cell<bool>,
    dirty: Cell<bool>,
    editor: Cell<HWND>,
    notice: Cell<&'static str>,
    hot: Cell<Option<usize>>,
}

fn reading_rect(panel: RECT, work: RECT, dpi: i32) -> RECT {
    let px = |n| n * dpi / 96;
    let left = panel.left - work.left - px(10);
    let right = work.right - panel.right - px(10);
    let width = px(408).min(left.max(right).max(px(260)));
    let x = if left >= width || left > right {
        panel.left - width - px(10)
    } else {
        panel.right + px(10)
    };
    fit(work, x, panel.top, width, px(456))
}

impl TipText {
    fn new(width: i32, height: i32, dpi: i32, value: &str, editable: bool) -> Result<Self, String> {
        let px = |n| n * dpi / 96;
        let surface = paint::Surface::blank(width, height)?;
        let body = paint::Font::new(px(15), FW_NORMAL)?;
        let small = paint::Font::new(px(13), FW_NORMAL)?;
        unsafe { SelectObject(surface.dc, body.0) };
        let normalized = value.replace("\r\n", "\n").replace('\r', "\n");
        let text: Vec<u16> = normalized.replace('\t', "    ").encode_utf16().collect();
        // 只存行首偏移。滚动时仅绘制可见行，不反复排版整篇文本。
        let mut starts = vec![0];
        let mut start = 0;
        while start < text.len() {
            let part = &text[start..(start + 256).min(text.len())];
            let end = part.iter().position(|&ch| ch == 10).unwrap_or(part.len());
            let mut fit = 0;
            if end > 0 {
                let ok = unsafe {
                    GetTextExtentExPointW(surface.dc, part.as_ptr(), end as i32,
                        (width - px(42)).max(1), &mut fit, null_mut(), &mut SIZE::default())
                };
                if ok == 0 {
                    return Err("无法计算预览行宽".into());
                }
            }
            let mut take = fit as usize;
            if take == end && end < part.len() {
                take += 1;
            }
            take = take.max(1);
            if (0xd800..=0xdbff).contains(&part[take - 1]) {
                if take == 1 {
                    take += 1;
                } else {
                    take -= 1;
                }
            }
            start += take;
            if start < text.len() {
                starts.push(start as u32);
            }
        }
        Ok(Self {
            surface, body, small, text, original: normalized, starts, dpi, editable,
            count: Cell::new(value.chars().count()),
            first: Cell::new(0),
            wheel: Cell::new(0),
            grab: Cell::new(0),
            selecting: Cell::new(false),
            anchor: Cell::new(0),
            caret: Cell::new(0),
            editing: Cell::new(false),
            dirty: Cell::new(false),
            editor: Cell::new(null_mut()),
            notice: Cell::new(""),
            hot: Cell::new(None),
        })
    }

    fn px(&self, n: i32) -> i32 {
        n * self.dpi / 96
    }

    fn visible(&self) -> i32 {
        ((self.surface.height - self.px(48) - self.px(TIP_BOTTOM)) / self.px(24)).max(1)
    }

    fn limit(&self) -> i32 {
        (self.starts.len() as i32 - self.visible()).max(0)
    }

    fn thumb(&self) -> RECT {
        let top = self.px(48);
        let track = (self.surface.height - self.px(TIP_BOTTOM) - top).max(1);
        let height = (track * self.visible() / self.starts.len() as i32)
            .max(self.px(28)).min(track);
        let y = top + (i64::from(track - height) * i64::from(self.first.get())
            / i64::from(self.limit().max(1))) as i32;
        RECT { left: self.surface.width - self.px(10), right: self.surface.width - self.px(5),
            top: y, bottom: y + height }
    }

    fn scroll_to(&self, hwnd: HWND, line: i32) {
        let line = line.clamp(0, self.limit());
        if self.first.replace(line) != line {
            unsafe { InvalidateRect(hwnd, null(), 0) };
        }
    }

    fn selection(&self) -> (usize, usize) {
        let (a, b) = (self.anchor.get(), self.caret.get());
        (a.min(b).min(self.text.len()), a.max(b).min(self.text.len()))
    }

    fn selected_text(&self) -> Option<String> {
        let (lo, hi) = self.selection();
        if lo == hi {
            return None;
        }
        String::from_utf16(&self.text[lo..hi]).ok()
    }

    fn select_all(&self, hwnd: HWND) {
        self.anchor.set(0);
        self.caret.set(self.text.len());
        unsafe { InvalidateRect(hwnd, null(), 0) };
    }

    fn text_width(&self, text: &[u16]) -> i32 {
        if text.is_empty() {
            return 0;
        }
        let mut size = SIZE::default();
        unsafe {
            SelectObject(self.surface.dc, self.body.0);
            GetTextExtentPoint32W(self.surface.dc, text.as_ptr(), text.len() as i32, &mut size);
        }
        size.cx.max(0)
    }

    unsafe fn draw_piece(&self, dc: HDC, x: i32, mut area: RECT, text: &[u16], color: u32) {
        if text.is_empty() {
            return;
        }
        area.left = x;
        SetTextColor(dc, opaste::colorref(color));
        DrawTextW(dc, text.as_ptr(), text.len() as i32, &mut area, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
    }

    fn offset_at(&self, x: i32, y: i32) -> usize {
        if self.starts.is_empty() {
            return 0;
        }
        let line = ((y - self.px(48)) / self.px(24) + self.first.get())
            .clamp(0, self.starts.len() as i32 - 1) as usize;
        let start = self.starts[line] as usize;
        let end = self.starts.get(line + 1).map_or(self.text.len(), |n| *n as usize);
        let mut end = end;
        if self.text.get(end.saturating_sub(1)) == Some(&10) {
            end -= 1;
        }
        let line_text = &self.text[start..end];
        if line_text.is_empty() {
            return start;
        }
        let mut fit = 0;
        unsafe {
            SelectObject(self.surface.dc, self.body.0);
            GetTextExtentExPointW(
                self.surface.dc,
                line_text.as_ptr(),
                line_text.len() as i32,
                (x - self.px(18)).max(0),
                &mut fit,
                null_mut(),
                &mut SIZE::default(),
            );
        }
        let mut fit = (fit as usize).min(line_text.len());
        if fit > 0 && (0xd800..=0xdbff).contains(&line_text[fit - 1]) && fit < line_text.len() {
            fit += 1;
        }
        start + fit
    }

    fn place_caret(&self, hwnd: HWND, x: i32, y: i32) {
        if y < self.px(48) {
            self.scroll_to(hwnd, self.first.get() - 1);
        } else if y >= self.surface.height - self.px(TIP_BOTTOM) {
            self.scroll_to(hwnd, self.first.get() + 1);
        }
        self.caret.set(self.offset_at(x, y));
        unsafe { InvalidateRect(hwnd, null(), 0) };
    }

    fn commands(&self) -> [(&'static str, usize, bool); 3] {
        if self.editing.get() {
            [
                ("更多", TIP_MORE, true),
                ("复制", TIP_COPY_EDIT, true),
                ("保存", TIP_SAVE, true),
            ]
        } else {
            let copy = if self.anchor.get() == self.caret.get() {
                ("复制", TIP_COPY_ALL, true)
            } else {
                ("复制", TIP_COPY_SELECTION, true)
            };
            [
                ("更多", TIP_MORE, true),
                copy,
                ("编辑", TIP_EDIT, self.editable),
            ]
        }
    }

    fn button_rect(&self, index: usize) -> RECT {
        let p = |n| self.px(n);
        // 操作位置只随窗口宽度变化，选中文字、切换编辑时不移动。
        let width = p(58).min((self.surface.width - p(116)) / 3).max(p(38));
        let gap = p(6);
        let right = self.surface.width - p(16) - (2 - index as i32) * (width + gap);
        let top = (p(42) - p(28)) / 2;
        RECT { left: right - width, top, right, bottom: top + p(28) }
    }

    fn edited_text(&self) -> String {
        let editor = self.editor.get();
        if editor.is_null() {
            return self.original.clone();
        }
        let length = unsafe { GetWindowTextLengthW(editor) }.max(0) as usize;
        let mut buffer = vec![0u16; length + 1];
        let read = unsafe { GetWindowTextW(editor, buffer.as_mut_ptr(), buffer.len() as i32) }.max(0) as usize;
        buffer.truncate(read);
        String::from_utf16_lossy(&buffer).replace("\r\n", "\n").replace('\r', "\n")
    }

    fn begin_edit(&self, hwnd: HWND) -> Result<(), String> {
        if self.editing.get() || !self.editable {
            return Ok(());
        }
        unsafe {
            // 编辑框在后台准备好文字、字体和选区后再显示，避免先露出空白控件。
            let mut edit = self.editor.get();
            if edit.is_null() {
                let mut style = WS_CHILD | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32;
                if self.limit() > 0 {
                    style |= WS_VSCROLL;
                }
                edit = CreateWindowExW(
                    0, w!("EDIT"), null(), style,
                    self.px(16), self.px(50),
                    (self.surface.width - self.px(32)).max(1),
                    (self.surface.height - self.px(50) - self.px(TIP_BOTTOM)).max(1),
                    hwnd, 1 as HMENU, GetModuleHandleW(null()), null(),
                );
                if edit.is_null() {
                    return Err("无法打开文本编辑".into());
                }
                SendMessageW(edit, WM_SETFONT, self.body.0 as usize, 0);
                SendMessageW(edit, EM_SETLIMITTEXT, 16 * 1024 * 1024, 0);
                if SetWindowSubclass(edit, Some(tip_edit_proc), TIP_SUBCLASS, hwnd as usize) == 0 {
                    DestroyWindow(edit);
                    return Err("无法编辑文本".into());
                }
                self.editor.set(edit);
            }
            let chars = wide(&self.original.replace('\n', "\r\n"));
            if SetWindowTextW(edit, chars.as_ptr()) == 0
                || GetWindowTextLengthW(edit) as usize != chars.len() - 1
            {
                return Err("无法完整载入原文，未进入编辑模式".into());
            }
            self.editing.set(true);
            self.dirty.set(false);
            self.notice.set("");
            self.hot.set(None);
            // 预览展开了制表符，编辑框使用 CRLF。切换时把选区还原到原文位置。
            let (start, end) = self.selection();
            if start != end {
                let mut display = 0;
                let mut first = 0;
                let mut last = 0;
                for ch in self.original.encode_utf16() {
                    if display >= end {
                        break;
                    }
                    display += if ch == 9 { 4 } else { 1 };
                    last += if ch == 10 { 2 } else { 1 };
                    if display <= start {
                        first = last;
                    }
                }
                SendMessageW(edit, EM_SETSEL, first as usize, last as isize);
            }
            ShowWindow(edit, SW_SHOWNOACTIVATE);
            if IsWindowVisible(hwnd) != 0 {
                SetForegroundWindow(hwnd);
                SetFocus(edit);
                UpdateWindow(edit);
            }
            self.refresh_header(hwnd);
        }
        Ok(())
    }

    fn cancel_edit(&self, hwnd: HWND) {
        self.editing.set(false);
        self.dirty.set(false);
        self.hot.set(None);
        self.notice.set("");
        self.count.set(self.original.chars().count());
        unsafe {
            ShowWindow(self.editor.get(), SW_HIDE);
            InvalidateRect(hwnd, null(), 0);
            UpdateWindow(hwnd);
            let owner = GetWindow(hwnd, GW_OWNER);
            if IsWindowVisible(owner) != 0 {
                SetForegroundWindow(owner);
                SetFocus(owner);
            }
        }
    }

    fn refresh_header(&self, hwnd: HWND) {
        let header = RECT { left: 0, top: 0, right: self.surface.width, bottom: self.px(42) };
        unsafe { InvalidateRect(hwnd, &header, 0) };
    }

    fn mark_dirty(&self, hwnd: HWND) {
        let text = self.edited_text();
        self.dirty.set(text != self.original);
        self.count.set(text.chars().count());
        self.notice.set("");
        self.refresh_header(hwnd);
    }

    fn button_at(&self, x: i32, y: i32) -> Option<usize> {
        self.commands().into_iter().enumerate().find_map(|(index, (_, _, enabled))| {
            let area = self.button_rect(index);
            (enabled && x >= area.left && x < area.right && y >= area.top && y < area.bottom)
                .then_some(index)
        })
    }

    unsafe fn draw_buttons(&self, dc: HDC) {
        let t = opaste::palette();
        SelectObject(dc, self.small.0);
        SelectObject(dc, GetStockObject(DC_BRUSH));
        SelectObject(dc, GetStockObject(DC_PEN));
        let radius = self.px(14);
        for (index, (name, command, enabled)) in self.commands().into_iter().enumerate() {
            let area = self.button_rect(index);
            let hot = self.hot.get() == Some(index);
            let primary = matches!(command, TIP_EDIT | TIP_SAVE);
            let (fill, border, color) = match (enabled, primary, hot) {
                (false, _, _) => (t.page, t.line, t.muted),
                (true, true, true) => (0x194dab, 0x194dab, 0xffffff),
                (true, true, false) => (0x245fd4, 0x245fd4, 0xffffff),
                (true, false, true) => (t.wash, t.blue, t.ink),
                (true, false, false) => (t.page, t.line, t.ink),
            };
            SetDCBrushColor(dc, opaste::colorref(fill));
            SetDCPenColor(dc, opaste::colorref(border));
            RoundRect(dc, area.left, area.top, area.right, area.bottom, radius, radius);
            SetTextColor(dc, opaste::colorref(color));
            let mut text_area = area;
            DrawTextW(dc, wide(name).as_ptr(), -1, &mut text_area,
                DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX);
        }
    }

    /// 只读正文里的链接用蓝色。选中时仍让选区高亮优先。
    unsafe fn draw_line(&self, dc: HDC, area: RECT, line: &[u16]) {
        let t = opaste::palette();
        let mut cursor = 0;
        let mut x = area.left;
        while cursor < line.len() {
            let rest = &line[cursor..];
            let link = link_end(rest);
            let (count, color) = if link > 0 {
                (link, t.blue_down)
            } else {
                let next = rest.iter().position(|ch| *ch == u16::from(b'h')).unwrap_or(rest.len());
                (next.max(1), t.ink)
            };
            let piece = &rest[..count.min(rest.len())];
            self.draw_piece(dc, x, area, piece, color);
            x += self.text_width(piece);
            cursor += piece.len();
        }
    }

    unsafe fn draw(&self, target: HDC) {
        let dc = self.surface.dc;
        let (w, h) = (self.surface.width, self.surface.height);
        let p = |n| self.px(n);
        let t = opaste::palette();
        let fill = |area: RECT, color| {
            SetDCBrushColor(dc, opaste::colorref(color));
            FillRect(dc, &area, GetStockObject(DC_BRUSH));
        };
        let label = |value: &str, left, right, color| {
            let mut area = RECT { left, top: 0, right, bottom: p(42) };
            SetTextColor(dc, opaste::colorref(color));
            DrawTextW(dc, wide(value).as_ptr(), -1, &mut area,
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
        };
        fill(RECT { left: 0, top: 0, right: w, bottom: h }, t.card);
        SetBkMode(dc, TRANSPARENT as i32);
        fill(RECT { left: p(16), top: p(41), right: w - p(16), bottom: p(42) }, t.line);
        let editing = self.editing.get();
        let status_end = self.button_rect(0).left - p(6);
        let selected = !editing && self.anchor.get() != self.caret.get();
        let status = if !self.notice.get().is_empty() {
            self.notice.get().to_string()
        } else if self.dirty.get() {
            format!("{} 字符 · 未保存", self.count.get())
        } else if selected {
            "已选中".to_string()
        } else {
            format!("{} 字符", self.count.get())
        };
        let show_status = self.dirty.get() || selected || !self.notice.get().is_empty();
        let color = if show_status { t.blue_down } else { t.muted };
        SelectObject(dc, self.small.0);
        label(&status, p(16), status_end, color);
        self.draw_buttons(dc);
        let first = self.first.get();
        let last = (first + self.visible()).min(self.starts.len() as i32);
        if self.limit() > 0 && !self.editing.get() {
            fill(self.thumb(), t.meta);
        }
        if self.editing.get() {
            BitBlt(target, 0, 0, w, h, dc, 0, 0, SRCCOPY);
            return;
        }
        SelectObject(dc, self.body.0);
        let (sel_lo, sel_hi) = self.selection();
        for i in first..last {
            let top = p(48) + (i - first) * p(24);
            let start = self.starts[i as usize] as usize;
            let end = self.starts.get(i as usize + 1).map_or(self.text.len(), |&n| n as usize);
            let line = &self.text[start..end];
            let line = line.strip_suffix(&[10]).unwrap_or(line);
            let area = RECT { left: p(18), top, right: w - p(24), bottom: top + p(24) };
            let mark_lo = sel_lo.max(start).min(start + line.len());
            let mark_hi = sel_hi.max(start).min(start + line.len());
            if !line.is_empty() && mark_lo < mark_hi {
                let before = self.text_width(&line[..mark_lo - start]);
                let chosen = self.text_width(&line[mark_lo - start..mark_hi - start]);
                fill(RECT { left: area.left + before, top, right: area.left + before + chosen, bottom: area.bottom }, t.blue);
                self.draw_piece(dc, area.left, area, &line[..mark_lo - start], t.ink);
                self.draw_piece(dc, area.left + before, area, &line[mark_lo - start..mark_hi - start], t.on_tooltip);
                self.draw_piece(dc, area.left + before + chosen, area, &line[mark_hi - start..], t.ink);
            } else if !line.is_empty() {
                self.draw_line(dc, area, line);
            }
        }
        BitBlt(target, 0, 0, w, h, dc, 0, 0, SRCCOPY);
    }
}

impl Drop for TextTip {
    fn drop(&mut self) {
        unsafe {
            if !self.hwnd.is_null() {
                DestroyWindow(self.hwnd);
            }
        }
    }
}

impl TextTip {
    fn is_editing(&self) -> bool {
        self._state.editing.get()
    }

    fn dirty(&self) -> bool {
        self._state.dirty.get()
    }

    fn full_text(&self) -> String {
        self._state.original.clone()
    }

    fn edited_text(&self) -> String {
        self._state.edited_text()
    }

    fn notice(&self, text: &'static str) {
        self._state.notice.set(text);
        unsafe {
            SetTimer(self.hwnd, TIP_NOTICE_TIMER, 1500, None);
            InvalidateRect(self.hwnd, null(), 0);
        }
    }

    fn begin_edit(&self) -> Result<(), String> {
        self._state.begin_edit(self.hwnd)
    }

    fn focus_editor(&self) {
        unsafe {
            SetForegroundWindow(self.hwnd);
            SetFocus(self._state.editor.get());
        }
    }

    fn cancel_edit(&self) {
        self._state.cancel_edit(self.hwnd);
    }

    fn show_saved(&mut self, text: &str) -> Result<(), String> {
        let width = self._state.surface.width;
        let height = self._state.surface.height;
        let dpi = self._state.dpi;
        let next = Box::new(TipText::new(width, height, dpi, text, true)?);
        unsafe {
            let edit = self._state.editor.get();
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, std::ptr::from_ref(&*next) as isize);
            RemoveWindowSubclass(edit, Some(tip_edit_proc), TIP_SUBCLASS);
            DestroyWindow(edit);
            self._state = next;
            InvalidateRect(self.hwnd, null(), 0);
            UpdateWindow(self.hwnd);
            let owner = GetWindow(self.hwnd, GW_OWNER);
            if IsWindowVisible(owner) != 0 {
                SetForegroundWindow(owner);
                SetFocus(owner);
            }
        }
        self.notice("已保存");
        Ok(())
    }

    fn show(owner: HWND, id: i64, text: &str, editable: bool) -> Result<Self, String> {
        unsafe {
            let class = WNDCLASSW {
                hInstance: GetModuleHandleW(null()),
                lpszClassName: w!("OPaste.History.Tip"),
                lpfnWndProc: Some(tip_proc),
                style: CS_DROPSHADOW | CS_DBLCLKS,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err("无法注册文本预览".into());
            }
            let mut panel = RECT::default();
            if GetWindowRect(owner, &mut panel) == 0 {
                return Err("无法定位文本预览".into());
            }
            let dpi = (GetDpiForWindow(owner) as i32).max(96);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST), &mut info) == 0 {
                return Err("无法定位预览工作区".into());
            }
            let r = reading_rect(panel, info.rcWork, dpi);
            let width = r.right - r.left;
            // 短文本不需要整块长文阅读区，编辑时保持窗口高度稳定。
            let mut height = r.bottom - r.top;
            if text.chars().take(49).count() <= 48 && text.lines().count() <= 3 {
                height = height.min(164 * dpi / 96);
            } else if text.chars().take(121).count() <= 120 && text.lines().count() <= 5 {
                height = height.min(268 * dpi / 96);
            }
            let state = Box::new(TipText::new(width, height, dpi, text, editable)?);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                w!("OPaste.History.Tip"),
                w!(""),
                WS_POPUP | WS_CLIPCHILDREN,
                r.left,
                r.top,
                width,
                height,
                owner,
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            if hwnd.is_null() {
                return Err("无法打开文本预览".into());
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, std::ptr::from_ref(&*state) as isize);
            let round = DWMWCP_ROUND;
            DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&round as *const i32).cast(), size_of::<i32>() as u32);
            if IsWindowVisible(owner) != 0 {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            Ok(Self { hwnd, id, _state: state })
        }
    }

    fn select_all(&self) {
        self._state.select_all(self.hwnd);
    }

    fn selected_text(&self) -> Option<String> {
        self._state.selected_text()
    }

    fn contains_cursor(&self) -> bool {
        unsafe {
            let mut cursor = POINT::default();
            let mut window = RECT::default();
            GetCursorPos(&mut cursor) != 0
                && GetWindowRect(self.hwnd, &mut window) != 0
                && cursor.x >= window.left
                && cursor.x < window.right
                && cursor.y >= window.top
                && cursor.y < window.bottom
        }
    }
}

unsafe extern "system" fn tip_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TipText;
    let Some(state) = ptr.as_ref() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    match msg {
        WM_MOUSEACTIVATE if !state.editing.get() => MA_NOACTIVATE as LRESULT,
        WM_TIMER if wp == TIP_NOTICE_TIMER => {
            KillTimer(hwnd, TIP_NOTICE_TIMER);
            state.notice.set("");
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_CLOSE => {
            PostMessageW(GetWindow(hwnd, GW_OWNER), TIP_ACTION, TIP_CANCEL, hwnd as isize);
            0
        }
        WM_MOUSEWHEEL if state.editing.get() => 0,
        WM_MOUSEWHEEL => {
            let delta = state.wheel.get() + (wp >> 16) as i16 as i32;
            state.wheel.set(delta % 120);
            state.scroll_to(hwnd, state.first.get() - delta / 120 * 3);
            0
        }
        WM_COMMAND if wp >> 16 == EN_CHANGE as usize && state.editing.get() => {
            state.mark_dirty(hwnd);
            0
        }
        WM_CTLCOLOREDIT => {
            let dc = wp as HDC;
            let background = opaste::colorref(opaste::palette().card);
            SetTextColor(dc, opaste::colorref(opaste::palette().ink));
            SetBkColor(dc, background);
            SetDCBrushColor(dc, background);
            GetStockObject(DC_BRUSH) as LRESULT
        }
        WM_MOUSEMOVE if GetCapture() != hwnd => {
            let (x, y) = point_of(lp);
            let hot = state.button_at(x, y);
            if hot.is_some() && state.hot.get().is_none() {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut track);
            }
            if state.hot.replace(hot) != hot {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        MOUSE_LEAVE => {
            state.hot.set(None);
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_LBUTTONDOWN => {
            let (x, y) = point_of(lp);
            if let Some(index) = state.button_at(x, y) {
                let command = state.commands()[index].1;
                PostMessageW(GetWindow(hwnd, GW_OWNER), TIP_ACTION, command, hwnd as isize);
                return 0;
            }
            if state.editing.get() {
                return 0;
            }
            let thumb = state.thumb();
            if state.limit() > 0 && x >= thumb.left - state.px(6) && y >= state.px(48) {
                if y < thumb.top {
                    state.scroll_to(hwnd, state.first.get() - state.visible());
                } else if y >= thumb.bottom && y < state.surface.height - state.px(TIP_BOTTOM) {
                    state.scroll_to(hwnd, state.first.get() + state.visible());
                } else if y < state.surface.height - state.px(TIP_BOTTOM) {
                    state.selecting.set(false);
                    state.grab.set(y - thumb.top);
                    SetCapture(hwnd);
                }
            } else if y >= state.px(48) && y < state.surface.height - state.px(TIP_BOTTOM) {
                let offset = state.offset_at(x, y);
                state.anchor.set(offset);
                state.caret.set(offset);
                state.selecting.set(true);
                SetCapture(hwnd);
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_MOUSEMOVE if GetCapture() == hwnd && state.selecting.get() => {
            let (x, y) = point_of(lp);
            state.place_caret(hwnd, x, y);
            0
        }
        WM_LBUTTONDBLCLK if !state.editing.get() && point_of(lp).1 >= state.px(48)
            && point_of(lp).1 < state.surface.height - state.px(TIP_BOTTOM) => {
            state.select_all(hwnd);
            0
        }
        WM_MOUSEMOVE if GetCapture() == hwnd => {
            let thumb = state.thumb();
            let range = (state.surface.height - state.px(TIP_BOTTOM) - state.px(48)
                - (thumb.bottom - thumb.top)).max(1);
            let y = (point_of(lp).1 - state.grab.get() - state.px(48)).clamp(0, range);
            state.scroll_to(hwnd, (i64::from(y) * i64::from(state.limit()) / i64::from(range)) as i32);
            0
        }
        WM_LBUTTONUP if GetCapture() == hwnd => {
            state.selecting.set(false);
            ReleaseCapture();
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            state.draw(dc);
            EndPaint(hwnd, &paint);
            0
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn tip_edit_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    parent: usize,
) -> LRESULT {
    if msg == WM_KEYDOWN {
        let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
        let command = match wp as u16 {
            VK_ESCAPE => TIP_ESCAPE,
            VK_S if ctrl => TIP_SAVE,
            VK_A if ctrl => return SendMessageW(hwnd, EM_SETSEL, 0, -1),
            _ => return DefSubclassProc(hwnd, msg, wp, lp),
        };
        PostMessageW(GetWindow(parent as HWND, GW_OWNER), TIP_ACTION, command, parent as isize);
        return 0;
    }
    if msg == WM_CHAR && matches!(wp, 1 | 19 | 27) {
        return 0;
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}
