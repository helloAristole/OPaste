//! 预览和导出共用同一套标注绘制逻辑，坐标始终相对冻屏原图。
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;

use super::{with_saved_dc, Area, Dib, Editor, Mark, Tool};

unsafe fn clipped(dc: HDC, area: Area, draw: impl FnOnce() -> bool) -> bool {
    with_saved_dc(dc, || {
        match IntersectClipRect(dc, area.left, area.top, area.right, area.bottom) {
            RGN_ERROR => false,
            NULLREGION => true,
            _ => draw(),
        }
    })
}

// 仅接收临时创建的笔和字体，先换回原对象再释放，不能用于系统库存对象。
unsafe fn with_owned_object(dc: HDC, object: HGDIOBJ, draw: impl FnOnce() -> bool) -> bool {
    if object.is_null() {
        return false;
    }
    let previous = SelectObject(dc, object);
    if previous.is_null() {
        DeleteObject(object);
        return false;
    }
    let ok = draw();
    let restored = !SelectObject(dc, previous).is_null();
    DeleteObject(object) != 0 && restored && ok
}

pub(super) unsafe fn draw(buffer: &Dib, area: Area, editor: &Editor, source: &Dib) -> bool {
    let dc = buffer.dc;
    if editor.marks.is_empty() && editor.draft.is_none() {
        return true;
    }
    clipped(dc, area, || {
        // 正在输入的文字由输入框自己画，避免和最终文字叠在一起。
        let paint_mark = |mark: &Mark| {
            let paint = || draw_mark(buffer, mark, editor.screen, source);
            // 马赛克始终直接覆盖背景，不允许参与透明混合。
            if mark.tool.has_style() && mark.tool != Tool::Arrow && mark.opacity < 100 {
                draw_translucent(dc, mark, editor.screen, paint)
            } else {
                paint()
            }
        };
        for (index, mark) in editor.marks.iter().enumerate() {
            if editor.editing_text == Some(index) {
                continue;
            }
            if !paint_mark(mark) {
                return false;
            }
        }
        // 移动中的标注已从 marks 暂时移入 draft。
        if let Some(mark) = &editor.draft {
            if !paint_mark(mark) {
                return false;
            }
        }
        true
    })
}

unsafe fn draw_translucent(dc: HDC, mark: &Mark, screen: Area, paint: impl Fn() -> bool) -> bool {
    let mut clip = RECT::default();
    match GetClipBox(dc, &mut clip) {
        RGN_ERROR => return false,
        NULLREGION => return true,
        _ => {}
    }
    let mut bounds = mark.bounds();
    let pad = match mark.tool {
        Tool::Text => {
            bounds.right = screen.right;
            bounds.bottom = bounds.top + mark.weight;
            0
        }
        Tool::Number => mark.number_radius(),
        _ => mark.weight / 2 + 1,
    };
    let left = (bounds.left - pad).max(clip.left);
    let top = (bounds.top - pad).max(clip.top);
    let right = (bounds.right + pad).min(clip.right);
    let bottom = (bounds.bottom + pad).min(clip.bottom);
    if left >= right || top >= bottom {
        return true;
    }

    // 先存下已有图层，整条笔迹画完再混回背景，交叉处不会重复加深。
    // 每块最多 1 MiB，跨块不改变绘图坐标，也不增加常驻全屏缓冲。
    const TILE: i32 = 512;
    let Ok(background) = Dib::new((right - left).min(TILE), (bottom - top).min(TILE)) else {
        return false;
    };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: (((100 - mark.opacity) * 255 + 50) / 100) as u8,
        AlphaFormat: 0,
    };
    for y in (top..bottom).step_by(TILE as usize) {
        for x in (left..right).step_by(TILE as usize) {
            let w = (right - x).min(TILE);
            let h = (bottom - y).min(TILE);
            if BitBlt(background.dc, 0, 0, w, h, dc, x, y, SRCCOPY) == 0
                || !clipped(dc, Area::new(x, y, x + w, y + h), &paint)
                || GdiAlphaBlend(dc, x, y, w, h, background.dc, 0, 0, w, h, blend) == 0
            {
                return false;
            }
        }
    }
    true
}

