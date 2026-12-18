//! 面板只消费当前页的摘要。布局、命中和绘制均使用客户区物理像素。
use std::ptr::null_mut;

use opaste::{icon::AppIcon, wide, Bitmap, Filter};
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{DrawIconEx, DI_NORMAL};

use super::view::{Hit, View};
use super::{DEFAULT_HEIGHT, DEFAULT_WIDTH, MIN_WIDTH};

#[path = "glyphs.rs"]
mod glyphs;
use glyphs::Canvas;

// DIB 中的 B、G、R 三个字节对应 0xRRGGBB；只在调用 SetTextColor 时转换。
const WHITE: u32 = 0xffffff;

fn tone() -> opaste::Palette {
    #[cfg(test)]
    {
        opaste::LIGHT
    }
    #[cfg(not(test))]
    {
        opaste::palette()
    }
}
const PAGE_SIZE: usize = 30;
const CARD_GAP: i32 = 8;
const CARD_STEP: i32 = 120;
const COMPACT_STEP: i32 = 92;

thread_local! {
    static COMPACT_CARDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn set_compact_cards(enabled: bool) {
    COMPACT_CARDS.set(enabled);
}

pub(super) fn compact_cards() -> bool {
    COMPACT_CARDS.get()
}
const HEADER_TOP: i32 = 5;
const BODY_TOP: i32 = 31;
const BODY_BOTTOM: i32 = 6;

fn rect(left: i32, top: i32, width: i32, height: i32) -> RECT {
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

fn inset(r: RECT, n: i32) -> RECT {
    RECT {
        left: r.left + n,
        top: r.top + n,
        right: r.right - n,
        bottom: r.bottom - n,
    }
}

fn bitmap_info(width: i32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    }
}

// 菜单只借用位图，必须等菜单销毁后再释放。
pub(super) struct MenuIcon(pub HBITMAP);

impl Drop for MenuIcon {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.0) };
    }
}

pub(super) fn menu_icon(style: u8, dpi: u32) -> Option<MenuIcon> {
    let size = (18 * dpi as i32 / 96).clamp(16, 96);
    let mut bits = null_mut();
    let bitmap = unsafe {
        CreateDIBSection(
            null_mut(),
            &bitmap_info(size, size),
            DIB_RGB_COLORS,
            &mut bits,
            null_mut(),
            0,
        )
    };
    if bitmap.is_null() {
        return None;
    }
    let icon = MenuIcon(bitmap);
    if bits.is_null() {
        return None;
    }
    let pixels =
        unsafe { std::slice::from_raw_parts_mut(bits.cast::<u32>(), (size * size) as usize) };
    pixels.fill(0);
    Canvas {
        width: size,
        pixels,
    }
    .icon(
        rect(0, 0, size, size),
        size - 2,
        Hit::Filter(Filter::Group(style.into())),
        WHITE,
    );
    // 白色线条的覆盖率转为菜单所需的预乘透明度。
    for pixel in pixels {
        let alpha = *pixel & 255;
        *pixel = (alpha << 24) | (alpha * 72 / 255 * 0x010101);
    }
    Some(icon)
}

pub(super) struct Surface {
    pub(super) dc: HDC,
    bitmap: HBITMAP,
    bits: *mut u32,
    pub(super) width: i32,
    pub(super) height: i32,
}

impl Surface {
    pub(super) fn blank(width: i32, height: i32) -> Result<Self, String> {
        Self::new(width, height)
    }

    // 预览窗口只保留按屏幕尺寸缩放后的画面，原图在绘制完成后即可释放。
    pub(super) fn preview(
        bitmap: &Bitmap,
        width: i32,
        height: i32,
        padding: i32,
    ) -> Result<Self, String> {
        if !valid_image(bitmap) || width <= padding * 2 || height <= padding * 2 {
            return Err("图片预览尺寸无效".into());
        }
        let surface = Self::new(width, height)?;
        let bounds = rect(0, 0, width, height);
        unsafe {
            FillRect(surface.dc, &bounds, GetStockObject(WHITE_BRUSH));
            image(surface.dc, bitmap, inset(bounds, padding));
            GdiFlush();
        }
        Ok(surface)
    }

    fn new(width: i32, height: i32) -> Result<Self, String> {
        if !(1..=32767).contains(&width)
            || !(1..=32767).contains(&height)
            || i64::from(width) * i64::from(height) * 4 > isize::MAX as i64
        {
            return Err("面板尺寸无效".into());
        }
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return Err("无法创建面板内存 DC".into());
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(
                dc,
                &bitmap_info(width, height),
                DIB_RGB_COLORS,
                &mut bits,
                null_mut(),
                0,
            );
            let surface = Self {
                dc,
                bitmap,
                bits: bits.cast(),
                width,
                height,
            };
            if bitmap.is_null() || bits.is_null() || SelectObject(dc, bitmap).is_null() {
                return Err("无法创建面板缓冲区".into());
            }
            SetBkMode(dc, TRANSPARENT as i32);
            SetStretchBltMode(dc, HALFTONE);
            SetBrushOrgEx(dc, 0, 0, null_mut());
            Ok(surface)
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.dc);
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
        }
    }
}

pub(super) struct Font(pub(super) HFONT);

impl Font {
    pub(super) fn new(height: i32, weight: u32) -> Result<Self, String> {
        let font = unsafe {
            CreateFontW(
                -height,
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
                CLEARTYPE_QUALITY as u32,
                0,
                wide("Microsoft YaHei UI").as_ptr(),
            )
        };
        if font.is_null() {
            return Err("无法创建面板字体".into());
        }
        Ok(Self(font))
    }

    fn mono(height: i32) -> Result<Self, String> {
        let font = unsafe {
            CreateFontW(
                -height,
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                CLEARTYPE_QUALITY as u32,
                0,
                wide("Consolas").as_ptr(),
            )
        };
        if font.is_null() {
            return Self::new(height, FW_NORMAL);
        }
        Ok(Self(font))
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.0);
        }
    }
}

pub(super) struct Paint {
    // 先释放选入字体的内存 DC，再释放各字体。
    surface: Surface,
    body: Font,
    brand: Font,
    small: Font,
    edit: Font,
    mono: Font,
    logo: AppIcon,
    source_logo: AppIcon,
    dpi: i32,
    search: RECT,
    buttons: [(Hit, RECT); 7],
    list: RECT,
    count: usize,
}

impl Paint {
    pub fn new(width: i32, height: i32, dpi: i32) -> Result<Self, String> {
        let surface = Surface::new(width, height)?;
        // 正文下限按屏幕 DPI 换算，不能跟着窗口再缩一次。
        let min_body = (14 * dpi + 48) / 96;
        // 绘制、搜索框和鼠标命中共用同一比例。窗口缩短到最小字号后改为减少行数。
        let width_dpi = (width * 96 + DEFAULT_WIDTH / 2) / DEFAULT_WIDTH;
        let height_dpi = (height * 96 + DEFAULT_HEIGHT / 2) / DEFAULT_HEIGHT;
        let min_dpi = (dpi * MIN_WIDTH + DEFAULT_WIDTH / 2) / DEFAULT_WIDTH;
        let dpi = dpi
            .min(width_dpi)
            .min(height_dpi.max(min_dpi))
            .min(height * 96 / 230)
            .max(1);
        let px = |v: i32| (v * dpi + 48) / 96;
        let right = width - px(16);
        let button = |x, y| rect(x, y, px(32), px(32));
        let tab = |x| button(px(x), px(57));
        let footer = |x| button(right - px(x), height - px(38));
        let search_left = px(132);
        let search = rect(search_left, px(16), right - px(74) - search_left, px(32));
        let list = rect(px(16), px(98), width - 2 * px(16), height - px(44) - px(98));
        // 卡片留出两到三行正文，或一张能看清的图片。
        let step = if COMPACT_CARDS.get() {
            COMPACT_STEP
        } else {
            CARD_STEP
        };
        let count = ((list.bottom - list.top + px(CARD_GAP)) / px(step)).clamp(1, PAGE_SIZE as i32);
        Ok(Self {
            surface,
            body: Font::new(px(17).max(min_body), FW_NORMAL)?,
            brand: Font::new(px(19), FW_BOLD)?,
            small: Font::new(px(14), FW_NORMAL)?,
            edit: Font::new(px(16), FW_NORMAL)?,
            mono: Font::mono(px(14))?,
            logo: AppIcon::logo(px(28))?,
            source_logo: AppIcon::logo(px(20))?,
            dpi,
            search,
            buttons: [
                (Hit::PinWindow, button(right - px(67), px(16))),
                (Hit::More, button(right - px(32), px(16))),
                (Hit::Filter(Filter::All), tab(16)),
                (Hit::Filter(Filter::Favorites), tab(51)),
                (Hit::Prev, footer(102)),
                (Hit::Next, footer(70)),
                (Hit::Help, footer(32)),
            ],
            list,
            count: count as usize,
        })
    }

    fn px(&self, v: i32) -> i32 {
        (v * self.dpi + 48) / 96
    }

    pub fn clear_search(&self, view: &View) -> Option<RECT> {
        if view.query.is_empty() {
            return None;
        }
        let p = |n| self.px(n);
        Some(rect(
            self.search.right - p(28),
            self.search.top + p(4),
            p(24),
            p(24),
        ))
    }

    pub fn edit_rect(&self) -> RECT {
        let mut r = inset(self.search, self.px(5));
        r.left = self.search.left + self.px(36);
        r.right = self.search.right - self.px(8);
        r
    }

    pub fn edit_rect_for(&self, view: &View) -> RECT {
        let mut r = self.edit_rect();
        if let Some(clear) = self.clear_search(view) {
            r.right = clear.left - self.px(4);
        }
        r
    }

    pub fn edit_font(&self) -> HFONT {
        self.edit.0
    }

    pub fn visible(&self, view: &View) -> usize {
        self.fitted(view).max(1)
    }

    /// 行高随内容变化。确保选中项完整可见，到页尾再向前补足能放下的记录。
    pub(super) fn align_rows(&self, view: &mut View) {
        view.selected = view.selected.min(view.rows.len().saturating_sub(1));
        view.first = view.first.min(view.selected);
        let gap = self.px(CARD_GAP);
        let capacity = self.list.bottom - self.list.top + gap;
        let mut used = 0;
        for index in (view.first..=view.selected).rev() {
            let step = self.row_height(view, index) + gap;
            if used + step > capacity && index < view.selected {
                view.first = index + 1;
                break;
            }
            used += step;
        }
        for index in view.selected + 1..view.rows.len() {
            used += self.row_height(view, index) + gap;
            if used > capacity {
                return;
            }
        }
        while view.first > 0 {
            used += self.row_height(view, view.first - 1) + gap;
            if used > capacity {
                break;
            }
            view.first -= 1;
        }
    }

    fn body_lines(&self, view: &View, index: usize) -> i32 {
        let Some(row) = view.rows.get(index) else {
            return 2;
        };
        if row.kind == Filter::Images {
            return 3;
        }
        let text = if row.note.is_empty() {
            display_preview(row.kind, row.html, &row.label)
        } else {
            display_preview(row.kind, row.html, &row.note)
        };
        let width = (self.list.right - self.list.left - self.px(24)).max(self.px(40));
        let char_width = if row.note.is_empty() && is_link(row.kind, &row.label) && text.is_ascii() {
            self.px(10)
        } else {
            self.px(16)
        };
        let per = (width / char_width.max(1)).max(4) as usize;
        let mut lines = 0;
        for line in text.split('\n') {
            let count = line.chars().count().max(1);
            lines += count.div_ceil(per) as i32;
        }
        lines.clamp(1, 3)
    }

    fn row_height(&self, view: &View, index: usize) -> i32 {
        let lines = self.body_lines(view, index);
        self.px(28) + lines * self.px(30) + self.px(8)
    }

