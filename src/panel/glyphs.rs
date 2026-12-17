//! 在 32 位 DIB 上按边缘到像素中心的距离抗锯齿，无需额外的高分辨率整窗位图。
use super::{rect, Filter, Hit, RECT};

pub(super) struct Canvas<'a> {
    pub width: i32,
    pub pixels: &'a mut [u32],
}

fn blend(pixel: &mut u32, color: u32, coverage: f32) {
    let a = (coverage.clamp(0.0, 1.0) * 256.0) as u32;
    let b = 256 - a;
    let rb = ((*pixel & 0xff00ff) * b + (color & 0xff00ff) * a) >> 8;
    let g = ((*pixel & 0xff00) * b + (color & 0xff00) * a) >> 8;
    *pixel = (rb & 0xff00ff) | (g & 0xff00);
}

impl Canvas<'_> {
    /// 只混合菜单外侧的一圈像素，阴影向下略微偏移。
    pub fn menu_shadow(&mut self, r: RECT, radius: i32, blur: i32) {
        let height = self.pixels.len() as i32 / self.width;
        let offset = blur / 3;
        for y in (r.top - blur).max(0)..(r.bottom + blur + offset).min(height) {
            let dy = (r.top + radius + offset - y).max(y - r.bottom + radius - offset).max(0);
            for x in (r.left - blur).max(0)..(r.right + blur).min(self.width) {
                let dx = (r.left + radius - x).max(x - r.right + radius).max(0);
                if dx == 0 && dy == 0 {
                    continue;
                }
                let distance = ((dx * dx + dy * dy) as f32).sqrt() - radius as f32;
                let fade = (1.0 - distance / blur as f32).clamp(0.0, 1.0);
                blend(&mut self.pixels[(y * self.width + x) as usize], 0x102040, 0.16 * fade * fade);
            }
        }
    }

    pub fn round(&mut self, r: RECT, radius: i32, color: u32) {
        let radius = radius
            .min((r.right - r.left) / 2)
            .min((r.bottom - r.top) / 2);
        let left = r.left.max(0);
        let right = r.right.min(self.width);
        if left >= right {
            return;
        }
        let height = self.pixels.len() as i32 / self.width;
        for y in r.top.max(0)..r.bottom.min(height) {
            let start = (y * self.width) as usize;
            let row = &mut self.pixels[start..start + self.width as usize];
            let edge = (y - r.top).min(r.bottom - 1 - y);
            if edge >= radius {
                row[left as usize..right as usize].fill(color);
                continue;
            }
            // 只有四个角需要混色，直边保持整像素对齐。
            let dy = (radius - edge) as f32 - 0.5;
            for x in left..right.min(r.left + radius) {
                let dx = (r.left + radius - x) as f32 - 0.5;
                let coverage = radius as f32 + 0.5 - (dx * dx + dy * dy).sqrt();
                blend(&mut row[x as usize], color, coverage);
                let mirror = r.right - 1 - (x - r.left);
                if mirror < right {
                    blend(&mut row[mirror as usize], color, coverage);
                }
            }
            let a = (r.left + radius).max(left);
            let b = (r.right - radius).min(right);
            if a < b {
                row[a as usize..b as usize].fill(color);
            }
        }
    }

    // 路径使用 24 × 24 网格，线段取到最近点的距离，自然形成圆角端点。
    pub fn icon(&mut self, area: RECT, size: i32, hit: Hit, color: u32) {
        self.draw_icon(area, size, hit, color, false);
    }

    /// 收藏和置顶处于选中状态时填充图标，不靠改描边颜色表示状态。
    pub fn icon_solid(&mut self, area: RECT, size: i32, hit: Hit, color: u32) {
        self.draw_icon(area, size, hit, color, true);
    }

    fn draw_icon(&mut self, area: RECT, size: i32, hit: Hit, color: u32, solid: bool) {
        let scale = size as f32 / 24.0;
        let left = (area.left + area.right - size) as f32 / 2.0;
        let top = (area.top + area.bottom - size) as f32 / 2.0;
        macro_rules! stroke {
            ($points:expr, $weight:expr) => {
                self.stroke_icon($points, $weight, left, top, scale, color)
            };
        }
        macro_rules! line {
            ($points:expr) => {
                stroke!($points, 2.0)
            };
        }
        macro_rules! fill {
            ($points:expr) => {
                self.fill_icon($points, left, top, scale, color)
            };
        }
        match hit {
            Hit::Search => {
                line!(&[(16, 16), (22, 22)]);
                self.ring(
                    left + 10.5 * scale,
                    top + 10.5 * scale,
                    7.6 * scale,
                    scale,
                    color,
                );
            }
            Hit::PinWindow | Hit::Pin(_) => {
                // 描边以路径为中心向外扩。实心先填内部，再描同一圈，外沿才和线框一样大。
                let head = [
                    (13, 2),
                    (22, 11),
                    (19, 12),
                    (16, 16),
                    (16, 20),
                    (4, 8),
                    (8, 8),
                    (12, 5),
                ];
                if solid {
                    fill!(&head);
                }
                line!(&head);
                line!(&[(13, 2), (12, 5)]);
                line!(&[(10, 14), (3, 21)]);
            }
            Hit::More => {
                for x in [4, 12, 20] {
                    stroke!(&[(x, 12), (x, 12)], 4.5);
                }
            }
            Hit::Filter(Filter::All) => {
                for x in [2, 14] {
                    for y in [2, 14] {
                        line!(&[(x, y), (x + 8, y), (x + 8, y + 8), (x, y + 8), (x, y)]);
                    }
                }
            }
            Hit::Filter(Filter::Favorites) | Hit::Favorite(_) => {
                let star = [
                    (12, 2),
                    (15, 9),
                    (22, 10),
                    (17, 15),
                    (18, 22),
                    (12, 18),
                    (6, 22),
                    (7, 15),
                    (2, 10),
                    (9, 9),
                ];
                if solid {
                    fill!(&star);
                }
                line!(&star);
                line!(&[(12, 2), (9, 9)]);
            }
            Hit::Filter(Filter::Text) => {
                line!(&[
                    (5, 2),
                    (14, 2),
                    (20, 8),
                    (20, 21),
                    (19, 22),
                    (5, 22),
                    (4, 21),
                    (4, 3),
                    (5, 2),
                ]);
                line!(&[(13, 2), (13, 9), (20, 9)]);
                line!(&[(8, 13), (16, 13)]);
                line!(&[(8, 17), (13, 17)]);
            }
            Hit::Filter(Filter::Images) => {
                line!(&[
                    (5, 2),
                    (19, 2),
                    (22, 5),
                    (22, 19),
                    (19, 22),
                    (5, 22),
                    (2, 19),
                    (2, 5),
                    (5, 2),
                ]);
                line!(&[(3, 17), (9, 11), (14, 16), (17, 13), (22, 18)]);
                stroke!(&[(16, 8), (16, 8)], 3.5);
            }
            Hit::Filter(Filter::Files) => {
                line!(&[
                    (2, 7),
                    (10, 7),
                    (13, 11),
                    (21, 11),
                    (22, 12),
                    (22, 20),
                    (21, 21),
                    (3, 21),
                    (2, 20),
                    (2, 7),
                ]);
                line!(&[(6, 7), (6, 3), (15, 3), (19, 7), (19, 11)]);
            }
            // 绘图使用样式编号，分组的实际 ID 只用于命中和数据操作。
            Hit::Filter(Filter::Group(style)) => match style {
                1 => {
                    line!(&[
                        (5, 3),
                        (19, 3),
                        (21, 5),
                        (21, 15),
                        (19, 17),
                        (11, 17),
                        (5, 21),
                        (5, 17),
                        (3, 15),
                        (3, 5),
                        (5, 3),
                    ]);
                    line!(&[(8, 10), (16, 10)]);
                }
                2 => line!(&[(6, 3), (18, 3), (18, 21), (12, 17), (6, 21), (6, 3)]),
                3 => line!(&[
                    (14, 2),
                    (4, 14),
                    (11, 14),
                    (10, 22),
                    (20, 10),
                    (13, 10),
                    (14, 2),
                ]),
                4 => {
                    line!(&[(2, 9), (7, 3), (17, 3), (22, 9), (12, 21), (2, 9), (22, 9)]);
                    line!(&[(8, 9), (12, 3), (16, 9), (12, 21), (8, 9)]);
                }
                5 => {
                    line!(&[(3, 10), (21, 3), (15, 21), (11, 14), (3, 10)]);
                    line!(&[(11, 14), (21, 3)]);
                }
                6 => {
                    line!(&[
                        (3, 4),
                        (12, 6),
                        (21, 4),
                        (21, 18),
                        (12, 20),
                        (3, 18),
                        (3, 4),
                    ]);
                    line!(&[(12, 6), (12, 20)]);
                }
                7 => line!(&[
                    (12, 21),
                    (3, 12),
                    (2, 8),
                    (4, 5),
                    (8, 4),
                    (12, 7),
                    (16, 4),
                    (20, 5),
                    (22, 8),
                    (21, 12),
                    (12, 21),
                ]),
                _ => {
                    line!(&[(3, 3), (12, 3), (22, 13), (13, 22), (3, 12), (3, 3)]);
                    stroke!(&[(8, 8), (8, 8)], 3.5);
                }
            },
            Hit::AddGroup => {
                line!(&[(4, 12), (20, 12)]);
                line!(&[(12, 4), (12, 20)]);
            }
            Hit::Copy(_) => {
                line!(&[(8, 8), (21, 8), (21, 21), (8, 21), (8, 8)]);
                line!(&[(4, 16), (3, 16), (3, 3), (16, 3), (16, 4)]);
            }
            Hit::MenuSettings => {
                for (x, y) in [(8, 7), (16, 17)] {
                    line!(&[(3, y), (x - 3, y)]);
                    line!(&[(x + 3, y), (21, y)]);
                    self.ring(left + x as f32 * scale, top + y as f32 * scale, 3.0 * scale, scale, color);
                }
            }
            Hit::ShowHidden => {
                line!(&[(2, 12), (6, 7), (10, 5), (14, 5), (18, 7), (22, 12),
                    (18, 17), (14, 19), (10, 19), (6, 17), (2, 12)]);
                self.ring(left + 12.0 * scale, top + 12.0 * scale, 3.0 * scale, scale, color);
            }
            Hit::ClearRecords | Hit::Delete(_) => {
                line!(&[(3, 6), (21, 6)]);
                line!(&[(9, 6), (9, 3), (15, 3), (15, 6)]);
                line!(&[(5, 6), (6, 21), (18, 21), (19, 6)]);
                for x in [10, 14] {
                    line!(&[(x, 10), (x, 17)]);
                }
            }
            Hit::Prev => line!(&[(15, 5), (8, 12), (15, 19)]),
            Hit::Next => line!(&[(9, 5), (16, 12), (9, 19)]),
            Hit::Help => {
                line!(&[
                    (2, 4),
                    (22, 4),
                    (23, 5),
                    (23, 19),
                    (22, 20),
                    (2, 20),
                    (1, 19),
                    (1, 5),
                    (2, 4),
                ]);
                line!(&[(7, 16), (17, 16)]);
                for y in [8, 12] {
                    for x in [5, 10, 14, 19] {
                        stroke!(&[(x, y), (x, y)], 2.5);
                    }
                }
            }
            _ => {}
        }
    }

    fn stroke_icon(
        &mut self,
        points: &[(i32, i32)],
        weight: f32,
        left: f32,
        top: f32,
        scale: f32,
        color: u32,
    ) {
        let radius = weight * scale / 2.0 + 0.5;
        for pair in points.windows(2) {
            let (x, y) = pair[0];
            let (u, v) = pair[1];
            let x0 = left + x as f32 * scale;
            let y0 = top + y as f32 * scale;
            let dx = (u - x) as f32 * scale;
            let dy = (v - y) as f32 * scale;
            let length2 = (dx * dx + dy * dy).max(0.001);
            let x1 = (x0 + dx.min(0.0) - radius).floor() as i32;
            let y1 = (y0 + dy.min(0.0) - radius).floor() as i32;
            let x2 = (x0 + dx.max(0.0) + radius).ceil() as i32;
            let y2 = (y0 + dy.max(0.0) + radius).ceil() as i32;
            let height = self.pixels.len() as i32 / self.width;
            for j in y1.max(0)..y2.min(height) {
                for i in x1.max(0)..x2.min(self.width) {
                    let px = i as f32 + 0.5 - x0;
                    let py = j as f32 + 0.5 - y0;
                    let t = ((px * dx + py * dy) / length2).clamp(0.0, 1.0);
                    let (a, b) = (px - dx * t, py - dy * t);
                    let coverage = radius - (a * a + b * b).sqrt();
                    blend(
                        &mut self.pixels[(j * self.width + i) as usize],
                        color,
                        coverage,
                    );
                }
            }
        }
    }

    fn fill_icon(&mut self, points: &[(i32, i32)], left: f32, top: f32, scale: f32, color: u32) {
        let shape: Vec<(f32, f32)> = points
            .iter()
            .map(|&(x, y)| (left + x as f32 * scale, top + y as f32 * scale))
            .collect();
        if shape.len() < 3 {
            return;
        }
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        for &(x, y) in &shape {
            min_x = min_x.min(x.floor() as i32);
            min_y = min_y.min(y.floor() as i32);
            max_x = max_x.max(x.ceil() as i32);
            max_y = max_y.max(y.ceil() as i32);
        }
        let height = self.pixels.len() as i32 / self.width;
        for y in min_y.max(0)..max_y.min(height) {
            for x in min_x.max(0)..max_x.min(self.width) {
                let mut covered = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let px = x as f32 + (sx as f32 + 0.5) / 4.0;
                        let py = y as f32 + (sy as f32 + 0.5) / 4.0;
                        if polygon_contains(&shape, px, py) {
                            covered += 1;
                        }
                    }
                }
                if covered > 0 {
                    blend(
                        &mut self.pixels[(y * self.width + x) as usize],
                        color,
                        covered as f32 / 16.0,
                    );
                }
            }
        }
    }

    pub fn ring(&mut self, x: f32, y: f32, radius: f32, half: f32, color: u32) {
        let bound = (radius + half + 1.0).ceil() as i32;
        let r = rect(x as i32 - bound, y as i32 - bound, 2 * bound, 2 * bound);
        let height = self.pixels.len() as i32 / self.width;
        for j in r.top.max(0)..r.bottom.min(height) {
            for i in r.left.max(0)..r.right.min(self.width) {
                let dx = i as f32 + 0.5 - x;
                let dy = j as f32 + 0.5 - y;
                let distance = ((dx * dx + dy * dy).sqrt() - radius).abs();
                blend(
                    &mut self.pixels[(j * self.width + i) as usize],
                    color,
                    half + 0.5 - distance,
                );
            }
        }
    }
}

fn polygon_contains(points: &[(f32, f32)], x: f32, y: f32) -> bool {
    let mut inside = false;
    let mut previous = points.len() - 1;
    for index in 0..points.len() {
        let (x0, y0) = points[previous];
        let (x1, y1) = points[index];
        if (y0 > y) != (y1 > y) {
            let cross = x0 + (x1 - x0) * (y - y0) / (y1 - y0);
            if x < cross {
                inside = !inside;
            }
        }
        previous = index;
    }
    inside
}
