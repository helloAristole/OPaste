//! 选区只保存阅读顺序中的两个词下标，缩放贴图时不必重算选区。
use opaste::OcrWord;
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    AlphaBlend, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, SelectObject,
    SetPixelV, AC_SRC_OVER, BLENDFUNCTION, HDC,
};

pub(crate) struct Selection {
    words: Vec<OcrWord>,
    original: (i32, i32),
    // 第一个下标固定为按下位置，反向拖动时也不交换。
    endpoints: Option<(usize, usize)>,
}

impl Selection {
    pub fn new(mut words: Vec<OcrWord>, original: (i32, i32)) -> Self {
        words.retain_mut(|word| {
            word.left = word.left.max(0);
            word.top = word.top.max(0);
            word.right = word.right.min(original.0);
            word.bottom = word.bottom.min(original.1);
            word.left < word.right && word.top < word.bottom && !word.text.trim().is_empty()
        });
        Self {
            words,
            original,
            endpoints: None,
        }
    }

    pub fn hit(&self, point: POINT, area: RECT) -> bool {
        self.word_at(point, area).is_some()
    }

    pub fn begin(&mut self, point: POINT, area: RECT) -> bool {
        self.endpoints = self.word_at(point, area).map(|index| (index, index));
        self.has_selection()
    }

    fn word_at(&self, point: POINT, area: RECT) -> Option<usize> {
        if point.x < area.left
            || point.x >= area.right
            || point.y < area.top
            || point.y >= area.bottom
        {
            return None;
        }
        let p = self.original_point(point, area);
        self.words.iter().position(|word| {
            word.left <= p.x && p.x < word.right && word.top <= p.y && p.y < word.bottom
        })
    }

    fn original_point(&self, point: POINT, area: RECT) -> POINT {
        // 每次移动只换算一次鼠标位置，不为所有词构造缩放后的副本。
        let map = |value: i32, start: i32, end: i32, size: i32| {
            let offset = i64::from(value) - i64::from(start);
            let span = i64::from(end) - i64::from(start);
            (offset * i64::from(size) / span) as i32
        };
        POINT {
            x: map(point.x, area.left, area.right, self.original.0),
            y: map(point.y, area.top, area.bottom, self.original.1),
        }
    }

    pub fn drag(&mut self, point: POINT, area: RECT) {
        let Some((anchor, _)) = self.endpoints else {
            return;
        };
        if area.left >= area.right || area.top >= area.bottom {
            return;
        }
        let end = if point.y < area.top {
            0
        } else if point.y >= area.bottom {
            self.words.len() - 1
        } else {
            let point = POINT {
                x: point.x.clamp(area.left, area.right),
                y: point.y,
            };
            self.nearest_word(self.original_point(point, area))
        };
        self.endpoints = Some((anchor, end));
    }

    // 拖进空白时先找最近的行，再在行内按横向距离选词，避免跳到更长的相邻行。
    fn nearest_word(&self, point: POINT) -> usize {
        let mut best = (u32::MAX, u32::MAX);
        let mut target = 0;
        let mut start = 0;
        for line in self.words.chunk_by(|a, b| a.line == b.line) {
            let mut vertical = u32::MAX;
            let mut horizontal = u32::MAX;
            let mut nearest = start;
            for (offset, word) in line.iter().enumerate() {
                let dx = point.x.abs_diff(point.x.clamp(word.left, word.right - 1));
                let dy = point.y.abs_diff(point.y.clamp(word.top, word.bottom - 1));
                if dx == 0 && dy == 0 {
                    return start + offset;
                }
                vertical = vertical.min(dy);
                if dx < horizontal {
                    horizontal = dx;
                    nearest = start + offset;
                }
            }
            if (vertical, horizontal) < best {
                best = (vertical, horizontal);
                target = nearest;
            }
            start += line.len();
        }
        target
    }

    pub fn clear(&mut self) {
        self.endpoints = None;
    }

    pub fn select_all(&mut self) {
        self.endpoints = self.words.len().checked_sub(1).map(|last| (0, last));
    }

    pub fn has_selection(&self) -> bool {
        self.endpoints.is_some()
    }

    fn selected_words(&self) -> Option<&[OcrWord]> {
        let (anchor, end) = self.endpoints?;
        Some(&self.words[anchor.min(end)..=anchor.max(end)])
    }

    pub fn selected(&self) -> Option<String> {
        self.selected_words().map(join_words)
    }

    pub fn all_text(&self) -> String {
        join_words(&self.words)
    }

    /// 在已绘制图片的有效内存 DC 上叠加选区，不改动原图像素。
    pub unsafe fn paint(&self, dc: HDC, area: RECT) {
        let Some(words) = self.selected_words() else {
            return;
        };
        if dc.is_null() || area.left >= area.right || area.top >= area.bottom {
            return;
        }

        // 用同一个浅蓝色像素拉伸覆盖各词框，不创建整图大小的蒙层。
        let source = CreateCompatibleDC(dc);
        if source.is_null() {
            return;
        }
        let pixel = CreateCompatibleBitmap(dc, 1, 1);
        if pixel.is_null() {
            DeleteDC(source);
            return;
        }
        let previous = SelectObject(source, pixel);
        if !previous.is_null() && SetPixelV(source, 0, 0, 0x00FF_AC54) != 0 {
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 105,
                AlphaFormat: 0,
            };
            for word in words {
                let rect = self.display_rect(word, area);
                let width = rect.right - rect.left;
                let height = rect.bottom - rect.top;
                if width > 0 && height > 0 {
                    AlphaBlend(
                        dc, rect.left, rect.top, width, height, source, 0, 0, 1, 1, blend,
                    );
                }
            }
        }
        if !previous.is_null() {
            SelectObject(source, previous);
        }
        DeleteObject(pixel);
        DeleteDC(source);
    }

    fn display_rect(&self, word: &OcrWord, area: RECT) -> RECT {
        // 命中检测向下取整，这里对两端向上取整，保证共用边界的词框不重复着色。
        let map = |value: i32, start: i32, end: i32, size: i32| {
            let span = i64::from(end) - i64::from(start);
            let size = i64::from(size);
            (i64::from(start) + (i64::from(value) * span + size - 1) / size) as i32
        };
        RECT {
            left: map(word.left, area.left, area.right, self.original.0),
            top: map(word.top, area.top, area.bottom, self.original.1),
            right: map(word.right, area.left, area.right, self.original.0),
            bottom: map(word.bottom, area.top, area.bottom, self.original.1),
        }
    }
}