    fn fitted(&self, view: &View) -> usize {
        if view.rows.is_empty() {
            return self.count;
        }
        let gap = self.px(CARD_GAP);
        let mut y = self.list.top;
        let mut count = 0;
        while view.first + count < view.rows.len() && count < PAGE_SIZE {
            let next = y + self.row_height(view, view.first + count);
            if next > self.list.bottom && count > 0 {
                break;
            }
            y = next + gap;
            count += 1;
        }
        count
    }

    fn rows(&self, view: &View) -> std::ops::Range<usize> {
        let count = self.fitted(view);
        let mut end = (view.first + count).min(view.rows.len());
        // 底部还能露出下一条时允许绘制，但翻页和滚轮仅计算完整行。
        if end < view.rows.len() && self.card(view, count).top < self.list.bottom {
            end += 1;
        }
        view.first..end
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn size(&self) -> (i32, i32) {
        (self.surface.width, self.surface.height)
    }

    pub(super) fn card(&self, view: &View, slot: usize) -> RECT {
        let gap = self.px(CARD_GAP);
        let mut top = self.list.top;
        for i in 0..slot {
            top += self.row_height(view, view.first + i) + gap;
        }
        let height = self.row_height(view, view.first + slot);
        RECT {
            top,
            bottom: top + height,
            ..self.list
        }
    }

    fn time_rect(&self, card: RECT, view: &View, i: usize) -> RECT {
        let right = card.right - self.px(12);
        let width = if view.rows[i].time.len() <= 5 { 50 } else { 96 };
        // 四个图标始终占位，窄卡片里优先保住图标，时间省略。
        let reserved = self.px(28) * 4 + self.px(8);
        let left = (right - self.px(width)).max(card.left + self.px(84) + reserved);
        rect(
            left.min(right - 1),
            card.top + self.px(HEADER_TOP),
            (right - left).max(1),
            self.px(26),
        )
    }

    /// 复制、删除、收藏、置顶都固定在时间左侧，不随鼠标出现或消失。
    fn actions(&self, card: RECT, view: &View, i: usize) -> [(Hit, RECT); 4] {
        let size = self.px(28);
        let right = self.time_rect(card, view, i).left - self.px(4);
        let top = card.top + self.px(HEADER_TOP - 1);
        let button = |n| rect(right - n * size, top, size, size);
        [
            (Hit::Copy(i), button(4)),
            (Hit::Delete(i), button(3)),
            (Hit::Favorite(i), button(2)),
            (Hit::Pin(i), button(1)),
        ]
    }

    fn enabled(view: &View, hit: Hit) -> bool {
        match hit {
            Hit::Prev => view.page > 0,
            Hit::Next => view.page.saturating_add(1) < view.total.div_ceil(PAGE_SIZE),
            _ => true,
        }
    }

    fn group_count(&self, view: &View) -> usize {
        let slots = (self.list.right - self.px(242)) / self.px(35).max(1);
        view.groups.len().min(slots.clamp(1, 8) as usize)
    }

    fn toolbar(&self, view: &View) -> Vec<(Hit, RECT)> {
        let mut items: Vec<_> = self
            .buttons
            .iter()
            .copied()
            .filter(|(hit, _)| !matches!(hit, Hit::Filter(_)))
            .collect();
        items.extend(self.filter_slots(view).0);
        items
    }

    /// 放得下的分类留在栏上，其余记为溢出。溢出不是用户隐藏，加宽窗口后会回到栏上。
    fn filter_slots(&self, view: &View) -> (Vec<(Hit, RECT)>, Vec<Filter>) {
        if view.bar.is_empty() {
            self.legacy_filters(view)
        } else {
            self.ordered_filters(view)
        }
    }

    fn overflow_filters(&self, view: &View) -> Vec<Filter> {
        self.filter_slots(view).1
    }

    fn legacy_filters(&self, view: &View) -> (Vec<(Hit, RECT)>, Vec<Filter>) {
        let count = self.group_count(view);
        let tab = |x| rect(self.px(x), self.px(57), self.px(32), self.px(32));
        let mut items = vec![
            (Hit::Filter(Filter::All), tab(16)),
            (Hit::Filter(Filter::Favorites), tab(51)),
        ];
        for (i, group) in view.groups[..count].iter().enumerate() {
            let mut id = group.id;
            if i + 1 == count {
                if let Filter::Group(selected) = view.filter {
                    if selected > id {
                        id = selected;
                    }
                }
            }
            items.push((Hit::Filter(Filter::Group(id)), tab(86 + 35 * i as i32)));
        }
        let x = 86 + 35 * count as i32;
        items.extend([
            (Hit::AddGroup, tab(x)),
            (Hit::Filter(Filter::Text), tab(x + 51)),
            (Hit::Filter(Filter::Images), tab(x + 86)),
            (Hit::Filter(Filter::Files), tab(x + 121)),
        ]);
        let shown = |filter: Filter| items.iter().any(|(hit, _)| *hit == Hit::Filter(filter));
        let mut overflow = Vec::new();
        for group in &view.groups {
            let filter = Filter::Group(group.id);
            if !shown(filter) {
                overflow.push(filter);
            }
        }
        for filter in [Filter::Text, Filter::Images, Filter::Files] {
            if !shown(filter) {
                overflow.push(filter);
            }
        }
        (items, overflow)
    }

    fn ordered_filters(&self, view: &View) -> (Vec<(Hit, RECT)>, Vec<Filter>) {
        let tab = |x| rect(self.px(x), self.px(57), self.px(32), self.px(32));
        let mut items = Vec::new();
        let mut overflow = Vec::new();
        let mut x = 16;
        // 加号始终留一个位置。
        let limit = self.surface.width - self.px(16 + 35);
        for filter in &view.bar {
            let area = tab(x);
            if area.right > limit {
                overflow.push(*filter);
                continue;
            }
            items.push((Hit::Filter(*filter), area));
            x += 35;
        }
        let add = tab(x);
        if add.right <= self.surface.width - self.px(16) {
            items.push((Hit::AddGroup, add));
        }
        (items, overflow)
    }

    pub(super) fn restore_hover(&self, view: &mut View, x: i32, y: i32) {
        // 刷新可能改变行顺序。先确定鼠标下的新卡片，再命中该卡片的操作按钮。
        view.hover = self.hit(view, x, y);
        if matches!(view.hover, Hit::Row(_)) {
            view.hover = self.hit(view, x, y);
        }
    }

    fn delete_buttons(&self, card: RECT) -> [(Hit, RECT); 2] {
        let p = |n| self.px(n);
        let y = card.bottom - p(40);
        [
            (
                Hit::CancelDelete,
                rect(card.right - p(148), y, p(64), p(30)),
            ),
            (
                Hit::ConfirmDelete,
                rect(card.right - p(76), y, p(64), p(30)),
            ),
        ]
    }

    fn undo_rect(&self, view: &View) -> Option<RECT> {
        if view.undo_hide.is_none() || !view.recording || view.collecting.is_some() {
            return None;
        }
        let p = |n| self.px(n);
        Some(rect(
            self.list.right - p(180),
            self.list.bottom + p(10),
            p(40),
            p(22),
        ))
    }

    pub(super) fn toolbar_band(&self) -> RECT {
        rect(0, self.px(52), self.surface.width, self.px(40))
    }

    fn more_button(&self) -> RECT {
        self.buttons
            .iter()
            .find(|(hit, _)| *hit == Hit::More)
            .map(|(_, area)| *area)
            .unwrap_or(RECT::default())
    }

    /// 菜单贴在「更多」按钮下方，右边缘对齐，避免挡住搜索框。
    pub(super) fn more_menu(&self, view: &View) -> Option<RECT> {
        if !view.more_open {
            return None;
        }
        let p = |n| self.px(n);
        let button = self.more_button();
        let width = if view.more_confirm { p(196) } else { p(172) };
        let mut height = p(12) + 3 * p(32);
        if view.more_confirm {
            height = p(118);
        } else {
            if !view.hidden_filters.is_empty() {
                height += p(32);
                if view.show_open {
                    height += view.hidden_filters.len() as i32 * p(26);
                }
            }
            height += self.overflow_filters(view).len() as i32 * p(32);
        }
        let right = button.right.min(self.surface.width - p(8));
        let left = (right - width).max(p(8));
        let top = button.bottom + p(6);
        Some(rect(left, top, right - left, height))
    }

    fn more_rows(&self, menu: RECT, confirm: bool) -> [(Hit, RECT); 2] {
        let p = |n| self.px(n);
        if confirm {
            let y = menu.bottom - p(40);
            [
                (Hit::CancelClear, rect(menu.right - p(148), y, p(64), p(30))),
                (Hit::ConfirmClear, rect(menu.right - p(76), y, p(64), p(30))),
            ]
        } else {
            let row = |n| {
                rect(
                    menu.left + p(6),
                    menu.top + p(6) + n * p(32),
                    menu.right - menu.left - p(12),
                    p(32),
                )
            };
            [(Hit::ClearRecords, row(0)), (Hit::MenuSettings, row(1))]
        }
    }

    fn show_entry(&self, menu: RECT, view: &View) -> Option<(Hit, RECT)> {
        if view.more_confirm || view.hidden_filters.is_empty() {
            return None;
        }
        let p = |n| self.px(n);
        Some((
            Hit::ShowHidden,
            rect(
                menu.left + p(6),
                menu.top + p(6) + 3 * p(32),
                menu.right - menu.left - p(12),
                p(32),
            ),
        ))
    }

    /// 分类在同一张菜单内向下展开，鼠标从标题移到分类时没有空隙。
    pub(super) fn show_menu(&self, view: &View) -> Option<RECT> {
        if !view.show_open || view.more_confirm || view.hidden_filters.is_empty() {
            return None;
        }
        let menu = self.more_menu(view)?;
        let (_, entry) = self.show_entry(menu, view)?;
        Some(RECT {
            left: entry.left,
            top: entry.bottom,
            right: entry.right,
            bottom: entry.bottom + self.px(26) * view.hidden_filters.len() as i32,
        })
    }

    fn compact_entry(&self, menu: RECT, view: &View) -> Option<(Hit, RECT)> {
        if view.more_confirm {
            return None;
        }
        let p = |n| self.px(n);
        Some((
            Hit::CompactCards,
            rect(
                menu.left + p(6),
                menu.top + p(6) + 2 * p(32),
                menu.right - menu.left - p(12),
                p(32),
            ),
        ))
    }

    fn overflow_rows(&self, menu: RECT, view: &View) -> Vec<(Hit, RECT)> {
        if view.more_confirm {
            return Vec::new();
        }
        let p = |n| self.px(n);
        let mut top = menu.top + p(6) + 3 * p(32);
        if !view.hidden_filters.is_empty() {
            top += p(32);
            if view.show_open {
                top += view.hidden_filters.len() as i32 * p(26);
            }
        }
        self.overflow_filters(view)
            .into_iter()
            .enumerate()
            .map(|(i, filter)| {
                (
                    Hit::Filter(filter),
                    rect(
                        menu.left + p(6),
                        top + i as i32 * p(32),
                        menu.right - menu.left - p(12),
                        p(32),
                    ),
                )
            })
            .collect()
    }

    fn show_rows(&self, menu: RECT, view: &View) -> Vec<(Hit, RECT)> {
        let p = |n| self.px(n);
        view.hidden_filters
            .iter()
            .enumerate()
            .map(|(i, filter)| {
                (
                    Hit::Restore(*filter),
                    rect(
                        menu.left,
                        menu.top + i as i32 * p(26),
                        menu.right - menu.left,
                        p(26),
                    ),
                )
            })
            .collect()
    }

    pub fn hit(&self, view: &View, x: i32, y: i32) -> Hit {
        let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if !inside(rect(0, 0, self.surface.width, self.surface.height)) {
            return Hit::Nothing;
        }
        if let Some(menu) = self.show_menu(view) {
            if inside(menu) {
                for (hit, row) in self.show_rows(menu, view) {
                    if inside(row) {
                        return hit;
                    }
                }
                return Hit::ShowHidden;
            }
        }
        if let Some(menu) = self.more_menu(view) {
            if inside(menu) {
                for (hit, row) in self
                    .more_rows(menu, view.more_confirm)
                    .into_iter()
                    .chain(self.compact_entry(menu, view))
                    .chain(self.show_entry(menu, view))
                    .chain(self.overflow_rows(menu, view))
                {
                    if inside(row) {
                        return hit;
                    }
                }
                return Hit::Nothing;
            }
        }
        if let Some(clear) = self.clear_search(view) {
            if inside(clear) {
                return Hit::ClearSearch;
            }
        }
        if let Some(undo) = self.undo_rect(view) {
            if inside(undo) {
                return Hit::UndoHide;
            }
        }
        if inside(self.search) {
            return Hit::Search;
        }
        for (hit, r) in self.toolbar(view) {
            if inside(r) && Self::enabled(view, hit) {
                return hit;
            }
        }
        if y < self.list.top {
            return Hit::Drag;
        }
        if y >= self.list.bottom {
            return Hit::Nothing;
        }
        for i in self.rows(view) {
            let card = self.card(view, i - view.first);
            if !inside(card) {
                continue;
            }
            if view.deleting == Some(view.rows[i].id) {
                for (hit, button) in self.delete_buttons(card) {
                    if inside(button) {
                        return hit;
                    }
                }
                return Hit::Nothing;
            }
            for (hit, r) in self.actions(card, view, i) {
                if inside(r) {
                    return hit;
                }
            }
            return Hit::Row(i);
        }
        Hit::Nothing
    }

    fn chrome(&self, canvas: &mut Canvas, view: &View) {
        let p = |n| self.px(n);
        let t = tone();
        let border = if view.hover == Hit::Search {
            t.blue
        } else {
            t.line
        };
        canvas.round(self.search, p(10), border);
        canvas.round(inset(self.search, p(1)), p(9), t.card);
        let lens = RECT {
            right: self.search.left + p(36),
            ..self.search
        };
        canvas.icon(lens, p(19), Hit::Search, t.muted);
        if let Some(clear) = self.clear_search(view) {
            let fill = if view.hover == Hit::ClearSearch {
                t.hover
            } else {
                t.card
            };
            canvas.round(clear, p(8), fill);
        }
        if let Some(filter) = view.drag_swap {
            if let Some((_, area)) = self
                .toolbar(view)
                .into_iter()
                .find(|(hit, _)| *hit == Hit::Filter(filter))
            {
                canvas.round(inset(area, p(2)), p(8), t.wash);
            }
        }
        if view.drag_outside {
            canvas.round(
                rect(self.list.left, p(92), p(88), p(22)),
                p(8),
                t.tooltip,
            );
        }
        let divider = 127 + 35 * self.group_count(view) as i32;
        canvas.round(rect(p(divider), p(65), p(1), p(16)), 0, t.line);
        for (hit, area) in self.toolbar(view) {
            let active = match hit {
                Hit::Filter(f) => view.filter == f,
                Hit::PinWindow => view.pinned,
                _ => false,
            };
            let mut color = match hit {
                Hit::PinWindow | Hit::More | Hit::Help => t.ink,
                _ => t.icon,
            };
            if !Self::enabled(view, hit) {
                color = t.meta;
            } else if active {
                canvas.round(area, p(9), t.wash);
                color = t.blue;
            } else if hit == view.hover {
                canvas.round(area, p(9), t.hover);
                color = t.ink;
            }
            let size = match hit {
                Hit::Prev | Hit::Next | Hit::More => p(17),
                _ => p(20),
            };
            let solid = matches!(
                (hit, view.filter, view.pinned),
                (Hit::Filter(Filter::Favorites), Filter::Favorites, _) | (Hit::PinWindow, _, true)
            );
            if solid {
                canvas.icon_solid(area, size, Self::glyph(view, hit), color);
            } else {
                canvas.icon(area, size, Self::glyph(view, hit), color);
            }
        }
        if view.rows.is_empty() {
            let y = (self.list.top + self.list.bottom) / 2 - p(47);
            let area = rect(self.surface.width / 2 - p(26), y, p(52), p(52));
            canvas.round(area, p(16), t.wash);
            let icon = if view.query.is_empty() {
                Hit::Filter(view.filter)
            } else {
                Hit::Search
            };
            let icon = Self::glyph(view, icon);
            if matches!(icon, Hit::Filter(Filter::Favorites)) {
                canvas.icon_solid(area, p(28), icon, t.blue);
            } else {
                canvas.icon(area, p(28), icon, t.blue);
            }
        } else if view.total > self.visible(view) {
            let visible = self.visible(view);
            let height = self.list.bottom - self.list.top;
            let fraction = visible as f64 / view.total as f64;
            let thumb = ((height as f64 * fraction).round() as i32).max(p(28));
            let first = view
                .page
                .saturating_mul(PAGE_SIZE)
                .saturating_add(view.first);
            let progress = (first as f64 / (view.total - visible) as f64).min(1.0);
            let y = self.list.top + ((height - thumb) as f64 * progress).round() as i32;
            canvas.round(
                rect(self.surface.width - p(6), y, p(3), thumb),
                p(2),
                0xd5dbe3,
            );
        }
    }

    fn card_background(&self, canvas: &mut Canvas, view: &View, i: usize) {
        let p = |n| self.px(n);
        let t = tone();
        let row = &view.rows[i];
        let card = self.card(view, i - view.first);
        let hover = view.hover.row() == Some(i);
        let (border, background, radius) = if view.selected == i {
            let fill = if t.card == WHITE { 0xdbeafe } else { 0x263e60 };
            (t.blue, fill, p(10))
        } else if hover {
            (t.hover, t.hover, p(10))
        } else {
            (t.page, t.page, 0)
        };
        if radius > 0 {
            canvas.round(card, radius, border);
            if background != border {
                canvas.round(inset(card, p(1)), radius - 1, background);
                let mark = rect(
                    card.left + p(4),
                    card.top + p(10),
                    p(4),
                    card.bottom - card.top - p(20),
                );
                canvas.round(mark, p(2), t.blue);
            }
        } else {
            canvas.round(
                rect(card.left + p(16), card.bottom, card.right - card.left - p(32), p(1)),
                0,
                t.line,
            );
        }
        if view.deleting == Some(row.id) {
            let icon = rect(card.left + p(12), card.top + p(10), p(28), p(28));
            canvas.round(icon, p(8), 0xffeded);
            canvas.icon(icon, p(17), Hit::Delete(i), 0xc53943);
            for (hit, button) in self.delete_buttons(card) {
                let focused = if matches!(view.hover, Hit::CancelDelete | Hit::ConfirmDelete) {
                    view.hover == hit
                } else {
                    view.delete_focused == (hit == Hit::ConfirmDelete)
                };
                let color = match (hit, focused) {
                    (Hit::ConfirmDelete, true) => 0xb42b39,
                    (Hit::ConfirmDelete, false) => 0xcd3946,
                    (_, true) => 0xe1ecff,
                    (_, false) => 0xedf1f7,
                };
                canvas.round(button, p(8), color);
            }
            return;
        }
        if !row.icon.as_ref().is_some_and(valid_image)
            && !row.source.eq_ignore_ascii_case("opaste.exe")
        {
            let area = rect(
                card.left + p(12),
                card.top + p(HEADER_TOP + 3),
                p(20),
                p(20),
            );
            let color = match row.kind {
                Filter::Images => 0x16a27e,
                Filter::Files => 0xd99527,
                _ if row.html => 0x8157d8,
                _ => t.blue,
            };
            canvas.icon(area, p(19), Hit::Filter(row.kind), color);
        }
        let show_actions = hover || view.hover.row() == Some(i);
        for (hit, area) in self.actions(card, view, i) {
            let marked = matches!(hit, Hit::Favorite(_) if row.favorite)
                || matches!(hit, Hit::Pin(_) if row.pinned);
            if !show_actions && !marked {
                continue;
            }
            let engaged = hover || view.selected == i;
            let mut color = match hit {
                Hit::Favorite(_) if row.favorite => t.gold,
                Hit::Pin(_) if row.pinned => t.blue,
                _ if engaged => t.icon,
                _ => t.meta,
            };
            if view.hover == hit {
                if hit == Hit::Delete(i) {
                    color = 0xd64145;
                    canvas.round(area, p(6), 0xffeded);
                } else {
                    if color == t.meta || color == t.icon {
                        color = t.blue;
                    }
                    canvas.round(area, p(6), t.hover);
                }
            }
            let solid = matches!(hit, Hit::Favorite(_) if row.favorite)
                || matches!(hit, Hit::Pin(_) if row.pinned);
            if solid {
                canvas.icon_solid(area, p(17), hit, color);
            } else {
                canvas.icon(area, p(17), hit, color);
            }
        }
    }

    fn glyph(view: &View, hit: Hit) -> Hit {
        if let Hit::Filter(Filter::Group(id)) = hit {
            let style = view.group(id).map_or(0, |group| group.icon);
            return Hit::Filter(Filter::Group(style.into()));
        }
        hit
    }

    unsafe fn tooltip(&self, view: &View) {
        // 菜单打开时提示会压在卡片正文上，字和内容叠在一起。
        if view.more_open {
            return;
        }
        let hint = match view.hover {
            Hit::Filter(Filter::Group(id)) => {
                view.group(id).map_or("", |group| group.name.as_str())
            }
            Hit::Filter(Filter::All) => "全部记录",
            Hit::Filter(Filter::Text) => "文本",
            Hit::Filter(Filter::Images) => "图片",
            Hit::Filter(Filter::Files) => "文件",
            Hit::Filter(Filter::Favorites) => "收藏",
            Hit::AddGroup => "新建分组",
            Hit::ClearSearch => "清空搜索",
            Hit::UndoHide => "撤销隐藏",
            Hit::CompactCards => "切换紧凑列表",
            Hit::ShowHidden | Hit::Restore(_) => return,
            Hit::PinWindow if view.pinned => "取消固定面板",
            Hit::PinWindow => "固定面板",
            Hit::More => "更多",
            Hit::Copy(_) => "复制",
            Hit::Favorite(i) if view.rows.get(i).is_some_and(|row| row.favorite) => "取消收藏",
            Hit::Favorite(_) => "加入收藏",
            Hit::Pin(i) if view.rows.get(i).is_some_and(|row| row.pinned) => "取消置顶",
            Hit::Pin(_) => "置顶记录",
            Hit::Delete(_) => "删除记录",
            Hit::Prev => "上一页",
            Hit::Next => "下一页",
            Hit::Help => "快捷键",
            _ => return,
        };
        let button = if let Some(row) = view.hover.row() {
            if !self.rows(view).contains(&row) {
                return;
            }
            self.actions(self.card(view, row - view.first), view, row)
                .into_iter()
                .find(|item| item.0 == view.hover)
        } else {
            self.toolbar(view).into_iter().find(|item| item.0 == view.hover)
        };
        let Some((_, area)) = button else { return };
        let p = |n| self.px(n);
        let dc = self.surface.dc;
        let saved = SaveDC(dc);
        SelectObject(dc, self.small.0);
        let mut bounds = RECT::default();
        DrawTextW(
            dc,
            wide(hint).as_ptr(),
            -1,
            &mut bounds,
            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
        );
        let width = (bounds.right + p(20)).min(self.list.right - self.list.left);
        let height = p(28);
        let x =
            ((area.left + area.right - width) / 2).clamp(self.list.left, self.list.right - width);
        let mut y = area.bottom + p(4);
        if y + height > self.surface.height {
            y = area.top - p(4) - height;
        }
        SelectObject(dc, GetStockObject(DC_BRUSH));
        SelectObject(dc, GetStockObject(NULL_PEN));
        let t = tone();
        SetDCBrushColor(dc, t.tooltip.swap_bytes() >> 8);
        RoundRect(dc, x, y, x + width, y + height, p(12), p(12));
        text(
            dc,
            rect(x + p(6), y, width - p(12), height),
            hint,
            t.on_tooltip,
            DT_CENTER,
        );
        RestoreDC(dc, saved);
    }

    unsafe fn content(&self, view: &View) {
        let p = |n| self.px(n);
        let t = tone();
        let dc = self.surface.dc;
        DrawIconEx(
            dc,
            p(16),
            p(18),
            self.logo.handle(),
            p(28),
            p(28),
            0,
            null_mut(),
            DI_NORMAL,
        );
        SelectObject(dc, self.brand.0);
        text(dc, rect(p(51), p(15), p(80), p(33)), "OPaste", t.ink, DT_LEFT);
        SelectObject(dc, self.edit_font());
        if view.query.is_empty() {
            text(dc, self.edit_rect_for(view), "搜索剪贴板", t.muted, DT_LEFT);
        } else {
            text(dc, self.edit_rect_for(view), &view.query, t.ink, DT_LEFT);
        }
        if let Some(clear) = self.clear_search(view) {
            text(dc, clear, "×", t.muted, DT_CENTER);
        }
        if view.drag_outside {
            SelectObject(dc, self.small.0);
            text(
                dc,
                rect(self.list.left, p(92), p(88), p(22)),
                "松开隐藏",
                t.on_tooltip,
                DT_CENTER,
            );
        }
        SelectObject(dc, self.small.0);
        let footer = rect(
            self.list.left,
            self.list.bottom,
            self.list.right - p(132),
            p(44),
        );
        if !view.recording {
            text(dc, footer, "已暂停记录 · 历史仍可用", 0x975616, DT_LEFT);
        } else if let Some(group) = &view.collecting {
            text(
                dc,
                footer,
                &format!("收集到：{group}  ·  共 {} 项", view.total),
                t.blue,
                DT_LEFT,
            );
        } else {
            let pages = view.total.div_ceil(PAGE_SIZE);
            let page = if view.total > PAGE_SIZE {
                format!("  ·  第 {} / {pages} 页", view.page + 1)
            } else {
                String::new()
            };
            text(
                dc,
                footer,
                &format!("{} · {} 项{page}", Self::scope_name(view.filter), view.total),
                t.muted,
                DT_LEFT,
            );
            if let Some(undo) = self.undo_rect(view) {
                text(dc, undo, "撤销", t.blue, DT_LEFT);
            }
        }
        if view.rows.is_empty() {
            let y = (self.list.top + self.list.bottom) / 2 + p(12);
            let (message, detail) = if !view.query.is_empty() {
                ("没有找到匹配的记录", "换个关键词，或按 Esc 清空搜索")
            } else if !view.recording {
                ("记录已暂停", "在设置中开启记录后，新内容会显示在这里")
            } else {
                match view.filter {
                    Filter::Favorites => ("还没有收藏", "点击卡片上的星标，收藏常用内容"),
                    Filter::Group(_) => ("这个分组还是空的", "右键一条记录，可以把它移入分组"),
                    Filter::Images => ("还没有图片", "复制图片或截图后，在这里查看"),
                    Filter::Files => ("还没有文件", "复制文件后，这里会显示它的路径"),
                    _ => ("还没有复制记录", "复制一段文字试试"),
                }
            };
            SelectObject(dc, self.body.0);
            text(
                dc,
                rect(0, y, self.surface.width, p(28)),
                message,
                t.ink,
                DT_CENTER,
            );
            SelectObject(dc, self.small.0);
            text(
                dc,
                rect(p(10), y + p(32), self.surface.width - p(20), p(24)),
                detail,
                t.muted,
                DT_CENTER,
            );
        } else {
            let clip = SaveDC(dc);
            IntersectClipRect(dc, self.list.left, self.list.top, self.list.right, self.list.bottom);
            for i in self.rows(view) {
                let row = &view.rows[i];
                let card = self.card(view, i - view.first);
                let left = card.left + p(12);
                let right = card.right - p(12);
                let top = card.top + p(HEADER_TOP);
                if view.deleting == Some(row.id) {
                    SelectObject(dc, self.edit.0);
                    text(
                        dc,
                        rect(left + p(36), card.top + p(10), right - left - p(36), p(28)),
                        "删除这条记录？",
                        t.ink,
                        DT_LEFT,
                    );
                    SelectObject(dc, self.small.0);
                    let summary = if row.note.is_empty() {
                        &row.label
                    } else {
                        &row.note
                    };
                    let preview = summary.lines().next().unwrap_or_default();
                    let preview = if preview.is_empty() {
                        &row.time
                    } else {
                        preview
                    };
                    text(
                        dc,
                        rect(left, card.top + p(40), right - left, p(22)),
                        preview,
                        t.meta,
                        DT_LEFT,
                    );
                    let [(_, cancel), (_, delete)] = self.delete_buttons(card);
                    text(
                        dc,
                        rect(
                            left,
                            cancel.top,
                            cancel.left - left - p(8),
                            cancel.bottom - cancel.top,
                        ),
                        "不会删除原文件",
                        t.muted,
                        DT_LEFT,
                    );
                    text(dc, cancel, "取消", t.blue, DT_CENTER);
                    text(dc, delete, "删除", WHITE, DT_CENTER);
                    continue;
                }
                // 普通文本占大多数，类型留给图片、文件和 HTML。
                let kind = match row.kind {
                    Filter::Images => "图片",
                    Filter::Files => "文件",
                    _ if row.html => "HTML",
                    _ => "",
                };
                if let Some(icon) = row.icon.as_ref().filter(|image| valid_image(image)) {
                    image(
                        dc,
                        icon,
                        rect(left, card.top + p(HEADER_TOP + 3), p(20), p(20)),
                    );
                } else if row.source.eq_ignore_ascii_case("opaste.exe") {
                    DrawIconEx(
                        dc,
                        left,
                        card.top + p(HEADER_TOP + 3),
                        self.source_logo.handle(),
                        p(20),
                        p(20),
                        0,
                        null_mut(),
                        DI_NORMAL,
                    );
                }
                SelectObject(dc, self.small.0);
                if !kind.is_empty() {
                    text(
                        dc,
                        rect(left + p(26), top, p(46), p(26)),
                        kind,
                        t.meta,
                        DT_LEFT,
                    );
                }
                text(dc, self.time_rect(card, view, i), &row.time, t.meta, DT_RIGHT);
                if !row.source.is_empty() && row.source != "未知来源" {
                    let marks = self.actions(card, view, i);
                    let copy = marks
                        .iter()
                        .find(|(hit, _)| matches!(hit, Hit::Copy(_)))
                        .map(|(_, area)| *area)
                        .unwrap_or(card);
                    let start = if kind.is_empty() {
                        left + p(26)
                    } else {
                        card.left + p(84)
                    };
                    let end = copy.left - p(8);
                    if end > start {
                        let source = row.source.strip_suffix(".exe").unwrap_or(&row.source);
                        text(
                            dc,
                            rect(start, top, end - start, p(26)),
                            source,
                            t.muted,
                            DT_LEFT,
                        );
                    }
                }
                let body_top = card.top + p(BODY_TOP);
                let body_height = card.bottom - p(BODY_BOTTOM) - body_top;
                if body_height <= 0 {
                    continue;
                }
                let body = rect(left, body_top, right - left, body_height);
                if row.kind == Filter::Images {
                    if let Some(thumbnail) =
                        row.thumbnail.as_ref().filter(|image| valid_image(image))
                    {
                        let wide = thumbnail.width * 12 > thumbnail.height * 5 * 5;
                        let picture = if wide {
                            rect(body.left, body.top, body.right - body.left, body.bottom - body.top - p(18))
                        } else {
                            body
                        };
                        image(dc, thumbnail, picture);
                        if wide {
                            text(
                                dc,
                                rect(body.left, body.bottom - p(18), body.right - body.left, p(18)),
                                "单击查看原图",
                                t.muted,
                                DT_RIGHT,
                            );
                        }
                    } else {
                        text(dc, body, "单击查看原图", t.muted, DT_CENTER);
                    }
                } else {
                    let title = if row.note.is_empty() {
                        &row.label
                    } else {
                        &row.note
                    };
                    let link = row.note.is_empty() && is_link(row.kind, title);
                    let title = display_preview(row.kind, row.html, title);
                    if looks_like_code(&title) {
                        SelectObject(dc, self.mono.0);
                    } else {
                        SelectObject(dc, self.body.0);
                    }
                    let saved = SaveDC(dc);
                    IntersectClipRect(dc, body.left, body.top, body.right, body.bottom);
                    let color = if !link {
                        t.ink
                    } else if t.card == WHITE {
                        t.blue_down
                    } else {
                        t.blue
                    };
                    text_wrap(dc, body, &title, color);
                    RestoreDC(dc, saved);
                }
            }
            RestoreDC(dc, clip);
        }
    }

    fn scope_name(filter: Filter) -> &'static str {
        match filter {
            Filter::All => "全部",
            Filter::Favorites => "收藏",
            Filter::Text => "文本",
            Filter::Images => "图片",
            Filter::Files => "文件",
            // 分组名只在悬停图标时出现，页脚不把自定义名称画出来。
            Filter::Group(_) => "分组",
        }
    }

