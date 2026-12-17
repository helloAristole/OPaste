//! 图片预览允许鼠标移入，但不抢走历史面板的键盘焦点。
use super::*;
use crate::selection::Selection;
use opaste::{Bitmap, OcrWord};
use std::rc::{Rc, Weak};
use std::sync::Arc;

pub(super) struct Preview {
    pub(super) hwnd: HWND,
    pub(super) id: i64,
    pending_ocr: Option<Arc<Bitmap>>,
    state: Rc<State>,
}

struct State {
    hwnd: HWND,
    surface: RefCell<paint::Surface>,
    image: Arc<Bitmap>,
    area: Cell<RECT>,
    scale: Cell<f64>,
    /// 图片左上角在客户区中的位置。放大到超出窗口时可以为负数。
    origin: Cell<(i32, i32)>,
    padding: i32,
    fit_scale: f64,
    wheel: Cell<i32>,
    original: (i32, i32),
    text: RefCell<Option<Selection>>,
    status: Cell<&'static str>,
    dragging: Cell<bool>,
    moving: Cell<bool>,
    /// 按下时，鼠标相对窗口左上角的偏移。
    grab: Cell<(i32, i32)>,
    card: RECT,
    hover: Cell<RECT>,
    pending_drag: Cell<Option<(POINT, POINT)>>,
}

impl State {
    fn should_move(&self, point: POINT) -> bool {
        if unsafe { GetKeyState(VK_MENU as i32) < 0 } {
            return true;
        }
        let area = self.area.get();
        let on_image = point.x >= area.left
            && point.y >= area.top
            && point.x < area.right
            && point.y < area.bottom;
        if !on_image {
            return true;
        }
        // 识别还没返回时，图片上的拖动仍留给选字。空白处和边距用来移动窗口。
        self.text
            .borrow()
            .as_ref()
            .is_some_and(|text| !text.hit(point, area))
    }

    fn begin_move(&self) {
        unsafe {
            let mut cursor = POINT::default();
            let mut window = RECT::default();
            if GetCursorPos(&mut cursor) == 0 || GetWindowRect(self.hwnd, &mut window) == 0 {
                return;
            }
            self.grab.set((cursor.x - window.left, cursor.y - window.top));
            self.moving.set(true);
            SetCapture(self.hwnd);
        }
    }

    fn move_to_cursor(&self) {
        unsafe {
            let mut cursor = POINT::default();
            let mut window = RECT::default();
            if GetCursorPos(&mut cursor) == 0 || GetWindowRect(self.hwnd, &mut window) == 0 {
                return;
            }
            let grab = self.grab.get();
            let width = window.right - window.left;
            let height = window.bottom - window.top;
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let mut x = cursor.x - grab.0;
            let mut y = cursor.y - grab.1;
            if GetMonitorInfoW(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST), &mut info) != 0
            {
                let work = info.rcWork;
                x = x.clamp(work.left - width + 48, (work.right - 48).max(work.left));
                y = y.clamp(work.top, (work.bottom - 48).max(work.top));
            }
            SetWindowPos(
                self.hwnd,
                null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            self.hover.set(hover_area(
                RECT {
                    left: x,
                    top: y,
                    right: x + width,
                    bottom: y + height,
                },
                self.card,
            ));
        }
    }

    fn begin(&self, point: POINT) -> bool {
        if let Some(text) = self.text.borrow_mut().as_mut() {
            return text.begin(point, self.area.get());
        }
        // 识别尚未返回时也接收第一次拖选，结果到达后按原来的起止点补上高亮。
        self.pending_drag.set(Some((point, point)));
        true
    }

