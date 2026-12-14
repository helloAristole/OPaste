//! 只在贴图外侧绘制四条窄边，避免为大截图再分配一张全尺寸透明位图。
use super::*;

#[derive(Default)]
pub(super) struct Glow {
    edges: Cell<[HWND; 4]>,
    rendered: Cell<Option<(Size, i32, i32)>>,
}

impl Glow {
    pub(super) unsafe fn attach(&self, owner: HWND) {
        let mut edges = [null_mut(); 4];
        // 附属窗口由贴图窗口一并销毁，不抢焦点，也不挡住周围应用的点击。
        for edge in &mut edges {
            *edge = CreateWindowExW(
                EX_STYLE | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                owner,
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            if edge.is_null() {
                for hwnd in edges {
                    if !hwnd.is_null() {
                        DestroyWindow(hwnd);
                    }
                }
                return;
            }
        }
        self.edges.set(edges);
    }

    pub(super) unsafe fn sync(&self, owner: HWND, opacity: i32) {
        let edges = self.edges.get();
        if edges[0].is_null() {
            return;
        }
        let mut area = RECT::default();
        if IsWindowVisible(owner) == 0 || GetWindowRect(owner, &mut area) == 0 {
            for hwnd in edges {
                ShowWindow(hwnd, SW_HIDE);
            }
            return;
        }
        let dpi = GetDpiForWindow(owner) as i32;
        let radius = ((12 * dpi + 48) / 96).clamp(8, 64);
        let width = area.right - area.left;
        let height = area.bottom - area.top;
        let key = ((width, height), radius, opacity);
        let redraw = self.rendered.get() != Some(key);
        let strips = [
            (
                area.left - radius,
                area.top - radius,
                width + 2 * radius,
                radius,
            ),
            (area.left - radius, area.bottom, width + 2 * radius, radius),
            (area.left - radius, area.top, radius, height),
            (area.right, area.top, radius, height),
        ];
        for (hwnd, (x, y, w, h)) in edges.into_iter().zip(strips) {
            // 拖动时复用系统保存的图层，仅更新位置。
            if redraw
                && !render(
                    hwnd,
                    area,
                    POINT { x, y },
                    SIZE { cx: w, cy: h },
                    radius,
                    opacity,
                )
            {
                self.rendered.set(None);
                for edge in edges {
                    ShowWindow(edge, SW_HIDE);
                }
                return;
            }
            SetWindowPos(
                hwnd,
                null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        self.rendered.set(Some(key));
    }
}

fn pixel(area: RECT, x: i32, y: i32, radius: i32) -> u32 {
    let dx = (area.left - x).max(x - area.right + 1).max(0);
    let dy = (area.top - y).max(y - area.bottom + 1).max(0);
    let distance = ((dx * dx + dy * dy) as f32).sqrt();
    if distance == 0.0 || distance >= radius as f32 {
        return 0;
    }
    // 紧贴原图的一圈实线保证浅底对比度，外围平滑衰减，四角按径向距离过渡。
    let line = ((radius + 6) / 12) as f32;
    let alpha = if distance <= line {
        240u32
    } else {
        let fade = (radius as f32 - distance) / (radius as f32 - line);
        (135.0 * fade * fade).round() as u32
    };
    // 分层窗口使用预乘 BGRA。
    (alpha << 24) | ((65 * alpha / 255) << 16) | ((145 * alpha / 255) << 8) | alpha
}

unsafe fn render(
    hwnd: HWND,
    area: RECT,
    origin: POINT,
    size: SIZE,
    radius: i32,
    opacity: i32,
) -> bool {
    if size.cx <= 0 || size.cy <= 0 {
        return false;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size.cx,
            biHeight: -size.cy,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let dc = CreateCompatibleDC(null_mut());
    if dc.is_null() {
        return false;
    }
    let mut bits = null_mut();
    let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    let mut ok = false;
    if !bitmap.is_null() && !bits.is_null() && !SelectObject(dc, bitmap).is_null() {
        let pixels =
            std::slice::from_raw_parts_mut(bits.cast::<u32>(), size.cx as usize * size.cy as usize);
        for (y, row) in pixels.chunks_exact_mut(size.cx as usize).enumerate() {
            for (x, value) in row.iter_mut().enumerate() {
                *value = pixel(area, origin.x + x as i32, origin.y + y as i32, radius);
            }
        }
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: (opacity * 255 / 100) as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        ok = UpdateLayeredWindow(
            hwnd,
            null_mut(),
            &origin,
            &size,
            dc,
            &POINT::default(),
            0,
            &blend,
            ULW_ALPHA,
        ) != 0;
    }
    DeleteDC(dc);
    if !bitmap.is_null() {
        DeleteObject(bitmap);
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_glow_accepts_alpha_pixels_and_closes_with_owner() {
        unsafe {
            let owner = CreateWindowExW(
                EX_STYLE,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                120,
                80,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            assert!(!owner.is_null());
            let glow = Glow::default();
            glow.attach(owner);
            let edges = glow.edges.get();
            let area = RECT {
                left: 0,
                top: 0,
                right: 120,
                bottom: 80,
            };
            for edge in edges {
                assert!(!edge.is_null());
                assert_eq!(GetWindow(edge, GW_OWNER), owner);
                assert_ne!(
                    GetWindowLongW(edge, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT,
                    0
                );
                assert!(render(
                    edge,
                    area,
                    POINT { x: -12, y: 0 },
                    SIZE { cx: 12, cy: 80 },
                    12,
                    70
                ));
                assert_eq!(IsWindowVisible(edge), 0);
            }
            DestroyWindow(owner);
            for edge in edges {
                assert_eq!(IsWindow(edge), 0);
            }
        }
    }

    #[test]
    fn glow_fades_outside_all_four_edges_and_leaves_image_untouched() {
        let area = RECT {
            left: -100,
            top: 50,
            right: -20,
            bottom: 80,
        };
        for radius in [12, 18, 24] {
            let sample = |x, y| pixel(area, x, y, radius);
            assert_eq!(sample(-100, 50), 0);
            assert_eq!(sample(-21, 79), 0);
            let edge = sample(-101, 60);
            assert_eq!(edge >> 24, 240);
            assert_eq!(edge, sample(-20, 60));
            assert_eq!(edge, sample(-50, 49));
            assert_eq!(edge, sample(-50, 80));
            assert!(edge > sample(-104, 60));
            assert!(sample(-104, 60) > sample(-104, 46));
            assert_eq!(sample(-100 - radius, 60), 0);
        }
    }
}
