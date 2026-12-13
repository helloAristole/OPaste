use std::ffi::OsString;
use std::fs;
use std::io::{BufWriter, Write};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use opaste::{wide, Bitmap};
use windows_sys::Win32::UI::Controls::Dialogs::*;

pub(crate) fn save(image: Bitmap) -> Result<(), String> {
    save_as(&image)
}

pub(crate) fn save_as(image: &Bitmap) -> Result<(), String> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut name = wide(&format!("OPaste-{timestamp}.png"));
    name.resize(32_768, 0);
    let filter = wide("PNG 图片 (*.png)\0*.png\0");
    let extension = wide("png");
    let title = wide("保存截图");
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        lpstrTitle: title.as_ptr(),
        lpstrFilter: filter.as_ptr(),
        nFilterIndex: 1,
        lpstrDefExt: extension.as_ptr(),
        lpstrFile: name.as_mut_ptr(),
        nMaxFile: name.len() as u32,
        Flags: OFN_EXPLORER
            | OFN_HIDEREADONLY
            | OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | OFN_OVERWRITEPROMPT
            | OFN_NOTESTFILECREATE,
        ..Default::default()
    };
    if unsafe { GetSaveFileNameW(&mut dialog) } == 0 {
        let code = unsafe { CommDlgExtendedError() };
        if code == 0 {
            return Ok(());
        }
        return Err(format!("无法打开截图保存对话框（错误码：{code:#x}）"));
    }
    let end = name
        .iter()
        .position(|&c| c == 0)
        .ok_or("截图保存路径过长")?;
    let path = PathBuf::from(OsString::from_wide(&name[..end]));
    save_to(&path, image)
}

fn save_to(path: &Path, image: &Bitmap) -> Result<(), String> {
    // 只写入对话框已确认的路径，避免改后缀后覆盖未经确认的文件。
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        return Err("请使用 .png 文件扩展名".into());
    }
    let size = (image.width as usize)
        .checked_mul(image.height as usize)
        .and_then(|pixels| pixels.checked_mul(4));
    if image.pixels.is_empty() || size != Some(image.pixels.len()) {
        return Err("截图尺寸与像素数据不匹配".into());
    }

    // 同目录独占创建临时文件，完整写入并关闭后再替换，失败时不动原文件。
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = path.with_file_name(format!(".opaste-{}-{stamp}.tmp", std::process::id()));
    let file = fs::File::create_new(&temp).map_err(|e| format!("无法创建截图临时文件：{e}"))?;
    let result = encode_png(BufWriter::new(&file), image)
        .map_err(|e| format!("写入 PNG 失败：{e}"))
        .and_then(|()| {
            file.sync_all()
                .map_err(|e| format!("同步截图文件失败：{e}"))
        });
    drop(file);
    let result =
        result.and_then(|()| fs::rename(&temp, path).map_err(|e| format!("保存截图失败：{e}")));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn encode_png(output: impl Write, image: &Bitmap) -> Result<(), png::EncodingError> {
    let mut encoder = png::Encoder::new(output, image.width, image.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header()?;
    let mut stream = writer.stream_writer()?;
    let mut rgb = Vec::with_capacity(image.width as usize * 3);
    for row in image.pixels.chunks_exact(image.width as usize * 4) {
        rgb.clear();
        for pixel in row.chunks_exact(4) {
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
        stream.write_all(&rgb)?;
    }
    stream.finish()?;
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn saves_rgb_rows_in_screen_order() {
        let _: fn(Bitmap) -> Result<(), String> = save;
        let image = Bitmap {
            width: 2,
            height: 2,
            pixels: vec![3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255],
        };
        let mut bytes = Vec::new();
        encode_png(&mut bytes, &image).unwrap();

        let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
        assert_eq!(
            reader.output_color_type(),
            (png::ColorType::Rgb, png::BitDepth::Eight)
        );
        assert_eq!(
            reader.next_row().unwrap().unwrap().data(),
            &[1, 2, 3, 4, 5, 6]
        );
        assert_eq!(
            reader.next_row().unwrap().unwrap().data(),
            &[7, 8, 9, 10, 11, 12]
        );
        reader.finish().unwrap();
    }

    #[test]
    fn failed_save_keeps_original_and_removes_temporary_file() {
        let dir = std::env::temp_dir().join(format!(
            "opaste-save-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("截图.PNG");
        fs::write(&path, b"original").unwrap();
        let mut image = Bitmap {
            width: 1,
            height: 1,
            pixels: vec![3, 2, 1],
        };
        assert!(save_to(&path, &image).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");

        // 禁止共享删除，模拟编码成功但无法替换目标文件。
        image.pixels.push(255);
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(save_to(&path, &image).is_err());
        drop(lock);
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        save_to(&path, &image).unwrap();
        assert!(fs::read(&path).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