unsafe fn draw_mosaic(dc: HDC, mark: &Mark, screen: Area, source: &Dib) -> bool {
    let block = mark.weight.clamp(4, 64);
    let radius = (block / 2).max(1);
    let mut area = if mark.path.is_empty() {
        Area::between(mark.start, mark.end)
    } else {
        let mut bounds = mark.bounds();
        bounds.left -= radius;
        bounds.top -= radius;
        bounds.right += radius;
        bounds.bottom += radius;
        bounds
    };
    area.left = area.left.max(screen.left).max(0);
    area.top = area.top.max(screen.top).max(0);
    area.right = area.right.min(screen.right).min(source.width);
    area.bottom = area.bottom.min(screen.bottom).min(source.height);
    if area.width() < 1 || area.height() < 1 {
        return true;
    }
    // 色块对齐整张画面，移动框选范围时格子不会跳动。
    let grid_left = area.left - area.left.rem_euclid(block);
    let grid_top = area.top - area.top.rem_euclid(block);
    let cols = ((area.right - grid_left + block - 1) / block).max(1);
    let rows = ((area.bottom - grid_top + block - 1) / block).max(1);
    let Ok(small) = super::Dib::new(cols, rows) else {
        return false;
    };
    // 每格按原图实际像素求均值。默认缩小模式会把白底上的细黑线扩成整格黑色。
    let pixels = source.pixels();
    let stride = source.width as usize * 4;
    for row in 0..rows {
        let top = grid_top + row * block;
        let bottom = (top + block).min(source.height);
        for col in 0..cols {
            let left = grid_left + col * block;
            let right = (left + block).min(source.width);
            let mut sum = [0u32; 3];
            for y in top..bottom {
                let start = y as usize * stride;
                let line = &pixels[start + left as usize * 4..start + right as usize * 4];
                for pixel in line.chunks_exact(4) {
                    sum[0] += u32::from(pixel[0]);
                    sum[1] += u32::from(pixel[1]);
                    sum[2] += u32::from(pixel[2]);
                }
            }
            let count = ((right - left) * (bottom - top)) as u32;
            let [b, g, r] = sum.map(|value| ((value + count / 2) / count) as u8);
            let offset = (row * cols + col) as usize * 4;
            small
                .bits
                .add(offset)
                .copy_from_nonoverlapping([b, g, r, 255].as_ptr(), 4);
        }
    }
    super::with_saved_dc(dc, || {
        SetStretchBltMode(dc, COLORONCOLOR);
        if mark.path.is_empty() {
            if IntersectClipRect(dc, area.left, area.top, area.right, area.bottom) == RGN_ERROR {
                return false;
            }
        } else {
            if BeginPath(dc) == 0 {
                return false;
            }
            let stamp = |x, y| Ellipse(dc, x - radius, y - radius, x + radius, y + radius) != 0;
            if !stamp(mark.path[0].x, mark.path[0].y) {
                return false;
            }
            // 鼠标消息可能跨过多个色块，沿线补齐圆形笔触。
            for pair in mark.path.windows(2) {
                let from = pair[0];
                let dx = pair[1].x - from.x;
                let dy = pair[1].y - from.y;
                let spacing = radius / 2;
                let steps = (dx.abs().max(dy.abs()) + spacing - 1) / spacing;
                for i in 1..=steps {
                    if !stamp(from.x + dx * i / steps, from.y + dy * i / steps) {
                        return false;
                    }
                }
            }
            // 重叠的圆要用绕数规则合并，交替填充会在交叉处挖空。
            if EndPath(dc) == 0
                || SetPolyFillMode(dc, WINDING) == 0
                || SelectClipPath(dc, RGN_AND) == 0
            {
                return false;
            }
        }
        StretchBlt(
            dc,
            grid_left,
            grid_top,
            cols * block,
            rows * block,
            small.dc,
            0,
            0,
            cols,
            rows,
            SRCCOPY,
        ) != 0
    })
}

