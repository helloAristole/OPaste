use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::editor::{Area, Point};

const MAX_DEPTH: usize = 16;
const MAX_SIBLINGS: usize = 1024;
const MAX_CONTROLS: usize = 2048;

pub(crate) struct Snap {
    windows: Vec<Window>,
}

struct Window {
    area: Area,
    children: Vec<Window>,
}

impl Snap {
    /// 冻屏显示前采集一次，只保留按前后顺序排列的矩形。
    pub(super) fn empty() -> Self {
        Self { windows: Vec::new() }
    }

    pub fn collect(origin: Point, screen: Area) -> Self {
        let mut controls_left = MAX_CONTROLS;
        let windows = collect_windows(null_mut(), origin, screen, 0, &mut controls_left);
        Self { windows }
    }

    /// `level` 从窗口外框向内数：0 是窗口本身，增大后进入子控件。
    pub fn at(&self, point: Point, level: usize, windows_only: bool) -> Option<Area> {
        let mut current = self.windows.iter().find(|w| w.area.contains(point))?;
        if windows_only {
            return Some(current.area);
        }

        // 每层只进入最前面的命中分支，忽略与父级同尺寸的包装控件。
        let mut path = [current.area; MAX_DEPTH + 1];
        let mut depth = 0;
        while let Some(child) = current.children.iter().find(|w| w.area.contains(point)) {
            if child.area != current.area {
                depth += 1;
                path[depth] = child.area;
            }
            current = child;
        }
        Some(path[level.min(depth)])
    }
}

/// 向上滚靠近窗口外框，向下滚进入更小的子控件。
pub(crate) fn next_level(level: usize, steps: i32) -> usize {
    (level as i32 - steps).clamp(0, MAX_DEPTH as i32) as usize
}

fn collect_windows(
    parent: HWND,
    origin: Point,
    bounds: Area,
    depth: usize,
    controls_left: &mut usize,
) -> Vec<Window> {
    let mut windows: Vec<Window> = Vec::new();
    let mut next = unsafe { GetTopWindow(parent) };
    // 枚举期间窗口可能重排或销毁，限制访问次数而非仅限制有效矩形数。
    for _ in 0..MAX_SIBLINGS {
        if next.is_null() || (depth > 0 && *controls_left == 0) {
            break;
        }
        if depth > 0 {
            *controls_left -= 1;
        }
        let hwnd = next;
        next = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
        let Some(rect) = window_rect(hwnd, depth == 0) else {
            continue;
        };
        let Some(area) = clipped(rect, origin, bounds) else {
            continue;
        };
        if windows.iter().any(|front| {
            front.area.left <= area.left
                && front.area.top <= area.top
                && front.area.right >= area.right
                && front.area.bottom >= area.bottom
        }) {
            continue;
        }

        let mut children = Vec::new();
        if depth < MAX_DEPTH && *controls_left > 0 {
            children = collect_windows(hwnd, origin, area, depth + 1, controls_left);
        }
        windows.push(Window { area, children });
    }
    windows
}

fn window_rect(hwnd: HWND, top_level: bool) -> Option<RECT> {
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return None;
        }
        let mut rect = RECT::default();
        if top_level {
            let mut class = [0u8; 64];
            let len = GetClassNameA(hwnd, class.as_mut_ptr(), class.len() as i32);
            if ignored_top_level(&class[..len as usize]) {
                return None;
            }
            // 点击穿透和完全透明的浮层没有可截取的窗口边框。
            let exstyle = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if exstyle & WS_EX_TRANSPARENT != 0 {
                return None;
            }
            if exstyle & WS_EX_LAYERED != 0 {
                let mut alpha = 255u8;
                let mut flags = 0u32;
                if GetLayeredWindowAttributes(hwnd, null_mut(), &mut alpha, &mut flags) != 0
                    && flags & LWA_ALPHA != 0
                    && alpha == 0
                {
                    return None;
                }
            }
            let mut cloaked = 0u32;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                (&mut cloaked as *mut u32).cast(),
                size_of::<u32>() as u32,
            ) == 0
                && cloaked != 0
            {
                return None;
            }
            // DWM 排除了不可见的调整大小边框；不支持时回退到普通窗口矩形。
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                (&mut rect as *mut RECT).cast(),
                size_of::<RECT>() as u32,
            ) == 0
            {
                return Some(rect);
            }
        }
        (GetWindowRect(hwnd, &mut rect) != 0).then_some(rect)
    }
}