    fn filter_name(view: &View, filter: Filter) -> String {
        match filter {
            Filter::All => "全部".into(),
            Filter::Favorites => "收藏".into(),
            Filter::Text => "文本".into(),
            Filter::Images => "图片".into(),
            Filter::Files => "文件".into(),
            Filter::Group(id) => view
                .group(id)
                .map(|group| group.name.clone())
                .unwrap_or_else(|| "分组".into()),
        }
    }

    unsafe fn paint_more_text(&self, dc: HDC, view: &View, menu: RECT) {
        let p = |n| self.px(n);
        let t = tone();
        SelectObject(dc, self.edit_font());
        if view.more_confirm {
            text(
                dc,
                rect(
                    menu.left + p(14),
                    menu.top + p(12),
                    menu.right - menu.left - p(28),
                    p(24),
                ),
                "清空当前所有记录？",
                t.ink,
                DT_LEFT,
            );
            SelectObject(dc, self.small.0);
            text(
                dc,
                rect(
                    menu.left + p(14),
                    menu.top + p(36),
                    menu.right - menu.left - p(28),
                    p(22),
                ),
                "不会删除原文件",
                t.muted,
                DT_LEFT,
            );
            let [(_, cancel), (_, clear)] = self.more_rows(menu, true);
            text(dc, cancel, "取消", t.blue, DT_CENTER);
            text(dc, clear, "清空", WHITE, DT_CENTER);
            return;
        }
        SelectObject(dc, self.small.0);
        let label = |mut row: RECT| {
            row.left += p(32);
            row.right -= p(8);
            row
        };
        let [(_, clear), (_, settings)] = self.more_rows(menu, false);
        let danger = if t.card == WHITE { 0xc53943 } else { 0xff9098 };
        text(dc, label(clear), "清空当前所有记录", danger, DT_LEFT);
        text(dc, label(settings), "设置", t.ink, DT_LEFT);
            if let Some((_, row)) = self.compact_entry(menu, view) {
                let color = if view.compact { t.blue } else { t.ink };
                text(dc, label(row), "紧凑列表", color, DT_LEFT);
                if view.compact {
                    text(dc, label(row), "开", color, DT_RIGHT);
                }
            }
            if let Some((_, row)) = self.show_entry(menu, view) {
                let color = if view.show_open { t.blue } else { t.ink };
                text(dc, label(row), "显示分类", color, DT_LEFT);
                text(dc, label(row), if view.show_open { "▴" } else { "▾" }, color, DT_RIGHT);
            }
        for (hit, row) in self.overflow_rows(menu, view) {
            let Hit::Filter(filter) = hit else { continue };
            text(dc, label(row), &Self::filter_name(view, filter), t.ink, DT_LEFT);
        }
        let Some(submenu) = self.show_menu(view) else {
            return;
        };
        for (hit, mut row) in self.show_rows(submenu, view) {
            let Hit::Restore(filter) = hit else { continue };
            row.left += p(22);
            row.right -= p(12);
            let mut name = label(row);
            name.right -= p(10);
            text(dc, name, &Self::filter_name(view, filter), t.ink, DT_LEFT);
            if view.hover == hit {
                text(dc, row, "+", t.blue, DT_RIGHT);
            }
        }
    }

