use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};

use opaste::wide;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::EM_SETLIMITTEXT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::editor::{Action, Area, Editor, Point};

const TEXT_LIMIT: usize = 500;

fn layout(point: Point, area: Area, size: i32) -> Option<Area> {
    if !area.contains(point) || area.width() < 48 || area.height() < size + 6 {
        return None;
    }
    // 小字号也保留可操作的输入框；靠近右边缘时向左移。
    let cell = size.max(12);
    let left = point.x.min(area.right - (cell * 10).min(area.width()));
    let width = (area.right - left).min(cell * 20);
    let height = area.height().min(cell * 3 / 2 + 8);
    let top = point.y.min(area.bottom - height);
    Some(Area::new(left, top, left + width, top + height))
}

pub(crate) fn input(
    parent: HWND,
    point: Point,
    area: Area,
    editor: &RefCell<Editor>,
) -> Result<Option<(Point, String)>, String> {
    // 创建、派发消息和销毁控件时，都可能同步重入。
    thread_local! { static ACTIVE: Cell<bool> = const { Cell::new(false) }; }
    if ACTIVE.replace(true) {
        return Ok(None);
    }
    let result = unsafe { open(parent, point, area, editor) };
    ACTIVE.set(false);
    result
}

unsafe fn open(
    parent: HWND,
    point: Point,
    area: Area,
    editor: &RefCell<Editor>,
) -> Result<Option<(Point, String)>, String> {
    let mut size = editor.borrow().size();
    let Some(mut rect) = layout(point, area, size) else {
        return Ok(None);
    };
    if IsWindow(parent) == 0 || GetActiveWindow() != parent {
        return Ok(None);
    }
    let edit = CreateWindowExW(
        0,
        wide("EDIT").as_ptr(),
        null(),
        WS_CHILD | WS_VISIBLE | WS_BORDER | ES_AUTOHSCROLL as u32,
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
    if GetActiveWindow() == parent && IsWindow(edit) != 0 {
        SetFocus(edit);
    }
    let result = pump(parent, edit, || {
        let new_size = editor.borrow().size();
        if size == new_size {
            return;
        }
        // 输入框放不下新字号时保留原设置，避免提交后文字与输入位置不一致。
        let Some(new_rect) = layout(point, area, new_size) else {
            editor.borrow_mut().apply(Action::Weight(size));
            return;
        };
        let new_font = create_font(new_size);
        if new_font.is_null() {
            editor.borrow_mut().apply(Action::Weight(size));
            return;
        }
        SendMessageW(edit, WM_SETFONT, new_font as usize, 1);
        if !font.is_null() {
            DeleteObject(font);
        }
        font = new_font;
        size = new_size;
        if SetWindowPos(
            edit,
            null_mut(),
            new_rect.left,
            new_rect.top,
            new_rect.width(),
            new_rect.height(),
            SWP_NOZORDER | SWP_NOACTIVATE,
        ) != 0
        {
            rect = new_rect;
        }
    });

    // 父窗口可能已被其它消息销毁或失活，不能抢回其它窗口的焦点。
    if IsWindow(edit) != 0 {
        DestroyWindow(edit);
    }
    if !font.is_null() {
        DeleteObject(font);
    }
    if GetActiveWindow() == parent && IsWindow(parent) != 0 && GetFocus().is_null() {
        SetFocus(parent);
    }
    // 右下角输入框会向内避让，提交后也必须使用同一位置。
    let anchor = Point::new(rect.left, rect.top);
    Ok(result?.map(|text| (anchor, text)))
}

unsafe fn pump(
    parent: HWND,
    edit: HWND,
    mut sync_font: impl FnMut(),
) -> Result<Option<String>, String> {
    let editing = || GetActiveWindow() == parent && GetFocus() == edit && IsWindow(edit) != 0;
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

        // 只拦截普通按键，输入法处理的 VK_PROCESSKEY 和组合消息交给原生 EDIT。
        let edit_key = msg.hwnd == edit && msg.message == WM_KEYDOWN;
        let on_parent = msg.hwnd == parent;
        if msg.message == WM_MOUSEWHEEL && (on_parent || msg.hwnd == edit) {
            // 统一交给截图窗口累计滚轮；不重建 EDIT，保留输入法和插入点。
            SendMessageW(parent, WM_MOUSEWHEEL, msg.wParam, msg.lParam);
            if editing() {
                sync_font();
            }
            continue;
        }
        if (edit_key && msg.wParam == VK_ESCAPE as usize)
            || (on_parent && msg.message == WM_RBUTTONDOWN)
        {
            break;
        }
        if (edit_key && msg.wParam == VK_RETURN as usize)
            || (on_parent && msg.message == WM_LBUTTONDOWN)
        {
            if !editing() {
                break;
            }
            let mut buffer = [0; TEXT_LIMIT + 1];
            let len = GetWindowTextW(edit, buffer.as_mut_ptr(), buffer.len() as i32);
            let text = String::from_utf16_lossy(&buffer[..len as usize]);
            return Ok((!text.trim().is_empty()).then_some(text));
        }

        TranslateMessage(&msg);
        DispatchMessageW(&msg);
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
        assert_eq!((rect.left, rect.top), (90, 80));
        assert!(rect.width() >= 300 && rect.height() >= 30);
    }

    #[test]
    fn moves_inward_at_bottom_right() {
        let area = Area::new(10, 20, 810, 420);
        let rect = layout(Point::new(809, 419), area, 20).unwrap();
        assert_eq!((rect.right, rect.bottom), (810, 420));
        assert!(rect.width() >= 200 && rect.height() >= 30);
    }

    #[test]
    fn uses_narrow_selection_without_creating_unusable_controls() {
        let area = Area::new(30, 50, 140, 90);
        let rect = layout(Point::new(120, 80), area, 20).unwrap();
        assert_eq!((rect.left, rect.right), (30, 140));
        assert!(rect.top >= area.top && rect.bottom <= area.bottom);
        assert_eq!(layout(Point::new(1, 1), Area::new(0, 0, 4, 5), 20), None);
    }
}
