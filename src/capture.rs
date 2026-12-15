//! 屏幕只在进入截图时冻结一次。选区、标注、工具和放大镜全部离屏合成。
#[path = "capture/editor.rs"]
mod editor;
#[path = "capture/frame.rs"]
mod frame;
#[path = "capture/lens.rs"]
mod lens;
#[path = "capture/save.rs"]
pub(crate) mod save;
#[path = "capture/scroll.rs"]
mod scroll;
#[path = "capture/snap.rs"]
mod snap;
#[path = "capture/text.rs"]
mod text;
#[path = "capture/toolbar.rs"]
mod toolbar;
#[path = "capture/transcript.rs"]
mod transcript;

use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};

use opaste::{wide, Bitmap};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[cfg(not(test))]
use {editor::*, frame::Frame, lens::lens_bounds, toolbar::Toolbar};
#[cfg(test)]
pub(super) use {editor::*, frame::Frame, lens::lens_bounds, toolbar::Toolbar};

pub enum Output {
    Copy(Bitmap),
    Long(Bitmap),
    Stick(Bitmap, Option<Overlay>),
    Ocr(Bitmap),
    Color(String),
}

/// 贴图画好第一帧才释放冻屏；窗口已解除与栈上 Session 的关联。
pub struct Overlay {
    hwnd: HWND,
    pub anchor: POINT,
}

impl Drop for Overlay {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

pub struct Options<'a> {
    pub windows_only: bool,
    pub show_lens: bool,
    pub arrow_size: &'a mut i32,
    pub text_size: &'a mut i32,
    pub line_size: &'a mut i32,
}

struct TextRequest {
    point: Point,
    existing: Option<usize>,
}

struct Session {
    editor: RefCell<Editor>,
    frame: Frame,
    toolbar: Toolbar,
    snap: snap::Snap,
    level: Cell<usize>,
    windows_only: Cell<bool>,
    show_lens: bool,
    text_at: Cell<Option<TextRequest>>,
    transcript: RefCell<transcript::Transcript>,
    dpi: i32,
    destroyed: Cell<bool>,
    paint_failed: Cell<bool>,
}

impl Session {
    fn highlight(&self, editor: &mut Editor) {
        if editor.draft.is_none() && editor.selection().is_none() {
            editor.hover = self
                .snap
                .at(editor.cursor, self.level.get(), self.windows_only.get());
        }
    }
}

unsafe extern "system" fn collect_monitor(
    _: HMONITOR,
    _: HDC,
    rect: *mut RECT,
    context: LPARAM,
) -> i32 {
    // EnumDisplayMonitors 同步回调，坐标在枚举后统一转成冻屏局部坐标。
    let screens = &mut *(context as *mut Vec<RECT>);
    screens.push(*rect);
    1
}

pub fn run(options: Options<'_>) -> Result<Option<Output>, String> {
    // 派发其他窗口消息时可能再次收到截图热键。
    thread_local! { static ACTIVE: Cell<bool> = const { Cell::new(false) }; }
    if ACTIVE.replace(true) {
        return Ok(None);
    }
    unsafe {
        let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let result = open(options);
        if !previous.is_null() {
            SetThreadDpiAwarenessContext(previous);
        }
        ACTIVE.set(false);
        result
    }
}

