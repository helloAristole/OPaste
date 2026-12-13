//! 仅在鼠标停留在图片卡片时显示，不获取焦点，也不拦截下方窗口的输入。
use super::*;
use opaste::Bitmap;

pub(super) struct Preview {
    hwnd: HWND,
    // 窗口过程借用画布的 DC，先销毁窗口再释放画布。
    _surface: paint::Surface,
}

impl Drop for Preview {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

fn placement(panel: RECT, work: RECT, cursor: POINT, image: &Bitmap, dpi: i32) -> (RECT, i32) {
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
    (fit(work, x, cursor.y - height / 2, width, height), padding)
}

impl Preview {
    pub(super) fn show(owner: HWND, cursor: POINT, image: &Bitmap) -> Result<Self, String> {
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
            let (r, padding) = placement(panel, info.rcWork, cursor, image, dpi);
            let width = r.right - r.left;
            let height = r.bottom - r.top;
            let surface = paint::Surface::preview(image, width, height, padding)?;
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
                WS_EX_TOPMOST
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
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
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, surface.dc as isize);
            let preview = Self {
                hwnd,
                _surface: surface,
            };
            if SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0 {
                return Err("无法显示图片预览".into());
            }
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            UpdateWindow(hwnd);
            Ok(preview)
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_ERASEBKGND => 1,
        WM_CLOSE => 0,
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let src = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as HDC;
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
            let (r, pad) = placement(panel, work, cursor, &image, 144);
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