    fn paint_menu_chrome(&self, canvas: &mut Canvas<'_>, view: &View, menu: RECT) {
        let p = |n| self.px(n);
        let t = tone();
        canvas.menu_shadow(menu, p(11), p(12));
        canvas.round(menu, p(11), t.line);
        canvas.round(inset(menu, p(1)), p(10), t.card);
        let rows = self.more_rows(menu, view.more_confirm);
        for (hit, row) in rows
            .into_iter()
            .chain(self.compact_entry(menu, view))
            .chain(self.show_entry(menu, view))
            .chain(self.overflow_rows(menu, view))
        {
            let color = match (hit, view.hover == hit) {
                (Hit::ConfirmClear, true) => 0xb42b39,
                (Hit::ConfirmClear, false) => 0xcd3946,
                (Hit::CancelClear, true) => t.wash,
                (Hit::CancelClear, false) => t.hover,
                (Hit::ShowHidden, _) if view.show_open => t.wash,
                (_, true) => t.hover,
                _ => t.card,
            };
            if color != t.card {
                canvas.round(row, p(6), color);
            }
            if view.more_confirm {
                continue;
            }
            let ink = match hit {
                Hit::ClearRecords if t.card == WHITE => 0xc53943,
                Hit::ClearRecords => 0xff9098,
                Hit::ShowHidden if view.show_open => t.blue,
                _ => t.icon,
            };
            let icon = rect(row.left + p(8), row.top, p(16), row.bottom - row.top);
            canvas.icon(icon, p(16), hit, ink);
        }
        let Some(submenu) = self.show_menu(view) else { return };
        let guide = rect(submenu.left + p(16), submenu.top + p(3), p(1),
            submenu.bottom - submenu.top - p(6));
        canvas.round(guide, 0, t.line);
        for (hit, mut row) in self.show_rows(submenu, view) {
            let Hit::Restore(filter) = hit else { continue };
            row.left += p(22);
            if view.hover == hit {
                canvas.round(row, p(6), t.wash);
            }
            let icon = rect(row.left + p(8), row.top, p(16), row.bottom - row.top);
            canvas.icon(icon, p(15), Self::glyph(view, Hit::Filter(filter)), t.blue);
        }
    }

