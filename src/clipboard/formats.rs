//! 只处理剪贴板声明的有效范围，不把分配器填充或结束符后的数据带入历史。
use opaste::{wide, Bitmap};

const MAX_TEXT: usize = 16 * 1024 * 1024;
const MAX_FILES: usize = 16_384;
const MAX_IMAGE: usize = 64 * 1024 * 1024;
const DROP_HEADER: usize = 20;
const DIB_HEADER: usize = 40;

pub(crate) fn encode_text(text: &str) -> Result<Vec<u8>, String> {
    if text.contains('\0') || text.len() > MAX_TEXT || text.encode_utf16().count() >= MAX_TEXT / 2 {
        return Err("文本过大或包含空字符".into());
    }
    Ok(wide(text).into_iter().flat_map(u16::to_le_bytes).collect())
}

fn read_wide(data: &[u8]) -> Result<(String, usize), String> {
    let mut units = Vec::new();
    for pair in data.chunks_exact(2) {
        let unit = u16::from_le_bytes([pair[0], pair[1]]);
        if unit == 0 {
            let text = String::from_utf16(&units).map_err(|_| "无效的 UTF-16")?;
            return Ok((text, (units.len() + 1) * 2));
        }
        units.push(unit);
    }
    Err("缺少 UTF-16 结束符".into())
}

pub(crate) fn decode_text(data: &[u8]) -> Result<String, String> {
    let (text, _) = read_wide(&data[..data.len().min(MAX_TEXT)])?;
    if text.len() > MAX_TEXT {
        return Err("文本过大".into());
    }
    Ok(text)
}

// 偏移按 UTF-8 字节计数。固定字段宽度，重建头部时不改变偏移。
pub(crate) fn html_format(fragment: &str) -> Result<Vec<u8>, String> {
    const PREFIX: &str = "<html><body><!--StartFragment-->";
    const SUFFIX: &str = "<!--EndFragment--></body></html>";
    let header = |start, end, first, last| {
        format!(
            "Version:1.0\r\nStartHTML:{start:010}\r\nEndHTML:{end:010}\r\n\
             StartFragment:{first:010}\r\nEndFragment:{last:010}\r\n"
        )
    };
    let start = header(0, 0, 0, 0).len();
    let first = start + PREFIX.len();
    let last = first + fragment.len();
    let end = last + SUFFIX.len();
    if fragment.is_empty() || fragment.contains('\0') || end >= MAX_TEXT {
        return Err("HTML 片段无效或过大".into());
    }
    let mut html = header(start, end, first, last);
    html.push_str(PREFIX);
    html.push_str(fragment);
    html.push_str(SUFFIX);
    html.push('\0');
    Ok(html.into_bytes())
}

pub(crate) fn normalize_html(data: &[u8], text: &str) -> Result<Vec<u8>, String> {
    const INVALID: &str = "HTML 剪贴板偏移无效";
    let bounded = &data[..data.len().min(MAX_TEXT)];
    let data = bounded.split(|&b| b == 0).next().unwrap_or_default();
    let mut start_html = None;
    let mut end_html = None;
    let mut first = None;
    let mut last = None;
    let mut selection_start = None;
    let mut selection_end = None;
    let mut header_len = 0;
    for line in data.split_inclusive(|&b| matches!(b, b'\r' | b'\n')) {
        if header_len + line.len() > start_html.or(first).unwrap_or(data.len()) {
            break;
        }
        header_len += line.len();
        let line = std::str::from_utf8(line).map_err(|_| INVALID)?;
        let Some((key, value)) = line.trim_end().split_once(':') else {
            continue;
        };
        let offset = || value.trim().parse::<usize>().map_err(|_| INVALID);
        match key {
            "StartHTML" if value.trim() != "-1" => start_html = Some(offset()?),
            "EndHTML" if value.trim() != "-1" => end_html = Some(offset()?),
            "StartFragment" => first = Some(offset()?),
            "EndFragment" => last = Some(offset()?),
            "StartSelection" => selection_start = Some(offset()?),
            "EndSelection" => selection_end = Some(offset()?),
            _ => {}
        }
    }
    let first = first.ok_or(INVALID)?;
    let last = last.ok_or(INVALID)?;
    let start = start_html.unwrap_or(header_len);
    let end = end_html.unwrap_or(data.len());
    if start < header_len || first < start || last > end || end > data.len() {
        return Err(INVALID.into());
    }
    // 不保留 SourceURL 或选区外的页面上下文，也不解析、渲染 HTML。
    let range = match (selection_start, selection_end) {
        (None, None) => first..last,
        (Some(a), Some(b)) if a >= first && b <= last => a..b,
        _ => return Err(INVALID.into()),
    };
    let fragment = std::str::from_utf8(data.get(range).ok_or(INVALID)?).map_err(|_| INVALID)?;
    let html = html_format(fragment)?;
    if text.len().saturating_add(html.len()) > MAX_TEXT {
        return Err("富文本过大".into());
    }
    Ok(html)
}

