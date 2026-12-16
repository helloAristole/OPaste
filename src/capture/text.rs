use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};

use opaste::wide;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{EM_SETLIMITTEXT, EM_SETMARGINS, EM_SETRECT, EM_SETSEL};
use windows_sys::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, GCS_COMPSTR,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::editor::{Action, Area, Editor, Point};

const TEXT_LIMIT: usize = 500;
/// 文字到卡片边缘的距离。双线边框占 2 像素，其余是留白。
const INSET: i32 = 8;
/// 暖白纸色，BGR。比纯白柔和，深色截图上也能把字托出来。
pub(super) const PAPER: u32 = 0x00F4F8FB;

pub(super) fn paper_brush() -> HBRUSH {
    use std::sync::OnceLock;
    static BRUSH: OnceLock<isize> = OnceLock::new();
    let brush = *BRUSH.get_or_init(|| unsafe { CreateSolidBrush(PAPER) as isize });
    brush as HBRUSH
}

/// 边框跟当前文字颜色走，再混进纸色，避免一根纯黑线。
/// 文字本身很浅时改成暖灰，白底上仍能看清卡片在哪。
fn frame_color(text: u32) -> u32 {
    let mix = |channel: u32, paper: u32| -> u32 {
        let darkened = channel * 55 / 100;
        (darkened * 62 + paper * 38) / 100
    };
    let blue = mix(text & 0xff, PAPER & 0xff);
    let green = mix((text >> 8) & 0xff, (PAPER >> 8) & 0xff);
    let red = mix((text >> 16) & 0xff, (PAPER >> 16) & 0xff);
    let luminance = (red * 30 + green * 59 + blue * 11) / 100;
    if luminance <= 150 {
        return blue | (green << 8) | (red << 16);
    }
    let pull = |channel: u32| (channel * 40 + 0x68 * 60) / 100;
    pull(blue) | (pull(green) << 8) | (pull(red) << 16)
}

fn layout(point: Point, area: Area, size: i32) -> Option<Area> {
    if !area.contains(point) || area.width() < 8 || area.height() < 8 {
        return None;
    }
    // 空框只包住一个字，再留出细边。文字原点仍是点击处。
    let width = (size + INSET * 2).clamp(1, area.width());
    let height = (size + INSET * 2).clamp(1, area.height());
    let mut left = point.x - INSET;
    let mut top = point.y - INSET;
    if left < area.left {
        left = area.left;
    }
    if top < area.top {
        top = area.top;
    }
    if left + width > area.right {
        left = (area.right - width).max(area.left);
    }
    if top + height > area.bottom {
        top = (area.bottom - height).max(area.top);
    }
    Some(Area::new(left, top, left + width, top + height))
}

pub(crate) fn input(
    parent: HWND,
    point: Point,
    area: Area,
    editor: &RefCell<Editor>,
    initial: &str,
    keep_style: impl FnMut(Point) -> bool,
) -> Result<Option<(Point, String)>, String> {
    // 创建、派发消息和销毁控件时，都可能同步重入。
    thread_local! { static ACTIVE: Cell<bool> = const { Cell::new(false) }; }
    if ACTIVE.replace(true) {
        return Ok(None);
    }
    let result = unsafe { open(parent, point, area, editor, initial, keep_style) };
    ACTIVE.set(false);
    result
}

