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

fn style_value(attrs: &str) -> Option<&str> {
    let rest = attrs.split("style=").nth(1)?.trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    rest[1..].split(quote).next()
}
