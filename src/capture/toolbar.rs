use opaste::wide;
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;

use super::editor::*;
use super::frame::Frame;

#[path = "icons.rs"]
mod icons;

const BUTTONS: &[(&str, Action)] = &[
    ("选择  S", Action::Tool(Tool::Select)),
    (
        "矩形  R / Shift+1  ·  Shift 拖出正方形",
        Action::Tool(Tool::Rectangle),
    ),
    ("椭圆  E  ·  Shift 拖出正圆", Action::Tool(Tool::Ellipse)),
    (
        "箭头  A / Shift+3  ·  拖两端改方向和长短，Shift 锁定 45°",
        Action::Tool(Tool::Arrow),
    ),
    (
        "画笔  B / Shift+5  ·  Shift 画直线",
        Action::Tool(Tool::Pen),
    ),
    (
        "文字  T / Shift+8  ·  回车换行，Esc 结束，拖动移动，滚轮调字号",
        Action::Tool(Tool::Text),
    ),
    ("序号  N / Shift+4", Action::Tool(Tool::Number)),
    (
        "马赛克  M / Shift+7  ·  可框选或涂抹",
        Action::Tool(Tool::Mosaic),
    ),
    ("撤销上一个标注  Ctrl+Z", Action::Undo),
    ("恢复刚撤销的标注  Ctrl+Y", Action::Redo),
    ("取色  I", Action::Tool(Tool::Picker)),
    ("长截图  L", Action::Long),
    ("文字识别  O  ·  结果显示在右侧", Action::Ocr),
    ("贴图  P", Action::Stick),
    ("保存 PNG  Ctrl+S", Action::Save),
    ("取消  Esc", Action::Cancel),
    ("复制  Enter", Action::Copy),
];

pub(super) const EDIT_TOOLS: &[(&str, Action)] = &[
    BUTTONS[1], BUTTONS[2], BUTTONS[3], BUTTONS[4], BUTTONS[5], BUTTONS[6], BUTTONS[7],
    BUTTONS[10], BUTTONS[8], BUTTONS[9], BUTTONS[15], ("完成", Action::Copy),
];

// Win32 COLORREF 按 0x00BBGGRR 排列。
const STYLES: &[(&str, Action)] = &[
    ("红色", Action::Color(0x4643ff)),
    ("橙色", Action::Color(0x188aff)),
    ("黄色", Action::Color(0x32d5ff)),
    ("绿色", Action::Color(0x76bf1c)),
    ("蓝色", Action::Color(0xff801e)),
    ("紫色", Action::Color(0xf55893)),
    ("黑色", Action::Color(0x222222)),
    ("白色", Action::Color(0xffffff)),
    ("细", Action::Weight(1)),
    ("中", Action::Weight(3)),
    ("粗", Action::Weight(5)),
];

const MOSAIC: &[(&str, Action)] = &[
    ("小色块  8 px", Action::MosaicBlock(8)),
    ("中色块  16 px", Action::MosaicBlock(16)),
    ("大色块  28 px", Action::MosaicBlock(28)),
    ("框选", Action::MosaicBrush(false)),
    ("涂抹", Action::MosaicBrush(true)),
];

const WHITE: u32 = 0xffffff;

fn colors() -> opaste::Palette {
    #[cfg(test)]
    {
        opaste::LIGHT
    }
    #[cfg(not(test))]
    {
        opaste::palette()
    }
}

fn ink() -> u32 {
    opaste::colorref(colors().ink)
}

fn accent() -> u32 {
    opaste::colorref(colors().blue)
}

fn tint() -> u32 {
    opaste::colorref(colors().wash)
}

fn border() -> u32 {
    opaste::colorref(colors().line)
}

fn rect(a: Area) -> RECT {
    RECT {
        left: a.left,
        top: a.top,
        right: a.right,
        bottom: a.bottom,
    }
}

fn center(a: Area) -> Point {
    Point::new(a.left + a.width() / 2, a.top + a.height() / 2)
}

fn inset(a: Area, amount: i32) -> Area {
    Area::new(
        a.left + amount,
        a.top + amount,
        a.right - amount,
        a.bottom - amount,
    )
}

#[derive(Clone, Copy)]
struct Panel {
    area: Area,
    items: &'static [(&'static str, Action)],
    dividers: &'static [usize],
    wrap: usize,
    cell: i32,
    pad: i32,
}

impl Panel {
    fn hit(self, point: Point, tool: Tool) -> Option<Action> {
        if !self.area.contains(point) {
            return None;
        }
        for (index, &(_, action)) in self.items.iter().enumerate() {
            if self.button(index).contains(point) {
                if let Action::Weight(weight) = action {
                    return Some(Action::Weight(tool.preset(weight)));
                }
                return Some(action);
            }
        }
        None
    }

    fn button(self, index: usize) -> Area {
        let second_row = index >= self.wrap;
        let first = if second_row { self.wrap } else { 0 };
        let mut x = self.area.left + self.pad + (index - first) as i32 * self.cell;
        for &divider in self.dividers {
            if divider > first && divider <= index {
                x += 2 * self.pad;
            }
        }
        let mut y = self.area.top + self.pad;
        if second_row {
            y += self.cell;
        }
        Area::new(x, y, x + self.cell, y + self.cell)
    }
}

struct Layout {
    main: Panel,
    palette: Option<Panel>,
    // 提示条的可用带固定不随鼠标变化，移出按钮后也能擦掉上一次的提示。
    tip_band: Option<Area>,
    redraw: Area,
}

impl Layout {
    fn panels(&self) -> impl Iterator<Item = Panel> {
        std::iter::once(self.main).chain(self.palette)
    }

