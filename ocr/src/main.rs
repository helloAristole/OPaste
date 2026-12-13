use std::io::{self, Read, Write};
use std::process::ExitCode;
use windows::Foundation::Rect;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

const MAX_PIXEL_BYTES: usize = 64 * 1024 * 1024;
const MAX_LAYOUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_WORDS: u32 = 65_536;
const MAX_WORD_BYTES: usize = 4096;

struct Frame {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

fn pixel_bytes(width: u32, height: u32) -> Result<usize, &'static str> {
    if width == 0 || height == 0 {
        return Err("图片宽高必须大于零");
    }
    // 先限制像素总数，再转换为本机长度，避免字节数乘法溢出。
    let count = u64::from(width) * u64::from(height);
    if count > (MAX_PIXEL_BYTES / 4) as u64 {
        return Err("图片像素数据超过 64 MiB");
    }
    Ok(count as usize * 4)
}

fn read_frame(mut input: impl Read) -> Result<Frame, &'static str> {
    let mut width = [0; 4];
    let mut height = [0; 4];
    input
        .read_exact(&mut width)
        .map_err(|_| "读取图片宽度失败")?;
    input
        .read_exact(&mut height)
        .map_err(|_| "读取图片高度失败")?;
    let width = u32::from_le_bytes(width);
    let height = u32::from_le_bytes(height);

    // 管道只传一帧，读满即返回，不能等待父进程关闭写端。
    let mut pixels = vec![0; pixel_bytes(width, height)?];
    input
        .read_exact(&mut pixels)
        .map_err(|_| "读取图片像素失败")?;
    Ok(Frame {
        width,
        height,
        pixels,
    })
}

fn create_engine() -> Result<OcrEngine, &'static str> {
    let languages = OcrEngine::AvailableRecognizerLanguages().map_err(|_| "系统 OCR 不可用")?;
    let count = languages.Size().map_err(|_| "读取 OCR 语言包失败")?;
    let mut english = None;

    // 简中引擎也能处理英文；没有简中时，使用已安装的任一英文地区版本。
    for index in 0..count {
        let language = languages.GetAt(index).map_err(|_| "读取 OCR 语言包失败")?;
        let tag = language.LanguageTag().map_err(|_| "读取 OCR 语言包失败")?;
        let tag = tag.to_string_lossy().to_ascii_lowercase();
        if tag.starts_with("zh-hans") || tag == "zh-cn" || tag == "zh-sg" {
            return OcrEngine::TryCreateFromLanguage(&language)
                .map_err(|_| "创建简中 OCR 引擎失败");
        }
        if tag == "en" || tag.starts_with("en-") {
            english = Some(language);
        }
    }
    let language = english.ok_or("缺少 OCR 语言包，请安装简体中文或英文文字识别功能")?;
    OcrEngine::TryCreateFromLanguage(&language).map_err(|_| "创建英文 OCR 引擎失败")
}

fn make_bitmap(frame: Frame) -> windows::core::Result<SoftwareBitmap> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(&frame.pixels)?;
    drop(frame.pixels);
    let buffer = writer.DetachBuffer()?;
    SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        frame.width as i32,
        frame.height as i32,
        BitmapAlphaMode::Ignore,
    )
}

fn append_line(text: &mut String, line: &str) {
    fn is_han(ch: char) -> bool {
        matches!(ch, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}')
    }

    // 简中引擎常把汉字逐个分词，只移除相邻汉字之间的单个空格。
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == ' ' && text.ends_with(is_han) && chars.peek().copied().is_some_and(is_han) {
            continue;
        }
        text.push(ch);
    }
}

fn encode_word(
    output: &mut Vec<u8>,
    line: u32,
    rect: Rect,
    text: &str,
    width: u32,
    height: u32,
) -> Result<(), &'static str> {
    // 原图未经缩放。向外取整，保留与词框相交的像素，右、下边界不含。
    let left = rect.X.floor();
    let top = rect.Y.floor();
    let right = (rect.X + rect.Width).ceil();
    let bottom = (rect.Y + rect.Height).ceil();
    if !(rect.Width > 0.0
        && rect.Height > 0.0
        && 0.0 <= left
        && left < right
        && right <= width as f32
        && 0.0 <= top
        && top < bottom
        && bottom <= height as f32)
    {
        return Err("识别词框超出图片范围");
    }
    if text.len() > MAX_WORD_BYTES || text.trim().is_empty() || text.contains(char::is_control) {
        return Err("识别词文本无效");
    }
    if output.len() + 24 + text.len() > MAX_LAYOUT_BYTES {
        return Err("识别结果过大");
    }
    for value in [
        line,
        left as u32,
        top as u32,
        right as u32,
        bottom as u32,
        text.len() as u32,
    ] {
        output.extend_from_slice(&value.to_le_bytes());
    }
    output.extend_from_slice(text.as_bytes());
    Ok(())
}