/// 能解析但没有实际格式时返回空，调用方按纯文本保存。
pub(crate) fn formatted_html(data: &[u8], text: &str) -> Result<Option<Vec<u8>>, String> {
    let html = normalize_html(data, text)?;
    if opaste::html_has_formatting(&html) {
        Ok(Some(html))
    } else {
        Ok(None)
    }
}

pub(crate) fn encode_files(paths: &[String]) -> Result<Vec<u8>, String> {
    if paths.is_empty() || paths.len() > MAX_FILES {
        return Err("文件列表为空或数量过多".into());
    }
    let mut data = vec![0; DROP_HEADER];
    data[..4].copy_from_slice(&(DROP_HEADER as u32).to_le_bytes());
    data[16..20].copy_from_slice(&1u32.to_le_bytes()); // DROPFILES.fWide
    let mut total = 0;
    for path in paths {
        total += path.len() + 1;
        if total > MAX_TEXT || path.is_empty() || path.contains(['\0', '\r', '\n']) {
            return Err("文件路径无效或过长".into());
        }
        if data.len() + (path.encode_utf16().count() + 2) * 2 > MAX_TEXT {
            return Err("文件列表过大".into());
        }
        data.extend(wide(path).into_iter().flat_map(u16::to_le_bytes));
    }
    data.extend_from_slice(&[0, 0]);
    Ok(data)
}

pub(crate) fn decode_files(data: &[u8]) -> Result<Vec<String>, String> {
    let data = &data[..data.len().min(MAX_TEXT)];
    if data.len() < DROP_HEADER || data[16..20] == [0; 4] {
        return Err("需要 Unicode DROPFILES".into());
    }
    let mut offset = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
    if offset < DROP_HEADER || offset >= data.len() || !offset.is_multiple_of(2) {
        return Err("文件列表偏移无效".into());
    }
    let mut paths = Vec::new();
    let mut total = 0;
    loop {
        let (path, used) = read_wide(&data[offset..])?;
        if path.is_empty() {
            if paths.is_empty() {
                return Err("文件列表为空".into());
            }
            return Ok(paths);
        }
        total += path.len() + 1;
        if total > MAX_TEXT || paths.len() >= MAX_FILES || path.contains(['\r', '\n']) {
            return Err("文件路径无效或数量过多".into());
        }
        paths.push(path);
        offset += used;
    }
}

pub(crate) fn pixel_bytes(width: u32, height: u32) -> Result<usize, String> {
    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        return Err("位图尺寸无效".into());
    }
    let size = width as usize * height as usize * 4;
    if size > MAX_IMAGE {
        return Err("位图超过 64 MiB".into());
    }
    Ok(size)
}

pub(crate) fn encode_dib(bitmap: &Bitmap) -> Result<Vec<u8>, String> {
    let size = pixel_bytes(bitmap.width, bitmap.height)?;
    if size != bitmap.pixels.len() {
        return Err("位图数据长度错误".into());
    }
    let mut data = Vec::with_capacity(DIB_HEADER + size);
    data.resize(DIB_HEADER, 0);
    data[..4].copy_from_slice(&(DIB_HEADER as u32).to_le_bytes());
    data[4..8].copy_from_slice(&bitmap.width.to_le_bytes());
    // 负高度表示第一行为图像顶部，和 Bitmap 的布局一致。
    data[8..12].copy_from_slice(&(-(bitmap.height as i32)).to_le_bytes());
    data[12..14].copy_from_slice(&1u16.to_le_bytes());
    data[14..16].copy_from_slice(&32u16.to_le_bytes());
    data[20..24].copy_from_slice(&(size as u32).to_le_bytes());
    data.extend_from_slice(&bitmap.pixels);
    for alpha in data[DIB_HEADER + 3..].iter_mut().step_by(4) {
        *alpha = 255;
    }
    Ok(data)
}