unsafe fn draw_mark(buffer: &Dib, mark: &Mark, screen: Area, source: &Dib) -> bool {
    let dc = buffer.dc;
    let area = Area::between(mark.start, mark.end);
    match mark.tool {
        Tool::Select | Tool::Picker => true,
        Tool::Mosaic => draw_mosaic(dc, mark, screen, source),
        Tool::Text | Tool::Number => draw_label(dc, mark, screen),
        Tool::Arrow => draw_arrow(buffer, mark),
        Tool::Pen if mark.path.len() < 2 => {
            let r = mark.weight / 2;
            let p = mark.start;
            if !solid_fill(dc, mark.color) {
                return false;
            }
            if r == 0 {
                return PatBlt(dc, p.x, p.y, 1, 1, PATCOPY) != 0;
            }
            Ellipse(
                dc,
                p.x - r,
                p.y - r,
                p.x - r + mark.weight,
                p.y - r + mark.weight,
            ) != 0
        }
        Tool::Rectangle | Tool::Ellipse | Tool::Pen => {
            if SelectObject(dc, GetStockObject(NULL_BRUSH)).is_null() {
                return false;
            }
            let pen = CreatePen(PS_SOLID, mark.weight, mark.color);
            with_owned_object(dc, pen, || match mark.tool {
                Tool::Rectangle => Rectangle(dc, area.left, area.top, area.right, area.bottom) != 0,
                Tool::Ellipse => Ellipse(dc, area.left, area.top, area.right, area.bottom) != 0,
                _ => Polyline(dc, mark.path.as_ptr(), mark.path.len() as i32) != 0,
            })
        }
    }
}

unsafe fn solid_fill(dc: HDC, color: u32) -> bool {
    !SelectObject(dc, GetStockObject(NULL_PEN)).is_null()
        && !SelectObject(dc, GetStockObject(DC_BRUSH)).is_null()
        && SetDCBrushColor(dc, color) != CLR_INVALID
}

unsafe fn draw_arrow(buffer: &Dib, mark: &Mark) -> bool {
    let (a, b) = (mark.start, mark.end);
    let dx = f64::from(b.x - a.x);
    let dy = f64::from(b.y - a.y);
    let length = dx.hypot(dy);
    if length == 0.0 {
        return true;
    }
    // 沿箭身和垂直方向定位顶点，短箭头等比缩短箭头尖部，保留两侧内凹。
    let (ux, uy) = (dx / length, dy / length);
    // 奇数线宽对齐像素中心，偶数线宽对齐像素边界；斜线保留亚像素坐标。
    let offset = f64::from(mark.weight % 2) * 0.5;
    let point = |back: f64, side: f64| {
        (
            f64::from(b.x) + offset - ux * back - uy * side,
            f64::from(b.y) + offset - uy * back + ux * side,
        )
    };
    let half = f64::from(mark.weight) / 2.0;
    let head = (8.0 + 6.0 * half).min(length * 0.65);
    let wing = (head * 0.48).max(half + 1.0);
    let points = [
        point(length, -half),
        point(head * 0.74, -half),
        point(head, -wing),
        point(-1.0, 0.0),
        point(head, wing),
        point(head * 0.74, half),
        point(length, half),
    ];
    // 合成缓冲的裁剪区是选区与本次重绘矩形的交集。
    let mut clip = RECT::default();
    match GetClipBox(buffer.dc, &mut clip) {
        NULLREGION => return true,
        SIMPLEREGION => {}
        _ => return false,
    }
    let mut left = buffer.width;
    let mut right = 0;
    let mut top = buffer.height;
    let mut bottom = 0;
    for (x, y) in points {
        left = left.min(x.floor() as i32);
        right = right.max(x.ceil() as i32);
        top = top.min(y.floor() as i32);
        bottom = bottom.max(y.ceil() as i32);
    }
    left = left.max(clip.left).max(0);
    right = right.min(clip.right).min(buffer.width);
    top = top.max(clip.top).max(0);
    bottom = bottom.min(clip.bottom).min(buffer.height);
    if left >= right || top >= bottom {
        return true;
    }
    if GdiFlush() == 0 {
        return false;
    }

    // COLORREF 低字节是红，DIB 内存的第一个字节是蓝。
    let [red, green, blue, _] = mark.color.to_le_bytes();
    let ink = [blue, green, red];
    let width = (right - left) as usize;
    let mut coverage = vec![0.0_f64; width];
    let mut hits = Vec::with_capacity(points.len());
    const ROWS: i32 = 8;
    for y in top..bottom {
        // 每行取八条水平采样线，按实际相交长度累加面积，浅斜线也不会漏边。
        let mut first = width;
        let mut last = 0;
        for sub in 0..ROWS {
            let scan = f64::from(y) + (f64::from(sub) + 0.5) / f64::from(ROWS);
            hits.clear();
            let (mut x0, mut y0) = points[points.len() - 1];
            for (x1, y1) in points {
                if (y0 > scan) != (y1 > scan) {
                    hits.push(x0 + (x1 - x0) * (scan - y0) / (y1 - y0));
                }
                (x0, y0) = (x1, y1);
            }
            hits.sort_unstable_by(f64::total_cmp);
            for pair in hits.chunks_exact(2) {
                let start = pair[0].max(f64::from(left));
                let end = pair[1].min(f64::from(right));
                if start >= end {
                    continue;
                }
                let from = start.floor() as i32;
                let to = end.ceil() as i32;
                first = first.min((from - left) as usize);
                last = last.max((to - left) as usize);
                for x in from..to {
                    coverage[(x - left) as usize] +=
                        end.min(f64::from(x + 1)) - start.max(f64::from(x));
                }
            }
        }
        if first >= last {
            continue;
        }
        // 只写合成缓冲的当前行，借用期间不调用 GDI。透明度和覆盖率只混合一次。
        let offset = (y as usize * buffer.width as usize + left as usize + first) * 4;
        let row = std::slice::from_raw_parts_mut(buffer.bits.add(offset), (last - first) * 4);
        for (pixel, area) in row.chunks_exact_mut(4).zip(&mut coverage[first..last]) {
            let alpha = (*area * f64::from(mark.opacity) / (100.0 * f64::from(ROWS))).min(1.0);
            *area = 0.0;
            if alpha == 1.0 {
                pixel[..3].copy_from_slice(&ink);
            } else {
                for channel in 0..3 {
                    let bg = f64::from(pixel[channel]);
                    pixel[channel] = (bg + (f64::from(ink[channel]) - bg) * alpha).round() as u8;
                }
            }
        }
    }
    true
}