    pub fn render(&self, view: &View) {
        let s = &self.surface;
        unsafe { GdiFlush() };
        // 先独占 DIB 画底色和矢量图形；结束像素借用后再交给 GDI 排字、缩放图像。
        {
            let pixels =
                unsafe { std::slice::from_raw_parts_mut(s.bits, (s.width * s.height) as usize) };
            pixels.fill(tone().page);
            let mut canvas = Canvas {
                width: s.width,
                pixels,
            };
            self.chrome(&mut canvas, view);
            canvas.pixels = &mut canvas.pixels[..(s.width * self.list.bottom) as usize];
            for i in self.rows(view) {
                self.card_background(&mut canvas, view, i);
            }
        }
        unsafe { self.content(view) };
        if let Some(menu) = self.more_menu(view) {
            // 等卡片文字、时间和缩略图全部写入后，再用菜单底色覆盖它们。
            unsafe { GdiFlush() };
            {
                let pixels =
                    unsafe { std::slice::from_raw_parts_mut(s.bits, (s.width * s.height) as usize) };
                let mut canvas = Canvas {
                    width: s.width,
                    pixels,
                };
                self.paint_menu_chrome(&mut canvas, view, menu);
            }
            unsafe { self.paint_more_text(s.dc, view, menu) };
        } else {
            unsafe { self.tooltip(view) };
        }
    }

    pub unsafe fn blit(&self, dc: HDC) -> bool {
        let s = &self.surface;
        BitBlt(dc, 0, 0, s.width, s.height, s.dc, 0, 0, SRCCOPY) != 0
    }

    #[cfg(test)]
    pub fn sample(&self, view: &View) -> Bitmap {
        let target = Surface::new(self.surface.width, self.surface.height).unwrap();
        let mut pixels = unsafe {
            self.render(view);
            assert!(self.blit(target.dc));
            assert_ne!(GdiFlush(), 0);
            let len = (target.width * target.height) as usize * 4;
            std::slice::from_raw_parts(target.bits.cast::<u8>(), len).to_vec()
        };
        for alpha in pixels.iter_mut().skip(3).step_by(4) {
            *alpha = 255;
        }
        Bitmap {
            width: target.width as u32,
            height: target.height as u32,
            pixels,
        }
    }
}

fn valid_image(image: &Bitmap) -> bool {
    let (w, h) = (image.width, image.height);
    w > 0 && h > 0 && w <= 32767 && h <= 32767 && image.pixels.len() == w as usize * h as usize * 4
}

pub(super) unsafe fn paint_scaled_image(
    dc: HDC,
    bitmap: &Bitmap,
    origin: (i32, i32),
    width: i32,
    height: i32,
    smooth: bool,
) {
    if width < 1 || height < 1 {
        return;
    }
    // 滚轮过程中直接拉伸，停稳后再平滑放大。每格都重算整张图会把预览卡成一顿一顿。
    let enlarged;
    let image = if smooth && (width > bitmap.width as i32 || height > bitmap.height as i32) {
        enlarged = bitmap.smooth_enlarge(width as u32, height as u32);
        &enlarged
    } else {
        bitmap
    };
    let exact = width == image.width as i32 && height == image.height as i32;
    let mode = if exact { COLORONCOLOR } else { HALFTONE };
    let previous = SetStretchBltMode(dc, mode);
    if mode == HALFTONE {
        SetBrushOrgEx(dc, 0, 0, null_mut());
    }
    StretchDIBits(
        dc,
        origin.0,
        origin.1,
        width,
        height,
        0,
        0,
        image.width as i32,
        image.height as i32,
        image.pixels.as_ptr().cast(),
        &bitmap_info(image.width as i32, image.height as i32),
        DIB_RGB_COLORS,
        SRCCOPY,
    );
    if previous != 0 {
        SetStretchBltMode(dc, previous);
    }
}

unsafe fn image(dc: HDC, bitmap: &Bitmap, bounds: RECT) -> i32 {
    let (w, h) = (bitmap.width as i32, bitmap.height as i32);
    let box_w = (bounds.right - bounds.left).max(1);
    let box_h = (bounds.bottom - bounds.top).max(1);
    // 宽而矮的图如果整张塞进卡片，会变成一条细线。改成铺满高度，只取左侧能辨认的一段。
    let fitted_height = h as f64 * box_w as f64 / w as f64;
    if fitted_height < box_h as f64 * 0.55 && w > h {
        let src_w = ((h as f64 * box_w as f64 / box_h as f64).round() as i32).clamp(1, w);
        let previous = SetStretchBltMode(dc, HALFTONE);
        SetBrushOrgEx(dc, 0, 0, null_mut());
        StretchDIBits(
            dc,
            bounds.left,
            bounds.top,
            box_w,
            box_h,
            0,
            0,
            src_w,
            h,
            bitmap.pixels.as_ptr().cast(),
            &bitmap_info(w, h),
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        if previous != 0 {
            SetStretchBltMode(dc, previous);
        }
        return box_w;
    }
    let scale = (box_w as f64 / w as f64).min(box_h as f64 / h as f64);
    let width = ((w as f64 * scale).round() as i32).max(1);
    let height = ((h as f64 * scale).round() as i32).max(1);
    let previous = SetStretchBltMode(dc, HALFTONE);
    SetBrushOrgEx(dc, 0, 0, null_mut());
    StretchDIBits(
        dc,
        (bounds.left + bounds.right - width) / 2,
        (bounds.top + bounds.bottom - height) / 2,
        width,
        height,
        0,
        0,
        w,
        h,
        bitmap.pixels.as_ptr().cast(),
        &bitmap_info(w, h),
        DIB_RGB_COLORS,
        SRCCOPY,
    );
    if previous != 0 {
        SetStretchBltMode(dc, previous);
    }
    width
}

unsafe fn text(dc: HDC, mut r: RECT, value: &str, color: u32, align: u32) {
    if r.right <= r.left || r.bottom <= r.top || value.is_empty() {
        return;
    }
    let mut buffer = [0u16; 512];
    let len = preview_text(value, &mut buffer);
    SetTextColor(dc, color.swap_bytes() >> 8);
    DrawTextW(
        dc,
        buffer.as_ptr(),
        len as i32,
        &mut r,
        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX | align,
    );
}

/// 只改列表里看到的字。搜索、复制和粘贴仍使用原始内容。
fn display_preview(kind: Filter, html: bool, value: &str) -> String {
    if kind == Filter::Files {
        return file_preview(value);
    }
    if html || looks_like_code(value) {
        return value.to_string();
    }
    if let Some(url) = url_preview(value) {
        return url;
    }
    collapse_separators(value)
}

fn looks_like_code(value: &str) -> bool {
    value.contains('{')
        || value.contains("=>")
        || value.contains("fn ")
        || value.contains("def ")
        || value.contains("function ")
}

fn is_link(kind: Filter, value: &str) -> bool {
    let value = value.trim();
    if kind != Filter::Text || value.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((scheme, rest)) = value.split_once("://") else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !rest.is_empty()
        && !rest.starts_with('/')
}

fn url_preview(value: &str) -> Option<String> {
    let text = value.trim();
    if !is_link(Filter::Text, text) {
        return None;
    }
    let rest = text.split_once("://")?.1;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split('@').next_back().unwrap_or(host);
    let host = host.split(':').next().unwrap_or(host);
    if host.is_empty() {
        return None;
    }
    let path = if path.is_empty() {
        String::new()
    } else if path.chars().count() > 28 {
        let head: String = path.chars().take(12).collect();
        let tail: String = path.chars().rev().take(10).collect::<String>().chars().rev().collect();
        format!("/{head}…{tail}")
    } else {
        format!("/{path}")
    };
    Some(format!("{host}{path}"))
}

fn collapse_separators(value: &str) -> String {
    let mut output = String::new();
    for line in value.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let ending = &line[body.len()..];
        let chars: Vec<char> = body.chars().collect();
        if chars.len() >= 8 && chars.iter().all(|ch| *ch == '=' || *ch == '-' || *ch == '—') {
            output.push('—');
            output.push('—');
            output.push_str(ending);
            continue;
        }
        let mut run = 0;
        let mut mark = None;
        for ch in chars {
            if ch == '=' || ch == '-' {
                if mark == Some(ch) {
                    run += 1;
                } else {
                    flush_run(&mut output, mark, run);
                    mark = Some(ch);
                    run = 1;
                }
            } else {
                flush_run(&mut output, mark, run);
                mark = None;
                run = 0;
                output.push(ch);
            }
        }
        flush_run(&mut output, mark, run);
        output.push_str(ending);
    }
    output
}

fn flush_run(output: &mut String, mark: Option<char>, run: usize) {
    let Some(mark) = mark else { return };
    if run >= 16 {
        output.push('—');
        output.push('—');
    } else {
        for _ in 0..run {
            output.push(mark);
        }
    }
}

fn file_preview(value: &str) -> String {
    let paths: Vec<&str> = value
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if paths.is_empty() {
        return value.to_string();
    }
    let mut lines = Vec::new();
    for path in paths.iter().take(2) {
        let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
        lines.push(file.to_string());
    }
    if paths.len() > 2 {
        lines.push(format!("还有 {} 个", paths.len() - 2));
    } else if let Some(path) = paths.first() {
        if let Some(parent) = path.rsplit_once(['\\', '/']).map(|(dir, _)| dir) {
            if !parent.is_empty() {
                lines.push(parent.to_string());
            }
        }
    }
    lines.join("\n")
}

