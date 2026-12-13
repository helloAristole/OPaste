//! 各个原生窗口和历史库之间传递的内容。位图按行自上而下排列。
pub mod icon;

#[derive(Debug, PartialEq, Eq)]
pub enum Clip {
    Text(String),
    Rich { text: String, html: Vec<u8> },
    Files(Vec<String>),
    Image(Bitmap),
}

#[derive(Debug, PartialEq, Eq)]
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