fn join_words(words: &[OcrWord]) -> String {
    let mut text = String::new();
    let mut previous_line = None;
    let english = |ch: char| ch.is_ascii_alphanumeric();
    for word in words {
        let part = word.text.trim();
        if let Some(line) = previous_line {
            if line != word.line {
                text.push_str("\r\n");
            } else if text.ends_with(english) && part.starts_with(english) {
                text.push(' ');
            }
        }
        text.push_str(part);
        previous_line = Some(word.line);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: RECT = RECT {
        left: 10,
        top: -5,
        right: 110,
        bottom: 45,
    };

    fn word(line: u32, left: i32, right: i32, text: &str) -> OcrWord {
        let top = 10 + line as i32 * 40;
        OcrWord {
            line,
            left,
            right,
            top,
            bottom: top + 20,
            text: text.into(),
        }
    }

    fn sample() -> Selection {
        let words = vec![
            word(0, 10, 50, "Hello"),
            word(0, 60, 110, "world"),
            word(1, 10, 30, "你"),
            word(1, 30, 50, "好"),
            word(1, 50, 70, "！"),
        ];
        Selection::new(words, (200, 100))
    }

    #[test]
    fn click_respects_offset_scale_and_exclusive_edges() {
        let mut selection = sample();
        assert!(selection.hit(POINT { x: 15, y: 0 }, AREA));
        assert!(!selection.hit(POINT { x: 35, y: 0 }, AREA));
        assert!(!selection.hit(POINT { x: 15, y: 10 }, AREA));
        assert!(selection.begin(POINT { x: 34, y: 9 }, AREA));
        assert_eq!(selection.selected().as_deref(), Some("Hello"));
    }

    #[test]
    fn fractional_zoom_keeps_highlight_and_hit_test_aligned() {
        let mut selection = sample();
        selection.begin(POINT { x: 15, y: 0 }, AREA);
        let zoomed = RECT {
            left: -20,
            top: 10,
            right: 250,
            bottom: 145,
        };
        let rect = selection.display_rect(&selection.words[0], zoomed);
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (-6, 24, 48, 51)
        );
        assert!(selection.hit(POINT { x: -6, y: 24 }, zoomed));
        assert!(!selection.hit(POINT { x: 48, y: 24 }, zoomed));
        selection.drag(POINT { x: 61, y: 24 }, zoomed);
        assert_eq!(selection.selected().as_deref(), Some("Hello world"));
    }

    #[test]
    fn reverse_drag_keeps_reading_order_and_original_anchor() {
        let mut selection = sample();
        assert!(selection.begin(POINT { x: 30, y: 25 }, AREA));
        selection.drag(POINT { x: 45, y: 5 }, AREA);
        assert_eq!(selection.selected().as_deref(), Some("world\r\n你好"));
        selection.drag(POINT { x: 40, y: 25 }, AREA);
        assert_eq!(selection.selected().as_deref(), Some("好！"));
    }

    #[test]
    fn dragging_outside_follows_the_line_or_document_edge() {
        let mut selection = sample();
        selection.begin(POINT { x: 45, y: 5 }, AREA);
        selection.drag(POINT { x: -100, y: 5 }, AREA);
        assert_eq!(selection.selected().as_deref(), Some("Hello world"));
        selection.drag(POINT { x: -100, y: 100 }, AREA);
        assert_eq!(selection.selected().as_deref(), Some("world\r\n你好！"));
        selection.drag(POINT { x: 200, y: -100 }, AREA);
        assert_eq!(selection.selected().as_deref(), Some("Hello world"));
    }

    #[test]
    fn blank_click_releases_mouse_for_moving_the_picture() {
        let mut selection = sample();
        selection.select_all();
        assert!(selection.has_selection());
        assert!(!selection.begin(POINT { x: 37, y: 5 }, AREA));
        selection.drag(POINT { x: 45, y: 5 }, AREA);
        assert!(!selection.has_selection());
        assert_eq!(selection.selected(), None);
    }

    #[test]
    fn clear_preserves_ocr_text_for_select_all() {
        let mut selection = sample();
        selection.begin(POINT { x: 30, y: 25 }, AREA);
        selection.clear();
        assert_eq!(selection.selected(), None);
        assert_eq!(selection.all_text(), "Hello world\r\n你好！");
        selection.select_all();
        assert_eq!(selection.selected(), Some(selection.all_text()));
    }

    #[test]
    fn empty_ocr_has_no_selection() {
        let mut selection = Selection::new(Vec::new(), (200, 100));
        selection.select_all();
        assert!(!selection.has_selection());
        assert_eq!(selection.selected(), None);
        assert_eq!(selection.all_text(), "");
    }
}
