use opaste::Limits;
use std::collections::HashSet;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

pub const MIB: u64 = 1024 * 1024;
const DEFAULT_EXCLUDED: &str = "KeePass.exe,KeePassXC.exe,1Password.exe,Bitwarden.exe";
const KEY_NAMES: [&str; 3] = ["history_key", "screenshot_key", "paste_key"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub limits: Limits,
    /// Alt 组合键依次对应历史、截图、贴图。
    pub keys: [u8; 3],
    pub excluded: Vec<String>,
    pub show_lens: bool,
    pub windows_only: bool,
    pub pin_ocr: bool,
    pub dark_mode: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            keys: *b"VSP",
            excluded: DEFAULT_EXCLUDED.split(',').map(String::from).collect(),
            show_lens: true,
            windows_only: false,
            pin_ocr: true,
            dark_mode: false,
        }
    }
}

impl Settings {
    // 仅替换配置值，保留原有注释；旧文件缺少的字段追加到末尾。
    fn render(&self, original: &str) -> String {
        let mut values = vec![
            ("text_days", self.limits.text_days.to_string()),
            ("image_days", self.limits.image_days.to_string()),
            ("file_days", self.limits.file_days.to_string()),
            ("per_kind", self.limits.per_kind.to_string()),
            ("total_mib", (self.limits.bytes / MIB).to_string()),
            ("excluded", self.excluded.join(",")),
            ("show_lens", self.show_lens.to_string()),
            ("windows_only", self.windows_only.to_string()),
            ("pin_ocr", self.pin_ocr.to_string()),
            ("dark_mode", self.dark_mode.to_string()),
        ];
        for (name, key) in KEY_NAMES.into_iter().zip(self.keys) {
            values.push((name, char::from(key).to_string()));
        }
        let mut output = String::new();
        if original.starts_with('\u{feff}') {
            output.push('\u{feff}');
        }
        for line in original.trim_start_matches('\u{feff}').lines() {
            if let Some((key, _)) = line.split_once('=') {
                if let Some(index) = values.iter().position(|(name, _)| *name == key.trim()) {
                    let (name, value) = values.remove(index);
                    output.push_str(&format!("{name}={value}\r\n"));
                    continue;
                }
            }
            output.push_str(line);
            output.push_str("\r\n");
        }
        for (name, value) in values {
            output.push_str(&format!("{name}={value}\r\n"));
        }
        output
    }

    pub fn save(&self, dir: &Path, previous: &Settings) -> Result<(), String> {
        let path = dir.join("settings.ini");
        let original = fs::read_to_string(&path).map_err(|e| format!("无法读取配置：{e}"))?;
        if parse(original.as_bytes())? != *previous {
            return Err("配置已在外部修改，请重启 OPaste 读取最新设置。".into());
        }
        let output = self.render(&original);
        if parse(output.as_bytes())? != *self {
            return Err("无法无损保存设置，请检查输入。".into());
        }
        save_file(&path, &output)
    }
}

pub fn load_arrow_size(dir: &Path) -> i32 {
    fs::read_to_string(dir.join("arrow-size.txt"))
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .filter(|size| (1..=50).contains(size))
        .unwrap_or(3)
}

pub fn save_arrow_size(dir: &Path, size: i32) -> Result<(), String> {
    if !(1..=50).contains(&size) {
        return Err("箭头粗细应为 1 至 50 像素".into());
    }
    save_file(&dir.join("arrow-size.txt"), &size.to_string())
}

pub fn load_line_size(dir: &Path) -> i32 {
    fs::read_to_string(dir.join("line-size.txt"))
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .filter(|size| (1..=50).contains(size))
        .unwrap_or(3)
}

pub fn save_line_size(dir: &Path, size: i32) -> Result<(), String> {
    if !(1..=50).contains(&size) {
        return Err("线宽应为 1 至 50 像素".into());
    }
    save_file(&dir.join("line-size.txt"), &size.to_string())
}

/// 与文字工具的中号一致：14 + 3 × 2。
pub const DEFAULT_TEXT_SIZE: i32 = 20;

pub fn load_text_size(dir: &Path) -> i32 {
    fs::read_to_string(dir.join("text-size.txt"))
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .filter(|size| (1..=400).contains(size))
        .unwrap_or(DEFAULT_TEXT_SIZE)
}

pub fn save_text_size(dir: &Path, size: i32) -> Result<(), String> {
    if !(1..=400).contains(&size) {
        return Err("字号应为 1 至 400 像素".into());
    }
    save_file(&dir.join("text-size.txt"), &size.to_string())
}

