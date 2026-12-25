use opaste::Bitmap;
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::WHEEL_DELTA;

#[path = "selection.rs"]
mod selection;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    pub fn from_mouse(lparam: isize) -> Self {
        // 捕获鼠标后，拖到窗口外的坐标可能为负。
        Self::new(lparam as i16 as i32, (lparam >> 16) as i16 as i32)
    }

    pub fn relative_to(self, origin: Self) -> Self {
        Self::new(self.x - origin.x, self.y - origin.y)
    }

    pub fn color(self, pixels: &[u8], stride: usize) -> String {
        let offset = (self.y as usize * stride + self.x as usize) * 4;
        let [b, g, r] = [pixels[offset], pixels[offset + 1], pixels[offset + 2]];
        format!("#{r:02X}{g:02X}{b:02X}")
    }

    pub fn channels(self, pixels: &[u8], stride: usize) -> (u8, u8, u8) {
        let offset = (self.y as usize * stride + self.x as usize) * 4;
        let [b, g, r] = [pixels[offset], pixels[offset + 1], pixels[offset + 2]];
        (r, g, b)
    }

    /// COLORREF：低字节是红。和上面的十六进制字符串是同一次取样。
    pub fn color_ref(self, pixels: &[u8], stride: usize) -> u32 {
        let offset = (self.y as usize * stride + self.x as usize) * 4;
        let [b, g, r] = [pixels[offset], pixels[offset + 1], pixels[offset + 2]];
        u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
    }
}