fn encode_layout(result: &OcrResult, width: u32, height: u32) -> Result<Vec<u8>, &'static str> {
    const READ_ERROR: &str = "读取识别词框失败";
    let lines = result.Lines().map_err(|_| READ_ERROR)?;
    let count = lines.Size().map_err(|_| READ_ERROR)?;
    if count > MAX_WORDS {
        return Err("识别行数过多");
    }
    // OPL1 + 小端词数，随后逐词写入行号、四边、UTF-8 字节数及正文。
    let mut output = b"OPL1\0\0\0\0".to_vec();
    let mut total = 0;
    let mut line = 0;
    for index in 0..count {
        let words = lines
            .GetAt(index)
            .and_then(|row| row.Words())
            .map_err(|_| READ_ERROR)?;
        let size = words.Size().map_err(|_| READ_ERROR)?;
        if size == 0 {
            continue;
        }
        if size > MAX_WORDS - total {
            return Err("识别词数过多");
        }
        // 保留引擎的阅读顺序，非空行从零连续编号。
        for position in 0..size {
            let word = words.GetAt(position).map_err(|_| READ_ERROR)?;
            let rect = word.BoundingRect().map_err(|_| READ_ERROR)?;
            let raw = word.Text().map_err(|_| READ_ERROR)?;
            let text = String::from_utf16(&raw).map_err(|_| "识别词文本无效")?;
            encode_word(&mut output, line, rect, &text, width, height)?;
        }
        total += size;
        line += 1;
    }
    output[4..8].copy_from_slice(&total.to_le_bytes());
    Ok(output)
}

fn recognize(frame: Frame, layout: bool) -> Result<Vec<u8>, &'static str> {
    let limit = OcrEngine::MaxImageDimension().map_err(|_| "系统 OCR 不可用")?;
    if frame.width > limit || frame.height > limit {
        return Err("图片边长超过系统 OCR 上限");
    }
    let engine = create_engine()?;
    let (width, height) = (frame.width, frame.height);
    let bitmap = make_bitmap(frame).map_err(|_| "创建 OCR 位图失败")?;
    let result = engine
        .RecognizeAsync(&bitmap)
        .and_then(|operation| operation.join())
        .map_err(|_| "文字识别失败")?;
    if layout {
        return encode_layout(&result, width, height);
    }

    let lines = result.Lines().map_err(|_| "读取识别结果失败")?;
    let count = lines.Size().map_err(|_| "读取识别结果失败")?;
    let mut text = String::new();
    for index in 0..count {
        let line = lines
            .GetAt(index)
            .and_then(|line| line.Text())
            .map_err(|_| "读取识别结果失败")?;
        if index > 0 {
            text.push('\n');
        }
        append_line(&mut text, &line.to_string_lossy());
    }
    Ok(text.into_bytes())
}

fn run(input: impl Read, mut output: impl Write, layout: bool) -> Result<(), &'static str> {
    let frame = read_frame(input)?;
    // 同一线程配对初始化与释放；识别返回后所有 WinRT 对象均已释放。
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|_| "初始化 WinRT 失败")?;
    let result = recognize(frame, layout);
    unsafe { RoUninitialize() };

    output.write_all(&result?).map_err(|_| "写入识别结果失败")?;
    output.flush().map_err(|_| "写入识别结果失败")
}

