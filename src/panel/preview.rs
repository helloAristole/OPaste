//! 图片预览允许鼠标移入，但不抢走历史面板的键盘焦点。
use super::*;
use crate::selection::Selection;
use opaste::{Bitmap, OcrWord};
use std::rc::{Rc, Weak};

pub(super) struct Preview {
    pub(super) hwnd: HWND,
    pub(super) id: i64,
    bounds: RECT,
    image: Option<Bitmap>,
    state: Rc<State>,
}

struct State {
    hwnd: HWND,
    surface: paint::Surface,
    area: RECT,
    original: (i32, i32),
    text: RefCell<Option<Selection>>,
    status: Cell<&'static str>,
    dragging: Cell<bool>,
    pending_drag: Cell<Option<(POINT, POINT)>>,
}

impl State {
    fn begin(&self, point: POINT) -> bool {
        if let Some(text) = self.text.borrow_mut().as_mut() {
            return text.begin(point, self.area);
        }
        // 识别尚未返回时也接收第一次拖选，结果到达后按原来的起止点补上高亮。
        self.pending_drag.set(Some((point, point)));
        true
    }

    fn drag(&self, point: POINT) {
        if let Some(text) = self.text.borrow_mut().as_mut() {
            text.drag(point, self.area);
        } else if let Some((anchor, _)) = self.pending_drag.get() {
            self.pending_drag.set(Some((anchor, point)));
        }
    }

    fn set_words(&self, words: Vec<OcrWord>) {
        self.status.set(if words.is_empty() {
            "未检测到可选文字"
        } else {
            "拖选文字，或按 Ctrl + A 全选"
        });
        let mut text = Selection::new(words, self.original);
        if let Some((start, end)) = self.pending_drag.take() {
            if text.begin(start, self.area) {
                text.drag(end, self.area);
            }
        }
        self.text.replace(Some(text));
    }
}

// 识别期间可能已经换图或关闭，不能凭可复用的窗口句柄回填。
pub(crate) struct PreviewTarget(Weak<State>);

impl PreviewTarget {
    pub(crate) fn closed(&self) -> bool {
        self.0.strong_count() == 0
    }

    pub(crate) fn complete(&self, result: Result<Vec<OcrWord>, String>) {
        if let Some(state) = self.0.upgrade() {
            match result {
                Ok(words) => state.set_words(words),
                Err(_) => {
                    state.set_words(Vec::new());
                    state.status.set("识别失败，请检查 OCR 程序和语言包");
                }
            }
            unsafe { InvalidateRect(state.hwnd, null(), 0) };
        }
    }
}