pub(crate) fn decode_dib(data: &[u8]) -> Result<Bitmap, String> {
    if data.len() < DIB_HEADER {
        return Err("位图头不完整".into());
    }
    let field = |i: usize| u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
    let header = field(0) as usize;
    let width = field(4);
    let signed_height = field(8) as i32;
    let height = signed_height.unsigned_abs();
    let size = pixel_bytes(width, height)?;
    let planes = u16::from_le_bytes([data[12], data[13]]);
    let bits = u16::from_le_bytes([data[14], data[15]]);
    if !matches!(header, 40 | 108 | 124) || planes != 1 || !matches!(bits, 24 | 32) {
        return Err("不支持的位图格式".into());
    }
    if field(32) != 0 {
        return Err("不支持带调色板的位图".into());
    }
    let offset = match field(16) {
        0 => header,
        // BI_BITFIELDS 的 RGB 掩码在信息头后，V4/V5 头则已包含它们。
        3 if bits == 32 && data.len() >= 52 => {
            if [field(40), field(44), field(48)] != [0xff0000, 0xff00, 0xff] {
                return Err("不支持的位图颜色掩码".into());
            }
            header.max(52)
        }
        _ => return Err("不支持的位图压缩格式".into()),
    };
    let channels = usize::from(bits / 8);
    let row_bytes = width as usize * channels;
    let stride = (row_bytes + 3) & !3;
    let end = offset + stride * height as usize;
    let rows = data.get(offset..end).ok_or("位图像素不完整")?;
    let mut pixels = Vec::with_capacity(size);
    for y in 0..height {
        let row = if signed_height < 0 { y } else { height - 1 - y };
        let start = row as usize * stride;
        for pixel in rows[start..start + row_bytes].chunks_exact(channels) {
            pixels.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
        }
    }
    Ok(Bitmap {
        width,
        height,
        pixels,
    })
}

pub(crate) fn encode_png(bitmap: &Bitmap) -> Result<Vec<u8>, String> {
    let size = pixel_bytes(bitmap.width, bitmap.height)?;
    if size != bitmap.pixels.len() {
        return Err("位图数据长度错误".into());
    }
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, bitmap.width, bitmap.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|_| "无法编码 PNG".to_string())?;
    let mut rgb = Vec::with_capacity(bitmap.width as usize * bitmap.height as usize * 3);
    for pixel in bitmap.pixels.chunks_exact(4) {
        rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
    }
    writer
        .write_image_data(&rgb)
        .map_err(|_| "无法编码 PNG".to_string())?;
    writer.finish().map_err(|_| "无法编码 PNG".to_string())?;
    Ok(bytes)
}

pub(crate) fn decode_png(data: &[u8]) -> Result<Bitmap, String> {
    if data.len() < 8 || !data.starts_with(b"\x89PNG\r\n\x1a\n") || data.len() > MAX_IMAGE {
        return Err("不是可用的 PNG".into());
    }
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(|_| "无法读取 PNG".to_string())?;
    let (color, bit_depth) = reader.output_color_type();
    if bit_depth != png::BitDepth::Eight {
        return Err("不支持的 PNG 位深".into());
    }
    let (width, height) = {
        let info = reader.info();
        (info.width, info.height)
    };
    let size = pixel_bytes(width, height)?;
    let buffer = reader
        .output_buffer_size()
        .ok_or("PNG 尺寸无效")?;
    let mut raw = vec![0; buffer];
    let frame = reader
        .next_frame(&mut raw)
        .map_err(|_| "PNG 数据不完整".to_string())?;
    let bytes = &raw[..frame.buffer_size()];
    let mut pixels = Vec::with_capacity(size);
    match color {
        png::ColorType::Rgb => {
            for rgb in bytes.chunks_exact(3) {
                pixels.extend_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
            }
        }
        png::ColorType::Rgba => {
            for pixel in bytes.chunks_exact(4) {
                pixels.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
            }
        }
        png::ColorType::Grayscale => {
            for gray in bytes {
                pixels.extend_from_slice(&[*gray, *gray, *gray, 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for pixel in bytes.chunks_exact(2) {
                pixels.extend_from_slice(&[pixel[0], pixel[0], pixel[0], 255]);
            }
        }
        _ => return Err("不支持的 PNG 颜色".into()),
    }
    if pixels.len() != size {
        return Err("PNG 数据不完整".into());
    }
    Ok(Bitmap {
        width,
        height,
        pixels,
    })
}

/// 截图工具经常同时放一张图和一个文件名。这种文字不是正文。
pub(crate) fn text_is_image_label(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() {
        return true;
    }
    if text.contains(['\n', '\r']) || text.chars().count() > 180 {
        return false;
    }
    let name = text.rsplit(['\\', '/']).next().unwrap_or(text);
    let lower = name.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".bmp", ".gif", ".webp", ".tif", ".tiff"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trip_keeps_the_pixel_and_a_filename_is_not_prose() {
        let bitmap = Bitmap {
            width: 1,
            height: 1,
            pixels: vec![10, 20, 30, 255],
        };
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
        encoder.set_color(png::ColorType::Rgb);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[30, 20, 10]).unwrap();
        writer.finish().unwrap();
        let decoded = decode_png(&bytes).unwrap();
        assert_eq!(decoded, bitmap);
        assert_eq!(decode_png(&encode_png(&bitmap).unwrap()).unwrap(), bitmap);
        assert!(text_is_image_label("截图.png"));
        assert!(text_is_image_label(""));
        assert!(!text_is_image_label("这是一段要保留的文字"));
    }
}
