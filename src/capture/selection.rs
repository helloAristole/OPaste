use super::{Area, Editor, Point, Tool};

impl Area {
    fn clipped(self, screen: Area) -> Option<Self> {
        let area = Self::new(
            self.left.max(screen.left),
            self.top.max(screen.top),
            self.right.min(screen.right),
            self.bottom.min(screen.bottom),
        );
        (area.left < area.right && area.top < area.bottom).then_some(area)
    }

    // 鼠标与键盘共用同一套边界约束：移动保持大小，缩放固定对边，至少留一个像素。
    fn adjusted(mut self, edges: (i32, i32), delta: Point, screen: Area) -> Self {
        if edges == (0, 0) {
            let dx = delta
                .x
                .clamp(screen.left - self.left, screen.right - self.right);
            let dy = delta
                .y
                .clamp(screen.top - self.top, screen.bottom - self.bottom);
            return Self::new(
                self.left + dx,
                self.top + dy,
                self.right + dx,
                self.bottom + dy,
            );
        }
        if edges.0 < 0 {
            self.left = (self.left + delta.x).clamp(screen.left, self.right - 1);
        } else if edges.0 > 0 {
            self.right = (self.right + delta.x).clamp(self.left + 1, screen.right);
        }
        if edges.1 < 0 {
            self.top = (self.top + delta.y).clamp(screen.top, self.bottom - 1);
        } else if edges.1 > 0 {
            self.bottom = (self.bottom + delta.y).clamp(self.top + 1, screen.bottom);
        }
        self
    }
}

impl Editor {
    /// 以重叠面积最大的实体屏幕为准，避免浮层落在虚拟桌面空洞中。
    pub fn monitor_for(&self, area: Area) -> Area {
        self.monitors
            .iter()
            .copied()
            .max_by_key(|monitor| monitor.clipped(area).map_or(0, |r| r.width() * r.height()))
            .unwrap_or(self.screen)
    }

    pub fn dragging(&self) -> bool {
        let Some(mark) = self.draft.as_ref() else {
            return false;
        };
        // 点在已有文字上、还没真正拖走时，下面的颜色和字号要留着。
        if mark.tool == Tool::Text {
            return self
                .moving
                .as_ref()
                .is_some_and(|moving| moving.offset.x.abs() > 3 || moving.offset.y.abs() > 3);
        }
        self.selected.is_none() || mark.tool != Tool::Select || mark.start != mark.end
    }

    pub fn visible_area(&self) -> Option<Area> {
        // 按下时保持高亮不变，真正发生拖动后再切到自由框选。
        self.pressed_hover
            .or_else(|| self.selection())
            .or_else(|| self.hover?.clipped(self.screen))
    }

    pub fn select_area(&mut self, area: Area) {
        let Some(area) = area.clipped(self.screen) else {
            return;
        };
        self.cancel_drag();
        self.selected = Some(area);
        self.tool = Tool::Select;
        self.active = None;
        self.hover = None;
    }

    pub fn selection(&self) -> Option<Area> {
        let Some(mark) = self.draft.as_ref().filter(|m| m.tool == Tool::Select) else {
            return self.selected;
        };
        // 始终从按下时的选区计算，拖出屏幕后再拖回不会累积偏差。
        if let Some(area) = self.selected {
            let edges = self.hit(mark.start);
            if edges != (0, 0) || area.contains(mark.start) {
                let delta = mark.end.relative_to(mark.start);
                return Some(area.adjusted(edges, delta, self.screen));
            }
            // 选区外误点不重选；真正拖动才开始新框。
            if mark.start == mark.end {
                return Some(area);
            }
        }
        Some(Area::between(mark.start, self.screen.clamp(mark.end)))
    }

    /// 两轴独立命中，角点同时命中两条边。小选区中心仍可拖动。
    pub fn hit(&self, point: Point) -> (i32, i32) {
        const RADIUS: i32 = 5;
        fn edge(p: i32, first: i32, last: i32) -> i32 {
            if first == last && p == first {
                return 0;
            }
            let radius = RADIUS.min((last - first) / 3);
            if p <= first + radius {
                return -1;
            }
            if p >= last - radius {
                return 1;
            }
            0
        }
        let Some(a) = self.selected else {
            return (0, 0);
        };
        if !(a.left - RADIUS..a.right + RADIUS).contains(&point.x)
            || !(a.top - RADIUS..a.bottom + RADIUS).contains(&point.y)
        {
            return (0, 0);
        }
        (
            edge(point.x, a.left, a.right - 1),
            edge(point.y, a.top, a.bottom - 1),
        )
    }

    pub fn nudge(&mut self, dx: i32, dy: i32, ctrl: bool, shift: bool) {
        let Some(area) = self.selected else { return };
        if self.draft.is_some() {
            return;
        }
        let (x, y) = (dx.signum(), dy.signum());
        let edges = if ctrl || shift { (x, y) } else { (0, 0) };
        let delta = if shift {
            Point::new(-x, -y)
        } else {
            Point::new(x, y)
        };
        self.selected = Some(area.adjusted(edges, delta, self.screen));
    }
}
