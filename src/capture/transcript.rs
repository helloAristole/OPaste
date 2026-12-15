//! 截图识别不直接结束选区。文字放在选区右侧的只读框里，由用户选中后再复制。
use std::sync::Arc;

use opaste::{wide, Bitmap, Clip, OcrWord};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::{EM_SETLIMITTEXT, EM_SETSEL};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::editor::{Area, Editor, Point};
use crate::clipboard;
use crate::recognition::Recognition;

pub(super) const TIMER: usize = 41;

const WHITE: u32 = 0xffffff;
const INK: u32 = 0x44352a;
const MUTED: u32 = 0x8d8074;
const BLUE: u32 = 0xef7415;
const BORDER: u32 = 0xe3dbd4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Hidden,
    Working,
    Ready,
    Failed,
}

pub(super) struct Transcript {
    parent: HWND,
    edit: HWND,
    font: HFONT,
    dpi: i32,
    mode: Mode,
    job: Option<Recognition>,
    text: String,
    status: String,
    placed: Option<Area>,
}

impl Drop for Transcript {
    fn drop(&mut self) {
        self.close();
        unsafe {
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
        }
    }
}

impl Transcript {
    pub fn new(dpi: i32) -> Self {
        let dpi = dpi.clamp(96, 384);
        let font = unsafe {
            CreateFontW(
                -(15 * dpi + 48) / 96,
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
            )
        };
        Self {
            parent: std::ptr::null_mut(),
            edit: std::ptr::null_mut(),
            font,
            dpi,
            mode: Mode::Hidden,
            job: None,
            text: String::new(),
            status: String::new(),
            placed: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.mode != Mode::Hidden
    }

    pub fn owns(&self, hwnd: HWND) -> bool {
        !self.edit.is_null() && hwnd == self.edit
    }

    pub fn edit_handle(&self) -> HWND {
        self.edit
    }

    pub fn open(&mut self, parent: HWND, image: Result<Bitmap, String>) {
        self.job = None;
        self.parent = parent;
        self.text.clear();
        self.placed = None;
        let image = match image {
            Ok(image) => image,
            Err(error) => {
                self.fail(error);
                return;
            }
        };
        self.mode = Mode::Working;
        self.status = "正在识别…".into();
        self.ensure_edit();
        self.set_edit_text("正在识别…");
        match Recognition::start_layout(Arc::new(image)) {
            Ok(job) => {
                self.job = Some(job);
                unsafe { SetTimer(parent, TIMER, 100, None) };
            }
            Err(error) => self.fail(error),
        }
    }

    pub fn poll(&mut self) -> bool {
        let Some(job) = &mut self.job else {
            return false;
        };
        let Some(result) = job.poll_layout() else {
            return false;
        };
        self.job = None;
        unsafe { KillTimer(self.parent, TIMER) };
        match result {
            Ok(words) => {
                let text = join_lines(&lines_from_words(&words));
                if text.trim().is_empty() {
                    self.fail("没有识别到文字".into());
                } else {
                    self.text = text;
                    self.mode = Mode::Ready;
                    self.status = "选中文字后 Ctrl + C，或点复制全部".into();
                    self.set_edit_text(&self.text.clone());
                    unsafe { SetFocus(self.edit) };
                }
            }
            Err(error) => self.fail(error),
        }
        true
    }

    pub fn close(&mut self) {
        self.job = None;
        if !self.parent.is_null() {
            unsafe { KillTimer(self.parent, TIMER) };
        }
        if !self.edit.is_null() {
            unsafe { DestroyWindow(self.edit) };
            self.edit = std::ptr::null_mut();
        }
        self.mode = Mode::Hidden;
        self.text.clear();
        self.status.clear();
        self.placed = None;
    }

    pub fn contains(&self, editor: &Editor, point: Point) -> bool {
        self.layout(editor)
            .is_some_and(|layout| layout.panel.contains(point))
    }

    /// 点在文字框上时返回 true，调用方不再开始新的框选。
    pub fn click(&mut self, editor: &Editor, point: Point) -> bool {
        let Some(layout) = self.layout(editor) else {
            return false;
        };
        if !layout.panel.contains(point) {
            return false;
        }
        if layout.close.contains(point) {
            self.close();
            return true;
        }
        if self.mode == Mode::Ready && layout.copy_all.contains(point) {
            self.copy_all();
        }
        true
    }

    pub fn copy_all(&mut self) -> bool {
        if self.mode != Mode::Ready || self.text.trim().is_empty() {
            self.status = "没有可复制的文字".into();
            return false;
        }
        match clipboard::write(self.parent, &Clip::Text(self.text.clone())) {
            Ok(()) => {
                unsafe { SendMessageW(self.edit, EM_SETSEL, 0, -1) };
                self.status = "已复制全部文字".into();
                true
            }
            Err(error) => {
                self.status = error;
                false
            }
        }
    }

    pub unsafe fn paint(&mut self, dc: HDC, editor: &Editor) {
        let Some(layout) = self.layout(editor) else {
            return;
        };
        let saved = SaveDC(dc);
        if saved == 0 {
            return;
        }
        SelectObject(dc, GetStockObject(NULL_PEN));
        SelectObject(dc, GetStockObject(DC_BRUSH));
        if !self.font.is_null() {
            SelectObject(dc, self.font);
        }
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, INK);
        rounded(dc, layout.panel, self.px(12), BORDER);
        rounded(dc, inset(layout.panel, 1), self.px(11), WHITE);
        draw(
            dc,
            layout.title,
            "识别文字",
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        SetTextColor(dc, MUTED);
        draw(
            dc,
            layout.status,
            &self.status,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        SetTextColor(dc, INK);
        draw(
            dc,
            layout.close,
            "×",
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        if self.mode == Mode::Ready {
            rounded(dc, layout.copy_all, self.px(8), BLUE);
            SetTextColor(dc, WHITE);
            draw(
                dc,
                layout.copy_all,
                "复制全部",
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
        RestoreDC(dc, saved);
    }

    pub fn text_bounds(&self, editor: &Editor) -> Option<Area> {
        self.layout(editor).map(|layout| layout.list)
    }

    /// 位置没变时不移动，避免文字框的滚动位置被重置。
    pub fn place_edit(&mut self, list: Option<Area>) {
        let Some(list) = list else {
            return;
        };
        if self.edit.is_null() || self.placed == Some(list) {
            return;
        }
        self.placed = Some(list);
        unsafe {
            MoveWindow(
                self.edit,
                list.left,
                list.top,
                list.width(),
                list.height(),
                0,
            );
        }
    }

    fn fail(&mut self, error: String) {
        self.mode = Mode::Failed;
        self.status = error;
        self.text.clear();
        self.set_edit_text("");
    }

    fn ensure_edit(&mut self) {
        if !self.edit.is_null() || self.parent.is_null() {
            return;
        }
        let edit = unsafe {
            CreateWindowExW(
                0,
                wide("EDIT").as_ptr(),
                std::ptr::null(),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_VSCROLL
                    | ES_MULTILINE as u32
                    | ES_AUTOVSCROLL as u32
                    | ES_READONLY as u32
                    | ES_NOHIDESEL as u32,
                0,
                0,
                1,
                1,
                self.parent,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if edit.is_null() {
            self.mode = Mode::Failed;
            self.status = "无法创建文字框".into();
            return;
        }
        unsafe {
            SendMessageW(edit, EM_SETLIMITTEXT, 0, 0);
            if !self.font.is_null() {
                SendMessageW(edit, WM_SETFONT, self.font as usize, 1);
            }
        }
        self.edit = edit;
    }

    fn set_edit_text(&mut self, text: &str) {
        self.ensure_edit();
        if self.edit.is_null() {
            return;
        }
        unsafe { SetWindowTextW(self.edit, wide(text).as_ptr()) };
    }

    fn layout(&self, editor: &Editor) -> Option<Layout> {
        if self.mode == Mode::Hidden {
            return None;
        }
        let selection = editor
            .selection()
            .or(editor.visible_area())
            .unwrap_or(editor.screen);
        let screen = editor.monitor_for(selection);
        let panel = place(selection, screen, self.dpi);
        let pad = self.px(12);
        let title_h = self.px(24);
        let status_h = self.px(18);
        let button_h = self.px(32);
        let footer = if self.mode == Mode::Ready {
            button_h + pad
        } else {
            0
        };
        let title = Area::new(
            panel.left + pad,
            panel.top + self.px(8),
            panel.right - pad - self.px(28),
            panel.top + self.px(8) + title_h,
        );
        let status = Area::new(
            title.left,
            title.bottom,
            title.right,
            title.bottom + status_h,
        );
        let close = Area::new(
            panel.right - pad - self.px(24),
            panel.top + self.px(8),
            panel.right - pad,
            panel.top + self.px(8) + self.px(24),
        );
        let list_top = status.bottom + self.px(8);
        let list_bottom = panel.bottom - pad - footer;
        let list = Area::new(
            panel.left + pad,
            list_top,
            panel.right - pad,
            list_bottom.max(list_top + self.px(24)),
        );
        let copy_all = Area::new(
            panel.left + pad,
            panel.bottom - pad - button_h,
            panel.right - pad,
            panel.bottom - pad,
        );
        Some(Layout {
            panel,
            title,
            status,
            close,
            list,
            copy_all,
        })
    }

    fn px(&self, value: i32) -> i32 {
        (value * self.dpi + 48) / 96
    }
}

struct Layout {
    panel: Area,
    title: Area,
    status: Area,
    close: Area,
    list: Area,
    copy_all: Area,
}

pub(super) fn lines_from_words(words: &[OcrWord]) -> Vec<String> {
    let mut lines: Vec<(u32, String)> = Vec::new();
    for word in words {
        let part = word.text.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((line, text)) = lines.last_mut() {
            if *line == word.line {
                if ends_with_ascii_alnum(text)
                    && part.starts_with(|c: char| c.is_ascii_alphanumeric())
                {
                    text.push(' ');
                }
                text.push_str(part);
                continue;
            }
        }
        lines.push((word.line, part.to_string()));
    }
    lines.into_iter().map(|(_, text)| text).collect()
}

fn join_lines(lines: &[String]) -> String {
    lines.join("\r\n")
}

fn ends_with_ascii_alnum(text: &str) -> bool {
    text.chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric())
}

/// 优先放在选区右侧，放不下时改到左侧，再不行就贴在屏幕右缘。
pub(super) fn place(selection: Area, screen: Area, dpi: i32) -> Area {
    let dpi = dpi.max(1);
    let gap = (12 * dpi / 96).max(8);
    let max_width = (screen.width() - 16).max(220);
    let width = (320 * dpi / 96).clamp(220, max_width);
    let preferred = selection.height().max(220 * dpi / 96);
    let height = preferred.min((screen.height() - 16).max(1));
    let mut left = selection.right + gap;
    if left + width > screen.right {
        left = selection.left - gap - width;
    }
    if left < screen.left {
        left = (screen.right - width - 8).max(screen.left);
    }
    let top_min = screen.top + 8;
    let top_max = (screen.bottom - height).max(top_min);
    let top = selection.top.clamp(top_min, top_max);
    let bottom = (top + height).min(screen.bottom - 8).max(top + 1);
    let right = (left + width).min(screen.right - 8).max(left + 1);
    Area::new(left, top, right, bottom)
}

unsafe fn rounded(dc: HDC, area: Area, radius: i32, color: u32) {
    SetDCBrushColor(dc, color);
    RoundRect(
        dc,
        area.left,
        area.top,
        area.right,
        area.bottom,
        radius,
        radius,
    );
}

unsafe fn draw(dc: HDC, area: Area, text: &str, format: u32) {
    if text.is_empty() {
        return;
    }
    let mut wide_text = wide(text);
    let mut rect = RECT {
        left: area.left,
        top: area.top,
        right: area.right,
        bottom: area.bottom,
    };
    DrawTextW(dc, wide_text.as_mut_ptr(), -1, &mut rect, format);
}

fn inset(area: Area, amount: i32) -> Area {
    Area::new(
        area.left + amount,
        area.top + amount,
        area.right - amount,
        area.bottom - amount,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(line: u32, text: &str) -> OcrWord {
        OcrWord {
            line,
            left: 0,
            top: 0,
            right: 10,
            bottom: 10,
            text: text.into(),
        }
    }

    #[test]
    fn words_on_the_same_line_join_and_lines_stay_separate() {
        let lines = lines_from_words(&[
            word(0, "Hello"),
            word(0, "OPaste"),
            word(0, "，"),
            word(1, "下一行"),
            word(1, "  "),
            word(2, "Third"),
        ]);
        assert_eq!(lines, ["Hello OPaste，", "下一行", "Third"]);
        assert_eq!(join_lines(&lines), "Hello OPaste，\r\n下一行\r\nThird");
    }

    #[test]
    fn panel_prefers_the_right_side_then_the_left() {
        let screen = Area::new(0, 0, 1200, 800);
        let right = place(Area::new(40, 80, 500, 420), screen, 96);
        assert!(right.left >= 500);
        assert!(right.right <= screen.right);
        assert!(right.top >= screen.top && right.bottom <= screen.bottom);

        let left = place(Area::new(700, 80, 1160, 420), screen, 96);
        assert!(left.right <= 700);
        assert!(left.left >= screen.left);
    }
}
