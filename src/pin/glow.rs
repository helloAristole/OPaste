//! 只在贴图外侧绘制四条窄边，避免为大截图再分配一张全尺寸透明位图。
use super::*;

#[derive(Default)]
pub(super) struct Glow {
    edges: Cell<[HWND; 4]>,
    rendered: Cell<Option<(Size, i32, i32, u8)>>,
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

    pub(super) unsafe fn sync(&self, owner: HWND, opacity: i32, edge: u8) {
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
        let radius = ((14 * dpi + 48) / 96).clamp(8, 64);
        let width = area.right - area.left;
        let height = area.bottom - area.top;
        let key = ((width, height), radius, opacity, edge);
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
                    edge,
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

/// 只看贴图最外一圈的明暗。浅图用淡阴影，深图用很轻的亮边，避免一圈固定的浓色。
pub(super) fn edge_luminance(width: u32, height: u32, pixels: &[u8]) -> u8 {
    let width = width as usize;
    let height = height as usize;
    if width == 0 || height == 0 || pixels.len() < width * height * 4 {
        return 128;
    }
    let mut sum = 0u64;
    let mut count = 0u64;
    let add = |sum: &mut u64, count: &mut u64, offset: usize| {
        let blue = pixels[offset] as u64;
        let green = pixels[offset + 1] as u64;
        let red = pixels[offset + 2] as u64;
        *sum += red * 30 + green * 59 + blue * 11;
        *count += 100;
    };
    let step = 4.max(width / 256).max(height / 256);
    for x in (0..width).step_by(step) {
        add(&mut sum, &mut count, x * 4);
        add(&mut sum, &mut count, ((height - 1) * width + x) * 4);
    }
    for y in (0..height).step_by(step) {
        add(&mut sum, &mut count, y * width * 4);
        add(&mut sum, &mut count, (y * width + width - 1) * 4);
    }
    if count == 0 {
        return 128;
    }
    (sum / count) as u8
}

fn pixel(area: RECT, x: i32, y: i32, radius: i32, edge: u8) -> u32 {
    let dx = (area.left - x).max(x - area.right + 1).max(0);
    let dy = (area.top - y).max(y - area.bottom + 1).max(0);
    let distance = ((dx * dx + dy * dy) as f32).sqrt();
    if distance == 0.0 || distance >= radius as f32 {
        return 0;
    }
    // 贴边从轻开始，向外平滑消失，不再画一条近乎不透明的色线。
    let remain = 1.0 - distance / radius as f32;
    let falloff = remain * remain * (3.0 - 2.0 * remain);
    let tone = u32::from(edge);
    let peak = 32 + tone * 20 / 255;
    let channel = |ink: u32, paper: u32| paper - (paper - ink) * tone / 255;
    let alpha = (peak as f32 * falloff).round() as u32;
    let premul = |value: u32| value * alpha / 255;
    // 分层窗口使用预乘 BGRA。深色贴图偏白，浅色贴图偏淡墨。
    (alpha << 24)
        | (premul(channel(18, 244)) << 16)
        | (premul(channel(22, 244)) << 8)
        | premul(channel(28, 244))
}

unsafe fn render(
    hwnd: HWND,
    area: RECT,
    origin: POINT,
    size: SIZE,
    radius: i32,
    opacity: i32,
    edge: u8,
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
                *value = pixel(area, origin.x + x as i32, origin.y + y as i32, radius, edge);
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
                    70,
                    180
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
            let sample = |x, y| pixel(area, x, y, radius, 210);
            assert_eq!(sample(-100, 50), 0);
            assert_eq!(sample(-21, 79), 0);
            let edge = sample(-101, 60);
            let alpha = edge >> 24;
            assert!((24..80).contains(&alpha), "{alpha}");
            assert_eq!(edge, sample(-20, 60));
            assert_eq!(edge, sample(-50, 49));
            assert_eq!(edge, sample(-50, 80));
            assert!(edge > sample(-104, 60));
            assert!(sample(-104, 60) > sample(-104, 46));
            assert_eq!(sample(-100 - radius, 60), 0);
            let on_dark = pixel(area, -101, 60, radius, 16);
            assert!((on_dark & 0xff) > (edge & 0xff));
        }
    }

    #[test]
    fn edge_luminance_reads_the_border() {
        assert!(edge_luminance(2, 2, &[255, 255, 255, 255].repeat(4)) > 200);
        assert!(edge_luminance(2, 2, &[0, 0, 0, 255].repeat(4)) < 20);
    }
}