    fn drag(&self, point: POINT) {
        if let Some(text) = self.text.borrow_mut().as_mut() {
            text.drag(point, self.area.get());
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
        let area = self.area.get();
        if let Some((start, end)) = self.pending_drag.take() {
            if text.begin(start, area) {
                text.drag(end, area);
            }
        }
        self.text.replace(Some(text));
    }

    fn paint_sharp(&self) {
        unsafe {
            let mut client = RECT::default();
            if GetClientRect(self.hwnd, &mut client) == 0 {
                return;
            }
            let area = self.area.get();
            paint_preview(
                &mut self.surface.borrow_mut(),
                &self.image,
                self.origin.get(),
                (area.right - area.left, area.bottom - area.top),
                (client.right, client.bottom),
                true,
            );
            RedrawWindow(
                self.hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_UPDATENOW | RDW_NOERASE,
            );
        }
    }

    fn zoom(&self, delta: i16, screen: POINT) -> Option<RECT> {
        if self.hwnd.is_null() {
            return None;
        }
        let mut pending = self.wheel.get() + i32::from(delta);
        let steps = pending / 120;
        pending %= 120;
        self.wheel.set(pending);
        if steps == 0 {
            return None;
        }
        unsafe {
            let mut window = RECT::default();
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetWindowRect(self.hwnd, &mut window) == 0
                || GetMonitorInfoW(
                    MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST),
                    &mut info,
                ) == 0
            {
                return None;
            }
            let old_scale = self.scale.get();
            let origin = self.origin.get();
            let image_screen = (window.left + origin.0, window.top + origin.1);
            let source = (
                ((screen.x - image_screen.0) as f64 / old_scale).clamp(0.0, self.original.0 as f64),
                ((screen.y - image_screen.1) as f64 / old_scale).clamp(0.0, self.original.1 as f64),
            );
            let max_side = self.original.0.max(self.original.1).max(1) as f64;
            let max_scale = 8.0_f64.min(12_000.0 / max_side).max(self.fit_scale);
            let min_scale = self.fit_scale * 0.25;
            let scale = (old_scale * 1.1_f64.powi(steps)).clamp(min_scale, max_scale);
            if (scale - old_scale).abs() < 0.0001 {
                return None;
            }
            let laid = zoom_layout(
                scale,
                self.original,
                source,
                screen,
                info.rcWork,
                self.padding,
            );
            let width = laid.window.right - laid.window.left;
            let height = laid.window.bottom - laid.window.top;
            if !ensure_surface(&self.surface, width, height) {
                return None;
            }
            self.scale.set(scale);
            self.origin.set(laid.origin);
            store_scale(scale);
            self.area.set(RECT {
                left: laid.origin.0,
                top: laid.origin.1,
                right: laid.origin.0 + laid.shown.0,
                bottom: laid.origin.1 + laid.shown.1,
            });
            // 先画进缓冲区，再无闪烁地改窗口，避免边框先跳、画面后跟上。
            paint_preview(
                &mut self.surface.borrow_mut(),
                &self.image,
                laid.origin,
                laid.shown,
                (width, height),
                false,
            );
            if SetWindowPos(
                self.hwnd,
                null_mut(),
                laid.window.left,
                laid.window.top,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW | SWP_NOCOPYBITS,
            ) == 0
            {
                return None;
            }
            RedrawWindow(
                self.hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_UPDATENOW | RDW_NOERASE,
            );
            SetTimer(self.hwnd, SHARPEN, 140, None);
            Some(laid.window)
        }
    }
}

struct ZoomLayout {
    window: RECT,
    origin: (i32, i32),
    shown: (i32, i32),
}

/// 以鼠标下的原图像素为锚点缩放。图片放得下时窗口跟着变，放不下时停在工作区内平移。
fn zoom_layout(
    scale: f64,
    image: (i32, i32),
    anchor_source: (f64, f64),
    anchor_screen: POINT,
    work: RECT,
    padding: i32,
) -> ZoomLayout {
    let shown = (
        ((image.0 as f64) * scale).round().max(1.0) as i32,
        ((image.1 as f64) * scale).round().max(1.0) as i32,
    );
    let mut image_x = anchor_screen.x - (anchor_source.0 * scale).round() as i32;
    let mut image_y = anchor_screen.y - (anchor_source.1 * scale).round() as i32;
    let work_w = (work.right - work.left).max(1);
    let work_h = (work.bottom - work.top).max(1);
    let fits_w = shown.0 + 2 * padding <= work_w;
    let fits_h = shown.1 + 2 * padding <= work_h;
    let win_w = if fits_w {
        shown.0 + 2 * padding
    } else {
        work_w
    };
    let win_h = if fits_h {
        shown.1 + 2 * padding
    } else {
        work_h
    };
    let mut win_x = if fits_w { image_x - padding } else { work.left };
    let mut win_y = if fits_h { image_y - padding } else { work.top };
    win_x = win_x.clamp(work.left, work.right - win_w);
    win_y = win_y.clamp(work.top, work.bottom - win_h);
    if !fits_w {
        let start = win_x + padding;
        let end = win_x + win_w - padding - shown.0;
        image_x = image_x.clamp(end.min(start), start.max(end));
    } else {
        image_x = win_x + padding;
    }
    if !fits_h {
        let start = win_y + padding;
        let end = win_y + win_h - padding - shown.1;
        image_y = image_y.clamp(end.min(start), start.max(end));
    } else {
        image_y = win_y + padding;
    }
    ZoomLayout {
        window: RECT {
            left: win_x,
            top: win_y,
            right: win_x + win_w,
            bottom: win_y + win_h,
        },
        origin: (image_x - win_x, image_y - win_y),
        shown,
    }
}