    fn tooltip(&self, button: Area, hint: &str) -> Option<Area> {
        let band = self.tip_band?;
        let width = label_width(hint, band.height()).min(band.width());
        let x = (center(button).x - width / 2).clamp(band.left, band.right - width);
        Some(Area::new(x, band.top, x + width, band.bottom))
    }
}

fn label_width(text: &str, height: i32) -> i32 {
    let units: i32 = text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum();
    height * (units + 3) / 4
}

fn adjacent_y(area: Area, screen: Area, height: i32, gap: i32, prefer_below: bool) -> Option<i32> {
    let below = area.bottom + gap;
    let above = area.top - gap - height;
    if prefer_below && below + height <= screen.bottom {
        return Some(below);
    }
    if above >= screen.top {
        return Some(above);
    }
    (below + height <= screen.bottom).then_some(below)
}

pub(crate) struct Toolbar {
    pub(super) font: HFONT,
    dpi: i32,
    icons: icons::Icons,
}

impl Drop for Toolbar {
    fn drop(&mut self) {
        if !self.font.is_null() {
            unsafe {
                DeleteObject(self.font);
            }
        }
    }
}

impl Toolbar {
    pub fn new(dpi: i32, _width: i32) -> Self {
        Self::build(dpi, false)
    }

    pub(super) fn build(dpi: i32, editing: bool) -> Self {
        let dpi = dpi.clamp(96, 384);
        let font = unsafe {
            CreateFontW(
                -(13 * dpi + 48) / 96,
                0,
                0,
                0,
                500,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                CLEARTYPE_QUALITY as u32,
                0,
                wide("Microsoft YaHei UI").as_ptr(),
            )
        };
        Self {
            font,
            dpi,
            icons: icons::Icons::new((20 * dpi + 48) / 96, editing),
        }
    }

    fn px(&self, size: i32) -> i32 {
        (size * self.dpi + 48) / 96
    }

    fn edit_panel(&self, available: i32) -> Panel {
        let pad = self.px(4);
        let count = EDIT_TOOLS.len() as i32;
        let cell = self.px(32).min((available - 6 * pad) / count).max(1);
        Panel {
            area: Area::new(0, 0, count * cell + 6 * pad, cell + 2 * pad),
            items: EDIT_TOOLS,
            dividers: &[8, 10],
            wrap: EDIT_TOOLS.len(),
            cell,
            pad,
        }
    }

    fn edit_palette(&self, main: Panel, tool: Tool) -> Panel {
        let (items, divider) = if tool == Tool::Mosaic {
            (MOSAIC, &[3][..])
        } else {
            (STYLES, &[8][..])
        };
        let pad = main.pad;
        let width = main.area.width();
        let cell = self.px(26).min((width - 4 * pad - self.px(60)) / STYLES.len() as i32).max(1);
        let top = main.area.bottom;
        Panel {
            area: Area::new(0, top, width, top + cell + 2 * pad),
            items,
            dividers: divider,
            wrap: items.len(),
            cell,
            pad,
        }
    }

    pub(super) fn edit_bounds(&self, image: RECT, work: RECT) -> Area {
        let main = self.edit_panel(work.right - work.left);
        let size = main.area;
        let height = self.edit_palette(main, Tool::Arrow).area.bottom;
        let gap = self.px(6);
        let x = image.left + (image.right - image.left - size.width()) / 2;
        let x = x.clamp(work.left, (work.right - size.width()).max(work.left));
        let mut y = image.bottom + gap;
        if y + height > work.bottom {
            y = image.top - gap - height;
        }
        let y = y.clamp(work.top, (work.bottom - height).max(work.top));
        Area::new(x, y, x + size.width(), y + height)
    }

    pub(super) fn edit_hit(&self, width: i32, point: Point, tool: Tool) -> Option<Action> {
        let main = self.edit_panel(width);
        let palette = self.edit_palette(main, tool);
        for panel in [main, palette] {
            if let Some(action) = panel.hit(point, tool) {
                return Some(action);
            }
        }
        None
    }

    pub(super) unsafe fn paint_edit(&self, dc: HDC, editor: &Editor, width: i32) {
        let panel = self.edit_panel(width);
        let palette = self.edit_palette(panel, editor.tool);
        let saved = SaveDC(dc);
        if saved == 0 {
            return;
        }
        SelectObject(dc, GetStockObject(NULL_PEN));
        SelectObject(dc, GetStockObject(DC_BRUSH));
        if !self.font.is_null() {
            SelectObject(dc, self.font);
        }
        SetBkMode(dc, TRANSPARENT as i32);
        SetDCBrushColor(dc, WHITE);
        let bounds = Area::new(0, 0, width, palette.area.bottom);
        FillRect(dc, &rect(bounds), GetStockObject(DC_BRUSH));
        self.paint_panel(dc, editor, panel);
        self.paint_panel(dc, editor, palette);
        paint_palette_value(dc, palette, editor);
        RestoreDC(dc, saved);
    }