fn main() -> ExitCode {
    let layout = std::env::args_os().skip(1).any(|arg| arg == "--layout");
    match run(io::stdin().lock(), io::stdout().lock(), layout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let _ = writeln!(io::stderr().lock(), "{message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_outward_rounded_word_in_original_pixels() {
        let rect = Rect {
            X: 1.8,
            Y: 3.5,
            Width: 6.5,
            Height: 4.5,
        };
        let mut bytes = Vec::new();
        encode_word(&mut bytes, 2, rect, "词", 9, 8).unwrap();
        let mut expected = Vec::new();
        for value in [2u32, 1, 3, 9, 8, 3] {
            expected.extend_from_slice(&value.to_le_bytes());
        }
        expected.extend_from_slice("词".as_bytes());
        assert_eq!(bytes, expected);
    }

    #[test]
    fn refuses_invalid_system_word_data() {
        let rect = Rect {
            X: 0.0,
            Y: 0.0,
            Width: 10.0,
            Height: 10.0,
        };
        for invalid in [
            Rect {
                X: f32::NAN,
                ..rect
            },
            Rect { Y: -1.0, ..rect },
            Rect { Width: 0.0, ..rect },
            Rect {
                Width: 11.0,
                ..rect
            },
            Rect {
                Height: f32::INFINITY,
                ..rect
            },
            Rect {
                Height: -1.0,
                ..rect
            },
        ] {
            assert!(encode_word(&mut Vec::new(), 0, invalid, "x", 10, 10).is_err());
        }
        for text in ["", " ", "a\0b", "a\nb", &"a".repeat(4097)] {
            assert!(encode_word(&mut Vec::new(), 0, rect, text, 10, 10).is_err());
        }
    }

    #[test]
    #[ignore = "需要 Windows 简体中文或英文 OCR 语言包"]
    fn blank_image_writes_empty_layout_header() {
        let mut input = vec![128, 0, 0, 0, 64, 0, 0, 0];
        input.extend_from_slice(&[255; 128 * 64 * 4]);
        let mut output = Vec::new();
        run(&input[..], &mut output, true).unwrap();
        assert_eq!(output, b"OPL1\0\0\0\0");
    }

    #[test]
    fn joins_han_characters_without_merging_other_words() {
        let mut text = String::from("第一行\n");
        append_line(&mut text, "你 好 世 界 OPaste OCR 1 23 甲  乙");
        assert_eq!(text, "第一行\n你好世界 OPaste OCR 1 23 甲  乙");
    }

    #[test]
    fn invalid_input_writes_nothing() {
        let mut output = Vec::new();
        assert!(run(&[0; 8][..], &mut output, false).is_err());
        assert!(output.is_empty());
    }

    #[test]
    #[ignore = "需要 Windows 简体中文或英文 OCR 语言包"]
    fn blank_image_writes_no_text_or_newline() {
        let mut input = vec![128, 0, 0, 0, 64, 0, 0, 0];
        input.extend_from_slice(&[255; 128 * 64 * 4]);
        let mut output = Vec::new();
        run(&input[..], &mut output, false).unwrap();
        assert!(output.is_empty());
    }

    #[test]
    fn rejects_zero_dimensions() {
        assert!(pixel_bytes(0, 1).is_err());
        assert!(pixel_bytes(1, 0).is_err());
    }

    #[test]
    fn accepts_64_mib_but_not_one_more_pixel() {
        assert_eq!(pixel_bytes(4096, 4096), Ok(64 * 1024 * 1024));
        assert!(pixel_bytes(16_777_217, 1).is_err());
    }

    #[test]
    fn rejects_overflowing_dimensions() {
        assert!(pixel_bytes(u32::MAX, u32::MAX).is_err());
        assert!(pixel_bytes(1 << 31, 2).is_err());
    }

    #[test]
    fn rejects_truncated_header_and_pixels() {
        assert!(read_frame(&[0; 7][..]).is_err());
        let truncated = [1, 0, 0, 0, 1, 0, 0, 0, 10, 20, 30];
        assert!(read_frame(&truncated[..]).is_err());
    }

    #[test]
    fn reads_one_little_endian_frame_without_waiting_for_eof() {
        let bytes = [2, 0, 0, 0, 1, 0, 0, 0, 1, 2, 3, 255, 4, 5, 6, 255, 99];
        let mut input = &bytes[..];
        let frame = read_frame(&mut input).unwrap();
        assert_eq!((frame.width, frame.height), (2, 1));
        assert_eq!(frame.pixels, [1, 2, 3, 255, 4, 5, 6, 255]);
        assert_eq!(input, &[99]);
    }
}