const SHARPEN: usize = 1;

fn ensure_surface(surface: &RefCell<paint::Surface>, width: i32, height: i32) -> bool {
    let current = surface.borrow();
    if current.width >= width && current.height >= height {
        return true;
    }
    let width = ((width.max(current.width) * 5) / 4).max(width);
    let height = ((height.max(current.height) * 5) / 4).max(height);
    drop(current);
    let Ok(next) = paint::Surface::blank(width, height) else {
        return false;
    };
    surface.replace(next);
    true
}

fn paint_preview(
    surface: &mut paint::Surface,
    image: &Bitmap,
    origin: (i32, i32),
    shown: (i32, i32),
    view: (i32, i32),
    smooth: bool,
) {
    unsafe {
        let bounds = RECT {
            left: 0,
            top: 0,
            right: view.0,
            bottom: view.1,
        };
        FillRect(surface.dc, &bounds, GetStockObject(WHITE_BRUSH));
        paint::paint_scaled_image(surface.dc, image, origin, shown.0, shown.1, smooth);
        GdiFlush();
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

thread_local! {
    static SAVED_SCALE: Cell<Option<f64>> = const { Cell::new(None) };
    static SCALE_FILE: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn load_scale(dir: &std::path::Path) {
    let path = dir.join("preview-scale.txt");
    let saved = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| text.trim().parse::<f64>().ok())
        .filter(|scale| (0.05..=8.0).contains(scale));
    SAVED_SCALE.set(saved);
    SCALE_FILE.with(|file| *file.borrow_mut() = Some(path));
}

fn saved_scale() -> Option<f64> {
    SAVED_SCALE.get()
}

fn store_scale(scale: f64) {
    if !(0.05..=8.0).contains(&scale) {
        return;
    }
    SAVED_SCALE.set(Some(scale));
    SCALE_FILE.with(|file| {
        if let Some(path) = file.borrow().as_ref() {
            let _ = std::fs::write(path, format!("{scale}\n"));
        }
    });
}

fn opening_layout(
    fit: RECT,
    padding: i32,
    fit_scale: f64,
    image: (i32, i32),
    work: RECT,
    saved: Option<f64>,
    min_height: i32,
) -> (RECT, (i32, i32), (i32, i32), f64) {
    let max_side = image.0.max(image.1).max(1) as f64;
    let max_scale = 8.0_f64.min(12_000.0 / max_side).max(fit_scale);
    // 很宽的截图像代码条，按宽度塞进侧栏后会变成一条读不清的细带。至少放大到能看清的高度。
    let readable = (min_height as f64 / image.1.max(1) as f64).clamp(fit_scale, 2.0);
    let scale = saved
        .unwrap_or(fit_scale)
        .max(readable)
        .clamp(fit_scale * 0.25, max_scale);
    let shown = (
        ((fit.right - fit.left - 2 * padding).max(1)) as i32,
        ((fit.bottom - fit.top - 2 * padding).max(1)) as i32,
    );
    if (scale - fit_scale).abs() < 0.02 {
        return (fit, (padding, padding), shown, fit_scale);
    }
    let center = POINT {
        x: (fit.left + fit.right) / 2,
        y: (fit.top + fit.bottom) / 2,
    };
    let laid = zoom_layout(
        scale,
        image,
        (image.0 as f64 / 2.0, image.1 as f64 / 2.0),
        center,
        work,
        padding,
    );
    (laid.window, laid.origin, laid.shown, scale)
}

fn placement(panel: RECT, work: RECT, cursor: POINT, image: &Bitmap, dpi: i32) -> (RECT, i32, f64) {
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
    (
        fit(work, x, cursor.y - height / 2, width, height),
        padding,
        scale,
    )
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
    pub(super) fn request(&mut self) -> Option<(PreviewTarget, Arc<Bitmap>)> {
        // 每次打开预览只提交一次，识别失败或无文字时也不自动重试。
        let image = self.pending_ocr.take()?;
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
        let r = self.state.hover.get();
        self.state.dragging.get()
            || self.state.moving.get()
            || (point.x >= r.left && point.x < r.right && point.y >= r.top && point.y < r.bottom)
    }

    /// 鼠标是否在预览窗口本身上。缩放只响应这里，不把卡片和预览之间的空隙算进去。
    pub(super) fn covers(&self, point: POINT) -> bool {
        unsafe {
            let mut window = RECT::default();
            GetWindowRect(self.hwnd, &mut window) != 0
                && point.x >= window.left
                && point.x < window.right
                && point.y >= window.top
                && point.y < window.bottom
        }
    }

    pub(super) fn zoom(&self, delta: i16, screen: POINT) {
        if let Some(window) = self.state.zoom(delta, screen) {
            self.state.hover.set(hover_area(window, self.state.card));
        }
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
            let (fit, padding, fit_scale) = placement(panel, info.rcWork, cursor, &image, dpi);
            let original = (image.width as i32, image.height as i32);
            let min_height = (240 * dpi + 48) / 96;
            let (r, origin, shown, scale) = opening_layout(
                fit,
                padding,
                fit_scale,
                original,
                info.rcWork,
                saved_scale(),
                min_height,
            );
            let width = r.right - r.left;
            let height = r.bottom - r.top;
            let mut surface = paint::Surface::blank(width, height)?;
            paint_preview(
                &mut surface,
                &image,
                origin,
                shown,
                (width, height),
                scale > fit_scale + 0.02,
            );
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
                surface: RefCell::new(surface),
                image: Arc::new(image),
                area: Cell::new(RECT {
                    left: origin.0,
                    top: origin.1,
                    right: origin.0 + shown.0,
                    bottom: origin.1 + shown.1,
                }),
                scale: Cell::new(scale),
                origin: Cell::new(origin),
                padding,
                fit_scale,
                wheel: Cell::new(0),
                original,
                text: RefCell::new(None),
                status: Cell::new("正在本机识别文字…"),
                dragging: Cell::new(false),
                moving: Cell::new(false),
                grab: Cell::new((0, 0)),
                card,
                hover: Cell::new(hover_area(r, card)),
                pending_drag: Cell::new(None),
            });
            // Preview 在销毁窗口后才释放状态，窗口过程只借用稳定的堆地址。
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::as_ptr(&state) as isize);
            let preview = Self {
                hwnd,
                id,
                pending_ocr: Some(Arc::clone(&state.image)),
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
            let cursor_id = if state.should_move(cursor) {
                IDC_SIZEALL
            } else if state
                .text
                .borrow()
                .as_ref()
                .is_some_and(|text| text.hit(cursor, state.area.get()))
            {
                IDC_IBEAM
            } else {
                IDC_ARROW
            };
            SetCursor(LoadCursorW(null_mut(), cursor_id));
            1
        }
        WM_LBUTTONDOWN => {
            if state.should_move(point) {
                state.begin_move();
            } else if state.begin(point) {
                state.dragging.set(true);
                SetCapture(hwnd);
            }
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_MOUSEMOVE | WM_LBUTTONUP if state.moving.get() => {
            state.move_to_cursor();
            if msg == WM_LBUTTONUP {
                state.moving.set(false);
                if GetCapture() == hwnd {
                    ReleaseCapture();
                }
            }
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
            state.moving.set(false);
            0
        }
        WM_TIMER if wp == SHARPEN => {
            KillTimer(hwnd, SHARPEN);
            state.paint_sharp();
            0
        }
        WM_MOUSEWHEEL => {
            let screen = POINT {
                x: lp as i16 as i32,
                y: (lp >> 16) as i16 as i32,
            };
            state.zoom((wp >> 16) as i16, screen);
            0
        }
        WM_ERASEBKGND => 1,
        WM_CLOSE => 0,
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let src = state.surface.borrow().dc;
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
                    text.paint(dc, state.area.get());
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

    fn preview_state() -> Rc<State> {
        let image = Bitmap {
            width: 200,
            height: 100,
            pixels: vec![255; 200 * 100 * 4],
        };
        Rc::new(State {
            hwnd: null_mut(),
            surface: RefCell::new(paint::Surface::preview(&image, 112, 62, 6).unwrap()),
            image: Arc::new(image),
            area: Cell::new(RECT {
                left: 6,
                top: 6,
                right: 106,
                bottom: 56,
            }),
            scale: Cell::new(0.5),
            origin: Cell::new((6, 6)),
            padding: 6,
            fit_scale: 0.5,
            wheel: Cell::new(0),
            original: (200, 100),
            text: RefCell::new(None),
            status: Cell::new("正在本机识别文字…"),
            dragging: Cell::new(false),
            moving: Cell::new(false),
            grab: Cell::new((0, 0)),
            card: RECT::default(),
            hover: Cell::new(RECT::default()),
            pending_drag: Cell::new(None),
        })
    }

    #[test]
    fn preview_shares_pixels_and_submits_once_even_after_cancellation() {
        let state = preview_state();
        let mut preview = Preview {
            hwnd: null_mut(),
            id: 1,
            pending_ocr: Some(Arc::clone(&state.image)),
            state,
        };
        let (target, image) = preview.request().unwrap();
        assert!(Arc::ptr_eq(&image, &preview.state.image));
        assert!(preview.request().is_none());
        drop(target);
        assert!(preview.request().is_none());
    }

    #[test]
    fn preview_selects_only_dragged_words_before_and_after_recognition() {
        let state = preview_state();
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
    fn remembered_scale_reopens_larger_than_the_fitted_preview() {
        let fit = RECT {
            left: 100,
            top: 100,
            right: 220,
            bottom: 160,
        };
        let work = RECT {
            left: 0,
            top: 0,
            right: 1600,
            bottom: 1000,
        };
        let (_, _, shown, scale) = opening_layout(fit, 6, 0.5, (200, 100), work, Some(2.0), 0);
        assert!((scale - 2.0).abs() < 0.01);
        assert_eq!(shown, (400, 200));
        let (_, _, fitted, scale) = opening_layout(fit, 6, 0.5, (200, 100), work, None, 0);
        assert!((scale - 0.5).abs() < 0.01);
        assert_eq!(fitted, (108, 48));
        let wide = RECT {
            left: 40,
            top: 200,
            right: 760,
            bottom: 248,
        };
        let (_, _, shown, scale) =
            opening_layout(wide, 6, 0.3, (2400, 140), work, None, 240);
        assert!((scale - 240.0 / 140.0).abs() < 0.01, "{scale}");
        assert!(shown.1 >= 240);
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
    fn wheel_zoom_keeps_the_pixel_under_the_cursor() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1200,
            bottom: 900,
        };
        let image = (400, 200);
        let anchor = POINT { x: 500, y: 400 };
        let source = (200.0, 100.0);
        let fitted = zoom_layout(1.0, image, source, anchor, work, 6);
        assert_eq!(fitted.shown, (400, 200));
        assert_eq!(fitted.origin, (6, 6));
        let pixel = (
            fitted.window.left + fitted.origin.0 + (source.0 as i32),
            fitted.window.top + fitted.origin.1 + (source.1 as i32),
        );
        assert_eq!(pixel, (anchor.x, anchor.y));
        let closer = zoom_layout(2.0, image, source, anchor, work, 6);
        let pixel = (
            closer.window.left + closer.origin.0 + (source.0 * 2.0).round() as i32,
            closer.window.top + closer.origin.1 + (source.1 * 2.0).round() as i32,
        );
        assert_eq!(pixel, (anchor.x, anchor.y));
        assert!(closer.shown.0 > fitted.shown.0);
        let wide = zoom_layout(8.0, (2000, 1000), (1000.0, 500.0), anchor, work, 6);
        assert_eq!(
            (
                wide.window.left,
                wide.window.top,
                wide.window.right,
                wide.window.bottom
            ),
            (work.left, work.top, work.right, work.bottom)
        );
        assert!(wide.origin.0 <= 6 && wide.origin.1 <= 6);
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
            let (r, pad, _) = placement(panel, work, cursor, &image, 144);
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
