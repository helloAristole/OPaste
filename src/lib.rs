//! 各个原生窗口和历史库之间传递的内容。位图按行自上而下排列。
pub mod icon;

#[derive(Debug, PartialEq, Eq)]
pub enum Clip {
    Text(String),
    Rich { text: String, html: Vec<u8> },
    Files(Vec<String>),
    Image(Bitmap),
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    /// 32 位 BGRA，不透明。
    pub pixels: Vec<u8>,
}

impl Bitmap {
    /// 用周围像素平滑放大。比直接拉大像素块少颗粒，也比系统缩放少发糊。
    pub fn smooth_enlarge(&self, width: u32, height: u32) -> Self {
        if width == 0
            || height == 0
            || width < self.width
            || height < self.height
            || (width == self.width && height == self.height)
        {
            return self.clone();
        }
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        let x_scale = self.width as f64 / width as f64;
        let y_scale = self.height as f64 / height as f64;
        for y in 0..height {
            let src_y = (y as f64 + 0.5) * y_scale - 0.5;
            let y1 = src_y.floor();
            let fy = src_y - y1;
            for x in 0..width {
                let src_x = (x as f64 + 0.5) * x_scale - 0.5;
                let x1 = src_x.floor();
                let fx = src_x - x1;
                let offset = (y * width + x) as usize * 4;
                for channel in 0..3 {
                    let mut rows = [0.0; 4];
                    for row in 0..4 {
                        let sample_y = y1 as i32 + row as i32 - 1;
                        let mut samples = [0.0; 4];
                        for column in 0..4 {
                            let sample_x = x1 as i32 + column as i32 - 1;
                            samples[column] = self.sample(sample_x, sample_y, channel);
                        }
                        rows[row] = cubic(samples[0], samples[1], samples[2], samples[3], fx);
                    }
                    let value = cubic(rows[0], rows[1], rows[2], rows[3], fy);
                    pixels[offset + channel] = value.round().clamp(0.0, 255.0) as u8;
                }
                pixels[offset + 3] = 255;
            }
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    fn sample(&self, x: i32, y: i32, channel: usize) -> f64 {
        let x = x.clamp(0, self.width as i32 - 1) as u32;
        let y = y.clamp(0, self.height as i32 - 1) as u32;
        self.pixels[(y * self.width + x) as usize * 4 + channel] as f64
    }
}

fn cubic(p0: f64, p1: f64, p2: f64, p3: f64, t: f64) -> f64 {
    // -0.75 比常见的 -0.5 更利落，放大后的边缘不那么发糊。
    const A: f64 = -0.75;
    let t2 = t * t;
    let t3 = t2 * t;
    let w0 = A * (t3 - 2.0 * t2 + t);
    let w1 = (A + 2.0) * t3 - (A + 3.0) * t2 + 1.0;
    let w2 = -(A + 2.0) * t3 + (2.0 * A + 3.0) * t2 - A * t;
    let w3 = A * (-t3 + t2);
    w0 * p0 + w1 * p1 + w2 * p2 + w3 * p3
}

/// 坐标相对于送入识别的原图，右、下边界不包含在词框内。
#[derive(Debug, PartialEq, Eq)]
pub struct OcrWord {
    pub line: u32,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    Text,
    Images,
    Files,
    Favorites,
    Group(i64),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Summary {
    pub id: i64,
    pub label: String,
    pub kind: Filter,
    pub favorite: bool,
    pub pinned: bool,
    pub html: bool,
    pub time: String,
    pub source: String,
    pub icon: Option<Bitmap>,
    pub thumbnail: Option<Bitmap>,
    pub note: String,
    pub group_id: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub text_days: u32,
    pub image_days: u32,
    pub file_days: u32,
    pub per_kind: u32,
    pub bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            text_days: 180,
            image_days: 30,
            file_days: 30,
            per_kind: 0,
            bytes: 2 * 1024 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub page: u32,
    pub sidebar: u32,
    pub card: u32,
    pub ink: u32,
    pub icon: u32,
    pub meta: u32,
    pub muted: u32,
    pub blue: u32,
    pub blue_down: u32,
    pub gold: u32,
    pub line: u32,
    pub wash: u32,
    pub hover: u32,
    pub selected: u32,
    pub tooltip: u32,
    pub on_tooltip: u32,
}

pub const LIGHT: Palette = Palette {
    page: 0xf3f5f8,
    sidebar: 0xf7f8fa,
    card: 0xffffff,
    ink: 0x1c2430,
    icon: 0x5c6b80,
    meta: 0x8b98a8,
    muted: 0x6d7c90,
    blue: 0x2f6fed,
    blue_down: 0x245fd4,
    gold: 0xe39b16,
    line: 0xe6ebf2,
    wash: 0xeef3ff,
    hover: 0xf3f5f8,
    selected: 0xeef3ff,
    tooltip: 0x1c2430,
    on_tooltip: 0xffffff,
};

const DARK: Palette = Palette {
    page: 0x1b1f26,
    sidebar: 0x15181e,
    card: 0x242933,
    ink: 0xe8eef6,
    icon: 0xb7c2d0,
    meta: 0x93a0b0,
    muted: 0x8b98a8,
    blue: 0x7aabff,
    blue_down: 0x5b92f5,
    gold: 0xf0b429,
    line: 0x3a4352,
    wash: 0x243044,
    hover: 0x2e3642,
    selected: 0x243044,
    tooltip: 0x11141a,
    on_tooltip: 0xf4f7fb,
};

pub fn set_dark_mode(enabled: bool) {
    DARK_MODE.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

pub fn palette() -> Palette {
    if DARK_MODE.load(std::sync::atomic::Ordering::Relaxed) {
        DARK
    } else {
        LIGHT
    }
}

pub fn colorref(rgb: u32) -> u32 {
    ((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff)
}

static DARK_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// 只有图片、表格、列表，或同一段里同时有强调和普通文字时才算富文本。
/// 链接、代码、整段加粗，以及浏览器或编辑器套上的样式外壳，都按纯文本显示。
pub fn html_has_formatting(html: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(html) else {
        return true;
    };
    let Some(start) = text.find("<!--StartFragment-->") else {
        return true;
    };
    let rest = &text[start + "<!--StartFragment-->".len()..];
    let Some(end) = rest.find("<!--EndFragment-->") else {
        return true;
    };
    fragment_has_formatting(&rest[..end])
}

fn fragment_has_formatting(fragment: &str) -> bool {
    let mut emphasis_stack = vec![false];
    let mut saw_plain = false;
    let mut saw_emphasis = false;
    let mut rest = fragment;
    while let Some(at) = rest.find('<') {
        note_text(
            &rest[..at],
            emphasis_stack.last().copied().unwrap_or(false),
            &mut saw_plain,
            &mut saw_emphasis,
        );
        rest = &rest[at + 1..];
        if rest.starts_with("!--") {
            let Some(close) = rest.find("-->") else {
                return true;
            };
            rest = &rest[close + 3..];
            continue;
        }
        let Some(end) = rest.find('>') else {
            return true;
        };
        let raw = rest[..end].trim();
        rest = &rest[end + 1..];
        let self_closing = raw.ends_with('/');
        let tag = raw.strip_suffix('/').unwrap_or(raw).trim();
        let name_token = tag.split_whitespace().next().unwrap_or("");
        let closing = name_token.starts_with('/');
        let name = name_token.trim_start_matches('/').to_ascii_lowercase();
        let attrs = tag[name_token.len()..].trim();
        if matches!(
            name.as_str(),
            "img" | "picture" | "video" | "audio" | "table" | "ul" | "ol" | "iframe" | "object"
        ) {
            return true;
        }
        if name == "style" || name == "script" {
            if !closing && !self_closing {
                let end_tag = format!("</{name}");
                let Some(pos) = rest.to_ascii_lowercase().find(&end_tag) else {
                    break;
                };
                rest = &rest[pos..];
            }
            continue;
        }
        if closing {
            if emphasis_stack.len() > 1 {
                emphasis_stack.pop();
            }
            continue;
        }
        if self_closing
            || matches!(
                name.as_str(),
                "br" | "hr" | "meta" | "link" | "wbr" | "source" | "col" | "input"
            )
        {
            continue;
        }
        let emphasized = emphasis_stack.last().copied().unwrap_or(false)
            || matches!(
                name.as_str(),
                "b" | "strong" | "i" | "em" | "u" | "s" | "strike" | "del" | "ins" | "mark"
            )
            || emphasis(attrs);
        emphasis_stack.push(emphasized);
    }
    note_text(
        rest,
        emphasis_stack.last().copied().unwrap_or(false),
        &mut saw_plain,
        &mut saw_emphasis,
    );
    saw_plain && saw_emphasis
}

fn note_text(text: &str, emphasized: bool, saw_plain: &mut bool, saw_emphasis: &mut bool) {
    if !visible_text(text) {
        return;
    }
    if emphasized {
        *saw_emphasis = true;
    } else {
        *saw_plain = true;
    }
}

fn visible_text(text: &str) -> bool {
    text.replace("&nbsp;", " ")
        .replace("&#160;", " ")
        .replace("&#xa0;", " ")
        .chars()
        .any(|ch| !ch.is_whitespace())
}

fn emphasis(attrs: &str) -> bool {
    let lower = attrs.to_ascii_lowercase();
    let Some(value) = style_value(&lower) else {
        return false;
    };
    for declaration in value.split(';') {
        let Some((key, raw)) = declaration.split_once(':') else {
            continue;
        };
        let value = raw.trim();
        match key.trim() {
            "font-weight" => {
                if value == "bold"
                    || value == "bolder"
                    || value.parse::<u16>().is_ok_and(|weight| weight >= 600)
                {
                    return true;
                }
            }
            "font-style" if value == "italic" || value.starts_with("oblique") => return true,
            "text-decoration" | "text-decoration-line"
                if value.contains("underline") || value.contains("line-through") =>
            {
                return true
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::Bitmap;

    #[test]
    fn enlarge_blends_neighbors_instead_of_repeating_pixels() {
        let source = Bitmap {
            width: 2,
            height: 1,
            pixels: vec![0, 0, 0, 255, 255, 255, 255, 255],
        };
        let scaled = source.smooth_enlarge(4, 1);
        assert_eq!((scaled.width, scaled.height), (4, 1));
        let second = scaled.pixels[4];
        let third = scaled.pixels[8];
        assert!(second > 0 && second < 255);
        assert!(third > 0 && third < 255);
        assert!(second < third);
    }
}

fn style_value(attrs: &str) -> Option<&str> {
    let rest = attrs.split("style=").nth(1)?.trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    rest[1..].split(quote).next()
}
