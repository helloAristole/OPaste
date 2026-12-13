use super::editor::{Area, Editor, Tool};
use super::frame::Frame;
use opaste::wide;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;

const CELLS: i32 = 17;

pub(crate) fn lens_bounds(editor: &Editor, dpi: i32) -> Option<RECT> {
    if editor.hidden
        || (editor.tool != Tool::Picker
            && (editor.tool != Tool::Select
                || (editor.selection().is_some() && !editor.dragging())))
    {
        return None;
    }
    let cell = (7 * dpi / 96).max(4);
    let width = CELLS * cell + 4;
    let height = width + 26 * dpi / 96;
    let gap = 18 * dpi / 96;
    let screen = editor.monitor_for(Area::between(editor.cursor, editor.cursor));
    if width > screen.width() || height > screen.height() {
        return None;
    }
    let place = |cursor: i32, size: i32, extent: i32| {
        if cursor + size + gap <= extent {
            cursor + gap
        } else {
            (cursor - gap - size).max(0)
        }
    };
    let x = screen.left + place(editor.cursor.x - screen.left, width, screen.width());
    let y = screen.top + place(editor.cursor.y - screen.top, height, screen.height());
    Some(RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    })
}

pub(super) unsafe fn paint(dc: HDC, editor: &Editor, frame: &Frame, dpi: i32) {
    let Some(rect) = lens_bounds(editor, dpi) else {
        return;
    };
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let brush = GetStockObject(DC_BRUSH);
    SetDCBrushColor(dc, 0x002d241e);
    FillRect(dc, &rect, brush);
    let cell = (rect.right - rect.left - 4) / CELLS;
    let x = rect.left + 2;
    let y = rect.top + 2;
    let p = editor.cursor;
    // 靠近显示器边缘时裁掉越界格子，准星始终对准原图鼠标像素。
    let sx = p.x - CELLS / 2;
    let sy = p.y - CELLS / 2;
    let left = sx.max(0);
    let top = sy.max(0);
    let width = (sx + CELLS).min(editor.screen.right) - left;
    let height = (sy + CELLS).min(editor.screen.bottom) - top;
    SetStretchBltMode(dc, COLORONCOLOR);
    StretchBlt(
        dc,
        x + (left - sx) * cell,
        y + (top - sy) * cell,
        width * cell,
        height * cell,
        frame.source_dc(),
        left,
        top,
        width,
        height,
        SRCCOPY,
    );
    let center = CELLS / 2 * cell;
    let mut focus = RECT {
        left: x + center,
        top: y + center,
        right: x + center + cell,
        bottom: y + center + cell,
    };
    let mx = focus.left + cell / 2;
    let my = focus.top + cell / 2;
    SetDCBrushColor(dc, 0x00ffb316);
    for r in [
        RECT {
            left: x,
            top: my,
            right: focus.left,
            bottom: my + 1,
        },
        RECT {
            left: focus.right,
            top: my,
            right: x + CELLS * cell,
            bottom: my + 1,
        },
        RECT {
            left: mx,
            top: y,
            right: mx + 1,
            bottom: focus.top,
        },
        RECT {
            left: mx,
            top: focus.bottom,
            right: mx + 1,
            bottom: y + CELLS * cell,
        },
    ] {
        FillRect(dc, &r, brush);
    }
    FrameRect(dc, &focus, GetStockObject(BLACK_BRUSH));
    InflateRect(&mut focus, 1, 1);
    FrameRect(dc, &focus, GetStockObject(WHITE_BRUSH));
    let mut label = RECT {
        top: y + CELLS * cell,
        ..rect
    };
    SetBkMode(dc, TRANSPARENT as i32);
    SelectObject(dc, GetStockObject(DEFAULT_GUI_FONT));
    SetTextColor(dc, 0xffffff);
    DrawTextW(
        dc,
        wide(&frame.color(p)).as_ptr(),
        -1,
        &mut label,
        DT_SINGLELINE | DT_CENTER | DT_VCENTER,
    );
    RestoreDC(dc, saved);
}