// 写完并同步临时文件再替换，磁盘满或写入中断时不截断原配置。
fn save_file(path: &Path, output: &str) -> Result<(), String> {
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let file = fs::File::create_new(&temp).map_err(|e| format!("无法创建临时配置：{e}"))?;
    let result = (|| -> std::io::Result<()> {
        let mut file = file;
        file.write_all(output.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(temp);
        return Err(format!("无法保存设置：{e}"));
    }
    Ok(())
}

pub fn load(dir: &Path) -> Result<Settings, String> {
    let path = dir.join("settings.ini");
    let contents = match fs::read(&path) {
        Ok(contents) => contents,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let template = Settings::default().render(
                "# OPaste 设置（UTF-8），保留天数、每类条数、总容量（MiB）设为 0 表示不限。\n\
                 # 快捷键：Alt + 单个英文字母，不可重复。排除程序只填 .exe 文件名，用英文逗号分隔。\n\
                 # 截图放大镜、仅定位窗口、贴图自动识别、黑夜模式：true 开启，false 关闭。\n"
            );
            fs::File::create_new(&path)
                .and_then(|mut file| file.write_all(template.as_bytes()))
                .map_err(|e| format!("无法创建 settings.ini：{e}"))?;
            template.into_bytes()
        }
        Err(e) => return Err(format!("无法读取 settings.ini：{e}")),
    };

    parse(&contents)
}

fn parse(contents: &[u8]) -> Result<Settings, String> {
    let mut config = Settings::default();
    let limits = &mut config.limits;
    let keys = &mut config.keys;
    let mut key_lines = [0; 3];
    let mut seen = HashSet::new();
    let contents = contents.strip_prefix(b"\xef\xbb\xbf").unwrap_or(contents);
    for (index, raw) in contents.split(|&byte| byte == b'\n').enumerate() {
        let number = index + 1;
        let error = |reason: &str| format!("settings.ini 第 {number} 行：{reason}");
        let line = std::str::from_utf8(raw)
            .map_err(|_| error("请使用 UTF-8 编码"))?
            .trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let (name, value) = line
            .split_once('=')
            .ok_or_else(|| error("应为 配置项=值"))?;
        let name = name.trim();
        let value = value.trim();
        if !seen.insert(name) {
            return Err(error("配置项重复"));
        }
        let count = || {
            value
                .parse::<u32>()
                .map_err(|_| error("应为 0 到 4294967295 之间的整数"))
        };
        let flag = || {
            value
                .parse::<bool>()
                .map_err(|_| error("开关应为 true 或 false"))
        };
        match name {
            "show_lens" => config.show_lens = flag()?,
            "windows_only" => config.windows_only = flag()?,
            "pin_ocr" => config.pin_ocr = flag()?,
            "dark_mode" => config.dark_mode = flag()?,
            "text_days" => limits.text_days = count()?,
            "image_days" => limits.image_days = count()?,
            "file_days" => limits.file_days = count()?,
            "per_kind" => limits.per_kind = count()?,
            "total_mib" => {
                let mib = value
                    .parse::<u64>()
                    .map_err(|_| error("总容量应为非负整数"))?;
                limits.bytes = mib
                    .checked_mul(MIB)
                    .ok_or_else(|| error("总容量超出范围"))?;
            }
            "excluded" => config.excluded = parse_excluded(value).map_err(error)?,
            _ => {
                let Some(slot) = KEY_NAMES.iter().position(|&key| key == name) else {
                    return Err(error("未知配置项"));
                };
                if value.len() != 1 || !value.as_bytes()[0].is_ascii_alphabetic() {
                    return Err(error("快捷键只能填写一个英文字母"));
                }
                keys[slot] = value.as_bytes()[0].to_ascii_uppercase();
                key_lines[slot] = number;
            }
        }
    }

    // 等所有覆盖项生效后再判断冲突，允许互换两个快捷键。
    for (a, b) in [(0, 1), (0, 2), (1, 2)] {
        if keys[a] == keys[b] {
            let number = key_lines[a].max(key_lines[b]);
            return Err(format!("settings.ini 第 {number} 行：快捷键冲突"));
        }
    }
    Ok(config)
}

pub fn parse_excluded(value: &str) -> Result<Vec<String>, &'static str> {
    let mut names = Vec::new();
    if value.is_empty() {
        return Ok(names);
    }
    for name in value.split(',').map(str::trim) {
        if name.len() <= 4
            || !name.to_ascii_lowercase().ends_with(".exe")
            || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
            || name.chars().any(char::is_control)
        {
            return Err("排除程序应为逗号分隔的 .exe 文件名，不含路径");
        }
        names.push(name.to_owned());
    }
    Ok(names)
}