    fn layout(&self, editor: &Editor) -> Option<Layout> {
        if editor.editing {
            return None;
        }
        // 只有重新框选时才随拖动隐藏工具栏，绘制和移动标注时保持原位。
        let selecting = editor.tool == Tool::Select && editor.dragging();
        if editor.hidden || selecting {
            return None;
        }
        let selection = editor.selection()?;
        let screen = editor.monitor_for(selection);
        // 宽度不足时先压缩按钮间距，再按标注 / 操作两组换行。
        let wrap = screen.width() < self.px(460);
        let (columns, rows, pads) = if wrap { (9, 2, 6) } else { (17, 1, 8) };
        let pad = self
            .px(4)
            .min(screen.width() / 80)
            .min(screen.height() / 24);
        let gap = self.px(10).min(screen.height() / 10);
        let cell = self
            .px(32)
            .min((screen.width() - pads * pad) / columns)
            .min((screen.height() - 2 * pad) / (rows + 1));
        if cell < 1 {
            return None;
        }
        let width = columns * cell + pads * pad;
        let height = rows * cell + 2 * pad;
        let x = (selection.right - width).clamp(screen.left, screen.right - width);
        let y = adjacent_y(selection, screen, height, gap, true)
            .unwrap_or_else(|| (screen.bottom - height - gap).max(screen.top));
        let main = Panel {
            area: Area::new(x, y, x + width, y + height),
            items: BUTTONS,
            dividers: &[8, 10, 15],
            wrap: if wrap { 8 } else { BUTTONS.len() },
            cell,
            pad,
        };

        // 主栏定位不依赖样式栏，重复点击同一个图标时按钮不能跳走。
        let below = y >= selection.bottom;
        let mut stack = main.area;
        let mut palette = None;
        let options = if editor.tool == Tool::Mosaic {
            Some(MOSAIC)
        } else if editor.tool.has_style() {
            Some(STYLES)
        } else {
            None
        };
        if let Some(options) = options {
            let index = BUTTONS
                .iter()
                .position(|&(_, action)| action == Action::Tool(editor.tool))?;
            let anchor = center(main.button(index));
            let count = options.len() as i32;
            let room = (screen.bottom - stack.bottom).max(stack.top - screen.top);
            // 极窄屏优先保留全部按钮，不再单独显示数值。槽宽按「400px」留足。
            let readout = if screen.width() >= self.px(280) {
                self.px(64)
            } else {
                0
            };
            let step = self
                .px(24)
                .min((screen.width() - 4 * pad - readout) / count)
                .min(room - 3 * pad);
            let width = count * step + 4 * pad + readout;
            let height = step + 2 * pad;
            if step > 0 {
                let x = (anchor.x - width / 2).clamp(screen.left, screen.right - width);
                let y = adjacent_y(stack, screen, height, pad, below)?;
                palette = Some(Panel {
                    area: Area::new(x, y, x + width, y + height),
                    items: options,
                    dividers: if editor.tool == Tool::Mosaic {
                        &[3]
                    } else {
                        &[8]
                    },
                    wrap: options.len(),
                    cell: step,
                    pad,
                });
                stack.left = stack.left.min(x);
                stack.right = stack.right.max(x + width);
                stack.top = stack.top.min(y);
                stack.bottom = stack.bottom.max(y + height);
            }
        }
        let h = self.px(26);
        let tip_band = adjacent_y(stack, screen, h, pad, below).map(|y| {
            let margin = self.px(84);
            Area::new(
                (stack.left - margin).max(screen.left),
                y,
                (stack.right + margin).min(screen.right),
                y + h,
            )
        });
        let mut redraw = stack;
        if let Some(band) = tip_band {
            redraw.left = band.left;
            redraw.right = band.right;
            redraw.top = stack.top.min(band.top);
            redraw.bottom = stack.bottom.max(band.bottom);
        }
        Some(Layout {
            main,
            palette,
            tip_band,
            redraw,
        })
    }

    #[cfg(test)]
    pub fn bounds(&self, editor: &Editor) -> Option<RECT> {
        Some(rect(self.layout(editor)?.main.area))
    }

    pub fn contains(&self, editor: &Editor, point: Point) -> bool {
        self.layout(editor)
            .is_some_and(|layout| layout.panels().any(|panel| panel.area.contains(point)))
    }

    pub fn hover_bounds(&self, editor: &Editor) -> Option<RECT> {
        Some(rect(self.layout(editor)?.redraw))
    }

    pub fn hit_test(&self, editor: &Editor, point: Point) -> Option<Action> {
        for panel in self.layout(editor)?.panels() {
            if let Some(action) = panel.hit(point, editor.tool) {
                return Some(action);
            }
        }
        None
    }

    pub fn mouse_down(&self, editor: &mut Editor, point: Point) {
        if !self.contains(editor, point) {
            editor.begin(point);
            return;
        }
        // 面板留白吞掉点击，但不改变选区或当前标注工具。
        if let Some(action) = self.hit_test(editor, point) {
            if action == Action::Tool(editor.tool) {
                editor.apply(Action::Tool(Tool::Select));
            } else {
                editor.apply(action);
            }
        }
    }

    pub unsafe fn paint(&self, dc: HDC, editor: &Editor, _frame: &Frame) {
        if editor.editing {
            return;
        }
        let Some(area) = editor.visible_area() else {
            return;
        };
        let saved = SaveDC(dc);
        if saved == 0 {
            return;
        }
        SelectObject(dc, GetStockObject(NULL_PEN));
        SelectObject(dc, GetStockObject(DC_BRUSH));
        if !self.font.is_null() {
            SelectObject(dc, self.font);
        }
        SetBkMode(dc, TRANSPARENT as i32);
        let layout = self.layout(editor);
        self.paint_selection(dc, editor, area, layout.as_ref());
        if let Some(layout) = layout {
            for panel in layout.panels() {
                self.paint_panel(dc, editor, panel);
            }
            if let Some(panel) = layout.palette {
                paint_palette_value(dc, panel, editor);
            }
            for panel in layout.panels() {
                for (index, &(hint, action)) in panel.items.iter().enumerate() {
                    let button = panel.button(index);
                    if editor.dragging() || !button.contains(editor.cursor) {
                        continue;
                    }
                    let detail;
                    let hint = if let Action::Weight(weight) = action {
                        let px = editor.tool.preset(weight);
                        let kind = if matches!(editor.tool, Tool::Text | Tool::Number) {
                            "字号"
                        } else {
                            "线宽"
                        };
                        detail = format!("{hint}  {px} px  ·  滚轮调{kind}");
                        &detail
                    } else {
                        hint
                    };
                    if let Some(tip) = layout.tooltip(button, hint) {
                        badge(dc, tip, hint);
                    }
                }
            }
        }
        self.paint_pick_notice(dc, editor);
        RestoreDC(dc, saved);
    }