fn ignored_top_level(class: &[u8]) -> bool {
    matches!(
        class,
        b"Progman"
            | b"WorkerW"
            | b"#32769"
            | b"SysShadow"
            | b"OPaste.Capture.Overlay"
            | b"EdgeUiInputTopWndClass"
            | b"EdgeUiInputWndClass"
            | b"DummyDWMListenerWindow"
    )
}

fn clipped(rect: RECT, origin: Point, bounds: Area) -> Option<Area> {
    let area = Area::new(
        rect.left.saturating_sub(origin.x).max(bounds.left),
        rect.top.saturating_sub(origin.y).max(bounds.top),
        rect.right.saturating_sub(origin.x).min(bounds.right),
        rect.bottom.saturating_sub(origin.y).min(bounds.bottom),
    );
    (area.left < area.right && area.top < area.bottom).then_some(area)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(area: Area, children: Vec<Window>) -> Window {
        Window { area, children }
    }

    #[test]
    fn front_window_blocks_controls_behind_it() {
        let front = Area::new(0, 0, 50, 50);
        let back = Area::new(0, 0, 100, 100);
        let button = Area::new(40, 40, 60, 60);
        let snap = Snap {
            windows: vec![
                window(front, vec![]),
                window(back, vec![window(button, vec![])]),
            ],
        };

        assert_eq!(snap.at(Point::new(40, 40), 0, false), Some(front));
        assert_eq!(snap.at(Point::new(50, 50), 0, false), Some(back));
        assert_eq!(snap.at(Point::new(50, 50), 1, false), Some(button));
        assert_eq!(snap.at(Point::new(100, 50), 0, false), None);
    }

    #[test]
    fn levels_follow_visible_ancestors_and_skip_identical_bounds() {
        let root = Area::new(0, 0, 100, 100);
        let pane = Area::new(10, 10, 90, 90);
        let button = Area::new(20, 20, 60, 60);
        let behind = Area::new(25, 25, 35, 35);
        let wrapper = window(pane, vec![window(button, vec![])]);
        let panel = window(pane, vec![wrapper, window(behind, vec![])]);
        let snap = Snap {
            windows: vec![window(root, vec![panel])],
        };
        let point = Point::new(30, 30);

        assert_eq!(snap.at(point, 0, false), Some(root));
        assert_eq!(snap.at(point, 1, false), Some(pane));
        assert_eq!(snap.at(point, 2, false), Some(button));
        assert_eq!(snap.at(point, usize::MAX, false), Some(button));
        assert_eq!(snap.at(point, 0, true), Some(root));
    }

    #[test]
    fn wheel_up_returns_toward_the_window_frame() {
        assert_eq!(next_level(0, 1), 0);
        assert_eq!(next_level(0, -1), 1);
        assert_eq!(next_level(2, 1), 1);
        assert_eq!(next_level(MAX_DEPTH, -3), MAX_DEPTH);
    }

    #[test]
    fn negative_origin_is_applied_before_clipping_to_screen_and_parent() {
        let origin = Point::new(-200, -100);
        let screen = Area::new(0, 0, 200, 100);
        let rect = RECT {
            left: -220,
            top: -80,
            right: -20,
            bottom: 20,
        };
        let parent = Area::new(10, 10, 100, 90);
        assert_eq!(
            clipped(rect, origin, screen),
            Some(Area::new(0, 20, 180, 100))
        );
        assert_eq!(
            clipped(rect, origin, parent),
            Some(Area::new(10, 20, 100, 90))
        );
        assert_eq!(clipped(rect, origin, Area::new(180, 0, 200, 100)), None);
        assert_eq!(clipped(RECT::default(), origin, screen), None);
    }
}
