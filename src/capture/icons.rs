//! 图标只用几何路径。每次截图复用一张小型 4 倍采样位图，生成普通和高亮两套像素。
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Graphics::Gdi::*;

use super::{accent, center, ink, tint, Action, Area, Tool, BUTTONS, EDIT_TOOLS, WHITE};

const SCALE: i32 = 4;

pub(super) struct Icons {
    size: i32,
    editing: bool,
    buttons: &'static [(&'static str, Action)],
    pixels: Vec<u32>,
}

fn bitmap_info(size: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    }
}

impl Icons {
    pub(super) fn new(size: i32, editing: bool) -> Self {
        let buttons = if editing { EDIT_TOOLS } else { BUTTONS };
        let mut icons = Self {
            size,
            editing,
            buttons,
            pixels: Vec::new(),
        };
        let len = size as usize * size as usize * 2 * buttons.len();
        if icons.pixels.try_reserve_exact(len).is_err() {
            return icons;
        }
        let side = size * SCALE;
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return icons;
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(
                dc,
                &bitmap_info(side),
                DIB_RGB_COLORS,
                &mut bits,
                null_mut(),
                0,
            );
            let pen = CreatePen(PS_SOLID, (side * 2 + 12) / 24, WHITE);
            if !bitmap.is_null()
                && !bits.is_null()
                && !pen.is_null()
                && !SelectObject(dc, bitmap).is_null()
                && !SelectObject(dc, pen).is_null()
            {
                SelectObject(dc, GetStockObject(NULL_BRUSH));
                for &(_, action) in buttons {
                    if PatBlt(dc, 0, 0, side, side, BLACKNESS) == 0 {
                        break;
                    }
                    draw(dc, action, 0, 0, side, WHITE, editing);
                    if GdiFlush() == 0 {
                        break;
                    }
                    // GDI 完成写入后才借用像素；下一次清屏前借用已结束。
                    let mask =
                        std::slice::from_raw_parts(bits.cast::<u32>(), (side * side) as usize);
                    icons.downsample(mask, action);
                }
            }
            // 临时 DC 自己持有选入的位图和画笔，先释放 DC 再删除对象。
            DeleteDC(dc);
            if !pen.is_null() {
                DeleteObject(pen);
            }
            if !bitmap.is_null() {
                DeleteObject(bitmap);
            }
        }
        icons
    }

    fn downsample(&mut self, mask: &[u32], action: Action) {
        let width = self.size as usize;
        let scale = SCALE as usize;
        let stride = width * scale;
        let ink = if action == Action::Copy { accent() } else { ink() };
        for (fg, bg) in [(ink, WHITE), (accent(), tint())] {
            // 4×4 的黑白采样只有 17 个覆盖率，预先换算成 32 位 DIB 的 BGR 字节序。
            let mut shades = [0u32; 17];
            for (coverage, shade) in shades.iter_mut().enumerate() {
                let n = coverage as u32;
                for channel in [0, 8, 16] {
                    let a = (fg >> channel) & 255;
                    let b = (bg >> channel) & 255;
                    *shade |= ((a * n + b * (16 - n) + 8) / 16) << (16 - channel);
                }
            }
            for y in 0..width {
                for x in 0..width {
                    let mut coverage = 0;
                    for dy in 0..scale {
                        let start = (y * scale + dy) * stride + x * scale;
                        for &pixel in &mask[start..start + scale] {
                            coverage += (pixel & 1) as usize;
                        }
                    }
                    self.pixels.push(shades[coverage]);
                }
            }
        }
    }

    pub(super) unsafe fn paint(&self, dc: HDC, index: usize, button: Area, highlight: bool) {
        let size = self.size.min((button.width() - 4).max(1));
        let c = center(button);
        let (x, y) = (c.x - size / 2, c.y - size / 2);
        let len = (self.size * self.size) as usize;
        let offset = (index * 2 + usize::from(highlight)) * len;
        if let Some(pixels) = self.pixels.get(offset..offset + len) {
            if size != self.size {
                SetStretchBltMode(dc, HALFTONE);
                SetBrushOrgEx(dc, 0, 0, null_mut());
            }
            if StretchDIBits(
                dc,
                x,
                y,
                size,
                size,
                0,
                0,
                self.size,
                self.size,
                pixels.as_ptr().cast(),
                &bitmap_info(self.size),
                DIB_RGB_COLORS,
                SRCCOPY,
            ) > 0
            {
                return;
            }
        }
        // 内存不足时仍然保留可辨识的原始路径。
        let saved = SaveDC(dc);
        if saved != 0 {
            SelectObject(dc, GetStockObject(DC_PEN));
            SelectObject(dc, GetStockObject(NULL_BRUSH));
            let color = if highlight { accent() } else { ink() };
            SetDCPenColor(dc, color);
            draw(dc, self.buttons[index].1, x, y, size, color, self.editing);
            RestoreDC(dc, saved);
        }
    }
}