fn preview_text(value: &str, buffer: &mut [u16; 512]) -> usize {
    // 长文本只转换预览所需的前缀，不在代理项中间截断。
    let mut len = 0;
    for ch in value.chars() {
        if len + ch.len_utf16() >= buffer.len() {
            buffer[len] = '…' as u16;
            len += 1;
            break;
        }
        let ch = if ch.is_control() { ' ' } else { ch };
        len += ch.encode_utf16(&mut buffer[len..]).len();
    }
    len
}

unsafe fn text_wrap(dc: HDC, mut r: RECT, value: &str, color: u32) {
    if r.right <= r.left || r.bottom <= r.top || value.is_empty() {
        return;
    }
    let mut buffer = [0u16; 512];
    let len = preview_text(value, &mut buffer);
    SetTextColor(dc, color.swap_bytes() >> 8);
    let flags = DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX;
    let mut metrics = TEXTMETRICW::default();
    let room = r.bottom - r.top;
    if GetTextMetricsW(dc, &mut metrics) == 0 || metrics.tmHeight > room || metrics.tmHeight <= 0 {
        DrawTextW(
            dc,
            buffer.as_ptr(),
            len as i32,
            &mut r,
            flags | DT_END_ELLIPSIS,
        );
        return;
    }
    let mut measured = r;
    let height = DrawTextW(
        dc,
        buffer.as_ptr(),
        len as i32,
        &mut measured,
        flags | DT_CALCRECT,
    );
    let line = metrics.tmHeight;
    let rows = (height / line).clamp(1, room / line);
    // 每张卡片的正文都从同一高度开始，剩余空白留在底部。
    let spare = room - rows * line;
    let gap = (line / 7).min(spare / (rows - 1).max(1));
    if rows == 1 || gap == 0 {
        DrawTextW(
            dc,
            buffer.as_ptr(),
            len as i32,
            &mut r,
            flags | DT_END_ELLIPSIS,
        );
        return;
    }
    let mut offset = 0;
    for index in 0..rows {
        r.bottom = r.top + line;
        let remaining = &mut buffer[offset..len];
        if index == rows - 1 {
            DrawTextW(
                dc,
                remaining.as_ptr(),
                remaining.len() as i32,
                &mut r,
                flags | DT_END_ELLIPSIS,
            );
            break;
        }
        // 让系统处理中文标点和英文单词的断行，按实际消费的 UTF-16 长度继续。
        let mut params = DRAWTEXTPARAMS {
            cbSize: size_of::<DRAWTEXTPARAMS>() as u32,
            ..Default::default()
        };
        DrawTextExW(
            dc,
            remaining.as_mut_ptr(),
            remaining.len() as i32,
            &mut r,
            flags,
            &raw mut params,
        );
        offset += params.uiLengthDrawn as usize;
        if params.uiLengthDrawn == 0 || offset >= len {
            break;
        }
        r.top += line + gap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_preview_actions_fit_the_header() {
        use windows_sys::Win32::Foundation::SIZE;
        let text = "周五下午三点讨论新版设计。\n\n请带上两张不同缩放比例的截图，重点看文字排版和图片预览。\nhttps://example.com/design/review";
        for (width, height, dpi) in [(260, 268, 96), (510, 335, 120), (390, 402, 144), (816, 536, 192)] {
            let tip = super::super::TipText::new(width, height, dpi, text, true).unwrap();
            let target = Surface::blank(width, height).unwrap();
            let positions = || [0, 1, 2].map(|i| {
                let r = tip.button_rect(i);
                (r.left, r.top, r.right, r.bottom)
            });
            let original = positions();
            assert_eq!(original[1].0 - original[0].2, original[2].0 - original[1].2);
            for (left, top, right, bottom) in original {
                assert_eq!(right - left, original[0].2 - original[0].0);
                assert_eq!((top, bottom), (original[0].1, original[0].3));
            }
            tip.caret.set(3);
            assert_eq!(positions(), original);
            tip.editing.set(true);
            assert_eq!(positions(), original);
            tip.editing.set(false);
            tip.caret.set(0);
            for (index, (name, _, _)) in tip.commands().into_iter().enumerate() {
                let button = tip.button_rect(index);
                unsafe { SelectObject(tip.surface.dc, tip.small.0) };
                let mut size = SIZE::default();
                let label = wide(name);
                unsafe {
                    GetTextExtentPoint32W(tip.surface.dc, label.as_ptr(), label.len() as i32 - 1, &mut size);
                }
                assert!(size.cx < button.right - button.left);
                assert!(button.bottom < tip.px(42) && button.right < width);
            }
            unsafe {
                tip.draw(target.dc);
                GdiFlush();
            }
            if dpi == 120 && std::env::var_os("OPASTE_PANEL_PREVIEW").is_some() {
                let export = |name: &str, rows: i32| {
                    let pixels = unsafe { std::slice::from_raw_parts(target.bits, (width * rows) as usize) };
                    let rgba: Vec<u8> = pixels.iter().flat_map(|p| {
                        let [b, g, r, _] = p.to_le_bytes();
                        [r, g, b, 255]
                    }).collect();
                    let file = std::fs::File::create(format!("target/{name}.png")).unwrap();
                    let mut encoder = png::Encoder::new(file, width as u32, rows as u32);
                    encoder.set_color(png::ColorType::Rgba);
                    encoder.write_header().unwrap().write_image_data(&rgba).unwrap();
                };
                export("opaste-text-preview", height);
                tip.editing.set(true);
                tip.dirty.set(true);
                unsafe {
                    tip.draw(target.dc);
                    GdiFlush();
                }
                export("opaste-edit-header", tip.px(42));
            }
        }
    }

    #[test]
    fn reading_window_keeps_the_last_line_and_scrolls_to_it() {
        let value = "长文本自动换行🐳".repeat(800) + "\r\n最后一行 🐳";
        let tip = super::super::TipText::new(510, 570, 120, &value, true).unwrap();
        let last = *tip.starts.last().unwrap() as usize;
        assert!(last > 4000);
        assert_eq!(String::from_utf16(&tip.text[last..]).unwrap(), "最后一行 🐳");
        tip.anchor.set(0);
        tip.caret.set(2);
        assert_eq!(tip.selected_text().as_deref(), Some("长文"));
        for range in tip.starts.windows(2) {
            let line = &tip.text[range[0] as usize..range[1] as usize];
            assert!(String::from_utf16(line).is_ok());
        }
        let top = tip.thumb();
        tip.first.set(tip.limit());
        assert_eq!(tip.first.get() + tip.visible(), tip.starts.len() as i32);
        assert!(tip.thumb().top > top.top);
        assert_eq!(tip.thumb().bottom, 570 - 15);
        let edit = tip.button_rect(2);
        let action = || tip.button_at((edit.left + edit.right) / 2, (edit.top + edit.bottom) / 2)
            .map(|index| tip.commands()[index].1);
        assert_eq!(action(), Some(super::super::TIP_EDIT));
        assert_eq!(tip.commands()[1].1, super::super::TIP_COPY_SELECTION);
        tip.caret.set(0);
        assert_eq!(tip.commands()[1].1, super::super::TIP_COPY_ALL);
        tip.editing.set(true);
        assert_eq!(tip.commands()[0].1, super::super::TIP_MORE);
        assert_eq!(tip.commands()[1].1, super::super::TIP_COPY_EDIT);
        assert_eq!(action(), Some(super::super::TIP_SAVE));
        tip.dirty.set(true);
        assert_eq!(action(), Some(super::super::TIP_SAVE));
        let link: Vec<u16> = "https://example.com/a b".encode_utf16().collect();
        assert!(super::super::link_end(&link) > 8);
    }

    fn history() -> View {
        let mut view = View {
            total: 65,
            page: 1,
            first: 3,
            selected: 4,
            ..View::default()
        };
        for id in 0..30 {
            view.rows.push(opaste::Summary {
                id,
                label: "剪贴板 & 测试\r\n".repeat(200),
                kind: Filter::Text,
                favorite: false,
                pinned: false,
                html: false,
                time: "12-12 19:26".into(),
                source: String::new(),
                icon: None,
                thumbnail: None,
                note: String::new(),
                group_id: None,
            });
        }
        view
    }

    #[test]
    fn group_icons_follow_favorites_and_keep_selected_group_reachable() {
        let mut view = history();
        for id in 1..=6 {
            view.groups.push(crate::history::Group {
                id,
                name: format!("分组{id}"),
                icon: id as u8,
            });
        }
        for dpi in [96, 120, 144, 192] {
            let panel = Paint::new(440 * dpi / 96, 760 * dpi / 96, dpi).unwrap();
            let hit = |view: &View, x| panel.hit(view, panel.px(x), panel.px(73));
            view.filter = Filter::All;
            assert_eq!(hit(&view, 67), Hit::Filter(Filter::Favorites));
            assert_eq!(hit(&view, 102), Hit::Filter(Filter::Group(1)));
            assert_eq!(hit(&view, 137), Hit::Filter(Filter::Group(2)));
            assert_eq!(hit(&view, 172), Hit::Filter(Filter::Group(3)));
            assert_eq!(hit(&view, 277), Hit::AddGroup);
            assert_eq!(hit(&view, 328), Hit::Filter(Filter::Text));
            view.filter = Filter::Group(6);
            assert_eq!(hit(&view, 242), Hit::Filter(Filter::Group(6)));
            panel.sample(&view);
        }
    }

    #[test]
    fn group_name_is_only_painted_below_the_hovered_icon() {
        let panel = Paint::new(440, 760, 96).unwrap();
        let mut view = history();
        view.groups.push(crate::history::Group {
            id: 1,
            name: "常用语".into(),
            icon: 1,
        });
        view.filter = Filter::Group(1);
        let normal = panel.sample(&view);
        view.groups[0].name = "工作".into();
        assert!(normal.pixels == panel.sample(&view).pixels);
        view.hover = Hit::Filter(view.filter);
        let hover = panel.sample(&view);
        let pixel = (98 * 440 + 102) * 4;
        assert_ne!(normal.pixels[pixel], hover.pixels[pixel]);
        view.hover = Hit::Nothing;
        view.groups[0].icon = 7;
        assert!(normal.pixels != panel.sample(&view).pixels);
        assert_eq!(panel.hit(&view, 102, 73), Hit::Filter(Filter::Group(1)));
    }

    #[test]
    fn scaled_layout_uses_page_relative_indices() {
        let view = history();
        for dpi in [96, 120, 144, 192] {
            let px = |v| v * dpi / 96;
            let panel = Paint::new(px(440), px(760), dpi).unwrap();
            assert!(panel.visible(&view) >= 4);
            let mut brief = history();
            for row in &mut brief.rows {
                row.label = "短".into();
            }
            assert!(panel.visible(&brief) > panel.visible(&view));
            assert!(!panel.edit_font().is_null());
            let edit = panel.edit_rect();
            assert_eq!(panel.hit(&view, edit.left, edit.top), Hit::Search);
            let hit = |x, y| panel.hit(&view, px(x), px(y));
            assert_eq!(hit(32, 32), Hit::Drag);
            assert_eq!(hit(32, 73), Hit::Filter(Filter::All));
            assert_eq!(hit(102, 73), Hit::AddGroup);
            assert_eq!(hit(223, 73), Hit::Filter(Filter::Files));
            let first = panel.card(&view, 0);
            assert_eq!(
                panel.hit(&view, first.left + 20, (first.top + first.bottom) / 2),
                Hit::Row(3)
            );
            let next = panel.card(&view, 1);
            assert_eq!(
                panel.hit(&view, next.left + 20, (next.top + next.bottom) / 2),
                Hit::Row(4)
            );
            assert_eq!(hit(410, 738), Hit::Help);
            assert_eq!(hit(440, 32), Hit::Nothing);
        }
    }

    #[test]
    fn compact_panel_scales_controls_text_and_image_together() {
        let mut view = history();
        view.rows[3].kind = Filter::Images;
        view.rows[3].label = "图片 641 × 1033".into();
        view.rows[3].thumbnail = Some(Bitmap {
            width: 20,
            height: 32,
            pixels: [85, 39, 12, 255].repeat(20 * 32),
        });
        view.rows[4].label =
            "缩小面板后，这段文字应当在卡片内自动换行，仍然可以看到后面的内容。".into();
        view.hover = Hit::Row(4);

        // 在 125% 的屏幕上缩到默认尺寸的 80%，工具栏和图片仍按窗口尺寸缩放。
        let normal = Paint::new(440, 760, 96).unwrap();
        let compact = Paint::new(440, 760, 120).unwrap();
        let image = compact.sample(&view);
        assert_eq!(compact.visible(&view), normal.visible(&view));
        assert_eq!(compact.edit_rect().left, normal.edit_rect().left);
        assert_eq!(compact.hit(&view, 102, 73), Hit::AddGroup);
        let first_card_end = (compact.card(&view, 0).bottom * 440 * 4) as usize;
        assert!(image.pixels[..first_card_end] == normal.sample(&view).pixels[..first_card_end]);

        // 旧记录的尺寸不能出现在预览旁边。
        view.rows[3].label.clear();
        assert!(image.pixels == compact.sample(&view).pixels);
    }

    #[test]
    fn either_edge_scales_controls_but_keeps_body_readable() {
        let view = history();
        for dpi in [96, 120, 144, 192] {
            let px = |v| v * dpi / 96;
            let narrow = Paint::new(px(304), px(760), dpi).unwrap();
            let short = Paint::new(px(440), px(360), dpi).unwrap();
            for panel in [&narrow, &short] {
                let mut font = LOGFONTW::default();
                let size = size_of::<LOGFONTW>() as i32;
                let read =
                    unsafe { GetObjectW(panel.body.0, size, (&mut font as *mut LOGFONTW).cast()) };
                assert_eq!(read, size);
                assert_eq!(-font.lfHeight, (14 * dpi + 48) / 96);
                assert_eq!(font.lfQuality, CLEARTYPE_QUALITY);
            }
            assert!(narrow.visible(&view) > 4);
            assert!(short.visible(&view) >= 2);
        }
    }

    #[test]
    fn compact_body_wraps_chinese_into_three_separate_lines() {
        let panel = Paint::new(380, 674, 120).unwrap();
        let mut view = history();
        view.rows[3].label = "国".repeat(48);
        let image = panel.sample(&view);
        let card = panel.card(&view, 0);
        let mut lines = 0;
        let mut previous_has_ink = false;
        for y in card.top + panel.px(BODY_TOP)..card.bottom - panel.px(BODY_BOTTOM) {
            let start = (y * 380 + card.left + panel.px(12)) as usize * 4;
            let end = (y * 380 + card.right - panel.px(12)) as usize * 4;
            let has_ink = image.pixels[start..end].chunks_exact(4).any(|p| p[1] < 160);
            if has_ink && !previous_has_ink {
                lines += 1;
            }
            previous_has_ink = has_ink;
        }
        assert_eq!(lines, 3);
        view.rows[3].label = "单行".into();
        let image = panel.sample(&view);
        let first = (card.top + panel.px(BODY_TOP)..card.bottom)
            .find(|&y| {
                let start = (y * 380 + card.left + panel.px(12)) as usize * 4;
                let end = (y * 380 + card.right - panel.px(12)) as usize * 4;
                image.pixels[start..end].chunks_exact(4).any(|p| p[1] < 160)
            })
            .unwrap();
        assert!(first < card.top + panel.px(BODY_TOP) + panel.px(22));
    }

    #[test]
    fn actions_stay_visible_when_hover_moves_to_button() {
        let panel = Paint::new(440, 760, 96).unwrap();
        let mut view = history();
        let normal = panel.sample(&view);
        view.hover = Hit::Row(3);
        for button in [Hit::Copy(3), Hit::Favorite(3), Hit::Pin(3), Hit::Delete(3)] {
            let x = (16..424)
                .find(|&x| panel.hit(&view, x, 123) == button)
                .unwrap();
            let time = panel.time_rect(panel.card(&view, 0), &view, 3);
            assert!(x < time.left, "按钮应位于时间左侧");
            view.hover = button;
            assert_eq!(panel.hit(&view, x, 123), button);
            assert_eq!(panel.hit(&view, x, 160), Hit::Row(3));
            let before = panel.sample(&view);
            view.hover = Hit::Nothing;
            panel.restore_hover(&mut view, x, 123);
            assert_eq!(view.hover, button);
            assert!(panel.sample(&view).pixels == before.pixels);
        }
        let hover = panel.sample(&view);
        let time_pixels = |image: &Bitmap| {
            (111..135)
                .flat_map(|y| 440 * y + 322..440 * y + 412)
                .filter(|i| image.pixels[i * 4] < 190)
                .count()
        };
        assert!(time_pixels(&normal) > 0);
        assert!(time_pixels(&hover) > 0);
    }

    #[test]
    fn favorite_and_pin_stay_visible_without_hiding_the_source() {
        let panel = Paint::new(440, 760, 96).unwrap();
        let mut view = history();
        view.rows[3].source = "Notepad.exe".into();
        view.rows[3].favorite = true;
        view.rows[3].pinned = false;
        let idle = panel.sample(&view);
        let marks = panel.actions(panel.card(&view, 0), &view, 3);
        let favorite = marks
            .iter()
            .find(|(hit, _)| matches!(hit, Hit::Favorite(_)))
            .unwrap()
            .1;
        let pin = marks
            .iter()
            .find(|(hit, _)| matches!(hit, Hit::Pin(_)))
            .unwrap()
            .1;
        assert_eq!(
            panel.hit(&view, (favorite.left + favorite.right) / 2, 123),
            Hit::Favorite(3)
        );
        assert_eq!(
            panel.hit(&view, (pin.left + pin.right) / 2, 123),
            Hit::Pin(3)
        );
        assert!(favorite.left > panel.card(&view, 0).left + 120);
        view.hover = Hit::Row(3);
        let hovered = panel.sample(&view);
        let source = |image: &Bitmap| {
            (111..130)
                .flat_map(|y| (panel.card(&view, 0).left + 36..favorite.left).map(move |x| (x, y)))
                .filter(|&(x, y)| image.pixels[((y * 440 + x) * 4) as usize] < 180)
                .count()
        };
        assert!(source(&idle) > 10);
        assert!(source(&hovered) > 10);
    }

    #[test]
    fn more_menu_lists_clear_and_settings() {
        let panel = Paint::new(440, 760, 96).unwrap();
        let mut view = history();
        assert!(panel.more_menu(&view).is_none());
        view.more_open = true;
        let menu = panel.more_menu(&view).unwrap();
        let rows = panel.more_rows(menu, false);
        let mid = |area: RECT| ((area.left + area.right) / 2, (area.top + area.bottom) / 2);
        let (clear_x, clear_y) = mid(rows[0].1);
        let (settings_x, settings_y) = mid(rows[1].1);
        assert_eq!(panel.hit(&view, clear_x, clear_y), Hit::ClearRecords);
        assert_eq!(panel.hit(&view, settings_x, settings_y), Hit::MenuSettings);
        let image = panel.sample(&view);
        let red = (rows[0].1.top..rows[0].1.bottom)
            .flat_map(|y| (rows[0].1.left..rows[0].1.right).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let pixel = &image.pixels[((y * 440 + x) * 4) as usize..][..3];
                pixel[2] > 160 && pixel[0] < 90
            })
            .count();
        assert!(red > 20, "清空入口应为红色");
        view.more_confirm = true;
        let menu = panel.more_menu(&view).unwrap();
        let rows = panel.more_rows(menu, true);
        let (cancel_x, cancel_y) = mid(rows[0].1);
        let (confirm_x, confirm_y) = mid(rows[1].1);
        assert_eq!(panel.hit(&view, cancel_x, cancel_y), Hit::CancelClear);
        assert_eq!(panel.hit(&view, confirm_x, confirm_y), Hit::ConfirmClear);
        assert_eq!(panel.hit(&view, menu.left + 8, menu.top + 8), Hit::Nothing);
    }

    #[test]
    fn card_content_cannot_show_through_menus() {
        for width in [MIN_WIDTH, 440] {
            let panel = Paint::new(width, 760, 96).unwrap();
            let mut view = history();
            view.more_open = true;
            view.hidden_filters = vec![Filter::Files, Filter::Images];
            for (show, confirm) in [(false, false), (true, false), (false, true)] {
                view.show_open = show;
                view.more_confirm = confirm;
                let menu = panel.more_menu(&view).unwrap();
                let submenu = panel.show_menu(&view);
                view.rows[3].label = "会议纪要".repeat(60);
                let full = panel.sample(&view);
                view.rows[3].label.clear();
                let empty = panel.sample(&view);
                assert_ne!(full.pixels, empty.pixels);
                for area in [Some(menu), submenu].into_iter().flatten() {
                    let inner = inset(area, 8);
                    for y in inner.top..inner.bottom {
                        let start = ((y * width + inner.left) * 4) as usize;
                        let end = ((y * width + inner.right) * 4) as usize;
                        assert!(full.pixels[start..end] == empty.pixels[start..end],
                            "卡片正文穿透菜单：width={width}, y={y}");
                    }
                }
                if let Some(submenu) = submenu {
                    let (_, entry) = panel.show_entry(menu, &view).unwrap();
                    assert_eq!(submenu.top, entry.bottom);
                    assert_eq!(submenu.right, entry.right);
                    assert!(submenu.bottom < menu.bottom);
                }
            }
        }
    }

    #[test]
    fn hidden_filters_expand_inside_the_menu() {
        let panel = Paint::new(440, 760, 96).unwrap();
        let mut view = history();
        view.more_open = true;
        assert!(panel.show_entry(panel.more_menu(&view).unwrap(), &view).is_none());
        view.hidden_filters = vec![Filter::Files, Filter::Images];
        let menu = panel.more_menu(&view).unwrap();
        let (_, entry) = panel.show_entry(menu, &view).unwrap();
        let (x, y) = ((entry.left + entry.right) / 2, (entry.top + entry.bottom) / 2);
        assert_eq!(panel.hit(&view, x, y), Hit::ShowHidden);
        assert!(menu.bottom <= entry.bottom + 16);
        view.show_open = true;
        assert_eq!(panel.more_menu(&view).unwrap().bottom, menu.bottom + 2 * 26);
        let submenu = panel.show_menu(&view).unwrap();
        assert_eq!(submenu.top, entry.bottom);
        assert_eq!(submenu.left, entry.left);
        assert_eq!(submenu.bottom - submenu.top, 2 * 26);
        let rows = panel.show_rows(submenu, &view);
        let file = rows[0].1;
        assert_eq!(
            panel.hit(
                &view,
                (file.left + file.right) / 2,
                (file.top + file.bottom) / 2
            ),
            Hit::Restore(Filter::Files)
        );
        view.hover = Hit::Restore(Filter::Files);
        let image = panel.sample(&view);
        let background = |row: RECT| {
            let index = (((row.top + 4) * 440 + row.right - 30) * 4) as usize;
            &image.pixels[index..index + 3]
        };
        assert_eq!(background(file), &tone().wash.to_le_bytes()[..3]);
        assert_eq!(background(rows[1].1), &tone().card.to_le_bytes()[..3]);
    }

    #[test]
    fn preview_shortens_links_files_and_separator_lines_only() {
        assert_eq!(
            display_preview(Filter::Text, false, "https://admuse.qq.com/a/index"),
            "admuse.qq.com/a/index"
        );
        let long = format!("https://example.com/{}", "p".repeat(40));
        let shown = display_preview(Filter::Text, false, &long);
        assert!(shown.starts_with("example.com/"));
        assert!(shown.contains('…'));
        assert_eq!(
            display_preview(Filter::Text, false, &format!("标题\n{}\n正文", "=".repeat(20))),
            "标题\n——\n正文"
        );
        assert!(display_preview(Filter::Text, false, "fn main() { let x = 1; }").contains("fn "));
        assert_eq!(
            display_preview(Filter::Files, false, "D:\\docs\\报告.pdf\nD:\\docs\\附件.docx\nD:\\docs\\图.png"),
            "报告.pdf\n附件.docx\n还有 1 个"
        );
    }

    #[test]
    fn search_clear_and_overflow_filters_stay_reachable() {
        let panel = Paint::new(304, 760, 96).unwrap();
        let mut view = history();
        view.query = "nvm".into();
        let clear = panel.clear_search(&view).unwrap();
        assert_eq!(
            panel.hit(&view, (clear.left + clear.right) / 2, (clear.top + clear.bottom) / 2),
            Hit::ClearSearch
        );
        assert!(panel.edit_rect_for(&view).right < clear.left);
        view.bar = (1..=16).map(Filter::Group).collect();
        view.groups = (1..=16)
            .map(|id| crate::history::Group {
                id,
                name: format!("组{id}"),
                icon: 0,
            })
            .collect();
        let overflow = panel.overflow_filters(&view);
        assert!(!overflow.is_empty());
        assert!(panel
            .toolbar(&view)
            .iter()
            .any(|(hit, _)| *hit == Hit::AddGroup));
        view.more_open = true;
        let menu = panel.more_menu(&view).unwrap();
        let row = panel.overflow_rows(menu, &view)[0].1;
        assert_eq!(
            panel.hit(&view, (row.left + row.right) / 2, (row.top + row.bottom) / 2),
            Hit::Filter(overflow[0])
        );
    }

    #[test]
    fn mixed_rows_fill_the_viewport_and_keep_selection_visible() {
        let mut view = history();
        for (i, row) in view.rows.iter_mut().enumerate() {
            if i % 3 == 0 {
                row.kind = Filter::Images;
            } else {
                row.label = "短文本".into();
            }
        }
        for dpi in [96, 144, 192] {
            let panel = Paint::new(400 * dpi / 96, 630 * dpi / 96, dpi).unwrap();
            view.first = 0;
            for i in (0..30).chain((0..30).rev()) {
                view.selected = i;
                panel.align_rows(&mut view);
                let selected = panel.card(&view, i - view.first);
                assert!(selected.bottom <= panel.list.bottom);
                let end = panel.rows(&view).end;
                if end < view.rows.len() {
                    let last = panel.card(&view, end - 1 - view.first);
                    assert!(last.bottom + panel.px(CARD_GAP) >= panel.list.bottom);
                }
                assert_eq!(panel.hit(&view, panel.list.left + 20, panel.list.bottom), Hit::Nothing);
            }
            view.first = 29;
            view.selected = 29;
            panel.align_rows(&mut view);
            assert!(view.first < 29);
            assert_eq!(view.first + panel.visible(&view), 30);
            panel.sample(&view);
        }
    }

    #[test]
    fn link_and_selection_have_distinct_blue_pixels() {
        let panel = Paint::new(440, 760, 96).unwrap();
        let mut view = history();
        view.selected = view.first;
        view.rows[view.first].label = "https://example.com/design/review".into();
        let card = panel.card(&view, 0);
        let image = panel.sample(&view);
        let blue = |x: i32, y: i32| {
            let p = &image.pixels[((y * 440 + x) * 4) as usize..];
            p[0].saturating_sub(p[2]) > 100
        };
        assert!(blue(card.left + 6, card.top + 20));
        for range in [35..115, 165..235] {
            assert!(range.clone().any(|x| {
                (card.top + BODY_TOP..card.bottom - BODY_BOTTOM).any(|y| blue(x, y))
            }));
        }
        assert!(!is_link(Filter::Text, "https://example.com 说明"));
        assert!(!is_link(Filter::Files, "https://example.com"));
    }

    #[test]
    fn selected_favorite_and_pin_are_solid() {
        let panel = Paint::new(440, 760, 96).unwrap();
        let mut view = history();
        let plain = panel.sample(&view);
        view.rows[4].favorite = true;
        view.rows[4].pinned = true;
        let marked = panel.sample(&view);
        assert!(marked.pixels != plain.pixels);
        let card = panel.card(&view, 1);
        let pin = panel
            .actions(card, &view, 4)
            .into_iter()
            .find(|(hit, _)| matches!(hit, Hit::Pin(_)))
            .unwrap()
            .1;
        let ink = |image: &Bitmap, area: RECT| {
            (area.top..area.bottom)
                .flat_map(|y| (area.left..area.right).map(move |x| (x, y)))
                .filter(|&(x, y)| {
                    let pixel = &image.pixels[((y * 440 + x) * 4) as usize..][..3];
                    pixel[0] > 160 && pixel[2] < 80
                })
                .count()
        };
        view.hover = Hit::Pin(4);
        view.rows[4].pinned = false;
        let outline = panel.sample(&view);
        view.rows[4].pinned = true;
        let solid = panel.sample(&view);
        let (outline_ink, solid_ink) = (ink(&outline, pin), ink(&solid, pin));
        assert!(
            solid_ink > outline_ink + 12,
            "实心图钉应盖住内部，实心 {solid_ink}，描边 {outline_ink}"
        );
        let extent = |image: &Bitmap| {
            let mut bounds: Option<(i32, i32, i32, i32)> = None;
            for y in pin.top..pin.bottom {
                for x in pin.left..pin.right {
                    let pixel = &image.pixels[((y * 440 + x) * 4) as usize..][..3];
                    if pixel[0] > 160 && pixel[2] < 80 {
                        bounds = Some(match bounds {
                            Some((l, t, r, b)) => (l.min(x), t.min(y), r.max(x), b.max(y)),
                            None => (x, y, x, y),
                        });
                    }
                }
            }
            bounds.expect("图钉应有蓝色像素")
        };
        let (ol, ot, oright, ob) = extent(&outline);
        let (sl, st, sright, sb) = extent(&solid);
        assert!(sl <= ol + 1 && st <= ot + 1, "实心图钉不能比线框更靠内");
        assert!(
            sright >= oright - 1 && sb >= ob - 1,
            "实心图钉不能比线框更瘦"
        );
    }

    #[test]
    fn delete_confirmation_replaces_only_the_target_card() {
        for (width, height, dpi) in [(440, 760, 96), (380, 674, 120), (880, 1520, 192)] {
            let panel = Paint::new(width, height, dpi).unwrap();
            let mut view = history();
            let before = panel.sample(&view);
            let card = panel.card(&view, 1);
            view.deleting = Some(view.rows[4].id);
            let after = panel.sample(&view);
            assert!(before.pixels != after.pixels);
            for y in 0..height {
                if y < card.top || y >= card.bottom {
                    let start = (y * width * 4) as usize;
                    let range = start..start + width as usize * 4;
                    assert!(before.pixels[range.clone()] == after.pixels[range]);
                }
            }
            for (hit, button) in panel.delete_buttons(card) {
                let x = (button.left + button.right) / 2;
                let y = (button.top + button.bottom) / 2;
                assert_eq!(panel.hit(&view, x, y), hit);
                view.deleting = None;
                assert_eq!(panel.hit(&view, x, y), Hit::Row(4));
                view.deleting = Some(view.rows[4].id);
            }
        }
    }

    #[test]
    fn page_controls_respect_partial_last_page() {
        let panel = Paint::new(440, 760, 96).unwrap();
        let mut view = history();
        view.page = 0;
        assert_eq!(panel.hit(&view, 338, 738), Hit::Nothing);
        assert_eq!(panel.hit(&view, 370, 738), Hit::Next);
        view.page = 2;
        view.first = 0;
        view.rows.truncate(1);
        assert_eq!(panel.hit(&view, 338, 738), Hit::Prev);
        assert_eq!(panel.hit(&view, 370, 738), Hit::Nothing);
        assert_eq!(panel.hit(&view, 60, 400), Hit::Nothing);
    }

    #[test]
    fn synthetic_panel_preview() {
        if std::env::var_os("OPASTE_PANEL_PREVIEW").is_none() {
            return;
        }
        let mut view = history();
        view.page = 0;
        view.first = 0;
        view.selected = 2;
        view.hover = Hit::Nothing;
        for (i, (label, time)) in [
            ("图片", "14:20"),
            ("周五下午三点讨论新版设计。请带上两张不同缩放比例的截图，重点看文字排版和图片预览。", "13:03"),
            ("https://example.com/design/review", "11:35"),
            (
                concat!("OPaste ", env!("CARGO_PKG_VERSION"), " · 剪贴板历史"),
                "11:28",
            ),
            ("项目计划.docx", "10:51"),
            ("整理设计稿，确认下一个版本的交互细节", "12-12 16:13"),
        ]
        .into_iter()
        .enumerate()
        {
            let row = &mut view.rows[i];
            row.label = label.into();
            row.time = time.into();
            row.html = i == 2;
            row.favorite = i == 5;
        }
        view.rows[0].source = "Photos.exe".into();
        view.rows[1].source = "Notepad.exe".into();
        view.rows[3].source = "OPaste.exe".into();
        view.rows[4].kind = Filter::Files;
        view.rows[0].kind = Filter::Images;
        let mut pixels = Vec::new();
        for y in 0..32 {
            for x in 0..57 {
                let color = if y > 12 + (x - 19i32).abs() / 2 {
                    [135, 144, 61, 255]
                } else if y > 8 + (x - 40i32).abs() / 2 {
                    [201, 182, 99, 255]
                } else {
                    [255, 220, 155, 255]
                };
                pixels.extend(color);
            }
        }
        view.rows[0].thumbnail = Some(Bitmap {
            width: 57,
            height: 32,
            pixels,
        });
        for (width, height, name) in [
            (550, 950, "opaste-panel"),
            (380, 674, "opaste-panel-compact"),
            (440, 760, "opaste-delete"),
        ] {
            if name == "opaste-delete" {
                view.hover = Hit::Nothing;
                view.deleting = Some(view.rows[2].id);
                view.rows[2].label = "人效/元效指标".into();
            }
            let panel = Paint::new(width, height, 120).unwrap();
            let mut image = panel.sample(&view);
            for pixel in image.pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            let file = std::fs::File::create(format!("target/{name}.png")).unwrap();
            let mut encoder = png::Encoder::new(file, image.width, image.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&image.pixels)
                .unwrap();
        }
    }

    #[test]
    fn preview_preserves_image_colors_orientation_and_white_padding() {
        let mut pixels = [15, 37, 190, 255].repeat(200 * 50);
        pixels.extend([200, 56, 22, 255].repeat(200 * 50));
        let bitmap = Bitmap {
            width: 200,
            height: 100,
            pixels,
        };
        let preview = Surface::preview(&bitmap, 112, 62, 6).unwrap();
        let pixel = |x: usize, y: usize| unsafe { *preview.bits.add(y * 112 + x) & 0xffffff };
        assert_eq!(pixel(2, 2), WHITE);
        assert_eq!(pixel(56, 12), 0xbe250f);
        assert_eq!(pixel(56, 48), 0x1638c8);
        assert_eq!(pixel(110, 61), WHITE);
    }

    #[test]
    fn memory_render_is_opaque_and_clears_previous_rows() {
        let panel = Paint::new(440, 760, 96).unwrap();
        let mut view = history();
        view.rows[3].icon = Some(Bitmap {
            width: 1,
            height: 1,
            pixels: vec![17, 41, 83, 255],
        });
        view.rows[4].kind = Filter::Images;
        view.rows[4].thumbnail = Some(Bitmap {
            width: 2,
            height: 1,
            pixels: [85, 39, 12, 255].repeat(2),
        });
        let image = panel.sample(&view);
        assert_eq!(image.pixels.len(), 440 * 760 * 4);
        assert!(image.pixels.chunks_exact(4).all(|p| p[3] == 255));
        assert!(image.pixels.chunks_exact(4).any(|p| p == [17, 41, 83, 255]));
        assert!(image.pixels.chunks_exact(4).any(|p| p == [85, 39, 12, 255]));
        let empty = panel.sample(&View::default());
        assert!(empty.pixels[98 * 440 * 4..190 * 440 * 4]
            .chunks_exact(4)
            .all(|pixel| pixel == (opaste::LIGHT.page | 0xff000000).to_le_bytes()));
    }
}