unsafe fn open(
    parent: HWND,
    point: Point,
    area: Area,
    editor: &RefCell<Editor>,
    initial: &str,
    keep_style: impl FnMut(Point) -> bool,
) -> Result<Option<(Point, String)>, String> {
    let mut size = editor.borrow().size();
    // 点击已经把整窗标脏。先取消这次重画，屏幕上的旧字留着，等卡片盖上去，避免闪一下空。
    ValidateRect(parent, null());
    let Some(rect) = layout(point, area, size) else {
        return Ok(None);
    };
    if IsWindow(parent) == 0 || GetActiveWindow() != parent {
        return Ok(None);
    }
    let edit = CreateWindowExW(
        0,
        wide("EDIT").as_ptr(),
        null(),
        // 拼音超出当前宽度时横向滚动，避免扩框前先折行；回车仍可换行。
        WS_CHILD
            | ES_MULTILINE as u32
            | ES_AUTOHSCROLL as u32
            | ES_AUTOVSCROLL as u32
            | ES_WANTRETURN as u32,
        rect.left,
        rect.top,
        rect.width(),
        rect.height(),
        parent,
        null_mut(),
        GetModuleHandleW(null()),
        null(),
    );
    if edit.is_null() {
        return Err(format!(
            "无法创建文字输入框：{}",
            std::io::Error::last_os_error()
        ));
    }
    SendMessageW(edit, EM_SETLIMITTEXT, TEXT_LIMIT, 0);
    SendMessageW(edit, EM_SETMARGINS, 0x0001 | 0x0002, 0);
    let previous = GetWindowLongPtrW(edit, GWLP_WNDPROC);
    SetWindowLongPtrW(edit, GWLP_USERDATA, previous);
    SetWindowLongPtrW(
        edit,
        GWLP_WNDPROC,
        border_proc as *const () as usize as isize,
    );
    let create_font = |size: i32| {
        CreateFontW(
            -size,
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
            wide("Microsoft YaHei UI").as_ptr(),
        )
    };
    let mut font = create_font(size);
    if !font.is_null() {
        SendMessageW(edit, WM_SETFONT, font as usize, 1);
    }
    let shown = initial.replace('\n', "\r\n");
    if !shown.is_empty() {
        let wide_text = wide(&shown);
        SetWindowTextW(edit, wide_text.as_ptr());
        let end = wide_text.len().saturating_sub(1);
        SendMessageW(edit, EM_SETSEL, end, end as isize);
    }
    let line = Cell::new(size);
    fit_edit(parent, edit, area, line.get());
    let mut fitted = RECT::default();
    if GetWindowRect(edit, &mut fitted) != 0 {
        place_text(edit, fitted.right - fitted.left, fitted.bottom - fitted.top);
    }
    ShowWindow(edit, SW_SHOW);
    if GetActiveWindow() == parent && IsWindow(edit) != 0 {
        SetFocus(edit);
    }
    // 点文字时可能已经按“正在拖动”擦掉样式条。输入框盖住文字后再把颜色和字号画回来。
    InvalidateRect(parent, null(), 0);
    UpdateWindow(parent);
    let result = pump(parent, edit, area, &line, keep_style, || {
        let new_size = editor.borrow().size();
        if size == new_size {
            return false;
        }
        // 选区放不下一行新字号时保留原设置，避免提交后文字与输入位置不一致。
        if layout(point, area, new_size).is_none() {
            editor.borrow_mut().apply(Action::Weight(size));
            return false;
        }
        let new_font = create_font(new_size);
        if new_font.is_null() {
            editor.borrow_mut().apply(Action::Weight(size));
            return false;
        }
        // 先不要重画。等窗口按新字号缩完，再一次性画上，避免放大时白一下。
        SendMessageW(edit, WM_SETREDRAW, 0, 0);
        SendMessageW(edit, WM_SETFONT, new_font as usize, 0);
        if !font.is_null() {
            DeleteObject(font);
        }
        font = new_font;
        size = new_size;
        line.set(new_size);
        true
    });

    // 提交位置用输入框最后的左上角，贴边时向内避让后文字不会跳走。
    let mut place = RECT::default();
    let anchor = if IsWindow(edit) != 0 && GetWindowRect(edit, &mut place) != 0 {
        MapWindowPoints(null_mut(), parent, &mut place as *mut RECT as *mut POINT, 2);
        Point::new(place.left + INSET, place.top + INSET)
    } else {
        Point::new(rect.left, rect.top)
    };
    // 先恢复标注再拆输入框，父窗口补画时直接画出提交后的文字。
    editor.borrow_mut().editing_text = None;
    if IsWindow(edit) != 0 {
        DestroyWindow(edit);
    }
    if !font.is_null() {
        DeleteObject(font);
    }
    if GetActiveWindow() == parent && IsWindow(parent) != 0 && GetFocus().is_null() {
        SetFocus(parent);
    }
    Ok(result?.map(|text| (anchor, text)))
}