unsafe fn open(options: Options<'_>) -> Result<Option<Output>, String> {
    let mut cursor = POINT::default();
    if GetCursorPos(&mut cursor) == 0 {
        return Err("无法定位鼠标".into());
    }
    let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(monitor, &mut info) == 0 {
        return Err("无法获取当前显示器".into());
    }
    let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
    let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
    let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    // 原图、合成缓冲各一份。超大或稀疏排列的桌面退回当前屏，避免按空白区域分配内存。
    let rect = if w > 0
        && h > 0
        && w <= 16384
        && h <= 16384
        && i64::from(w) * i64::from(h) <= 16_777_216
    {
        RECT {
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    } else {
        info.rcMonitor
    };
    let origin = Point::new(rect.left, rect.top);
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let class = wide("OPaste.Capture.Overlay");
    let instance = GetModuleHandleW(null());
    let wc = WNDCLASSW {
        style: CS_DBLCLKS,
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hCursor: LoadCursorW(null_mut(), IDC_CROSS),
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err("无法注册截图窗口".into());
    }
    // 先创建隐藏窗口以取得所在屏幕的 DPI，冻屏完成之前不显示。
    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        class.as_ptr(),
        wide("OPaste 截图").as_ptr(),
        WS_POPUP | WS_CLIPCHILDREN,
        origin.x,
        origin.y,
        width,
        height,
        null_mut(),
        null_mut(),
        instance,
        null(),
    );
    if hwnd.is_null() {
        return Err("无法创建截图窗口".into());
    }
    let disabled = 1i32;
    windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute(
        hwnd,
        windows_sys::Win32::Graphics::Dwm::DWMWA_TRANSITIONS_FORCEDISABLED as u32,
        std::ptr::from_ref(&disabled).cast(),
        size_of::<i32>() as u32,
    );
    let dpi = GetDpiForWindow(hwnd).max(96) as i32;
    let frame = match Frame::capture(origin, width, height, (3 * dpi + 48) / 96) {
        Ok(frame) => frame,
        Err(error) => {
            DestroyWindow(hwnd);
            return Err(error);
        }
    };
    let mut editor = Editor::new(width, height);
    editor.arrow_size = *options.arrow_size;
    editor.text_size = *options.text_size;
    editor.weight = *options.line_size;
    let mut monitors = Vec::<RECT>::new();
    EnumDisplayMonitors(
        null_mut(),
        null(),
        Some(collect_monitor),
        std::ptr::from_mut(&mut monitors) as isize,
    );
    for monitor in monitors {
        let mut r = RECT::default();
        if IntersectRect(&mut r, &rect, &monitor) != 0 {
            editor.monitors.push(Area::new(
                r.left - origin.x,
                r.top - origin.y,
                r.right - origin.x,
                r.bottom - origin.y,
            ));
        }
    }
    editor.drag(Point::new(cursor.x, cursor.y).relative_to(origin));
    let snap = snap::Snap::collect(origin, editor.screen);
    editor.hover = snap.at(editor.cursor, 0, options.windows_only);
    let session = Session {
        editor: RefCell::new(editor),
        frame,
        toolbar: Toolbar::new(dpi, width),
        snap,
        level: Cell::new(0),
        windows_only: Cell::new(options.windows_only),
        show_lens: options.show_lens,
        text_at: Cell::new(None),
        transcript: RefCell::new(transcript::Transcript::new(dpi)),
        dpi,
        destroyed: Cell::new(false),
        paint_failed: Cell::new(false),
    };
    // 仅在当前线程的模态循环中借出地址；移动或释放 session 前解除关联。
    let pointer = &session as *const Session as isize;
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, pointer);
    if GetWindowLongPtrW(hwnd, GWLP_USERDATA) != pointer {
        DestroyWindow(hwnd);
        return Err("无法初始化截图窗口".into());
    }
    InvalidateRect(hwnd, null(), 0);
    ShowWindow(hwnd, SW_SHOW);
    SetForegroundWindow(hwnd);
    UpdateWindow(hwnd);
    let result = pump(hwnd, &session);
    // 在复制、贴图、保存和取消各自退出前，一次性取回最后确认的粗细。
    *options.arrow_size = session.editor.borrow().arrow_size;
    *options.text_size = session.editor.borrow().text_size;
    *options.line_size = session.editor.borrow().weight;
    if !session.destroyed.get() {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if result.is_ok() && session.editor.borrow().result == Some(Action::Stick) {
            let editor = session.editor.into_inner();
            let mut overlay = Overlay {
                hwnd,
                anchor: POINT::default(),
            };
            let area = editor.selection().ok_or("请先选择贴图区域")?;
            overlay.anchor = POINT {
                x: origin.x + area.left,
                y: origin.y + area.top,
            };
            let Some(Output::Stick(bitmap, _)) = session.frame.finish(&editor)? else {
                return Err("无法生成贴图".into());
            };
            return Ok(Some(Output::Stick(bitmap, Some(overlay))));
        }
        DestroyWindow(hwnd);
    }
    result?;
    let mut editor = session.editor.into_inner();
    if editor.result == Some(Action::Long) {
        if !editor.marks.is_empty() {
            return Err("长截图重新采集原始页面，不包含标注。请先框选并直接启动长截图。".into());
        }
        let area = editor.selection().ok_or("请先选择滚动内容区域")?;
        // 开始滚动前释放冻屏和离屏缓冲，长图只保留当前选区。
        drop(session.frame);
        let rect = RECT {
            left: origin.x + area.left,
            top: origin.y + area.top,
            right: origin.x + area.right,
            bottom: origin.y + area.bottom,
        };
        return scroll::run(rect);
    }
    if editor.result == Some(Action::Save) {
        editor.result = Some(Action::Copy);
        if let Some(Output::Copy(bitmap)) = session.frame.finish(&editor)? {
            save::save(bitmap)?;
        }
        return Ok(None);
    }
    session.frame.finish(&editor)
}

