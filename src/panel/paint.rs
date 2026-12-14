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
const PAGE: u32 = 0xf5f7fb;
const INK: u32 = 0x192538;
const ICON: u32 = 0x506079;
const META: u32 = 0x52627a;
const MUTED: u32 = 0x63738a;
const BLUE: u32 = 0x245fdd;
const GOLD: u32 = 0xe79b14;
const PAGE_SIZE: usize = 30;
const CARD_GAP: i32 = 8;
const CARD_STEP: i32 = 120;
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
    width: i32,
    height: i32,
}

impl Surface {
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

struct Font(HFONT);

impl Font {
    fn new(height: i32, weight: u32) -> Result<Self, String> {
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
        let count =
            ((list.bottom - list.top + px(CARD_GAP)) / px(CARD_STEP)).clamp(1, PAGE_SIZE as i32);
        Ok(Self {
            surface,
            body: Font::new(px(17).max(min_body), FW_NORMAL)?,
            brand: Font::new(px(19), FW_BOLD)?,
            small: Font::new(px(14), FW_NORMAL)?,
            edit: Font::new(px(16), FW_NORMAL)?,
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

    pub fn edit_rect(&self) -> RECT {
        let mut r = inset(self.search, self.px(5));
        r.left = self.search.left + self.px(36);
        r.right = self.search.right - self.px(8);
        r
    }

    pub fn edit_font(&self) -> HFONT {
        self.edit.0
    }

    pub fn visible(&self) -> usize {
        self.count
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn size(&self) -> (i32, i32) {
        (self.surface.width, self.surface.height)
    }

    fn rows(&self, view: &View) -> std::ops::Range<usize> {
        view.first..view.first.saturating_add(self.count).min(view.rows.len())
    }

    pub(super) fn card(&self, slot: usize) -> RECT {
        let gap = self.px(CARD_GAP);
        let span = self.list.bottom - self.list.top + gap;
        // 用累计位置计算，避免非整数缩放时每行舍入误差叠加。
        let y = |n| self.list.top + span * n as i32 / self.count as i32;
        RECT {
            top: y(slot),
            bottom: y(slot + 1) - gap,
            ..self.list
        }
    }

    fn time_rect(&self, card: RECT, view: &View, i: usize) -> RECT {
        let right = card.right - self.px(12);
        let width = if view.rows[i].time.len() <= 5 { 50 } else { 96 };
        let mut left = right - self.px(width);
        if view.hover.row() == Some(i) {
            // 极窄窗口优先给类型和四个操作留位，日期在剩余空间内省略。
            left = left.max(card.left + self.px(90) + 4 * self.px(28));
        }
        rect(
            left,
            card.top + self.px(HEADER_TOP),
            right - left,
            self.px(26),
        )
    }

    fn actions(&self, card: RECT, view: &View, i: usize) -> [(Hit, RECT); 4] {
        let size = self.px(28);
        let right = self.time_rect(card, view, i).left - self.px(4);
        let button = |n| {
            rect(
                right - n * size,
                card.top + self.px(HEADER_TOP - 1),
                size,
                size,
            )
        };
        [
            (Hit::Copy(i), button(4)),
            (Hit::Favorite(i), button(3)),
            (Hit::Pin(i), button(2)),
            (Hit::Delete(i), button(1)),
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

    fn toolbar<'a>(&'a self, view: &'a View) -> impl Iterator<Item = (Hit, RECT)> + 'a {
        let count = self.group_count(view);
        let tab = move |x| rect(self.px(x), self.px(57), self.px(32), self.px(32));
        // 从“更多”选择未展示的分组时，只替换末位，保留常用入口的位置。
        let groups = view.groups[..count]
            .iter()
            .enumerate()
            .map(move |(i, group)| {
                let mut id = group.id;
                if i + 1 == count {
                    if let Filter::Group(selected) = view.filter {
                        if selected > id {
                            id = selected;
                        }
                    }
                }
                (Hit::Filter(Filter::Group(id)), tab(86 + 35 * i as i32))
            });
        let x = 86 + 35 * count as i32;
        self.buttons.iter().copied().chain(groups).chain([
            (Hit::AddGroup, tab(x)),
            (Hit::Filter(Filter::Text), tab(x + 51)),
            (Hit::Filter(Filter::Images), tab(x + 86)),
            (Hit::Filter(Filter::Files), tab(x + 121)),
        ])
    }

    pub fn hit(&self, view: &View, x: i32, y: i32) -> Hit {
        let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if !inside(rect(0, 0, self.surface.width, self.surface.height)) {
            return Hit::Nothing;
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
        for i in self.rows(view) {
            let card = self.card(i - view.first);
            if !inside(card) {
                continue;
            }
            // 进入按钮后仍属于同一行；未显示时不能误点删除。
            if view.hover.row() == Some(i) {
                for (hit, r) in self.actions(card, view, i) {
                    if inside(r) {
                        return hit;
                    }
                }
            }
            return Hit::Row(i);
        }
        Hit::Nothing
    }

    fn chrome(&self, canvas: &mut Canvas, view: &View) {
        let p = |n| self.px(n);
        let border = if view.hover == Hit::Search {
            0x7ba6fb
        } else {
            0xd8e0eb
        };
        canvas.round(self.search, p(10), border);
        canvas.round(inset(self.search, p(1)), p(9), WHITE);
        let lens = RECT {
            right: self.search.left + p(36),
            ..self.search
        };
        canvas.icon(lens, p(19), Hit::Search, MUTED);
        let divider = 127 + 35 * self.group_count(view) as i32;
        canvas.round(rect(p(divider), p(65), p(1), p(16)), 0, 0xd8dfeb);
        for (hit, area) in self.toolbar(view) {
            let active = match hit {
                Hit::Filter(f) => view.filter == f,
                Hit::PinWindow => view.pinned,
                _ => false,
            };
            let mut color = match hit {
                Hit::PinWindow | Hit::More | Hit::Help => INK,
                _ => ICON,
            };
            if !Self::enabled(view, hit) {
                color = 0xcdd1d8;
            } else if active {
                canvas.round(area, p(9), 0xdfeaff);
                color = BLUE;
            } else if hit == view.hover {
                canvas.round(area, p(9), 0xe8edf6);
                color = BLUE;
            }
            let size = match hit {
                Hit::Prev | Hit::Next | Hit::More => p(17),
                _ => p(20),
            };
            canvas.icon(area, size, Self::glyph(view, hit), color);
        }
        if view.rows.is_empty() {
            let y = (self.list.top + self.list.bottom) / 2 - p(47);
            let area = rect(self.surface.width / 2 - p(26), y, p(52), p(52));
            canvas.round(area, p(15), 0xe4edff);
            let icon = if view.query.is_empty() {
                Hit::Filter(view.filter)
            } else {
                Hit::Search
            };
            canvas.icon(area, p(28), Self::glyph(view, icon), BLUE);
        } else if view.total > self.count {
            let height = self.list.bottom - self.list.top;
            let fraction = self.count as f64 / view.total as f64;
            let thumb = ((height as f64 * fraction).round() as i32).max(p(28));
            let first = view
                .page
                .saturating_mul(PAGE_SIZE)
                .saturating_add(view.first);
            let progress = (first as f64 / (view.total - self.count) as f64).min(1.0);
            let y = self.list.top + ((height - thumb) as f64 * progress).round() as i32;
            canvas.round(
                rect(self.surface.width - p(6), y, p(3), thumb),
                p(2),
                0xd6d9de,
            );
        }
    }

    fn card_background(&self, canvas: &mut Canvas, view: &View, i: usize) {
        let p = |n| self.px(n);
        let row = &view.rows[i];
        let card = self.card(i - view.first);
        let hover = view.hover.row() == Some(i);
        let (border, background) = if view.selected == i {
            (0x82a9fb, 0xfafdff)
        } else if hover {
            (0xc1d2eb, WHITE)
        } else {
            (0xe1e7f0, WHITE)
        };
        canvas.round(card, p(13), border);
        canvas.round(inset(card, p(1)), p(12), background);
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
                _ => BLUE,
            };
            canvas.icon(area, p(19), Hit::Filter(row.kind), color);
        }
        if !hover {
            let mut badge = rect(
                card.left + p(84),
                card.top + p(HEADER_TOP + 3),
                p(20),
                p(20),
            );
            if row.favorite {
                canvas.icon(badge, p(15), Hit::Favorite(i), GOLD);
                badge.left += p(20);
                badge.right += p(20);
            }
            if row.pinned {
                canvas.icon(badge, p(15), Hit::Pin(i), BLUE);
            }
            return;
        }
        for (hit, area) in self.actions(card, view, i) {
            let mut color = match hit {
                Hit::Favorite(_) if row.favorite => GOLD,
                Hit::Pin(_) if row.pinned => BLUE,
                _ => META,
            };
            if view.hover == hit {
                if hit == Hit::Delete(i) {
                    color = 0xd64145;
                    canvas.round(area, p(6), 0xffeded);
                } else {
                    color = BLUE;
                    canvas.round(area, p(6), 0xe5efff);
                }
            }
            canvas.icon(area, p(17), hit, color);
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
            Hit::PinWindow if view.pinned => "取消固定面板",
            Hit::PinWindow => "固定面板",
            Hit::More => "更多与设置",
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
            self.actions(self.card(row - view.first), view, row)
                .into_iter()
                .find(|item| item.0 == view.hover)
        } else {
            self.toolbar(view).find(|item| item.0 == view.hover)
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
        SetDCBrushColor(dc, INK.swap_bytes() >> 8);
        RoundRect(dc, x, y, x + width, y + height, p(12), p(12));
        text(
            dc,
            rect(x + p(6), y, width - p(12), height),
            hint,
            WHITE,
            DT_CENTER,
        );
        RestoreDC(dc, saved);
    }

    unsafe fn content(&self, view: &View) {
        let p = |n| self.px(n);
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
        text(dc, rect(p(51), p(15), p(80), p(33)), "OPaste", INK, DT_LEFT);
        SelectObject(dc, self.edit_font());
        if view.query.is_empty() {
            text(dc, self.edit_rect(), "搜索剪贴板", MUTED, DT_LEFT);
        } else {
            text(dc, self.edit_rect(), &view.query, INK, DT_LEFT);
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
                BLUE,
                DT_LEFT,
            );
        } else if view.total > PAGE_SIZE {
            let pages = view.total.div_ceil(PAGE_SIZE);
            text(
                dc,
                footer,
                &format!(
                    "共 {} 项   ·   第 {} / {pages} 页",
                    view.total,
                    view.page + 1
                ),
                MUTED,
                DT_LEFT,
            );
        } else {
            text(dc, footer, &format!("共 {} 项", view.total), MUTED, DT_LEFT);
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
                    Filter::Group(_) => (
                        "这个分组还是空的",
                        "右键记录移入，或在「更多 → 分组」中指定收集",
                    ),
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
                INK,
                DT_CENTER,
            );
            SelectObject(dc, self.small.0);
            text(
                dc,
                rect(p(10), y + p(32), self.surface.width - p(20), p(24)),
                detail,
                MUTED,
                DT_CENTER,
            );
            return;
        }
        for i in self.rows(view) {
            let row = &view.rows[i];
            let card = self.card(i - view.first);
            let left = card.left + p(12);
            let right = card.right - p(12);
            let top = card.top + p(HEADER_TOP);
            let kind = match row.kind {
                Filter::Images => "图片",
                Filter::Files => "文件",
                _ if row.html => "HTML",
                _ => "文本",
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
            text(
                dc,
                rect(left + p(26), top, p(46), p(26)),
                kind,
                META,
                DT_LEFT,
            );
            text(dc, self.time_rect(card, view, i), &row.time, META, DT_RIGHT);
            if view.hover.row() != Some(i) && !row.source.is_empty() && row.source != "未知来源"
            {
                let badges = i32::from(row.favorite) + i32::from(row.pinned);
                let start = card.left + p(84 + badges * 20);
                let end = self.time_rect(card, view, i).left - p(8);
                let source = row.source.strip_suffix(".exe").unwrap_or(&row.source);
                text(
                    dc,
                    rect(start, top, end - start, p(26)),
                    source,
                    MUTED,
                    DT_LEFT,
                );
            }
            let body_top = card.top + p(BODY_TOP);
            let body_height = card.bottom - p(BODY_BOTTOM) - body_top;
            if body_height <= 0 {
                continue;
            }
            let body = rect(left, body_top, right - left, body_height);
            if row.kind == Filter::Images {
                if let Some(thumbnail) = row.thumbnail.as_ref().filter(|image| valid_image(image)) {
                    image(dc, thumbnail, body);
                } else {
                    text(dc, body, "单击查看原图", MUTED, DT_CENTER);
                }
            } else {
                let title = if row.note.is_empty() {
                    &row.label
                } else {
                    &row.note
                };
                SelectObject(dc, self.body.0);
                text_wrap(dc, body, title, INK);
            }
        }
    }

    pub fn render(&self, view: &View) {
        let s = &self.surface;
        unsafe { GdiFlush() };
        // 先独占 DIB 画底色和矢量图形；结束像素借用后再交给 GDI 排字、缩放图像。
        {
            let pixels =
                unsafe { std::slice::from_raw_parts_mut(s.bits, (s.width * s.height) as usize) };
            pixels.fill(PAGE);
            let mut canvas = Canvas {
                width: s.width,
                pixels,
            };
            self.chrome(&mut canvas, view);
            for i in self.rows(view) {
                self.card_background(&mut canvas, view, i);
            }
        }
        unsafe {
            self.content(view);
            self.tooltip(view);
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

unsafe fn image(dc: HDC, bitmap: &Bitmap, bounds: RECT) -> i32 {
    let (w, h) = (bitmap.width as i32, bitmap.height as i32);
    let scale = ((bounds.right - bounds.left) as f64 / w as f64)
        .min((bounds.bottom - bounds.top) as f64 / h as f64);
    let width = ((w as f64 * scale).round() as i32).max(1);
    let height = ((h as f64 * scale).round() as i32).max(1);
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
    // 优先保留完整行，再从剩余空间分配行距。
    let spare = room - rows * line;
    let gap = (line / 7).min(spare / (rows - 1).max(1));
    r.top += (spare - gap * (rows - 1)) / 2;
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
            assert_eq!(panel.visible(), 5);
            assert!(!panel.edit_font().is_null());
            let edit = panel.edit_rect();
            assert_eq!(panel.hit(&view, edit.left, edit.top), Hit::Search);
            let hit = |x, y| panel.hit(&view, px(x), px(y));
            assert_eq!(hit(32, 32), Hit::Drag);
            assert_eq!(hit(32, 73), Hit::Filter(Filter::All));
            assert_eq!(hit(102, 73), Hit::AddGroup);
            assert_eq!(hit(223, 73), Hit::Filter(Filter::Files));
            assert_eq!(hit(50, 130), Hit::Row(3));
            assert_eq!(hit(50, 219), Hit::Nothing);
            assert_eq!(hit(50, 620), Hit::Row(7));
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
        assert_eq!(compact.visible(), normal.visible());
        assert_eq!(compact.edit_rect().left, normal.edit_rect().left);
        assert_eq!(compact.hit(&view, 102, 73), Hit::AddGroup);
        let first_card_end = (compact.card(0).bottom * 440 * 4) as usize;
        assert!(image.pixels[..first_card_end] == normal.sample(&view).pixels[..first_card_end]);

        // 旧记录的尺寸不能出现在预览旁边。
        view.rows[3].label.clear();
        assert!(image.pixels == compact.sample(&view).pixels);
    }

    #[test]
    fn either_edge_scales_controls_but_keeps_body_readable() {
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
            assert!(narrow.visible() > 4);
            assert!(short.visible() >= 2);
        }
    }

    #[test]
    fn compact_body_wraps_chinese_into_three_separate_lines() {
        let panel = Paint::new(380, 674, 120).unwrap();
        let mut view = history();
        view.rows[3].label = "国".repeat(48);
        let image = panel.sample(&view);
        let card = panel.card(0);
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
            assert!(x < 320, "悬停按钮应位于时间左侧");
            view.hover = button;
            assert_eq!(panel.hit(&view, x, 123), button);
            assert_eq!(panel.hit(&view, x, 160), Hit::Row(3));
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
        view.hover = Hit::Favorite(2);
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
        ] {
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
            .all(|pixel| pixel == (PAGE | 0xff000000).to_le_bytes()));
    }
}