// 所有路径共用 24 × 24 网格，保留两侧留白，让相邻图标的笔画和视觉重心一致。
unsafe fn draw(dc: HDC, action: Action, left: i32, top: i32, size: i32, color: u32, editing: bool) {
    let x = |v: i32| left + (v * size + 12) / 24;
    let y = |v: i32| top + (v * size + 12) / 24;
    let point = |(u, v)| POINT { x: x(u), y: y(v) };
    let line = |path: &[(i32, i32)]| {
        let mut buffer = [POINT::default(); 12];
        let points = &mut buffer[..path.len()];
        for (out, &p) in points.iter_mut().zip(path) {
            *out = point(p);
        }
        Polyline(dc, points.as_ptr(), points.len() as i32);
    };
    match action {
        Action::Tool(Tool::Select) => {
            line(&[(4, 3), (20, 11), (13, 13), (11, 20), (4, 3)]);
            line(&[(13, 13), (20, 20)]);
        }
        Action::Tool(Tool::Rectangle) => {
            RoundRect(dc, x(2), y(4), x(22), y(20), size / 7, size / 7);
        }
        Action::Tool(Tool::Ellipse) => {
            Ellipse(dc, x(2), y(3), x(22), y(21));
        }
        Action::Tool(Tool::Arrow) => {
            line(&[(4, 20), (20, 4)]);
            line(&[(9, 4), (20, 4), (20, 15)]);
        }
        Action::Tool(Tool::Pen) => {
            line(&[
                (3, 21),
                (4, 15),
                (16, 3),
                (18, 3),
                (21, 6),
                (21, 8),
                (9, 20),
                (3, 21),
            ]);
            line(&[(13, 6), (18, 11)]);
        }
        Action::Tool(Tool::Text) => {
            line(&[(4, 8), (4, 4), (20, 4), (20, 8)]);
            line(&[(12, 4), (12, 20)]);
            line(&[(8, 20), (16, 20)]);
        }
        Action::Tool(Tool::Number) => {
            Ellipse(dc, x(2), y(2), x(22), y(22));
            line(&[(10, 10), (13, 8), (13, 16)]);
        }
        Action::Tool(Tool::Mosaic) => {
            SetDCBrushColor(dc, color);
            for row in 0..4 {
                for col in 0..4 {
                    if (row + col) % 2 == 0 {
                        let (u, v) = (4 + col * 4, 4 + row * 4);
                        let tile = super::rect(Area::new(x(u), y(v), x(u + 4), y(v + 4)));
                        FillRect(dc, &tile, GetStockObject(DC_BRUSH));
                    }
                }
            }
            Rectangle(dc, x(4), y(4), x(20), y(20));
        }
        Action::Undo | Action::Redo => {
            let mirror = |u| if action == Action::Redo { 24 - u } else { u };
            line(&[(mirror(9), 4), (mirror(3), 10), (mirror(9), 16)]);
            let curve = [(3, 10), (15, 10), (20, 8), (21, 19)].map(|(u, v)| point((mirror(u), v)));
            PolyBezier(dc, curve.as_ptr(), 4);
        }
        Action::Tool(Tool::Picker) => {
            line(&[(10, 9), (4, 15), (3, 21), (9, 20), (15, 14)]);
            line(&[(8, 7), (17, 16)]);
            line(&[(12, 10), (18, 3), (21, 6), (14, 12)]);
        }
        Action::Long => {
            line(&[(4, 8), (4, 2), (20, 2), (20, 8)]);
            line(&[(4, 16), (4, 22), (20, 22), (20, 16)]);
            line(&[(12, 6), (12, 17)]);
            line(&[(8, 13), (12, 17), (16, 13)]);
        }
        Action::Ocr => {
            for (u, dx) in [(2, 5), (22, -5)] {
                for (v, dy) in [(3, 5), (21, -5)] {
                    line(&[(u + dx, v), (u, v), (u, v + dy)]);
                }
            }
            line(&[(7, 17), (12, 6), (17, 17)]);
            line(&[(9, 14), (15, 14)]);
        }
        Action::Stick => {
            line(&[(13, 2), (22, 11)]);
            line(&[(14, 3), (8, 9), (4, 9), (15, 20), (15, 16), (21, 10)]);
            line(&[(9, 15), (3, 21)]);
        }
        Action::Save => {
            line(&[(3, 3), (16, 3), (21, 8), (21, 21), (3, 21), (3, 3)]);
            line(&[(8, 3), (8, 9), (15, 9), (15, 3)]);
            line(&[(7, 21), (7, 14), (17, 14), (17, 21)]);
        }
        Action::Cancel => {
            line(&[(5, 5), (19, 19)]);
            line(&[(19, 5), (5, 19)]);
        }
        Action::Copy if editing => line(&[(3, 12), (9, 18), (21, 5)]),
        Action::Copy => {
            line(&[(9, 9), (20, 9), (20, 20), (9, 20), (9, 9)]);
            line(&[(5, 15), (4, 15), (4, 4), (15, 4), (15, 5)]);
        }
        _ => {}
    }
}