/// 编辑文字时点颜色或字号，改的是这一段，输入框不关掉。
fn adjust_text_style(session: &Session, point: Point) -> bool {
    let editor = session.editor.borrow();
    if !session.toolbar.contains(&editor, point) {
        return false;
    }
    let action = session.toolbar.hit_test(&editor, point);
    drop(editor);
    match action {
        Some(action @ (Action::Color(_) | Action::Weight(_))) => {
            session.editor.borrow_mut().apply(action);
            true
        }
        // 点在样式条空白处不要结束输入。其它按钮仍按原来的方式收起文字。
        None => true,
        Some(_) => false,
    }
}

fn start_ocr(hwnd: HWND, session: &Session) {
    let image = {
        let mut editor = session.editor.borrow_mut();
        if !editor.ocr_request {
            return;
        }
        editor.ocr_request = false;
        let Some(area) = editor.selection() else {
            return;
        };
        session.frame.export(area)
    };
    session.transcript.borrow_mut().open(hwnd, image);
}

unsafe fn pump(hwnd: HWND, session: &Session) -> Result<(), String> {
    let mut msg = MSG::default();
    while !session.destroyed.get() && session.editor.borrow().result.is_none() {
        if session.paint_failed.get() {
            return Err("无法绘制截图预览".into());
        }
        if let Some(request) = session.text_at.take() {
            let area = session.editor.borrow().selection();
            if let Some(area) = area {
                let initial = request.existing.and_then(|index| {
                    session
                        .editor
                        .borrow()
                        .marks
                        .get(index)
                        .filter(|mark| mark.tool == Tool::Text)
                        .map(|mark| mark.text.clone())
                });
                if let Some(index) = request.existing {
                    session.editor.borrow_mut().use_text_style(index);
                    session.editor.borrow_mut().editing_text = Some(index);
                }
                if let Some((anchor, value)) = text::input(
                    hwnd,
                    request.point,
                    area,
                    &session.editor,
                    initial.as_deref().unwrap_or(""),
                    |point| adjust_text_style(session, point),
                )? {
                    session
                        .editor
                        .borrow_mut()
                        .commit_text(request.existing, anchor, value);
                }
                session.editor.borrow_mut().editing_text = None;
            }
            if !session.destroyed.get() {
                InvalidateRect(hwnd, null(), 0);
            }
            continue;
        }
        // 不过滤 HWND，托盘、贴图、剪贴板监听等窗口仍需响应消息。
        match GetMessageW(&mut msg, null_mut(), 0, 0) {
            -1 => {
                return Err(format!(
                    "读取截图消息失败：{}",
                    std::io::Error::last_os_error()
                ))
            }
            0 => {
                PostQuitMessage(msg.wParam as i32);
                session.editor.borrow_mut().apply(Action::Cancel);
                break;
            }
            _ => {
                // 文字框获得焦点时，Esc 先关掉文字框，不把按键交给输入框。
                if msg.message == WM_KEYDOWN
                    && msg.wParam == VK_ESCAPE as usize
                    && session.transcript.borrow().owns(msg.hwnd)
                {
                    session.transcript.borrow_mut().close();
                    InvalidateRect(hwnd, null(), 0);
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
                keep_sample(hwnd, session);
            }
        }
    }
    Ok(())
}

/// 取到的颜色交给剪贴板和之后的标注，冻屏窗口不关闭。
unsafe fn keep_sample(hwnd: HWND, session: &Session) {
    let Some(point) = session.editor.borrow_mut().sample.take() else {
        return;
    };
    let mut editor = session.editor.borrow_mut();
    match session.frame.sample_color(point) {
        Some((text, color)) => {
            editor.apply(Action::Color(color));
            editor.pick_notice = Some(PickNotice {
                point,
                text: text.clone(),
                ok: true,
            });
            drop(editor);
            let _ = crate::clipboard::write(hwnd, &opaste::Clip::Text(text));
        }
        None => {
            editor.pick_notice = Some(PickNotice {
                point,
                text: String::new(),
                ok: false,
            });
        }
    }
    InvalidateRect(hwnd, null(), 0);
}

pub(super) fn can_copy_at(editor: &Editor, toolbar: &Toolbar, point: Point) -> bool {
    editor.tool == Tool::Select
        && editor.selection().is_some_and(|a| a.contains(point))
        && !toolbar.contains(editor, point)
}

unsafe fn update_cursor(session: &Session) {
    let editor = session.editor.borrow();
    let point = editor.cursor;
    let over_transcript = session
        .transcript
        .try_borrow()
        .is_ok_and(|transcript| transcript.contains(&editor, point));
    let cursor = if over_transcript || session.toolbar.contains(&editor, point) {
        IDC_HAND
    } else if editor.tool == Tool::Arrow && editor.arrow_handle(point) {
        IDC_SIZEALL
    } else if editor.tool == Tool::Text {
        if editor.hit_mark_index(point).is_some() {
            IDC_SIZEALL
        } else {
            IDC_IBEAM
        }
    } else if editor.tool != Tool::Select {
        IDC_CROSS
    } else {
        let anchor = editor.draft.as_ref().map_or(point, |m| m.start);
        match editor.hit(anchor) {
            (0, 0) if editor.selection().is_some_and(|a| a.contains(anchor)) => IDC_SIZEALL,
            (0, 0) => IDC_CROSS,
            (0, _) => IDC_SIZENS,
            (_, 0) => IDC_SIZEWE,
            (x, y) if x == y => IDC_SIZENWSE,
            _ => IDC_SIZENESW,
        }
    };
    SetCursor(LoadCursorW(null_mut(), cursor));
}

unsafe fn mouse_move(hwnd: HWND, session: &Session, point: Point) {
    {
        let mut editor = session.editor.borrow_mut();
        let old_cursor = editor.cursor;
        let old_lens = lens_bounds(&editor, session.dpi);
        let old_area = editor.visible_area();
        let dragging = editor.dragging();
        editor.drag(point);
        // 换到另一个窗口时回到外框；同一窗口内移动保留滚轮选中的控件层级。
        if editor.cursor != old_cursor {
            let previous = session.snap.at(old_cursor, 0, true);
            let current = session.snap.at(editor.cursor, 0, true);
            if previous != current {
                session.level.set(0);
            }
        }
        session.highlight(&mut editor);
        let new_area = editor.visible_area();
        // 放大镜移动时只重绘新旧位置。只有选区或标注变化才触及画布。
        for rect in [old_lens, lens_bounds(&editor, session.dpi)]
            .into_iter()
            .flatten()
        {
            InvalidateRect(hwnd, &rect, 0);
        }
        if dragging != editor.dragging() {
            // 实际开始拖动时才隐藏整组工具，擦掉选区外的色板和提示。
            InvalidateRect(hwnd, null(), 0);
        } else if old_area != new_area || editor.draft.is_some() {
            let pad = 48 * session.dpi / 96;
            for area in [old_area, new_area].into_iter().flatten() {
                let rect = RECT {
                    left: area.left - 4 * pad,
                    top: area.top - pad,
                    right: area.right.max(area.left + 4 * pad) + 8,
                    bottom: area.bottom + pad,
                };
                InvalidateRect(hwnd, &rect, 0);
            }
        } else if session.toolbar.hit_test(&editor, old_cursor)
            != session.toolbar.hit_test(&editor, editor.cursor)
        {
            if let Some(rect) = session.toolbar.hover_bounds(&editor) {
                InvalidateRect(hwnd, &rect, 0);
            }
        }
    }
    update_cursor(session);
}

unsafe fn key_press(session: &Session, key: u16) {
    let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
    let shift = GetKeyState(VK_SHIFT as i32) < 0;
    let mut editor = session.editor.borrow_mut();
    editor.set_shift(shift);
    if shift && !ctrl {
        if let Some(action) = shift_shortcut(key) {
            editor.apply(action);
            return;
        }
    }
    match key {
        VK_TAB if editor.selection().is_none() => {
            session.windows_only.set(!session.windows_only.get());
            session.level.set(0);
            session.highlight(&mut editor);
        }
        VK_LEFT => editor.nudge(-1, 0, ctrl, shift),
        VK_RIGHT => editor.nudge(1, 0, ctrl, shift),
        VK_UP => editor.nudge(0, -1, ctrl, shift),
        VK_DOWN => editor.nudge(0, 1, ctrl, shift),
        VK_DELETE | VK_BACK => editor.delete_selected(),
        VK_ESCAPE => {
            let open = session.transcript.borrow().is_open();
            if open {
                session.transcript.borrow_mut().close();
                return;
            }
            if editor.leave_picker() {
                return;
            }
            editor.apply(Action::Cancel);
        }
        VK_C if shift && !ctrl => editor.apply(Action::Ocr),
        VK_A if ctrl && editor.draft.is_none() => {
            let current = editor.monitor_for(Area::between(editor.cursor, editor.cursor));
            let entire = editor.screen;
            if editor.selection() == Some(current) {
                editor.select_area(entire);
            } else {
                editor.select_area(current);
            }
        }
        _ => {
            if let Some(action) = shortcut(key, ctrl) {
                editor.apply(action);
            }
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Session;
    let Some(session) = pointer.as_ref() else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    let editor = &session.editor;
    // SetCapture、ReleaseCapture 和默认窗口过程都可能同步重入，不跨调用持有可变借用。
    match msg {
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            session.destroyed.set(true);
            PostMessageW(null_mut(), WM_NULL, 0, 0);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_ERASEBKGND => return 1,
        WM_SETCURSOR if wp == hwnd as usize => {
            update_cursor(session);
            return 1;
        }
        WM_PAINT => {
            // 识别框正在创建时，父窗口会同步收到绘制消息。借不到就等这次创建结束再画。
            let list = {
                let state = editor.borrow();
                session
                    .transcript
                    .try_borrow()
                    .ok()
                    .and_then(|transcript| transcript.text_bounds(&state))
            };
            if let Ok(mut transcript) = session.transcript.try_borrow_mut() {
                transcript.place_edit(list);
            }
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let state = editor.borrow();
            if dc.is_null()
                || !session.frame.present(dc, ps.rcPaint, &state, |buffer| {
                    session.toolbar.paint(buffer, &state, &session.frame);
                    if let Ok(mut transcript) = session.transcript.try_borrow_mut() {
                        transcript.paint(buffer, &state);
                    }
                    let over_text = session
                        .transcript
                        .try_borrow()
                        .is_ok_and(|transcript| transcript.contains(&state, state.cursor));
                    if (session.show_lens || state.tool == Tool::Picker) && !over_text {
                        lens::paint(
                            buffer,
                            &state,
                            &session.frame,
                            session.dpi,
                            session.toolbar.font,
                        );
                    }
                })
            {
                session.paint_failed.set(true);
                PostMessageW(hwnd, WM_NULL, 0, 0);
            }
            drop(state);
            EndPaint(hwnd, &ps);
            return 0;
        }
        WM_ACTIVATE if wp as u16 as u32 == WA_INACTIVE => editor.borrow_mut().apply(Action::Cancel),
        WM_CLOSE | WM_DISPLAYCHANGE | WM_DPICHANGED => {
            editor.borrow_mut().apply(Action::Cancel);
        }
        WM_RBUTTONDOWN => {
            editor.borrow_mut().back();
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
            session.highlight(&mut editor.borrow_mut());
        }
        WM_KEYDOWN => {
            key_press(session, wp as u16);
            start_ocr(hwnd, session);
            update_cursor(session);
        }
        WM_KEYUP if wp == VK_SHIFT as usize => {
            editor
                .borrow_mut()
                .set_shift(GetKeyState(VK_SHIFT as i32) < 0);
        }
        WM_TIMER if wp == transcript::TIMER => {
            if session.transcript.borrow_mut().poll() {
                InvalidateRect(hwnd, null(), 0);
            }
            return 0;
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let dc = wp as HDC;
            // 创建识别框时会同步询问文字颜色，这时识别框正被占用，先按识别框的颜色画。
            let annotation = match session.transcript.try_borrow() {
                Ok(transcript) => lp as HWND != transcript.edit_handle(),
                Err(_) => false,
            };
            let color = if annotation {
                editor.borrow().color
            } else {
                0x30241c
            };
            let background = if annotation { text::PAPER } else { 0xffffff };
            SetTextColor(dc, color);
            SetBkColor(dc, background);
            if annotation {
                return text::paper_brush() as LRESULT;
            }
            return GetStockObject(WHITE_BRUSH) as LRESULT;
        }
        WM_MOUSEWHEEL => {
            let over_text = {
                let state = editor.borrow();
                session.transcript.borrow().contains(&state, state.cursor)
            };
            if over_text {
                let edit = session.transcript.borrow().edit_handle();
                if !edit.is_null() {
                    SendMessageW(edit, WM_MOUSEWHEEL, wp, lp);
                }
                return 0;
            }
            // 使用消息携带的修饰键，避免快速松开 Ctrl 时把透明度误调为线宽。
            const MK_CONTROL: usize = 0x0008;
            let editing = editor.borrow().editing_text.is_some();
            let refresh = {
                let mut state = editor.borrow_mut();
                let before_style = state.wheel_outline();
                let before_opacity = state
                    .draft
                    .as_ref()
                    .map_or(state.opacity, |mark| mark.opacity);
                let levels = state.wheel((wp >> 16) as i16, wp & MK_CONTROL != 0);
                if levels != 0 {
                    let before = state.visible_area();
                    session
                        .level
                        .set(snap::next_level(session.level.get(), levels));
                    session.highlight(&mut state);
                    let after = state.visible_area();
                    // 工具栏画在选区外侧，脏区要比窗口矩形更大一圈。
                    let pad = 64 * session.dpi / 96;
                    let expand = |area: Option<Area>| {
                        area.map(|area| {
                            Area::new(
                                area.left - pad,
                                area.top - pad,
                                area.right + pad,
                                area.bottom + pad,
                            )
                        })
                    };
                    (before != after).then_some((expand(before), expand(after), None))
                } else {
                    let before = before_style;
                    let after = state.styled_outline();
                    let toolbar = session.toolbar.hover_bounds(&state);
                    // 透明度变化不会改变标注边界，也要立即重画。
                    let opacity = state
                        .draft
                        .as_ref()
                        .map_or(state.opacity, |mark| mark.opacity);
                    (before != after || before_opacity != opacity)
                        .then_some((before, after, toolbar))
                }
            };
            // 输入中只改字号，画面等输入框按新尺寸一次画完。整窗重画会把字闪掉。
            if !editing {
                if let Some((before, after, toolbar)) = refresh {
                    for area in [before, after].into_iter().flatten() {
                        let rect = RECT {
                            left: area.left,
                            top: area.top,
                            right: area.right,
                            bottom: area.bottom,
                        };
                        InvalidateRect(hwnd, &rect, 0);
                    }
                    if let Some(rect) = toolbar {
                        InvalidateRect(hwnd, &rect, 0);
                    }
                    // 滚轮消息可能连续到达，立刻提交这一帧，箭头粗细不用等鼠标移动。
                    UpdateWindow(hwnd);
                }
            }
            return 0;
        }
        WM_LBUTTONDBLCLK => {
            let point = Point::from_mouse(lp);
            if session
                .transcript
                .borrow()
                .contains(&editor.borrow(), point)
            {
                return 0;
            }
            if can_copy_at(&editor.borrow(), &session.toolbar, point) {
                editor.borrow_mut().apply(Action::Copy);
            }
        }
        WM_MBUTTONDOWN => {
            let point = Point::from_mouse(lp);
            if !session.toolbar.contains(&editor.borrow(), point) {
                editor.borrow_mut().apply(Action::Stick);
            }
        }
        WM_LBUTTONDOWN => {
            let point = Point::from_mouse(lp);
            if session
                .transcript
                .borrow_mut()
                .click(&editor.borrow(), point)
            {
                InvalidateRect(hwnd, null(), 0);
                return 0;
            }
            SetFocus(hwnd);
            {
                let mut state = editor.borrow_mut();
                state.set_shift(GetKeyState(VK_SHIFT as i32) < 0);
                state.cursor = state.screen.clamp(point);
                session.highlight(&mut state);
                let enter_text = state.tool == Tool::Text
                    && !session.toolbar.contains(&state, point)
                    && state.selection().is_some_and(|area| area.contains(point));
                session.toolbar.mouse_down(&mut state, point);
                if enter_text && state.draft.is_none() {
                    session.text_at.set(Some(TextRequest {
                        point,
                        existing: None,
                    }));
                }
            }
            if editor.borrow().draft.is_some() {
                SetCapture(hwnd);
            }
            start_ocr(hwnd, session);
        }
        WM_MOUSEMOVE => {
            mouse_move(hwnd, session, Point::from_mouse(lp));
            return 0;
        }
        WM_LBUTTONUP => {
            let point = Point::from_mouse(lp);
            let mut state = editor.borrow_mut();
            state.drag(point);
            if let Some(index) = state.unmoved_text() {
                state.cancel_drag();
                let origin = state
                    .marks
                    .get(index)
                    .map(|mark| mark.start)
                    .unwrap_or(point);
                session.text_at.set(Some(TextRequest {
                    point: origin,
                    existing: Some(index),
                }));
            } else if state.draft.is_some() {
                state.end(point);
            }
            drop(state);
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
        }
        WM_CAPTURECHANGED => editor.borrow_mut().cancel_drag(),
        WM_CANCELMODE => {
            editor.borrow_mut().cancel_drag();
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    if editor.borrow().result.is_some() {
        // 同步发送的关闭消息也要能唤醒正在等待队列的 GetMessage。
        PostMessageW(hwnd, WM_NULL, 0, 0);
    } else {
        InvalidateRect(hwnd, null(), 0);
    }
    0
}