unsafe fn current_text(edit: HWND) -> String {
    let mut buffer = [0; TEXT_LIMIT + 1];
    let len = GetWindowTextW(edit, buffer.as_mut_ptr(), buffer.len() as i32);
    String::from_utf16_lossy(&buffer[..len.max(0) as usize]).replace("\r\n", "\n")
}

unsafe fn text_box(edit: HWND, size: i32, pending: &[u16]) -> (i32, i32) {
    let text = current_text(edit);
    let dc = GetDC(edit);
    if dc.is_null() {
        return (size.max(1), size.max(1));
    }
    let font = SendMessageW(edit, WM_GETFONT, 0, 0) as HGDIOBJ;
    let previous = SelectObject(dc, font);
    let mut metrics = TEXTMETRICW::default();
    let measured = GetTextMetricsW(dc, &mut metrics) != 0;
    let line_height = if measured {
        metrics.tmHeight.max(1)
    } else {
        size.max(1)
    };
    // 空框留一个汉字宽。有字以后，宽度等于文字本身，再加一格给后面的光标。
    let mut width = 0;
    let mut lines = 0;
    for line in text.split('\n') {
        lines += 1;
        if line.is_empty() {
            continue;
        }
        let units = wide(line);
        let chars = units.len().saturating_sub(1);
        width = width.max(measure(dc, &units[..chars]));
    }
    // 候选窗由输入法定位，不占正文行。部分输入法已把拼音放进编辑框。
    let composition_width =
        if pending.is_empty() || text.contains(&String::from_utf16_lossy(pending)) {
            0
        } else {
            measure(dc, pending)
        };
    if !previous.is_null() {
        SelectObject(dc, previous);
    }
    ReleaseDC(edit, dc);
    let caret = if text.is_empty() && pending.is_empty() {
        0
    } else if measured {
        metrics.tmAveCharWidth.max(2)
    } else {
        2
    };
    let text_width = (width + composition_width + caret).max(size);
    (text_width, line_height * lines.max(1))
}

fn measure(dc: HDC, units: &[u16]) -> i32 {
    if units.is_empty() || dc.is_null() {
        return 0;
    }
    let mut extent = SIZE::default();
    let ok = unsafe { GetTextExtentPoint32W(dc, units.as_ptr(), units.len() as i32, &mut extent) };
    if ok == 0 {
        0
    } else {
        extent.cx.max(0)
    }
}