    unsafe fn paint_pick_notice(&self, dc: HDC, editor: &Editor) {
        let Some(notice) = &editor.pick_notice else {
            return;
        };
        let label = if notice.ok {
            format!("已取色 {}    右键或 Esc 回到截图", notice.text)
        } else {
            "没取到颜色    右键或 Esc 回到截图".to_owned()
        };
        let height = self.px(28);
        let swatch = if notice.ok { height - self.px(10) } else { 0 };
        let width = (label_width(&label, height) + swatch).min(editor.screen.width());
        let gap = self.px(18);
        let screen = editor.screen;
        let mut x = notice.point.x + gap;
        let mut y = notice.point.y + gap;
        if x + width > screen.right {
            x = notice.point.x - gap - width;
        }
        if y + height > screen.bottom {
            y = notice.point.y - gap - height;
        }
        x = x.clamp(screen.left, (screen.right - width).max(screen.left));
        y = y.clamp(screen.top, (screen.bottom - height).max(screen.top));
        let area = Area::new(x, y, x + width, y + height);
        rounded(dc, area, height / 3, ink());
        let mut text_box = rect(area);
        if notice.ok {
            let chip = Area::new(
                area.left + self.px(6),
                area.top + self.px(6),
                area.left + self.px(6) + swatch,
                area.bottom - self.px(6),
            );
            rounded(dc, chip, self.px(4), editor.color);
            text_box.left = chip.right + self.px(6);
        }
        SetTextColor(dc, WHITE);
        DrawTextW(
            dc,
            wide(&label).as_ptr(),
            -1,
            &mut text_box,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
    }

    unsafe fn paint_selection(
        &self,
        dc: HDC,
        editor: &Editor,
        area: Area,
        layout: Option<&Layout>,
    ) {
        let screen = editor.screen;
        // 边框画在选区外侧，导出的像素不含这圈线。两像素以上才看得清。
        let thickness = self.px(2).clamp(2, 4);
        SetDCBrushColor(dc, accent());
        let brush = GetStockObject(DC_BRUSH);
        for i in 1..=thickness {
            let border = Area::new(
                (area.left - i).max(screen.left),
                (area.top - i).max(screen.top),
                (area.right + i).min(screen.right),
                (area.bottom + i).min(screen.bottom),
            );
            FrameRect(dc, &rect(border), brush);
        }
        if editor.hidden {
            return;
        }
        if editor.selection().is_some() && layout.is_some() {
            let radius = self
                .px(5)
                .clamp(4, 7)
                .min((area.width().min(area.height()) / 5).max(1));
            let middle = center(area);
            for x in [area.left, middle.x, area.right - 1] {
                for y in [area.top, middle.y, area.bottom - 1] {
                    if x == middle.x && y == middle.y {
                        continue;
                    }
                    let dot = Area::new(x - radius, y - radius, x + radius + 1, y + radius + 1);
                    rounded(dc, dot, radius, accent());
                    rounded(dc, inset(dot, 1), radius, WHITE);
                }
            }
        }
        if let Some(area) = editor.handle_box() {
            let radius = self
                .px(5)
                .clamp(4, 7)
                .min((area.width().min(area.height()) / 5).max(1));
            let middle = center(area);
            let color = editor.handle_color().unwrap_or_else(accent);
            for x in [area.left, middle.x, area.right - 1] {
                for y in [area.top, middle.y, area.bottom - 1] {
                    if x == middle.x && y == middle.y {
                        continue;
                    }
                    let dot = Area::new(x - radius, y - radius, x + radius + 1, y + radius + 1);
                    rounded(dc, dot, radius, color);
                    rounded(dc, inset(dot, 1), radius, WHITE);
                }
            }
        }
        if let Some((tail, head)) = editor.handle_arrow() {
            let radius = self.px(5).clamp(4, 7);
            let color = editor.handle_arrow_color().unwrap_or_else(accent);
            for point in [tail, head] {
                let dot = Area::new(
                    point.x - radius,
                    point.y - radius,
                    point.x + radius + 1,
                    point.y + radius + 1,
                );
                rounded(dc, dot, radius, color);
                rounded(dc, inset(dot, 1), radius, WHITE);
            }
        }
    }

    unsafe fn paint_panel(&self, dc: HDC, editor: &Editor, panel: Panel) {
        let pad = panel.pad;
        rounded(dc, panel.area, pad * 4, border());
        rounded(dc, inset(panel.area, 1), pad * 4 - 2, WHITE);
        for (index, &(_, action)) in panel.items.iter().enumerate() {
            let button = panel.button(index);
            if index != panel.wrap && panel.dividers.contains(&index) {
                let x = button.left - pad;
                let line = Area::new(x, button.top + 2 * pad, x + 1, button.bottom - 2 * pad);
                SetDCBrushColor(dc, border());
                FillRect(dc, &rect(line), GetStockObject(DC_BRUSH));
            }
            let active = action == Action::Tool(editor.tool)
                || matches!(action, Action::Weight(w) if editor.tool.preset(w) == editor.size())
                || action == Action::Color(editor.color)
                || matches!(action, Action::MosaicBlock(size) if size == editor.mosaic_block)
                || matches!(action, Action::MosaicBrush(brush) if brush == editor.mosaic_brush);
            let highlight = active || (!editor.editing && !editor.dragging() && button.contains(editor.cursor));
            if highlight {
                rounded(dc, inset(button, 1), pad * 3, tint());
            }
            let c = center(button);
            match action {
                Action::Color(color) => {
                    let radius = panel.cell / 3;
                    let ring = if active {
                        self.px(2).min(radius / 2)
                    } else {
                        1
                    };
                    smooth_disc(
                        dc,
                        c,
                        radius,
                        radius - ring,
                        color,
                        if active { accent() } else { border() },
                    );
                }
                Action::Weight(weight) => {
                    let r = ((weight + 1) * panel.cell / 24).max(1);
                    SetDCBrushColor(dc, if highlight { accent() } else { ink() });
                    Ellipse(dc, c.x - r, c.y - r, c.x + r + 1, c.y + r + 1);
                }
                Action::MosaicBlock(size) => {
                    let r = match size {
                        8 => panel.cell / 10,
                        16 => panel.cell / 6,
                        _ => panel.cell / 4,
                    }
                    .max(2);
                    SetDCBrushColor(dc, if highlight { accent() } else { ink() });
                    Ellipse(dc, c.x - r, c.y - r, c.x + r + 1, c.y + r + 1);
                }
                Action::MosaicBrush(brush) => {
                    SetDCPenColor(dc, if highlight { accent() } else { ink() });
                    SelectObject(dc, GetStockObject(DC_PEN));
                    SelectObject(dc, GetStockObject(NULL_BRUSH));
                    let s = panel.cell / 3;
                    if brush {
                        let wave = [
                            POINT {
                                x: c.x - s,
                                y: c.y + s / 2,
                            },
                            POINT {
                                x: c.x - s / 3,
                                y: c.y - s,
                            },
                            POINT {
                                x: c.x + s / 3,
                                y: c.y + s,
                            },
                            POINT {
                                x: c.x + s,
                                y: c.y - s / 2,
                            },
                        ];
                        PolyBezier(dc, wave.as_ptr(), 4);
                    } else {
                        Rectangle(dc, c.x - s, c.y - s, c.x + s, c.y + s);
                    }
                    SelectObject(dc, GetStockObject(NULL_PEN));
                    SelectObject(dc, GetStockObject(DC_BRUSH));
                }
                _ => self.icons.paint(dc, index, button, highlight),
            }
        }
    }
}

// GDI 的 Ellipse 只有实心像素。色块按 4×4 覆盖率与背景混合，斜边才不会出现台阶。
unsafe fn smooth_disc(dc: HDC, center: Point, outer: i32, inner: i32, fill: u32, ring: u32) {
    if outer < 1 {
        return;
    }
    let inner = inner.clamp(0, outer);
    let left = center.x - outer;
    let top = center.y - outer;
    let side = outer * 2;
    const SCALE: i32 = 4;
    let samples = (SCALE * SCALE) as u32;
    let limit = |radius: i32| i64::from(radius) * i64::from(SCALE) * 2;
    let (outer_limit, inner_limit) = (limit(outer), limit(inner));
    for y in 0..side {
        for x in 0..side {
            let mut fill_count = 0;
            let mut ring_count = 0;
            for sy in 0..SCALE {
                for sx in 0..SCALE {
                    let dx = i64::from((x - outer) * SCALE + sx) * 2 + 1;
                    let dy = i64::from((y - outer) * SCALE + sy) * 2 + 1;
                    let distance = dx * dx + dy * dy;
                    if distance < inner_limit * inner_limit {
                        fill_count += 1;
                    } else if distance < outer_limit * outer_limit {
                        ring_count += 1;
                    }
                }
            }
            if fill_count + ring_count == 0 {
                continue;
            }
            let background = GetPixel(dc, left + x, top + y);
            if background == CLR_INVALID {
                continue;
            }
            SetPixel(
                dc,
                left + x,
                top + y,
                blend_coverage(background, ring, fill, ring_count, fill_count, samples),
            );
        }
    }
}

fn blend_coverage(
    background: u32,
    ring: u32,
    fill: u32,
    ring_count: u32,
    fill_count: u32,
    samples: u32,
) -> u32 {
    let outside = samples - ring_count - fill_count;
    let mut color = 0;
    for shift in [0, 8, 16] {
        let mixed = ((background >> shift) & 255) * outside
            + ((ring >> shift) & 255) * ring_count
            + ((fill >> shift) & 255) * fill_count;
        color |= ((mixed + samples / 2) / samples) << shift;
    }
    color
}

unsafe fn rounded(dc: HDC, area: Area, diameter: i32, color: u32) {
    SetDCBrushColor(dc, color);
    RoundRect(
        dc,
        area.left,
        area.top,
        area.right,
        area.bottom,
        diameter.max(1),
        diameter.max(1),
    );
}

unsafe fn paint_palette_value(dc: HDC, panel: Panel, editor: &Editor) {
    let last = panel.button(panel.items.len() - 1);
    let right = panel.area.right - panel.pad;
    if right > last.right {
        let readout = Area::new(last.right + panel.pad, last.top, right, last.bottom);
        paint_readout(dc, readout, &palette_value(editor));
    }
}

fn style_value(size: i32) -> String {
    format!("{size}px")
}

fn palette_value(editor: &Editor) -> String {
    if editor.tool == Tool::Mosaic {
        let size = editor
            .draft
            .as_ref()
            .filter(|mark| mark.tool == Tool::Mosaic)
            .map(|mark| mark.weight)
            .unwrap_or(editor.mosaic_block);
        return style_value(size);
    }
    if let Some(mark) = editor
        .draft
        .as_ref()
        .filter(|mark| mark.tool == editor.tool)
    {
        return style_value(mark.weight);
    }
    style_value(editor.size())
}

/// 字号直接写在白条上，左边一根细分隔线。
unsafe fn paint_readout(dc: HDC, area: Area, text: &str) {
    let inset = area.height() / 5;
    let divider = RECT {
        left: area.left,
        top: area.top + inset,
        right: area.left + 1,
        bottom: area.bottom - inset,
    };
    SetDCBrushColor(dc, border());
    FillRect(dc, &divider, GetStockObject(DC_BRUSH));
    let mut text_box = RECT {
        left: area.left + 8,
        top: area.top,
        right: area.right - 2,
        bottom: area.bottom,
    };
    SetTextColor(dc, ink());
    DrawTextW(
        dc,
        wide(text).as_ptr(),
        -1,
        &mut text_box,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
}

unsafe fn badge(dc: HDC, area: Area, text: &str) {
    rounded(dc, area, area.height() / 3, ink());
    let mut rect = rect(area);
    SetTextColor(dc, WHITE);
    DrawTextW(
        dc,
        wide(text).as_ptr(),
        -1,
        &mut rect,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_style_buttons_match_capture_presets() {
        let bar = Toolbar::build(144, true);
        let main = bar.edit_panel(1280);
        let width = main.area.width();
        for tool in [Tool::Arrow, Tool::Rectangle, Tool::Ellipse, Tool::Pen, Tool::Text, Tool::Number, Tool::Mosaic] {
            let palette = bar.edit_palette(main, tool);
            let expected = if tool == Tool::Mosaic { MOSAIC } else { STYLES };
            for (index, &(_, action)) in expected.iter().enumerate() {
                let point = center(palette.button(index));
                let expected = match action {
                    Action::Weight(w) => Action::Weight(tool.preset(w)),
                    other => other,
                };
                assert_eq!(bar.edit_hit(width, point, tool), Some(expected));
            }
        }
    }

    #[test]
    fn pin_edit_buttons_stay_on_screen_and_do_not_intercept_the_image() {
        let work = RECT { left: -1280, top: 0, right: 0, bottom: 960 };
        let mut image = RECT { left: -100, top: 120, right: 0, bottom: 260 };
        let bar = Toolbar::build(144, true);
        let bounds = bar.edit_bounds(image, work);
        assert_eq!(bounds.right, work.right);
        assert!(bounds.top > image.bottom);
        let panel = bar.edit_panel(bounds.width());
        for i in 0..EDIT_TOOLS.len() {
            assert_eq!(bar.edit_hit(bounds.width(), center(panel.button(i)), Tool::Arrow), Some(EDIT_TOOLS[i].1));
        }
        assert_eq!(bar.edit_hit(bounds.width(), Point::new(0, 0), Tool::Arrow), None);
        image.bottom = work.bottom;
        assert!(bar.edit_bounds(image, work).bottom < image.top);

        let mut editor = Editor::new(800, 400);
        editor.select_area(editor.screen);
        editor.editing = true;
        editor.tool = Tool::Arrow;
        assert!(bar.layout(&editor).is_none());
        bar.mouse_down(&mut editor, Point::new(400, 375));
        editor.end(Point::new(490, 340));
        assert_eq!(editor.marks.len(), 1);
        assert_eq!(editor.result, None);
    }

    #[test]
    fn arrow_gestures_keep_toolbar_and_palette_in_place() {
        let bar = Toolbar::new(96, 1280);
        let mut editor = Editor::new(1280, 720);
        editor.select_area(Area::new(50, 50, 1000, 400));
        editor.apply(Action::Tool(Tool::Arrow));
        let initial = bar.layout(&editor).unwrap();
        let palette = initial.palette.unwrap().area;
        let check = |editor: &Editor| {
            let layout = bar.layout(editor).expect("绘制箭头时工具栏应保持可见");
            assert_eq!(layout.main.area, initial.main.area);
            assert_eq!(layout.palette.unwrap().area, palette);
        };
        for (start, end) in [
            (Point::new(100, 100), Point::new(400, 100)),
            (Point::new(250, 100), Point::new(250, 150)),
            (Point::new(400, 150), Point::new(500, 230)),
        ] {
            editor.begin(start);
            check(&editor);
            editor.drag(end);
            check(&editor);
            editor.end(end);
            check(&editor);
            assert_eq!(editor.marks.len(), 1);
        }
    }

    #[test]
    fn other_annotations_keep_toolbar_and_palette_in_place() {
        let bar = Toolbar::new(96, 1280);
        for tool in [
            Tool::Rectangle,
            Tool::Ellipse,
            Tool::Pen,
            Tool::Mosaic,
            Tool::Number,
        ] {
            let mut editor = Editor::new(1280, 720);
            editor.select_area(Area::new(50, 50, 1000, 400));
            editor.apply(Action::Tool(tool));
            let initial = bar.layout(&editor).unwrap();
            let check = |editor: &Editor| {
                let layout = bar.layout(editor).expect("标注时工具栏应保持可见");
                assert_eq!(layout.main.area, initial.main.area, "{tool:?}");
                assert_eq!(
                    layout.palette.unwrap().area,
                    initial.palette.unwrap().area,
                    "{tool:?}"
                );
            };
            editor.begin(Point::new(100, 100));
            check(&editor);
            editor.drag(Point::new(250, 200));
            check(&editor);
            editor.end(Point::new(250, 200));
            check(&editor);
        }
    }

    #[test]
    fn pressing_existing_text_keeps_the_style_bar() {
        let bar = Toolbar::new(96, 800);
        let mut editor = Editor::new(800, 400);
        editor.apply(Action::Full);
        editor.apply(Action::Tool(Tool::Text));
        editor.apply(Action::Color(0x00ff00));
        editor.apply(Action::Weight(20));
        let origin = Point::new(80, 90);
        editor.add_text(origin, "标题".into());
        editor.apply(Action::Color(0x0000ff));
        editor.apply(Action::Weight(40));
        editor.begin(Point::new(origin.x + 2, origin.y + 2));
        assert!(editor.draft.is_some());
        assert!(!editor.dragging());
        assert!(bar.bounds(&editor).is_some());
        let initial = bar.layout(&editor).unwrap();
        editor.drag(Point::new(origin.x + 30, origin.y + 24));
        assert!(editor.dragging());
        let layout = bar.layout(&editor).unwrap();
        assert_eq!(layout.main.area, initial.main.area);
        assert_eq!(layout.palette.unwrap().area, initial.palette.unwrap().area);
    }

    #[test]
    fn no_panel_during_preview_drag_or_picker() {
        let bar = Toolbar::new(96, 1280);
        let mut editor = Editor::new(1280, 720);
        editor.hover = Some(Area::new(50, 50, 1000, 400));
        assert!(bar.bounds(&editor).is_none());
        editor.begin(Point::new(60, 60));
        editor.drag(Point::new(300, 200));
        assert!(bar.bounds(&editor).is_none());
        editor.end(Point::new(300, 200));
        let after = bar.layout(&editor).unwrap().main.area;
        editor.apply(Action::Tool(Tool::Picker));
        assert_eq!(bar.layout(&editor).unwrap().main.area, after);
    }

    #[test]
    fn single_icon_row_follows_selection_and_flips_above_at_bottom() {
        let bar = Toolbar::new(96, 1280);
        let mut editor = Editor::new(1280, 720);
        editor.select_area(Area::new(300, 80, 1000, 400));
        let below = bar.bounds(&editor).unwrap();
        assert_eq!(below.right, 1000);
        assert!(below.top > 405 && below.bottom - below.top <= 44);
        editor.select_area(Area::new(300, 350, 1000, 718));
        let above = bar.bounds(&editor).unwrap();
        assert_eq!(above.right, 1000);
        assert!(above.bottom < 345);
    }

    #[test]
    fn every_command_is_reachable_on_narrow_high_dpi_screens() {
        let bar = Toolbar::new(192, 1920);
        for (width, height) in [(1920, 1080), (480, 320), (320, 180), (160, 90)] {
            let mut editor = Editor::new(width, height);
            editor.apply(Action::Full);
            let panel = bar.bounds(&editor).unwrap();
            assert!(panel.left >= 0 && panel.right <= width);
            assert!(panel.top >= 0 && panel.bottom <= height);
            let mut actions = Vec::new();
            for y in (panel.top..panel.bottom).step_by(3) {
                for x in (panel.left..panel.right).step_by(3) {
                    if let Some(action) = bar.hit_test(&editor, Point::new(x, y)) {
                        if !actions.contains(&action) {
                            actions.push(action);
                        }
                    }
                }
            }
            assert_eq!(actions.len(), 17);
            assert_eq!(actions.last(), Some(&Action::Copy));
        }
    }

    #[test]
    fn palette_clicks_change_style_and_same_tool_closes_it() {
        let bar = Toolbar::new(96, 1280);
        let mut editor = Editor::new(1280, 720);
        editor.apply(Action::Full);
        let main = bar.layout(&editor).unwrap().main;
        let pen = center(main.button(4));
        bar.mouse_down(&mut editor, pen);
        assert_eq!(editor.tool, Tool::Pen);
        let layout = bar.layout(&editor).unwrap();
        assert_eq!(main.area, layout.main.area);
        let palette = layout.palette.unwrap();
        assert!(palette.area.bottom < main.area.top);
        for (index, &(_, action)) in STYLES.iter().enumerate() {
            let point = center(palette.button(index));
            assert!(bar.contains(&editor, point));
            assert_eq!(bar.hit_test(&editor, point), Some(action));
            bar.mouse_down(&mut editor, point);
            match action {
                Action::Color(color) => assert_eq!(editor.color, color),
                Action::Weight(weight) => assert_eq!(editor.weight, weight),
                _ => panic!("非样式操作"),
            }
        }
        bar.mouse_down(&mut editor, pen);
        assert_eq!(editor.tool, Tool::Select);
        assert!(!bar.contains(&editor, center(palette.area)));
        assert!(editor.draft.is_none());
    }

    #[test]
    fn palette_shows_wheel_changes_and_label_presets_keep_their_pixel_sizes() {
        let bar = Toolbar::new(96, 800);
        let mut editor = Editor::new(800, 400);
        editor.apply(Action::Full);
        let frame = Frame::synthetic(800, 400, &vec![160; 800 * 400 * 4]).unwrap();
        for (tool, sizes) in [
            (Tool::Pen, [1, 3, 5]),
            (Tool::Text, [16, 20, 24]),
            (Tool::Number, [13, 15, 17]),
        ] {
            editor.apply(Action::Tool(tool));
            let panel = bar.layout(&editor).unwrap().palette.unwrap();
            for (index, size) in sizes.into_iter().enumerate() {
                bar.mouse_down(&mut editor, center(panel.button(index + 8)));
                assert_eq!(editor.size(), size);
            }
            let readout = Area::new(
                panel.button(10).right,
                panel.area.top,
                panel.area.right,
                panel.area.bottom,
            );
            let render = |state: &Editor| {
                let image =
                    frame.render_sample(state, |dc| unsafe { bar.paint(dc, state, &frame) });
                readout.crop(&image.pixels, 800).unwrap().pixels
            };
            let before = render(&editor);
            editor.wheel(120, false);
            let thicker = render(&editor);
            editor.wheel(-120, true);
            assert_ne!(before, thicker);
            assert_eq!(thicker, render(&editor));
            assert!(bar.contains(&editor, center(readout)));
            assert_eq!(bar.hit_test(&editor, center(readout)), None);
        }
    }

    #[test]
    fn redraw_covers_all_tips_without_intercepting_clicks() {
        let bar = Toolbar::new(144, 1280);
        let mut editor = Editor::new(1280, 720);
        assert!(bar.hover_bounds(&editor).is_none());
        for selection in [Area::new(10, 10, 90, 70), Area::new(400, 480, 1280, 720)] {
            editor.select_area(selection);
            editor.apply(Action::Tool(Tool::Text));
            let layout = bar.layout(&editor).unwrap();
            let r = bar.hover_bounds(&editor).unwrap();
            let dirty = Area::new(r.left, r.top, r.right, r.bottom);
            assert!(r.left >= 0 && r.top >= 0 && r.right <= 1280 && r.bottom <= 720);
            assert!(!bar.contains(&editor, center(selection)));
            for panel in [layout.main, layout.palette.unwrap()] {
                for index in 0..panel.items.len() {
                    let button = panel.button(index);
                    let tip = layout.tooltip(button, panel.items[index].0).unwrap();
                    for rect in [button, tip] {
                        assert!(dirty.contains(Point::new(rect.left, rect.top)));
                        assert!(dirty.contains(Point::new(rect.right - 1, rect.bottom - 1)));
                    }
                    assert!(!bar.contains(&editor, center(tip)));
                }
            }
        }
        editor.apply(Action::ToggleBar);
        assert!(bar.hover_bounds(&editor).is_none());
    }

    #[test]
    fn tiny_selection_does_not_show_a_size_badge() {
        let mut editor = Editor::new(800, 400);
        editor.select_area(Area::new(0, 0, 8, 8));
        let frame = Frame::synthetic(800, 400, &vec![255; 800 * 400 * 4]).unwrap();
        let bar = Toolbar::new(96, 800);
        let image = frame.render_sample(&editor, |dc| unsafe { bar.paint(dc, &editor, &frame) });
        let main = bar.layout(&editor).unwrap().main.area;
        let badge_pixels = image
            .pixels
            .chunks_exact(4)
            .enumerate()
            .filter(|(i, pixel)| {
                let p = Point::new((i % 800) as i32, (i / 800) as i32);
                !main.contains(p) && pixel[..3] == ink().to_be_bytes()[1..]
            })
            .count();
        assert_eq!(badge_pixels, 0);
    }

    #[test]
    fn offscreen_icons_have_ink_and_antialiased_edges_and_tips_only_on_hover() {
        let mut editor = Editor::new(800, 400);
        editor.select_area(Area::new(100, 70, 720, 220));
        let frame = Frame::synthetic(800, 400, &vec![140; 800 * 400 * 4]).unwrap();
        let bar = Toolbar::new(96, 800);
        let render = |state: &Editor| {
            frame.render_sample(state, |dc| unsafe { bar.paint(dc, state, &frame) })
        };
        let image = render(&editor);
        let layout = bar.layout(&editor).unwrap();
        for (index, &(hint, action)) in BUTTONS.iter().enumerate() {
            let button = layout.main.button(index);
            let icon = inset(button, 6).crop(&image.pixels, 800).unwrap();
            let mut shades = std::collections::BTreeSet::new();
            for pixel in icon.pixels.chunks_exact(4) {
                shades.insert(pixel[2]);
            }
            assert!(
                shades.len() > 2 && shades.first() < Some(&100),
                "{action:?}"
            );
            let tip = layout.tooltip(button, hint).unwrap();
            let hidden = tip.crop(&image.pixels, 800).unwrap();
            assert!(hidden
                .pixels
                .chunks_exact(4)
                .all(|p| p == &hidden.pixels[..4]));
        }
        let text = layout.main.button(5);
        editor.drag(center(text));
        let hovered = render(&editor);
        let tip = layout.tooltip(text, BUTTONS[5].0).unwrap();
        for area in [tip, text] {
            assert_ne!(
                area.crop(&image.pixels, 800).unwrap(),
                area.crop(&hovered.pixels, 800).unwrap()
            );
        }
    }

    #[test]
    fn color_swatches_blend_their_edges() {
        let mut editor = Editor::new(800, 400);
        editor.select_area(Area::new(100, 70, 720, 220));
        editor.apply(Action::Tool(Tool::Arrow));
        let frame = Frame::synthetic(800, 400, &vec![140; 800 * 400 * 4]).unwrap();
        let bar = Toolbar::new(96, 800);
        let image = frame.render_sample(&editor, |dc| unsafe { bar.paint(dc, &editor, &frame) });
        let button = bar.layout(&editor).unwrap().palette.unwrap().button(0);
        let mut greens = std::collections::BTreeSet::new();
        for pixel in button
            .crop(&image.pixels, 800)
            .unwrap()
            .pixels
            .chunks_exact(4)
        {
            greens.insert(pixel[1]);
        }
        assert!(greens.len() > 6, "{greens:?}");
    }
}