/// 与 Win32 RECT 一致：左上包含，右下不包含。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Area {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Area {
    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn between(a: Point, b: Point) -> Self {
        Self::new(
            a.x.min(b.x),
            a.y.min(b.y),
            a.x.max(b.x) + 1,
            a.y.max(b.y) + 1,
        )
    }

    pub fn width(self) -> i32 {
        self.right - self.left
    }

    pub fn height(self) -> i32 {
        self.bottom - self.top
    }

    pub fn clamp(self, p: Point) -> Point {
        Point::new(
            p.x.clamp(self.left, self.right - 1),
            p.y.clamp(self.top, self.bottom - 1),
        )
    }

    pub fn contains(self, p: Point) -> bool {
        (self.left..self.right).contains(&p.x) && (self.top..self.bottom).contains(&p.y)
    }

    pub fn crop(self, source: &[u8], stride: usize) -> Result<Bitmap, String> {
        let row_bytes = self.width() as usize * 4;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(row_bytes * self.height() as usize)
            .map_err(|_| "内存不足，无法导出选区")?;
        for y in self.top..self.bottom {
            let start = (y as usize * stride + self.left as usize) * 4;
            pixels.extend_from_slice(&source[start..start + row_bytes]);
        }
        // GDI 的 32 位 BI_RGB 不保证保留 Alpha。
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        Ok(Bitmap {
            width: self.width() as u32,
            height: self.height() as u32,
            pixels,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    Select,
    Rectangle,
    Ellipse,
    Arrow,
    Pen,
    Mosaic,
    Text,
    Number,
    Picker,
}

impl Tool {
    pub fn has_style(self) -> bool {
        matches!(
            self,
            Self::Rectangle | Self::Ellipse | Self::Arrow | Self::Pen | Self::Text | Self::Number
        )
    }

    // 原有三个按钮仍对应原来的线宽、文字和序号字号，滚轮则直接按像素微调。
    pub fn preset(self, weight: i32) -> i32 {
        match self {
            Self::Text => 14 + weight * 2,
            Self::Number => 12 + weight,
            _ => weight,
        }
    }

    /// 线宽到 50 已经很粗。文字要能做成标题，单独放到 400。
    pub fn max_px(self) -> i32 {
        match self {
            Self::Text => 400,
            _ => 50,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Tool(Tool),
    Undo,
    Redo,
    Color(u32),
    Weight(i32),
    Full,
    Copy,
    Save,
    Long,
    Stick,
    Ocr,
    Pick,
    Cancel,
    ToggleBar,
    /// 马赛克色块边长，单位是屏幕像素。
    MosaicBlock(i32),
    /// `true` 为涂抹，`false` 为框选。
    MosaicBrush(bool),
}

pub(crate) fn shortcut(key: u16, ctrl: bool) -> Option<Action> {
    Some(match key {
        VK_ESCAPE => Action::Cancel,
        VK_A if ctrl => Action::Full,
        VK_S if ctrl => Action::Save,
        VK_Y if ctrl => Action::Redo,
        VK_T if ctrl => Action::Stick,
        VK_F => Action::Full,
        VK_S => Action::Tool(Tool::Select),
        VK_R => Action::Tool(Tool::Rectangle),
        VK_E => Action::Tool(Tool::Ellipse),
        VK_T => Action::Tool(Tool::Text),
        VK_N => Action::Tool(Tool::Number),
        VK_A => Action::Tool(Tool::Arrow),
        VK_B => Action::Tool(Tool::Pen),
        VK_M => Action::Tool(Tool::Mosaic),
        VK_Z => Action::Undo,
        VK_RETURN | VK_C => Action::Copy,
        VK_P => Action::Stick,
        VK_O => Action::Ocr,
        VK_L => Action::Long,
        VK_I => Action::Pick,
        VK_TAB | VK_SPACE => Action::ToggleBar,
        _ => return None,
    })
}

pub(crate) fn shift_shortcut(key: u16) -> Option<Action> {
    Some(Action::Tool(match key {
        VK_1 => Tool::Rectangle,
        VK_3 => Tool::Arrow,
        VK_4 => Tool::Number,
        VK_5 => Tool::Pen,
        VK_7 => Tool::Mosaic,
        VK_8 => Tool::Text,
        _ => return None,
    }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Style {
    color: u32,
    weight: i32,
    opacity: i32,
}

pub(crate) struct Mark {
    pub tool: Tool,
    pub start: Point,
    pub end: Point,
    pub path: Vec<POINT>,
    pub color: u32,
    pub weight: i32,
    pub opacity: i32,
    pub text: String,
}

impl Mark {
    fn style(&self) -> Style {
        Style {
            color: self.color,
            weight: self.weight,
            opacity: self.opacity,
        }
    }

    fn set_style(&mut self, style: Style) {
        self.color = style.color;
        self.weight = style.weight;
        self.opacity = style.opacity;
    }

    pub fn bounds(&self) -> Area {
        if self.tool == Tool::Text {
            let size = self.weight.max(1);
            // Microsoft YaHei UI 在 -size 字高下实际行高约 1.33 倍。
            let line_height = ((size * 4 + 2) / 3).max(size);
            let mut width = size;
            let mut lines = 0;
            for line in self.text.split('\n') {
                lines += 1;
                let mut line_width = 0;
                for c in line.chars() {
                    line_width += if c.is_ascii() {
                        (size * 3 + 3) / 5
                    } else {
                        size
                    };
                }
                width = width.max(line_width);
            }
            return Area::new(
                self.start.x,
                self.start.y,
                self.start.x + width,
                self.start.y + line_height * lines.max(1),
            );
        }
        let mut bounds = Area::between(self.start, self.end);
        for p in &self.path {
            bounds.left = bounds.left.min(p.x);
            bounds.top = bounds.top.min(p.y);
            bounds.right = bounds.right.max(p.x + 1);
            bounds.bottom = bounds.bottom.max(p.y + 1);
        }
        bounds
    }

    pub fn number_radius(&self) -> i32 {
        (self.weight - 3).max((self.weight * 3 + 3) / 4)
    }

    fn translate(&mut self, delta: Point) {
        self.start.x += delta.x;
        self.start.y += delta.y;
        self.end.x += delta.x;
        self.end.y += delta.y;
        for p in &mut self.path {
            p.x += delta.x;
            p.y += delta.y;
        }
    }

    fn hit(&self, p: Point) -> bool {
        let a = Area::between(self.start, self.end);
        let margin = 3 + self.weight / 2;
        let near_segment = |x: i32, y: i32, to_x: i32, to_y: i32| {
            let (dx, dy) = ((to_x - x) as f64, (to_y - y) as f64);
            let (px, py) = ((p.x - x) as f64, (p.y - y) as f64);
            let t = ((px * dx + py * dy) / (dx * dx + dy * dy).max(1.0)).clamp(0.0, 1.0);
            (px - dx * t).hypot(py - dy * t) <= margin as f64
        };
        match self.tool {
            Tool::Pen if self.path.len() > 1 => self
                .path
                .windows(2)
                .any(|pair| near_segment(pair[0].x, pair[0].y, pair[1].x, pair[1].y)),
            Tool::Pen | Tool::Arrow => {
                near_segment(self.start.x, self.start.y, self.end.x, self.end.y)
            }
            Tool::Mosaic if !self.path.is_empty() => {
                self.path
                    .windows(2)
                    .any(|pair| near_segment(pair[0].x, pair[0].y, pair[1].x, pair[1].y))
                    || self.path.len() == 1
                        && near_segment(
                            self.path[0].x,
                            self.path[0].y,
                            self.path[0].x,
                            self.path[0].y,
                        )
            }
            Tool::Mosaic => a.contains(p),
            Tool::Rectangle => {
                let x = (a.left - p.x).max(p.x - (a.right - 1));
                let y = (a.top - p.y).max(p.y - (a.bottom - 1));
                x.max(y).abs() <= margin
            }
            Tool::Ellipse => {
                let rx = (a.width() - 1) as f64 / 2.0;
                let ry = (a.height() - 1) as f64 / 2.0;
                let x = (p.x - a.left) as f64 - rx;
                let y = (p.y - a.top) as f64 - ry;
                let inside = |r: f64| (x / (rx + r)).hypot(y / (ry + r)) <= 1.0;
                let r = margin as f64;
                inside(r) && (rx <= r || ry <= r || !inside(-r))
            }
            Tool::Number => {
                let d = p.relative_to(self.start);
                (d.x as f64).hypot(d.y as f64) <= self.number_radius() as f64
            }
            Tool::Text => {
                // 四周留少量点击缓冲，悬停或拖动文字时更容易命中。
                let b = self.bounds();
                (b.left - 4..b.right + 4).contains(&p.x) && (b.top - 4..b.bottom + 4).contains(&p.y)
            }
            Tool::Select | Tool::Picker => false,
        }
    }
}

// 历史只存反向操作，移动和改样式不复制整段笔迹。
enum Edit {
    Insert(usize, Mark),
    Remove(usize),
    Change(usize, Point, Style),
    /// 改箭头两端。保存修改前的起点、终点和样式。
    Reshape(usize, Point, Point, Style),
    /// 一次撤销同时回退连续的样式调整和标注本身。
    Group(Vec<Edit>),
    /// 改一段已提交文字，保存修改前的内容。
    Retext(usize, String),
}

impl Edit {
    fn apply(self, marks: &mut Vec<Mark>) -> Self {
        match self {
            Self::Insert(index, mark) => {
                marks.insert(index, mark);
                Self::Remove(index)
            }
            Self::Remove(index) => Self::Insert(index, marks.remove(index)),
            Self::Change(index, delta, style) => {
                let mark = &mut marks[index];
                let previous = Self::Change(index, Point::new(-delta.x, -delta.y), mark.style());
                if delta != Point::new(0, 0) {
                    mark.translate(delta);
                }
                mark.set_style(style);
                previous
            }
            Self::Reshape(index, start, end, style) => {
                let mark = &mut marks[index];
                let previous = Self::Reshape(index, mark.start, mark.end, mark.style());
                mark.start = start;
                mark.end = end;
                mark.set_style(style);
                previous
            }
            Self::Group(edits) => {
                let mut inverse = Vec::with_capacity(edits.len());
                for edit in edits {
                    inverse.push(edit.apply(marks));
                }
                inverse.reverse();
                Self::Group(inverse)
            }
            Self::Retext(index, text) => {
                Self::Retext(index, std::mem::replace(&mut marks[index].text, text))
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Grip {
    /// 整支平移。
    Move,
    /// 拖箭头尖，改变方向和长短。
    Head,
    /// 拖箭头尾。
    Tail,
    /// 拖框的边或角。两个分量分别是左右、上下：-1 近边，1 远边，0 表示该轴不动。
    Resize(i32, i32),
}

struct Moving {
    index: usize,
    anchor: Point,
    bounds: Area,
    offset: Point,
    style: Style,
    grip: Grip,
    origin_start: Point,
    origin_end: Point,
}

// 每种操作单独累计高精度滚轮的余量；单条消息也可能跨过多格。
#[derive(Default)]
struct Wheel {
    level: i32,
    size: i32,
    opacity: i32,
}

fn wheel_steps(remainder: &mut i32, delta: i16) -> i32 {
    let total = *remainder + i32::from(delta);
    *remainder = total % WHEEL_DELTA as i32;
    total / WHEEL_DELTA as i32
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickNotice {
    pub point: Point,
    pub text: String,
    pub ok: bool,
}

/// 选区调整只改变裁剪范围，已提交的标注始终使用冻屏坐标。
pub(crate) struct Editor {
    pub screen: Area,
    pub monitors: Vec<Area>,
    pub cursor: Point,
    pub tool: Tool,
    pub marks: Vec<Mark>,
    pub draft: Option<Mark>,
    pub hidden: bool,
    pub result: Option<Action>,
    /// 取色点。窗口继续留着，由截图循环把颜色写入剪贴板。
    pub sample: Option<Point>,
    /// 最近一次取色的结果，画在取样点旁边，直到退出取色。
    pub pick_notice: Option<PickNotice>,
    pub ocr_request: bool,
    pub hover: Option<Area>,
    pub color: u32,
    pub weight: i32,
    pub opacity: i32,
    pub(crate) mosaic_block: i32,
    pub(crate) mosaic_brush: bool,
    pub(super) arrow_size: i32,
    pub(super) editing_text: Option<usize>,
    pub(super) text_size: i32,
    number_size: i32,
    wheel: Wheel,
    shift: bool,
    freehand: Option<Vec<POINT>>,
    selected: Option<Area>,
    pressed_hover: Option<Area>,
    active: Option<usize>,
    /// 贴图编辑时，完成会把标注画回原图，不再当作一次新的屏幕截图。
    pub(crate) editing: bool,
    moving: Option<Moving>,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
}

impl Editor {
    pub(super) fn retarget(&mut self, width: i32, height: i32) {
        self.screen = Area::new(0, 0, width, height);
        self.selected = Some(self.screen);
        self.result = Some(Action::Copy);
    }

    pub fn new(width: i32, height: i32) -> Self {
        Self {
            screen: Area::new(0, 0, width, height),
            monitors: Vec::new(),
            cursor: Point::new(0, 0),
            tool: Tool::Select,
            marks: Vec::new(),
            draft: None,
            hidden: false,
            result: None,
            sample: None,
            pick_notice: None,
            ocr_request: false,
            hover: None,
            color: 0x004643ff,
            weight: 3,
            opacity: 100,
            mosaic_block: 12,
            mosaic_brush: false,
            arrow_size: 3,
            editing_text: None,
            text_size: Tool::Text.preset(3),
            number_size: Tool::Number.preset(3),
            wheel: Wheel::default(),
            shift: false,
            freehand: None,
            selected: None,
            pressed_hover: None,
            active: None,
            editing: false,
            moving: None,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    fn clear_marks(&mut self) {
        self.active = None;
        self.editing_text = None;
        self.marks.clear();
        self.undo.clear();
        self.redo.clear();
    }

    fn commit(&mut self, edit: Edit) {
        self.undo.push(edit.apply(&mut self.marks));
        self.redo.clear();
    }

    pub fn delete_selected(&mut self) {
        if self.draft.is_some() {
            return;
        }
        if let Some(index) = self.active.take() {
            self.commit(Edit::Remove(index));
        }
    }

    /// 取色时先回到截图，不关掉冻屏。
    pub fn leave_picker(&mut self) -> bool {
        if self.tool != Tool::Picker {
            return false;
        }
        self.tool = if self.editing { Tool::Arrow } else { Tool::Select };
        self.sample = None;
        self.pick_notice = None;
        true
    }

    pub fn back(&mut self) {
        if self.draft.is_some() {
            self.cancel_drag();
        } else if self.editing {
            if !self.leave_picker() {
                self.apply(Action::Cancel);
            }
        } else if self.tool != Tool::Select {
            self.apply(Action::Tool(Tool::Select));
        } else if self.selected.take().is_some() {
            self.clear_marks();
        } else {
            self.apply(Action::Cancel);
        }
    }

    pub fn size(&self) -> i32 {
        self.size_for(self.tool)
    }

    /// 文字卡片上下各留 8 像素。选区更矮时，字号停在还能完整放下的一档。
    fn size_limit(&self) -> i32 {
        let mut limit = self.tool.max_px();
        if self.tool == Tool::Text {
            if let Some(area) = self.selection() {
                limit = limit.min((area.height() - 16).max(1));
            }
        }
        limit
    }

    fn size_for(&self, tool: Tool) -> i32 {
        match tool {
            Tool::Arrow => self.arrow_size,
            Tool::Mosaic => self.mosaic_block,
            Tool::Text => self.text_size,
            Tool::Number => self.number_size,
            _ => self.weight,
        }
    }

    fn style(&self) -> Style {
        Style {
            color: self.color,
            weight: self.size(),
            opacity: self.opacity,
        }
    }

    fn remember_style(&mut self, style: Style) {
        self.color = style.color;
        self.opacity = style.opacity;
        match self.tool {
            Tool::Arrow => self.arrow_size = style.weight,
            Tool::Mosaic => self.mosaic_block = style.weight,
            Tool::Text => self.text_size = style.weight,
            Tool::Number => self.number_size = style.weight,
            _ => self.weight = style.weight,
        }
    }

    fn change_style(&mut self, style: Style) {
        if let Some(draft) = &mut self.draft {
            // 草稿随本次绘制或移动一起提交，取消时也一起还原。
            draft.set_style(style);
            return;
        }
        self.remember_style(style);
        let Some(index) = self.active else {
            return;
        };
        if self.marks[index].style() == style {
            return;
        }
        // 连续滚轮只保留调整前的样式。撤销一次回到调整前，再撤销才删除标注。
        if let Some(Edit::Change(previous, delta, _)) = self.undo.last() {
            if *previous == index && *delta == Point::new(0, 0) {
                self.marks[index].set_style(style);
                self.redo.clear();
                return;
            }
        }
        self.commit(Edit::Change(index, Point::new(0, 0), style));
    }

    fn mark_outline(&self, mark: &Mark) -> Option<Area> {
        if !(mark.tool.has_style() || mark.tool == Tool::Mosaic) {
            return None;
        }
        let pad = match mark.tool {
            Tool::Mosaic => mark.weight + 4,
            Tool::Arrow => 12 + mark.weight * 4,
            Tool::Number => mark.number_radius() + 4,
            Tool::Text => mark.weight + 12,
            _ => mark.weight + 8,
        };
        let bounds = mark.bounds();
        Some(Area::new(
            bounds.left - pad,
            bounds.top - pad,
            bounds.right + pad,
            bounds.bottom + pad,
        ))
    }

    /// 鼠标停在箭头尖或尾上时，可以拖这一端改方向和长短。
    pub fn arrow_handle(&self, point: Point) -> bool {
        self.marks
            .iter()
            .rev()
            .any(|mark| arrow_grip(mark, point) != Grip::Move)
    }

    /// 当前工具下，指针落在哪个框的缩放边上。正在新画一个框时不抢缩放。
    pub fn box_handle(&self, point: Point) -> (i32, i32) {
        if self.moving.is_none() && self.draft.is_some() {
            return (0, 0);
        }
        self.handle_box()
            .map(|area| edge_hit(area, point))
            .unwrap_or((0, 0))
    }

    /// 需要画出缩放点的框：正在拖的框，或当前工具下刚画完、指针停着的框。
    pub fn handle_box(&self) -> Option<Area> {
        self.handle_mark().map(Mark::bounds)
    }

    pub fn handle_color(&self) -> Option<u32> {
        self.handle_mark().map(|mark| mark.color)
    }

    /// 当前要标出两端的箭头。新画一支时先不显示，避免挡住落点。
    pub fn handle_arrow(&self) -> Option<(Point, Point)> {
        self.handle_arrow_mark()
            .map(|mark| (mark.start, mark.end))
    }

    pub fn handle_arrow_color(&self) -> Option<u32> {
        self.handle_arrow_mark().map(|mark| mark.color)
    }

    /// 正在拖已有框的边或角。
    pub fn dragging_box(&self) -> bool {
        self.moving
            .as_ref()
            .is_some_and(|moving| matches!(moving.grip, Grip::Resize(_, _)))
    }

    /// 正在重新框选截图区域，或第一次拖出选区。
    pub fn selecting_new(&self) -> bool {
        let Some(mark) = self.draft.as_ref().filter(|mark| mark.tool == Tool::Select) else {
            return self.selected.is_none();
        };
        if self.selected.is_none() {
            return true;
        }
        let edges = self.hit(mark.start);
        edges == (0, 0) && !self.selected.is_some_and(|area| area.contains(mark.start))
    }

    fn handle_mark(&self) -> Option<&Mark> {
        if self.moving.is_some() {
            return self.draft.as_ref().filter(|mark| boxed(mark));
        }
        if self.draft.is_some() {
            return None;
        }
        let index = self
            .active
            .filter(|&index| self.marks.get(index).is_some_and(boxed))
            .or_else(|| self.hit_mark_index(self.cursor))
            .or_else(|| {
                self.marks.iter().rposition(|mark| {
                    mark.tool == self.tool
                        && boxed(mark)
                        && edge_hit(mark.bounds(), self.cursor) != (0, 0)
                })
            })?;
        let mark = self.marks.get(index)?;
        (mark.tool == self.tool && boxed(mark)).then_some(mark)
    }

    fn handle_arrow_mark(&self) -> Option<&Mark> {
        if self.tool != Tool::Arrow {
            return None;
        }
        if self.moving.is_some() {
            return self.draft.as_ref().filter(|mark| mark.tool == Tool::Arrow);
        }
        if self.draft.is_some() {
            return None;
        }
        let index = self
            .active
            .filter(|&index| {
                self.marks
                    .get(index)
                    .is_some_and(|mark| mark.tool == Tool::Arrow)
            })
            .or_else(|| self.hit_mark_index(self.cursor))
            .or_else(|| {
                self.marks
                    .iter()
                    .rposition(|mark| arrow_grip(mark, self.cursor) != Grip::Move)
            })?;
        self.marks
            .get(index)
            .filter(|mark| mark.tool == Tool::Arrow)
    }

    /// 命中当前工具下的已有标注，用来切换拖动光标、双击改字和悬停滚轮缩放。
    pub fn hit_mark_index(&self, point: Point) -> Option<usize> {
        if matches!(self.tool, Tool::Select | Tool::Picker)
            || !self.selected.is_some_and(|area| area.contains(point))
        {
            return None;
        }
        let point = self.screen.clamp(point);
        self.marks
            .iter()
            .rposition(|mark| mark.tool == self.tool && mark.hit(point))
    }

    /// 当前草稿或选中标注的绘制范围，含线宽和箭头两侧。滚轮改粗细后用它重画。
    pub fn styled_outline(&self) -> Option<Area> {
        let mark = self
            .draft
            .as_ref()
            .or_else(|| self.active.and_then(|index| self.marks.get(index)))?;
        self.mark_outline(mark)
    }

    /// 滚轮缩放前需要重画的区域；文字工具悬停在已有文字上时按该文字计算。
    pub fn wheel_outline(&self) -> Option<Area> {
        if self.draft.is_none() && self.tool == Tool::Text {
            if let Some(index) = self.hit_mark_index(self.cursor) {
                return self.mark_outline(&self.marks[index]);
            }
        }
        self.styled_outline()
    }

    /// 返回需要切换的窗口层级数。框选后滚轮只修改支持样式的标注。
    pub fn wheel(&mut self, delta: i16, ctrl: bool) -> i32 {
        if self.selection().is_none() {
            return wheel_steps(&mut self.wheel.level, delta);
        }
        if self.tool == Tool::Mosaic && !ctrl {
            let steps = wheel_steps(&mut self.wheel.size, delta);
            let size = (self.mosaic_block + steps * 4).clamp(8, 48);
            self.mosaic_block = size;
            if let Some(draft) = &mut self.draft {
                if draft.tool == Tool::Mosaic {
                    draft.weight = size;
                }
            } else if let Some(index) = self.active {
                if self
                    .marks
                    .get(index)
                    .is_some_and(|mark| mark.tool == Tool::Mosaic)
                    && self.marks[index].weight != size
                {
                    let mut style = self.marks[index].style();
                    style.weight = size;
                    self.change_style(style);
                }
            }
            return 0;
        }
        if !self.tool.has_style() {
            return 0;
        }
        // 光标停在已写好的文字上时，滚轮改的是这一段，而不是下一次输入的字号。
        // 正在输入时不能按鼠标位置重选，否则会丢掉刚刚换上的颜色。
        if self.draft.is_none() && self.tool == Tool::Text && self.editing_text.is_none() {
            self.active = self.hit_mark_index(self.cursor);
        }
        let mut style = if self.editing_text.is_some() {
            self.style()
        } else if let Some(draft) = &self.draft {
            draft.style()
        } else if let Some(mark) = self
            .active
            .and_then(|index| self.marks.get(index))
            .filter(|mark| mark.tool == self.tool)
        {
            mark.style()
        } else {
            self.style()
        };
        if ctrl {
            let steps = wheel_steps(&mut self.wheel.opacity, delta);
            style.opacity = (style.opacity + steps * 5).clamp(5, 100);
        } else {
            let steps = wheel_steps(&mut self.wheel.size, delta);
            // 已经超过选区能放下的字号时，不再被一次滚轮拽回去，只允许继续缩小。
            let ceiling = self.size_limit().max(style.weight);
            style.weight = (style.weight + steps).clamp(1, ceiling);
        }
        self.change_style(style);
        0
    }

    pub fn apply(&mut self, action: Action) {
        if action == Action::Cancel {
            self.result = Some(action);
            return;
        }
        if self.draft.is_some() {
            return;
        }
        match action {
            Action::Full if self.editing => self.selected = Some(self.screen),
            Action::Full => {
                self.select_area(self.screen);
                self.clear_marks();
            }
            Action::Undo => {
                self.active = None;
                let Some(edit) = self.undo.pop() else {
                    return;
                };
                let mut reversed = vec![edit.apply(&mut self.marks)];
                // 滚轮调整紧挨着创建记录时，一次撤销直接删除整个标注。
                if let Edit::Change(index, delta, _) = &reversed[0] {
                    if *delta == Point::new(0, 0)
                        && matches!(self.undo.last(), Some(Edit::Remove(at)) if *at == *index)
                    {
                        let creation = self.undo.pop().unwrap();
                        reversed.push(creation.apply(&mut self.marks));
                    }
                }
                reversed.reverse();
                self.redo.push(if reversed.len() == 1 {
                    reversed.pop().unwrap()
                } else {
                    Edit::Group(reversed)
                });
            }
            Action::Redo => {
                self.active = None;
                if let Some(edit) = self.redo.pop() {
                    self.undo.push(edit.apply(&mut self.marks));
                }
            }
            Action::Color(_) | Action::Weight(_) => {
                let mut style = self.style();
                match action {
                    Action::Color(color) => style.color = color,
                    Action::Weight(weight @ 1..=50) => style.weight = weight,
                    _ => return,
                }
                self.change_style(style);
            }
            Action::MosaicBlock(size @ 8..=48) => {
                self.mosaic_block = size;
                if let Some(index) = self.active {
                    if self
                        .marks
                        .get(index)
                        .is_some_and(|mark| mark.tool == Tool::Mosaic)
                        && self.marks[index].weight != size
                    {
                        let mut style = self.marks[index].style();
                        style.weight = size;
                        self.change_style(style);
                    }
                }
            }
            Action::MosaicBrush(brush) => self.mosaic_brush = brush,
            Action::Tool(Tool::Select) if self.editing => {}
            Action::Tool(tool) if self.selected.is_some() => {
                self.active = None;
                self.wheel = Wheel::default();
                if tool != Tool::Picker {
                    self.pick_notice = None;
                    self.sample = None;
                }
                self.tool = tool;
            }
            Action::ToggleBar => self.hidden = !self.hidden,
            Action::Pick => {
                // 不结束截图。选区和标注留在原地，可以继续点其他位置。
                self.active = None;
                self.sample = Some(self.cursor);
                self.tool = Tool::Picker;
            }
            Action::Ocr if self.editing => {}
            Action::Long if self.editing => {}
            Action::Copy | Action::Stick | Action::Save if self.editing && self.selected.is_some() => {
                self.result = Some(Action::Copy);
            }
            Action::Ocr if self.selected.is_some() => self.ocr_request = true,
            Action::Copy | Action::Stick | Action::Save | Action::Long
                if self.selected.is_some() =>
            {
                self.result = Some(action);
            }
            _ => {}
        }
    }

    fn new_mark(&self, tool: Tool, start: Point, text: String) -> Mark {
        Mark {
            tool,
            start,
            end: start,
            path: Vec::new(),
            color: self.color,
            weight: self.size_for(tool),
            opacity: if tool.has_style() { self.opacity } else { 100 },
            text,
        }
    }

    pub fn add_text(&mut self, point: Point, text: String) {
        if self.draft.is_some()
            || text.trim().is_empty()
            || !self.selected.is_some_and(|area| area.contains(point))
        {
            return;
        }
        let mark = self.new_mark(Tool::Text, point, text);
        self.commit(Edit::Insert(self.marks.len(), mark));
        self.active = Some(self.marks.len() - 1);
    }

    /// 结束一段文字。空内容会删掉正在修改的标注，新文字仍走插入。
    pub fn commit_text(&mut self, index: Option<usize>, anchor: Point, text: String) {
        let text = text.replace("\r\n", "\n");
        if let Some(index) = index {
            if !self
                .marks
                .get(index)
                .is_some_and(|mark| mark.tool == Tool::Text)
            {
                return;
            }
            if text.trim().is_empty() {
                self.active = None;
                self.commit(Edit::Remove(index));
                return;
            }
            // 输入框里看到的颜色和字号要一起留下。只改文字的话，缩小或换色会在点到别处时丢掉。
            self.active = Some(index);
            let style = self.style();
            if self.marks[index].style() != style {
                self.change_style(style);
            }
            if self.marks[index].text != text {
                let previous = std::mem::replace(&mut self.marks[index].text, text);
                self.undo.push(Edit::Retext(index, previous));
                self.redo.clear();
            }
            return;
        }
        self.add_text(anchor, text);
    }

    /// 再次编辑时，颜色和字号跟这段文字走，而不是跟下一次新建的默认值。
    pub fn use_text_style(&mut self, index: usize) {
        let Some(mark) = self.marks.get(index) else {
            return;
        };
        if mark.tool != Tool::Text {
            return;
        }
        let style = mark.style();
        self.remember_style(style);
        self.active = Some(index);
    }

    /// 点在文字上但几乎没有拖动时，松开鼠标应进入编辑，而不是记成一次移动。
    pub fn unmoved_text(&self) -> Option<usize> {
        let moving = self.moving.as_ref()?;
        let mark = self.draft.as_ref()?;
        if mark.tool != Tool::Text || moving.offset.x.abs() > 3 || moving.offset.y.abs() > 3 {
            return None;
        }
        Some(moving.index)
    }

    pub fn begin(&mut self, point: Point) {
        if self.draft.is_some() {
            return;
        }
        let start = self.screen.clamp(point);
        self.cursor = start;
        self.active = None;
        if self.tool == Tool::Picker {
            self.apply(Action::Pick);
            return;
        }
        if self.tool == Tool::Select {
            if self.selected.is_none() {
                self.pressed_hover = self.visible_area().filter(|area| area.contains(start));
            }
            self.draft = Some(self.new_mark(Tool::Select, start, String::new()));
            return;
        }
        if !self.selected.is_some_and(|area| area.contains(point)) {
            return;
        }
        // 同工具优先命中最上层标注。暂时移到草稿，避免预览同时绘制新旧位置。
        if let Some(index) = self.marks.iter().rposition(|m| {
            m.tool == self.tool
                && (m.hit(start) || arrow_grip(m, start) != Grip::Move || box_grip(m, start) != Grip::Move)
        }) {
            let mark = self.marks.remove(index);
            let grip = match box_grip(&mark, start) {
                Grip::Move => arrow_grip(&mark, start),
                grip => grip,
            };
            self.moving = Some(Moving {
                index,
                anchor: start,
                bounds: mark.bounds(),
                offset: Point::new(0, 0),
                style: mark.style(),
                grip,
                origin_start: mark.start,
                origin_end: mark.end,
            });
            self.draft = Some(mark);
            return;
        }
        if self.tool == Tool::Text {
            // 由窗口收集文字后调用 add_text。
            return;
        }
        let mut mark = self.new_mark(self.tool, start, String::new());
        if self.tool == Tool::Pen || (self.tool == Tool::Mosaic && self.mosaic_brush) {
            mark.path.push(POINT {
                x: start.x,
                y: start.y,
            });
        } else if self.tool == Tool::Number {
            let last = self.marks.iter().rev().find(|m| m.tool == Tool::Number);
            let number = last.and_then(|m| m.text.parse::<usize>().ok()).unwrap_or(0);
            mark.text = (number + 1).to_string();
        }
        self.draft = Some(mark);
    }

    pub fn set_shift(&mut self, shift: bool) {
        if self.shift != shift {
            self.shift = shift;
            if self.draft.is_some() && self.tool.has_style() && self.moving.is_none() {
                self.drag(self.cursor);
            }
        }
    }

    pub fn drag(&mut self, point: Point) {
        if point != self.cursor {
            self.wheel.level = 0;
        }
        self.cursor = self.screen.clamp(point);
        let Some(mark) = &mut self.draft else { return };
        if mark.tool == Tool::Select {
            if point != mark.start {
                self.pressed_hover = None;
            }
            // 外侧手柄可以拖到屏幕外，由 selection 约束最终边界。
            mark.end = point;
            return;
        }
        let bounds = self.selected.unwrap_or(self.screen);
        let mut end = bounds.clamp(point);
        if let Some(moving) = &mut self.moving {
            if let Grip::Resize(dx, dy) = moving.grip {
                resize_box(mark, moving.bounds, (dx, dy), end.relative_to(moving.anchor), bounds, self.shift);
                return;
            }
            if moving.grip != Grip::Move && mark.tool == Tool::Arrow {
                let mut next = end;
                let fixed = if moving.grip == Grip::Head {
                    mark.start
                } else {
                    mark.end
                };
                if self.shift {
                    next = constrained_end(Tool::Arrow, fixed, next, bounds);
                }
                if moving.grip == Grip::Head {
                    mark.end = next;
                } else {
                    mark.start = next;
                }
                return;
            }
            // 选区可能已缩小。允许把裁掉的部分拖回来，但不能继续拖远。
            let a = moving.bounds;
            let delta = end.relative_to(moving.anchor);
            let offset = Point::new(
                delta.x.clamp(
                    (bounds.left - a.left).min(0),
                    (bounds.right - a.right).max(0),
                ),
                delta.y.clamp(
                    (bounds.top - a.top).min(0),
                    (bounds.bottom - a.bottom).max(0),
                ),
            );
            mark.translate(offset.relative_to(moving.offset));
            moving.offset = offset;
            return;
        }
        if self.shift && matches!(mark.tool, Tool::Rectangle | Tool::Ellipse | Tool::Arrow) {
            end = constrained_end(mark.tool, mark.start, end, bounds);
        }
        if mark.tool == Tool::Pen {
            if self.shift {
                // 暂存手绘轨迹，松开 Shift 时可以恢复，避免来回切换丢掉原笔迹。
                if self.freehand.is_none() {
                    let start = mark.path[0];
                    self.freehand = Some(std::mem::replace(&mut mark.path, vec![start]));
                }
                mark.path.truncate(1);
                mark.end = mark.start;
            } else if let Some(path) = self.freehand.take() {
                mark.path = path;
                if let Some(last) = mark.path.last() {
                    mark.end = Point::new(last.x, last.y);
                }
            }
            if end != mark.end {
                mark.path.push(POINT { x: end.x, y: end.y });
            }
        }
        if mark.tool == Tool::Mosaic && !mark.path.is_empty() && end != mark.end {
            mark.path.push(POINT { x: end.x, y: end.y });
        }
        if mark.tool == Tool::Number {
            mark.start = end;
        }
        mark.end = end;
    }

    pub fn end(&mut self, point: Point) {
        self.drag(point);
        self.freehand = None;
        let area = self.selection();
        let Some(mark) = self.draft.take() else {
            return;
        };
        if mark.tool == Tool::Select {
            self.selected = self.pressed_hover.take().or(area);
            self.hover = None;
            return;
        }
        if mark.tool.has_style() {
            self.remember_style(mark.style());
        }
        if let Some(moving) = self.moving.take() {
            self.active = Some(moving.index);
            if moving.grip != Grip::Move {
                if mark.start != moving.origin_start
                    || mark.end != moving.origin_end
                    || mark.style() != moving.style
                {
                    self.undo.push(Edit::Reshape(
                        moving.index,
                        moving.origin_start,
                        moving.origin_end,
                        moving.style,
                    ));
                    self.redo.clear();
                }
                self.marks.insert(moving.index, mark);
                return;
            }
            let delta = moving.offset;
            if delta != Point::new(0, 0) || mark.style() != moving.style {
                self.undo.push(Edit::Change(
                    moving.index,
                    Point::new(-delta.x, -delta.y),
                    moving.style,
                ));
                self.redo.clear();
            }
            self.marks.insert(moving.index, mark);
            return;
        }
        if mark.path.is_empty()
            && mark.start == mark.end
            && matches!(
                mark.tool,
                Tool::Rectangle | Tool::Ellipse | Tool::Arrow | Tool::Mosaic
            )
        {
            return;
        }
        let index = self.marks.len();
        let adjustable = mark.tool.has_style() || mark.tool == Tool::Mosaic;
        self.commit(Edit::Insert(index, mark));
        // 松开后滚轮继续调节刚画完的这一笔。下一次落笔或换工具时再解除。
        if adjustable {
            self.active = Some(index);
        }
    }

    pub fn cancel_drag(&mut self) {
        self.pressed_hover = None;
        self.freehand = None;
        if let (Some(moving), Some(mut mark)) = (self.moving.take(), self.draft.take()) {
            if moving.grip == Grip::Move {
                mark.translate(Point::new(-moving.offset.x, -moving.offset.y));
            } else {
                mark.start = moving.origin_start;
                mark.end = moving.origin_end;
            }
            mark.set_style(moving.style);
            self.marks.insert(moving.index, mark);
        }
    }
}

fn boxed(mark: &Mark) -> bool {
    matches!(mark.tool, Tool::Rectangle | Tool::Ellipse)
        || (mark.tool == Tool::Mosaic && mark.path.is_empty())
}

/// 只在八个缩放点附近改大小。框线中间仍用来拖动整个框。
fn edge_hit(area: Area, point: Point) -> (i32, i32) {
    const RADIUS: i32 = 6;
    let radius = RADIUS.min((area.width().min(area.height()) / 3).max(1));
    let middle = Point::new((area.left + area.right - 1) / 2, (area.top + area.bottom - 1) / 2);
    let handles = [
        ((-1, -1), Point::new(area.left, area.top)),
        ((0, -1), Point::new(middle.x, area.top)),
        ((1, -1), Point::new(area.right - 1, area.top)),
        ((-1, 0), Point::new(area.left, middle.y)),
        ((1, 0), Point::new(area.right - 1, middle.y)),
        ((-1, 1), Point::new(area.left, area.bottom - 1)),
        ((0, 1), Point::new(middle.x, area.bottom - 1)),
        ((1, 1), Point::new(area.right - 1, area.bottom - 1)),
    ];
    let mut best = (0, 0);
    let mut best_distance = radius + 1;
    for (edges, handle) in handles {
        let delta = point.relative_to(handle);
        let distance = delta.x.abs().max(delta.y.abs());
        if distance <= radius && distance < best_distance {
            best = edges;
            best_distance = distance;
        }
    }
    best
}

fn box_grip(mark: &Mark, point: Point) -> Grip {
    if !boxed(mark) {
        return Grip::Move;
    }
    match edge_hit(mark.bounds(), point) {
        (0, 0) => Grip::Move,
        edges => Grip::Resize(edges.0, edges.1),
    }
}

fn resize_box(mark: &mut Mark, origin: Area, edges: (i32, i32), delta: Point, bounds: Area, shift: bool) {
    let mut area = origin;
    if edges.0 < 0 {
        area.left = (origin.left + delta.x).clamp(bounds.left, origin.right - 1);
    } else if edges.0 > 0 {
        area.right = (origin.right + delta.x).clamp(origin.left + 1, bounds.right);
    }
    if edges.1 < 0 {
        area.top = (origin.top + delta.y).clamp(bounds.top, origin.bottom - 1);
    } else if edges.1 > 0 {
        area.bottom = (origin.bottom + delta.y).clamp(origin.top + 1, bounds.bottom);
    }
    if shift && matches!(mark.tool, Tool::Rectangle | Tool::Ellipse) {
        let width = area.width();
        let height = area.height();
        let side = width.max(height);
        if edges.0 < 0 {
            area.left = (area.right - side).max(bounds.left);
        } else {
            area.right = (area.left + side).min(bounds.right);
        }
        if edges.1 < 0 {
            area.top = (area.bottom - side).max(bounds.top);
        } else {
            area.bottom = (area.top + side).min(bounds.bottom);
        }
    }
    mark.start = Point::new(area.left, area.top);
    mark.end = Point::new(area.right - 1, area.bottom - 1);
}

/// 点在箭头尖或尾附近时拖的是这一端，用来改方向和长短。箭身中间仍是整支移动。
fn arrow_grip(mark: &Mark, point: Point) -> Grip {
    if mark.tool != Tool::Arrow {
        return Grip::Move;
    }
    let head_reach = f64::from(mark.weight.max(1) * 2 + 10);
    let tail_reach = f64::from(mark.weight.max(1) + 8);
    let distance = |end: Point| {
        let delta = point.relative_to(end);
        (delta.x as f64).hypot(delta.y as f64)
    };
    let head = distance(mark.end);
    let tail = distance(mark.start);
    if head <= head_reach && head <= tail {
        Grip::Head
    } else if tail <= tail_reach {
        Grip::Tail
    } else {
        Grip::Move
    }
}

fn constrained_end(tool: Tool, start: Point, end: Point, bounds: Area) -> Point {
    let delta = end.relative_to(start);
    let (dx, dy) = (delta.x.abs(), delta.y.abs());
    let mut side = dx.max(dy);
    if tool == Tool::Arrow {
        // 以 22.5° 为界选最近的水平、垂直或对角方向。
        let threshold = std::f64::consts::SQRT_2 - 1.0;
        if f64::from(dy) <= f64::from(dx) * threshold {
            return Point::new(end.x, start.y);
        }
        if f64::from(dx) <= f64::from(dy) * threshold {
            return Point::new(start.x, end.y);
        }
        side = (dx + dy + 1) / 2;
    }
    // 两轴一起截短，靠近选区边界也保持等长。
    let x = if delta.x < 0 { -1 } else { 1 };
    let y = if delta.y < 0 { -1 } else { 1 };
    let limit = bounds.clamp(Point::new(start.x + x * side, start.y + y * side));
    side = (limit.x - start.x).abs().min((limit.y - start.y).abs());
    Point::new(start.x + x * side, start.y + y * side)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected() -> Editor {
        let mut editor = Editor::new(100, 80);
        editor.begin(Point::new(20, 10));
        editor.end(Point::new(59, 49));
        editor
    }

    #[test]
    fn move_is_relative_to_mouse_down_and_keeps_size_at_screen_edges() {
        let mut editor = selected();
        editor.begin(Point::new(30, 30));
        editor.drag(Point::new(-50, 100));
        assert_eq!(editor.selection(), Some(Area::new(0, 40, 40, 80)));
        editor.end(Point::new(33, 28));
        assert_eq!(editor.selection(), Some(Area::new(23, 8, 63, 48)));
    }

    #[test]
    fn resizing_clips_without_destroying_marks_and_cancel_restores_area() {
        let mut editor = selected();
        editor.apply(Action::Tool(Tool::Pen));
        editor.begin(Point::new(25, 25));
        editor.end(Point::new(55, 30));
        editor.apply(Action::Tool(Tool::Select));
        editor.begin(Point::new(59, 49));
        editor.drag(Point::new(1, 1));
        assert_eq!(editor.selection(), Some(Area::new(20, 10, 21, 11)));
        editor.cancel_drag();
        assert_eq!(editor.selection(), Some(Area::new(20, 10, 60, 50)));
        editor.begin(Point::new(59, 30));
        editor.end(Point::new(39, 70));
        assert_eq!(editor.selection(), Some(Area::new(20, 10, 40, 50)));
        assert_eq!(editor.marks[0].end, Point::new(55, 30));
    }

    #[test]
    fn hover_is_only_committed_by_click_and_never_exported_by_itself() {
        let mut editor = Editor::new(100, 80);
        editor.hover = Some(Area::new(-10, 10, 60, 90));
        assert_eq!(editor.visible_area(), Some(Area::new(0, 10, 60, 80)));
        assert_eq!(editor.selection(), None);
        editor.apply(Action::Save);
        editor.apply(Action::Long);
        assert_eq!(editor.result, None);
        let p = Point::new(30, 30);
        editor.begin(p);
        editor.drag(Point::new(40, 40));
        assert_eq!(editor.visible_area(), Some(Area::new(30, 30, 41, 41)));
        editor.cancel_drag();
        editor.begin(p);
        editor.end(p);
        assert_eq!(editor.selection(), Some(Area::new(0, 10, 60, 80)));
        editor.select_area(Area::new(-10, -10, -1, -1));
        assert_eq!(editor.selection(), Some(Area::new(0, 10, 60, 80)));
    }

    #[test]
    fn handles_resize_only_the_hit_edges() {
        for (x, dx) in [(20, -1), (40, 0), (59, 1)] {
            for (y, dy) in [(10, -1), (30, 0), (49, 1)] {
                let mut editor = selected();
                let p = Point::new(x, y);
                assert_eq!(editor.hit(p), (dx, dy));
                editor.begin(p);
                editor.end(Point::new(x + dx, y + dy));
                assert_eq!(
                    editor.selection(),
                    Some(Area::new(
                        20 + dx.min(0),
                        10 + dy.min(0),
                        60 + dx.max(0),
                        50 + dy.max(0),
                    ))
                );
            }
        }
        let mut editor = selected();
        assert_eq!(editor.hit(Point::new(20, 79)), (0, 0));
        editor.begin(Point::new(90, 70));
        editor.end(Point::new(90, 70));
        assert_eq!(editor.selection(), Some(Area::new(20, 10, 60, 50)));
    }

    #[test]
    fn tiny_selection_uses_nearest_external_handle_and_can_reach_screen_edge() {
        let mut editor = selected();
        editor.select_area(Area::new(10, 10, 11, 11));
        assert_eq!(editor.hit(Point::new(10, 10)), (0, 0));
        assert_eq!(editor.hit(Point::new(9, 9)), (-1, -1));
        assert_eq!(editor.hit(Point::new(11, 11)), (1, 1));
        editor.begin(Point::new(11, 11));
        editor.end(Point::new(120, 100));
        assert_eq!(editor.selection(), Some(Area::new(10, 10, 100, 80)));
    }

    #[test]
    fn click_uses_highlight_from_mouse_down_even_when_preview_changes() {
        let mut editor = Editor::new(100, 80);
        let point = Point::new(30, 30);
        let area = Area::new(10, 10, 60, 60);
        editor.hover = Some(area);
        editor.begin(point);
        editor.hover = None;
        editor.end(point);
        assert_eq!(editor.selection(), Some(area));
    }

    #[test]
    fn nudge_moves_or_adjusts_corresponding_edge_by_one_pixel() {
        let mut editor = selected();
        editor.nudge(-1, 0, false, false);
        editor.nudge(0, -1, true, false);
        editor.nudge(1, 0, false, true);
        assert_eq!(editor.selection(), Some(Area::new(19, 9, 58, 50)));
        editor.select_area(Area::new(0, 0, 1, 1));
        editor.nudge(0, -1, false, false);
        editor.nudge(-1, 0, true, false);
        editor.nudge(0, 1, false, true);
        assert_eq!(editor.selection(), Some(Area::new(0, 0, 1, 1)));
    }

    #[test]
    fn back_cancels_drag_then_tool_then_selection_then_session() {
        let mut editor = selected();
        editor.apply(Action::Tool(Tool::Ellipse));
        editor.begin(Point::new(30, 20));
        editor.back();
        assert!(editor.draft.is_none());
        assert_eq!(editor.tool, Tool::Ellipse);
        editor.back();
        assert_eq!(editor.tool, Tool::Select);
        assert!(editor.selection().is_some());
        editor.back();
        assert!(editor.selection().is_none());
        assert_eq!(editor.result, None);
        editor.back();
        assert_eq!(editor.result, Some(Action::Cancel));
        let mut editor = selected();
        editor.begin(Point::new(40, 30));
        editor.apply(shortcut(VK_ESCAPE, false).unwrap());
        assert_eq!(editor.result, Some(Action::Cancel));
    }

    #[test]
    fn ocr_asks_for_recognition_without_leaving_the_screenshot() {
        let mut editor = selected();
        editor.apply(Action::Ocr);
        assert!(editor.ocr_request);
        assert!(editor.result.is_none());
    }

    #[test]
    fn shortcuts_route_tools_and_exports() {
        for (key, ctrl, action) in [
            (VK_E, false, Action::Tool(Tool::Ellipse)),
            (VK_T, false, Action::Tool(Tool::Text)),
            (VK_N, false, Action::Tool(Tool::Number)),
            (VK_SPACE, false, Action::ToggleBar),
            (VK_Y, true, Action::Redo),
            (VK_T, true, Action::Stick),
            (VK_S, true, Action::Save),
            (VK_L, false, Action::Long),
        ] {
            assert_eq!(shortcut(key, ctrl), Some(action));
            if matches!(action, Action::Save | Action::Long | Action::Stick) {
                let mut editor = selected();
                editor.apply(action);
                assert_eq!(editor.result, Some(action));
            }
        }
    }

    #[test]
    fn dragging_the_arrow_head_turns_it_without_moving_the_tail() {
        let mut editor = Editor::new(200, 120);
        editor.apply(Action::Full);
        editor.apply(Action::Tool(Tool::Arrow));
        editor.begin(Point::new(40, 60));
        editor.end(Point::new(120, 60));
        let tail = editor.marks[0].start;
        let thick = editor.marks[0].weight;
        editor.begin(Point::new(120, 60));
        editor.drag(Point::new(120, 30));
        editor.end(Point::new(120, 30));
        assert_eq!(editor.marks[0].start, tail);
        assert_eq!(editor.marks[0].end, Point::new(120, 30));
        editor.wheel(120, false);
        assert!(editor.marks[0].weight > thick);
        editor.apply(Action::Undo);
        assert_eq!(editor.marks[0].weight, thick);
        assert_eq!(editor.marks[0].end, Point::new(120, 30));
        editor.apply(Action::Undo);
        assert_eq!(editor.marks[0].end, Point::new(120, 60));
    }

    #[test]
    fn restored_arrow_size_is_independent_of_pen_and_rectangle() {
        let mut editor = selected();
        editor.arrow_size = 8;
        editor.apply(Action::Tool(Tool::Arrow));
        editor.begin(Point::new(22, 12));
        editor.end(Point::new(54, 38));
        assert_eq!(editor.marks[0].weight, 8);
        editor.wheel(240, false);
        for tool in [Tool::Pen, Tool::Rectangle] {
            editor.apply(Action::Tool(tool));
            editor.apply(Action::Weight(2));
        }
        editor.apply(Action::Tool(Tool::Arrow));
        assert_eq!(editor.size(), 10);
        editor.apply(Action::Weight(7));
        assert_eq!(editor.arrow_size, 7);
    }

    #[test]
    fn recolor_then_shrink_stays_after_clicking_away() {
        let mut editor = selected();
        editor.apply(Action::Tool(Tool::Text));
        editor.apply(Action::Color(0x00111111));
        editor.apply(Action::Weight(24));
        let origin = Point::new(25, 20);
        editor.add_text(origin, "标题".into());
        editor.apply(Action::Tool(Tool::Select));
        editor.apply(Action::Tool(Tool::Text));
        editor.editing_text = Some(0);
        editor.apply(Action::Color(0x0000ff00));
        assert_ne!(editor.marks[0].color, 0x0000ff00);
        editor.drag(origin);
        let size_before = editor.size();
        editor.wheel(-120, false);
        assert_eq!(editor.color, 0x0000ff00);
        assert!(editor.size() < size_before);
        editor.commit_text(Some(0), origin, "标题".into());
        assert_eq!(editor.marks[0].color, 0x0000ff00);
        assert_eq!(editor.marks[0].weight, editor.size());
    }

    #[test]
    fn reopening_text_restores_that_marks_color_and_size() {
        let mut editor = selected();
        editor.apply(Action::Tool(Tool::Text));
        editor.apply(Action::Color(0x00111111));
        editor.apply(Action::Weight(18));
        editor.add_text(Point::new(25, 20), "甲".into());
        editor.apply(Action::Tool(Tool::Select));
        editor.apply(Action::Tool(Tool::Text));
        editor.apply(Action::Color(0x00222222));
        editor.apply(Action::Weight(30));
        assert_ne!(editor.marks[0].color, editor.color);
        editor.use_text_style(0);
        assert_eq!(editor.color, editor.marks[0].color);
        assert_eq!(editor.size(), editor.marks[0].weight);
    }

    #[test]
    fn wheel_over_text_resizes_only_that_mark() {
        let mut editor = selected();
        editor.apply(Action::Tool(Tool::Text));
        let p = Point::new(25, 20);
        editor.add_text(p, "字".into());
        editor.drag(p);
        let before = editor.marks[0].weight;
        editor.wheel(120, false);
        assert!(editor.marks[0].weight > before);
        editor.drag(Point::new(90, 70));
        let stayed = editor.marks[0].weight;
        editor.wheel(120, false);
        assert_eq!(editor.marks[0].weight, stayed);
        assert!(editor.size() > stayed);
    }

    #[test]
    fn text_and_numbers_keep_style_and_reject_duplicate_clicks() {
        let mut editor = selected();
        let p = Point::new(25, 20);
        assert_eq!((editor.color, editor.weight), (0x004643ff, 3));
        editor.apply(Action::Tool(Tool::Text));
        editor.begin(p);
        assert!(editor.draft.is_none());
        editor.add_text(p, "  ".into());
        editor.add_text(Point::new(0, 0), "外部".into());
        editor.add_text(p, "说明".into());
        editor.commit_text(Some(0), p, "第一行\n第二行".into());
        let written = editor.marks[0].bounds();
        assert!(editor.marks[0].hit(Point::new(written.left + 1, written.bottom - 1)));
        editor.commit_text(Some(0), p, " \n".into());
        assert!(editor.marks.is_empty());
        editor.apply(Action::Undo);
        assert_eq!(editor.marks[0].text, "第一行\n第二行");
        editor.apply(Action::Undo);
        assert_eq!(editor.marks[0].text, "说明");
        editor.apply(Action::Tool(Tool::Number));
        editor.apply(Action::Color(0x123456));
        editor.apply(Action::Weight(5));
        for point in [p, p, Point::new(50, 40)] {
            editor.begin(point);
            editor.end(point);
        }
        assert_eq!(editor.marks.len(), 3);
        assert_eq!(editor.marks[0].text, "说明");
        assert_eq!(editor.marks[0].color, 0x004643ff);
        assert_eq!(editor.marks[1].text, "1");
        assert_eq!(editor.marks[2].text, "2");
        assert_eq!(editor.marks[2].weight, 5);
        assert_eq!(editor.marks[2].color, 0x123456);
        editor.apply(Action::Undo);
        editor.begin(Point::new(50, 20));
        editor.end(Point::new(50, 20));
        editor.apply(Action::Redo);
        assert_eq!(editor.marks.len(), 3);
        assert_eq!(editor.marks[2].text, "2");
        editor.apply(Action::Full);
        editor.apply(Action::Undo);
        assert!(editor.marks.is_empty());
    }

    #[test]
    fn picking_a_pen_stroke_supports_cancel_style_delete_and_history() {
        let mut editor = selected();
        editor.apply(Action::Tool(Tool::Pen));
        let p = Point::new(30, 20);
        editor.begin(p);
        editor.end(Point::new(50, 40));
        editor.begin(Point::new(40, 30));
        editor.drag(Point::new(50, 40));
        editor.cancel_drag();
        assert_eq!(editor.marks[0].start, p);
        editor.begin(Point::new(40, 30));
        editor.end(Point::new(45, 30));
        assert_eq!(editor.marks.len(), 1);
        assert_eq!(editor.marks[0].path[0].x, 35);
        editor.apply(Action::Color(0xabcdef));
        editor.apply(Action::Weight(1));
        editor.delete_selected();
        assert!(editor.marks.is_empty());
        editor.apply(Action::Undo);
        assert_eq!(editor.marks[0].color, 0xabcdef);
        assert_eq!(editor.marks[0].weight, 1);
        for _ in 0..2 {
            editor.apply(Action::Undo);
        }
        assert_eq!(editor.marks[0].start, p);
        assert_eq!(editor.marks[0].color, 0x004643ff);
        editor.apply(Action::Redo);
        assert_eq!(editor.marks[0].end, Point::new(55, 40));
    }

    #[test]
    fn finished_arrow_shows_handles_on_both_ends() {
        let mut editor = selected();
        editor.apply(Action::Tool(Tool::Arrow));
        editor.begin(Point::new(28, 24));
        editor.drag(Point::new(52, 24));
        assert_eq!(editor.handle_arrow(), None);
        editor.end(Point::new(52, 24));
        assert_eq!(
            editor.handle_arrow(),
            Some((Point::new(28, 24), Point::new(52, 24)))
        );
        editor.apply(Action::Tool(Tool::Rectangle));
        assert_eq!(editor.handle_arrow(), None);
    }

    #[test]
    fn dragging_a_box_corner_resizes_it_instead_of_drawing_another() {
        for tool in [Tool::Rectangle, Tool::Ellipse, Tool::Mosaic] {
            let mut editor = selected();
            editor.apply(Action::Tool(tool));
            editor.begin(Point::new(28, 18));
            editor.end(Point::new(44, 32));
            assert_eq!(editor.marks.len(), 1);
            editor.begin(Point::new(44, 32));
            editor.end(Point::new(52, 40));
            assert_eq!(editor.marks.len(), 1, "{tool:?} 拖角后不应再画出第二个框");
            assert_eq!(editor.marks[0].bounds(), Area::new(28, 18, 53, 41));
            editor.apply(Action::Undo);
            assert_eq!(editor.marks[0].bounds(), Area::new(28, 18, 45, 33));
        }
    }
}