unsafe fn draw_label(dc: HDC, mark: &Mark, screen: Area) -> bool {
    let p = mark.start;
    let mut size = mark.weight;
    let mut rect = RECT {
        left: p.x,
        top: p.y,
        right: screen.right,
        bottom: p.y + size,
    };
    let mut color = mark.color;
    let mut flags = DT_NOPREFIX | DT_TOP;
    if mark.tool == Tool::Text {
        rect.bottom = screen.bottom;
    } else {
        flags |= DT_SINGLELINE | DT_VCENTER;
    }
    let mut weight = FW_MEDIUM;
    if mark.tool == Tool::Number {
        let r = mark.number_radius();
        rect = RECT {
            left: p.x - r,
            top: p.y - r,
            right: p.x + r + 1,
            bottom: p.y + r + 1,
        };
        if !solid_fill(dc, mark.color)
            || Ellipse(dc, rect.left, rect.top, rect.right, rect.bottom) == 0
        {
            return false;
        }
        // COLORREF 的低字节是红色，浅色圆底用深色数字。
        let [red, green, blue, _] = color.to_le_bytes();
        let brightness = 299 * u32::from(red) + 587 * u32::from(green) + 114 * u32::from(blue);
        color = if brightness > 150_000 {
            0x181818
        } else {
            0xffffff
        };
        size = size.min(3 * r / mark.text.len().max(1) as i32).max(1);
        flags = DT_SINGLELINE | DT_NOPREFIX | DT_VCENTER | DT_CENTER;
        weight = FW_BOLD;
    }
    if RectVisible(dc, &rect) == 0 {
        return true;
    }
    let mut text = Vec::new();
    if text.try_reserve_exact(mark.text.len()).is_err() {
        return false;
    }
    text.extend(mark.text.encode_utf16());
    let font = CreateFontW(
        -size,
        0,
        0,
        0,
        weight as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        0,
        0,
        ANTIALIASED_QUALITY as u32,
        0,
        windows_sys::w!("Microsoft YaHei UI"),
    );
    with_owned_object(dc, font, || {
        SetBkMode(dc, TRANSPARENT as i32) != 0
            && SetTextColor(dc, color) != CLR_INVALID
            && DrawTextW(dc, text.as_ptr(), text.len() as i32, &mut rect, flags) != 0
    })
}
