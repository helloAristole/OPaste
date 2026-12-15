use std::ptr::null_mut;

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
    let width = CELLS * cell + 8;
    let info = (72 * dpi + 48) / 96;
    let height = CELLS * cell + 8 + info;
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

pub(super) unsafe fn paint(dc: HDC, editor: &Editor, frame: &Frame, dpi: i32, font: HFONT) {
    let Some(rect) = lens_bounds(editor, dpi) else {
        return;
    };
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let brush = GetStockObject(DC_BRUSH);
    let radius = (12 * dpi / 96).max(8);
    let clip = CreateRoundRectRgn(
        rect.left,
        rect.top,
        rect.right + 1,
        rect.bottom + 1,
        radius,
        radius,
    );
    if !clip.is_null() {
        SelectClipRgn(dc, clip);
        DeleteObject(clip);
    }
    SetDCBrushColor(dc, 0x00222222);
    FillRect(dc, &rect, brush);
    let cell = (rect.right - rect.left - 8) / CELLS;
    let x = rect.left + 4;
    let y = rect.top + 4;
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
    SetDCBrushColor(dc, 0x00f0961e);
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
    FrameRect(dc, &focus, brush);
    SelectClipRgn(dc, null_mut());
    let (red, green, blue) = frame.channels(p);
    let screen_x = frame.origin.x + p.x;
    let screen_y = frame.origin.y + p.y;
    let rows = [
        ("坐标", format!("{screen_x}, {screen_y}")),
        ("HEX", format!("{red:02X}{green:02X}{blue:02X}")),
        ("RGB", format!("{red}, {green}, {blue}")),
    ];
    let info_top = y + CELLS * cell + (6 * dpi / 96).max(4);
    let row_height = (rect.bottom - info_top - (4 * dpi / 96).max(2)) / 3;
    // 借用本次截图的工具栏字体，由工具栏统一释放。
    if !font.is_null() {
        SelectObject(dc, font);
    }
    SetBkMode(dc, TRANSPARENT as i32);
    for (index, (label, value)) in rows.iter().enumerate() {
        let top = info_top + index as i32 * row_height;
        let mut name = RECT {
            left: rect.left + (10 * dpi / 96).max(8),
            top,
            right: rect.left + (rect.right - rect.left) * 2 / 5,
            bottom: top + row_height,
        };
        let mut number = RECT {
            left: name.right,
            top,
            right: rect.right - (10 * dpi / 96).max(8),
            bottom: top + row_height,
        };
        SetTextColor(dc, 0x00b0b0b0);
        DrawTextW(
            dc,
            wide(label).as_ptr(),
            -1,
            &mut name,
            DT_SINGLELINE | DT_LEFT | DT_VCENTER | DT_NOPREFIX,
        );
        SetTextColor(dc, 0x00ffffff);
        DrawTextW(
            dc,
            wide(value).as_ptr(),
            -1,
            &mut number,
            DT_SINGLELINE | DT_RIGHT | DT_VCENTER | DT_NOPREFIX,
        );
    }
    RestoreDC(dc, saved);
}