impl Drop for PreviewTarget {
    fn drop(&mut self) {
        if let Some(state) = self.0.upgrade() {
            if state.text.borrow().is_none() {
                state.set_words(Vec::new());
                state.status.set("识别已取消，重新预览可重试");
            }
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

fn placement(panel: RECT, work: RECT, cursor: POINT, image: &Bitmap, dpi: i32) -> (RECT, i32) {
    let px = |n| (n * dpi + 48) / 96;
    let gap = px(10);
    let padding = px(6);
    let left = panel.left - work.left;
    let right = work.right - panel.right;
    let mut space = work;
    if left.max(right) >= px(240) {
        if right >= left {
            space.left = panel.right + gap;
        } else {
            space.right = panel.left - gap;
        }
    } else if cursor.x < (work.left + work.right) / 2 {
        // 面板占满工作区时，在鼠标另一侧显示，避免覆盖鼠标所在位置。
        space.left = cursor.x + gap;
    } else {
        space.right = cursor.x - gap;
    }
    let max_width = (space.right - space.left - 2 * padding).clamp(1, px(760));
    let max_height = (work.bottom - work.top - 2 * (gap + padding)).clamp(1, px(900));
    let scale = (max_width as f64 / image.width as f64)
        .min(max_height as f64 / image.height as f64)
        .min(1.0);
    let width = ((image.width as f64 * scale).round() as i32).max(1) + 2 * padding;
    let height = ((image.height as f64 * scale).round() as i32).max(1) + 2 * padding;
    let x = if space.left == work.left {
        space.right - width
    } else {
        space.left
    };
    (fit(work, x, cursor.y - height / 2, width, height), padding)
}

// 横向留出从卡片走到预览的通道，即使慢慢移动也不会在两窗之间关闭。
fn hover_area(mut bounds: RECT, card: RECT) -> RECT {
    if bounds.left >= card.right {
        bounds.left = card.right;
    } else if bounds.right <= card.left {
        bounds.right = card.left;
    }
    bounds
}

impl Preview {
    pub(super) fn request(&mut self) -> Option<(PreviewTarget, Bitmap)> {
        let image = self.image.take()?;
        Some((PreviewTarget(Rc::downgrade(&self.state)), image))
    }

    pub(super) fn selected(&self) -> Option<String> {
        self.state.text.borrow().as_ref()?.selected()
    }

    pub(super) fn status(&self) -> &'static str {
        self.state.status.get()
    }

    pub(super) fn has_selection(&self) -> bool {
        self.state
            .text
            .borrow()
            .as_ref()
            .is_some_and(Selection::has_selection)
    }

    pub(super) fn select_all(&self) {
        if let Some(text) = self.state.text.borrow_mut().as_mut() {
            text.select_all();
        }
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
    }

    pub(super) fn contains(&self, point: POINT) -> bool {
        let r = self.bounds;
        self.state.dragging.get()
            || (point.x >= r.left && point.x < r.right && point.y >= r.top && point.y < r.bottom)
    }

    pub(super) fn show(
        owner: HWND,
        id: i64,
        mut card: RECT,
        cursor: POINT,
        image: Bitmap,
    ) -> Result<Self, String> {
        unsafe {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let mut panel = RECT::default();
            if GetWindowRect(owner, &mut panel) == 0
                || GetMonitorInfoW(
                    MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST),
                    &mut info,
                ) == 0
            {
                return Err("无法定位图片预览".into());
            }
            let dpi = GetDpiForWindow(owner).max(96) as i32;
            card.left += panel.left;
            card.right += panel.left;
            let (r, padding) = placement(panel, info.rcWork, cursor, &image, dpi);
            let width = r.right - r.left;
            let height = r.bottom - r.top;
            let surface = paint::Surface::preview(&image, width, height, padding)?;
            let class = WNDCLASSW {
                hInstance: GetModuleHandleW(null()),
                lpszClassName: w!("OPaste.History.Preview"),
                lpfnWndProc: Some(window_proc),
                style: CS_DROPSHADOW,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err("无法注册图片预览窗口".into());
            }
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class.lpszClassName,
                null(),
                WS_POPUP,
                r.left,
                r.top,
                width,
                height,
                owner,
                null_mut(),
                class.hInstance,
                null(),
            );
            if hwnd.is_null() {
                return Err("无法创建图片预览窗口".into());
            }
            let state = Rc::new(State {
                hwnd,
                surface,
                area: RECT {
                    left: padding,
                    top: padding,
                    right: width - padding,
                    bottom: height - padding,
                },
                original: (image.width as i32, image.height as i32),
                text: RefCell::new(None),
                status: Cell::new("正在本机识别文字…"),
                dragging: Cell::new(false),
                pending_drag: Cell::new(None),
            });
            // Preview 在销毁窗口后才释放状态，窗口过程只借用稳定的堆地址。
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::as_ptr(&state) as isize);
            let preview = Self {
                hwnd,
                id,
                bounds: hover_area(r, card),
                image: Some(image),
                state,
            };
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            UpdateWindow(hwnd);
            Ok(preview)
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(state) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref() else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    let point = POINT {
        x: lp as i16 as i32,
        y: (lp >> 16) as i16 as i32,
    };
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_SETCURSOR => {
            let mut cursor = POINT::default();
            GetCursorPos(&mut cursor);
            ScreenToClient(hwnd, &mut cursor);
            let on_text = state
                .text
                .borrow()
                .as_ref()
                .is_some_and(|text| text.hit(cursor, state.area));
            SetCursor(LoadCursorW(
                null_mut(),
                if on_text { IDC_IBEAM } else { IDC_ARROW },
            ));
            1
        }
        WM_LBUTTONDOWN => {
            if state.begin(point) {
                state.dragging.set(true);
                SetCapture(hwnd);
            }
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_MOUSEMOVE | WM_LBUTTONUP if state.dragging.get() => {
            state.drag(point);
            InvalidateRect(hwnd, null(), 0);
            if msg == WM_LBUTTONUP {
                state.dragging.set(false);
                if GetCapture() == hwnd {
                    ReleaseCapture();
                }
            }
            0
        }
        WM_CAPTURECHANGED => {
            state.dragging.set(false);
            0
        }
        WM_ERASEBKGND => 1,
        WM_CLOSE => 0,
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let src = state.surface.dc;
            let r = ps.rcPaint;
            if !src.is_null() {
                BitBlt(
                    dc,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    src,
                    r.left,
                    r.top,
                    SRCCOPY,
                );
                if let Some(text) = state.text.borrow().as_ref() {
                    text.paint(dc, state.area);
                }
            }
            EndPaint(hwnd, &ps);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_selects_only_dragged_words_before_and_after_recognition() {
        let image = Bitmap {
            width: 200,
            height: 100,
            pixels: vec![255; 200 * 100 * 4],
        };
        let state = Rc::new(State {
            hwnd: null_mut(),
            surface: paint::Surface::preview(&image, 112, 62, 6).unwrap(),
            area: RECT {
                left: 6,
                top: 6,
                right: 106,
                bottom: 56,
            },
            original: (200, 100),
            text: RefCell::new(None),
            status: Cell::new("正在本机识别文字…"),
            dragging: Cell::new(false),
            pending_drag: Cell::new(None),
        });
        let target = PreviewTarget(Rc::downgrade(&state));
        let word = |left, text: &str| OcrWord {
            line: 0,
            left,
            right: left + 40,
            top: 10,
            bottom: 30,
            text: text.into(),
        };
        assert!(state.begin(POINT { x: 55, y: 15 }));
        state.drag(POINT { x: 30, y: 15 });
        state.set_words(vec![word(0, "甲"), word(40, "乙"), word(80, "丙")]);
        assert_eq!(
            state.text.borrow().as_ref().unwrap().selected().as_deref(),
            Some("乙丙")
        );
        assert!(state.begin(POINT { x: 10, y: 15 }));
        state.drag(POINT { x: 30, y: 15 });
        assert_eq!(
            state.text.borrow().as_ref().unwrap().selected().as_deref(),
            Some("甲乙")
        );
        assert!(!state.begin(POINT { x: 2, y: 15 }));
        assert!(!state.text.borrow().as_ref().unwrap().has_selection());
        drop(state);
        assert!(target.closed());
        target.complete(Ok(vec![word(0, "过期")]));
    }

    #[test]
    fn hover_area_bridges_either_side_without_extending_past_the_image() {
        let panel = RECT {
            left: -400,
            right: 40,
            top: 0,
            bottom: 760,
        };
        let right = RECT {
            left: 55,
            right: 600,
            top: 100,
            bottom: 500,
        };
        let left = RECT {
            left: -960,
            right: -415,
            ..right
        };
        let area = hover_area(right, panel);
        assert_eq!(
            (area.left, area.right, area.top, area.bottom),
            (40, 600, 100, 500)
        );
        let area = hover_area(left, panel);
        assert_eq!((area.left, area.right), (-960, -400));
        let overlapping = RECT {
            left: -120,
            ..right
        };
        assert_eq!(hover_area(overlapping, panel).left, -120);
    }

    #[test]
    fn preview_fits_on_either_side_and_avoids_the_cursor_when_panel_is_full_width() {
        let work = RECT {
            left: -1600,
            top: -200,
            right: 0,
            bottom: 800,
        };
        let image = Bitmap {
            width: 800,
            height: 1600,
            pixels: Vec::new(),
        };
        for (left, right) in [(-1600, -1100), (-500, 0), (-1600, 0)] {
            let panel = RECT {
                left,
                right,
                ..work
            };
            let cursor = POINT {
                x: left + 120,
                y: 780,
            };
            let (r, pad) = placement(panel, work, cursor, &image, 144);
            assert!(r.left >= work.left && r.right <= work.right);
            assert!(r.top >= work.top && r.bottom <= work.bottom);
            assert!(cursor.x < r.left || cursor.x >= r.right);
            if right - left == 500 {
                assert!(r.right <= left || r.left >= right);
            }
            assert!((2 * (r.right - r.left - 2 * pad) - (r.bottom - r.top - 2 * pad)).abs() <= 1);
        }
    }
}