unsafe fn composition_units(edit: HWND) -> Vec<u16> {
    let context = ImmGetContext(edit);
    if context.is_null() {
        return Vec::new();
    }
    let bytes = ImmGetCompositionStringW(context, GCS_COMPSTR, null_mut(), 0);
    let units = if bytes > 0 && bytes % 2 == 0 {
        let mut units = vec![0u16; (bytes as usize) / 2];
        let read = ImmGetCompositionStringW(
            context,
            GCS_COMPSTR,
            units.as_mut_ptr().cast(),
            bytes as u32,
        );
        if read > 0 {
            units.truncate((read as usize) / 2);
            units
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    ImmReleaseContext(edit, context);
    units
}

struct Fit {
    changed: bool,
    /// 缩小或挪动后，父窗口要补上露出来的那一圈，不能整窗重画。
    uncovered: Option<RECT>,
}

unsafe fn fit_edit(parent: HWND, edit: HWND, area: Area, size: i32) -> Fit {
    let mut place = RECT::default();
    if size < 1 || GetWindowRect(edit, &mut place) == 0 {
        return Fit {
            changed: false,
            uncovered: None,
        };
    }
    MapWindowPoints(null_mut(), parent, &mut place as *mut RECT as *mut POINT, 2);
    let (text_width, text_height) = text_box(edit, size, &composition_units(edit));
    let width = (text_width + INSET * 2).min(area.width()).max(1);
    let height = (text_height + INSET * 2).min(area.height()).max(1);
    let mut left = place.left;
    let mut top = place.top;
    if left + width > area.right {
        left = (area.right - width).max(area.left);
    }
    if top + height > area.bottom {
        top = (area.bottom - height).max(area.top);
    }
    let old_width = place.right - place.left;
    let old_height = place.bottom - place.top;
    if left == place.left && top == place.top && old_width == width && old_height == height {
        return Fit {
            changed: false,
            uncovered: None,
        };
    }
    if SetWindowPos(
        edit,
        null_mut(),
        left,
        top,
        width,
        height,
        SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW | SWP_NOCOPYBITS,
    ) == 0
    {
        return Fit {
            changed: false,
            uncovered: None,
        };
    }
    place_text(edit, width, height);
    let uncovered =
        (left != place.left || top != place.top || width < old_width || height < old_height)
            .then_some(place);
    Fit {
        changed: true,
        uncovered,
    }
}

fn place_text(edit: HWND, width: i32, height: i32) {
    let mut inner = RECT {
        left: INSET,
        top: INSET,
        right: (width - INSET).max(INSET + 1),
        bottom: (height - INSET).max(INSET + 1),
    };
    unsafe { SendMessageW(edit, EM_SETRECT, 0, &mut inner as *mut RECT as isize) };
}

unsafe extern "system" fn border_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return 1;
    }
    if msg == WM_PAINT {
        paint_card(hwnd);
        return 0;
    }
    let previous = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if previous == 0 {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    CallWindowProcW(
        std::mem::transmute::<isize, WNDPROC>(previous),
        hwnd,
        msg,
        wp,
        lp,
    )
}

unsafe fn annotation_color(hwnd: HWND) -> u32 {
    let parent = GetParent(hwnd);
    let pointer = GetWindowLongPtrW(parent, GWLP_USERDATA) as *const super::Session;
    if pointer.is_null() {
        return 0x00404040;
    }
    (*pointer).editor.borrow().color
}

/// 卡片、文字和细边放在同一张位图里一次贴上，避免先擦白底再补边框。
unsafe fn paint_card(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let window = BeginPaint(hwnd, &mut ps);
    if window.is_null() {
        return;
    }
    let mut client = RECT::default();
    if GetClientRect(hwnd, &mut client) == 0 || client.right < 2 || client.bottom < 2 {
        EndPaint(hwnd, &ps);
        return;
    }
    let width = client.right;
    let height = client.bottom;
    let mem = CreateCompatibleDC(window);
    let bitmap = CreateCompatibleBitmap(window, width, height);
    if mem.is_null() || bitmap.is_null() {
        if !mem.is_null() {
            DeleteDC(mem);
        }
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        EndPaint(hwnd, &ps);
        return;
    }
    let previous_bitmap = SelectObject(mem, bitmap);
    let caret_hidden = HideCaret(hwnd) != 0;

    SelectObject(mem, GetStockObject(DC_PEN));
    SelectObject(mem, GetStockObject(DC_BRUSH));
    SetDCPenColor(mem, PAPER);
    SetDCBrushColor(mem, PAPER);
    Rectangle(mem, 0, 0, width, height);

    let previous = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if previous != 0 && width > INSET * 2 && height > INSET * 2 {
        let clip = CreateRectRgn(INSET, INSET, width - INSET, height - INSET);
        if !clip.is_null() {
            SelectClipRgn(mem, clip);
            DeleteObject(clip);
            CallWindowProcW(
                std::mem::transmute::<isize, WNDPROC>(previous),
                hwnd,
                WM_PRINTCLIENT,
                mem as WPARAM,
                PRF_CLIENT as LPARAM,
            );
            SelectClipRgn(mem, null_mut());
        }
    }

    // 外圈白线把卡片从深色画面上分开，内圈跟文字颜色走，不再用纯黑框。
    SelectObject(mem, GetStockObject(NULL_BRUSH));
    SelectObject(mem, GetStockObject(DC_PEN));
    SetDCPenColor(mem, 0x00ffffff);
    Rectangle(mem, 0, 0, width, height);
    SetDCPenColor(mem, frame_color(annotation_color(hwnd)));
    if width > 3 && height > 3 {
        Rectangle(mem, 1, 1, width - 1, height - 1);
    }

    BitBlt(window, 0, 0, width, height, mem, 0, 0, SRCCOPY);
    if caret_hidden {
        ShowCaret(hwnd);
    }
    SelectObject(mem, previous_bitmap);
    DeleteObject(bitmap);
    DeleteDC(mem);
    EndPaint(hwnd, &ps);
}

unsafe fn present_edit(edit: HWND) {
    if IsWindowVisible(edit) == 0 {
        return;
    }
    RedrawWindow(
        edit,
        null(),
        null_mut(),
        RDW_INVALIDATE | RDW_UPDATENOW | RDW_NOERASE,
    );
}

unsafe fn reveal(parent: HWND, uncovered: Option<RECT>) {
    let Some(rect) = uncovered else {
        return;
    };
    if IsWindow(parent) == 0 {
        return;
    }
    InvalidateRect(parent, &rect, 0);
    UpdateWindow(parent);
}

fn edits_text(message: u32) -> bool {
    matches!(
        message,
        WM_CHAR
            | WM_UNICHAR
            | WM_KEYDOWN
            | WM_PASTE
            | WM_CUT
            | WM_CLEAR
            | WM_UNDO
            | WM_IME_STARTCOMPOSITION
            | WM_IME_COMPOSITION
            | WM_IME_CHAR
            | WM_IME_ENDCOMPOSITION
    )
}

unsafe fn pump(
    parent: HWND,
    edit: HWND,
    area: Area,
    line: &Cell<i32>,
    mut keep_style: impl FnMut(Point) -> bool,
    mut sync_font: impl FnMut() -> bool,
) -> Result<Option<String>, String> {
    let editing = || GetActiveWindow() == parent && GetFocus() == edit && IsWindow(edit) != 0;
    let initial = fit_edit(parent, edit, area, line.get());
    if initial.changed {
        present_edit(edit);
        reveal(parent, initial.uncovered);
    }
    let mut msg = MSG::default();
    while editing() {
        // PeekMessage 也会派发同步消息。等待前再检查焦点，避免控件销毁后仍阻塞。
        if PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) == 0 {
            if !editing() {
                break;
            }
            if WaitMessage() == 0 {
                return Err(format!(
                    "等待文字输入失败：{}",
                    std::io::Error::last_os_error()
                ));
            }
            continue;
        }
        if msg.message == WM_QUIT {
            PostQuitMessage(msg.wParam as i32);
            break;
        }

        // 只拦截普通按键。回车交给多行输入框换行，输入法的 VK_PROCESSKEY 也不截走。
        let edit_key = msg.hwnd == edit && msg.message == WM_KEYDOWN;
        let on_parent = msg.hwnd == parent;
        let on_toolbar = matches!(msg.message, WM_LBUTTONDOWN | WM_MOUSEWHEEL)
            && msg.hwnd != edit
            && !msg.hwnd.is_null()
            && GetWindow(msg.hwnd, GW_OWNER) == parent;
        if msg.message == WM_MOUSEWHEEL && (on_parent || msg.hwnd == edit || on_toolbar) {
            // 统一交给截图窗口累计滚轮；不重建 EDIT，保留输入法和插入点。
            SendMessageW(parent, WM_MOUSEWHEEL, msg.wParam, msg.lParam);
            if editing() && sync_font() {
                let fit = fit_edit(parent, edit, area, line.get());
                SendMessageW(edit, WM_SETREDRAW, 1, 0);
                present_edit(edit);
                reveal(parent, fit.uncovered);
            }
            continue;
        }
        let changed_style = msg.message == WM_LBUTTONDOWN
            && ((on_parent && keep_style(Point::from_mouse(msg.lParam)))
                || (on_toolbar && DispatchMessageW(&msg) == 1));
        if changed_style {
            // 不把点击交给父窗口，否则会抢走输入焦点。颜色和字号已经写进这段文字。
            let resized = sync_font();
            if editing() {
                let fit = fit_edit(parent, edit, area, line.get());
                if resized && IsWindow(edit) != 0 {
                    SendMessageW(edit, WM_SETREDRAW, 1, 0);
                }
                present_edit(edit);
                reveal(parent, fit.uncovered);
            }
            InvalidateRect(parent, null(), 0);
            UpdateWindow(parent);
            continue;
        }
        // 独立工具栏不抢焦点，按下时先提交文字，抬起时再执行完成或切换工具。
        if on_toolbar || (edit_key && msg.wParam == VK_ESCAPE as usize)
            || (on_parent && matches!(msg.message, WM_LBUTTONDOWN | WM_RBUTTONDOWN))
        {
            return Ok(Some(current_text(edit)));
        }

        let text_changed = msg.hwnd == edit && edits_text(msg.message);
        if text_changed {
            SendMessageW(edit, WM_SETREDRAW, 0, 0);
        }
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
        if text_changed && IsWindow(edit) != 0 {
            SendMessageW(edit, WM_SETREDRAW, 1, 0);
        }
        if editing() {
            let fit = fit_edit(parent, edit, area, line.get());
            if text_changed || fit.changed {
                present_edit(edit);
                reveal(parent, fit.uncovered);
            }
        }
        if on_parent && matches!(msg.message, WM_CLOSE | WM_DISPLAYCHANGE | WM_DPICHANGED) {
            break;
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_at_click_when_there_is_room() {
        let area = Area::new(10, 20, 810, 420);
        let rect = layout(Point::new(90, 80), area, 20).unwrap();
        assert_eq!(
            (rect.left, rect.top, rect.width(), rect.height()),
            (82, 72, 36, 36)
        );
    }

    #[test]
    fn moves_inward_at_bottom_right() {
        let area = Area::new(10, 20, 810, 420);
        let rect = layout(Point::new(809, 419), area, 20).unwrap();
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (774, 384, 810, 420)
        );
    }

    #[test]
    fn uses_narrow_selection_without_creating_unusable_controls() {
        let area = Area::new(30, 50, 140, 90);
        let rect = layout(Point::new(120, 80), area, 20).unwrap();
        assert_eq!(
            (rect.left, rect.top, rect.width(), rect.height()),
            (104, 54, 36, 36)
        );
        assert!(rect.top >= area.top && rect.bottom <= area.bottom);
        assert_eq!(layout(Point::new(1, 1), Area::new(0, 0, 4, 5), 20), None);
    }

    #[test]
    fn pinyin_expands_width_without_adding_a_line() {
        unsafe {
            let edit = CreateWindowExW(
                0,
                wide("EDIT").as_ptr(),
                null(),
                WS_POPUP | ES_MULTILINE as u32 | ES_AUTOHSCROLL as u32,
                0,
                0,
                36,
                36,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            assert!(!edit.is_null());
            let pending: Vec<u16> = "zhongwen".encode_utf16().collect();
            let empty = text_box(edit, 20, &[]);
            let composing = text_box(edit, 20, &pending);
            SetWindowTextW(edit, wide("中文").as_ptr());
            let committed = text_box(edit, 20, &[]);
            let continued = text_box(edit, 20, &pending);
            SetWindowTextW(edit, wide("中文\r\n第二行").as_ptr());
            let multiline = text_box(edit, 20, &pending);
            DestroyWindow(edit);

            assert_eq!(empty.0, 20);
            assert!(composing.0 > empty.0 && composing.0 < 200);
            assert!(continued.0 > committed.0);
            assert_eq!(composing.1, empty.1);
            assert_eq!(continued.1, committed.1);
            assert_eq!(multiline.1, 2 * empty.1);
        }
    }

    #[test]
    fn frame_follows_text_color_without_turning_black_or_white() {
        let black = frame_color(0);
        assert_ne!(black, 0);
        assert_ne!(black, 0x00ffffff);
        for shift in [0, 8, 16] {
            let channel = (black >> shift) & 0xff;
            assert!((0x30..=0xB0).contains(&channel), "{black:#x}");
        }
        let white = frame_color(0x00ffffff);
        assert_ne!(white, 0x00ffffff);
        assert_ne!(white, 0);
    }
}
