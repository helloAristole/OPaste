//! 写入线程在剪贴板关闭后调用。只返回可展示的文件名和独立的像素副本。
use opaste::{wide, Bitmap};
use std::hash::{BuildHasher, RandomState};
use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;
use std::ptr::null_mut;
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, PatBlt, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, WHITENESS,
};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, FILE_ATTRIBUTE_REPARSE_POINT};
use windows_sys::Win32::UI::Shell::ExtractIconExW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, DrawIconEx, PrivateExtractIconsW, DI_NORMAL, HICON,
};

const SIZE: i32 = 96;
const CAPACITY: usize = 16;

#[derive(Default)]
pub struct Icons {
    // 每个缓存独立加盐，既能区分不同目录的同名应用，也不保留完整路径。
    hasher: RandomState,
    entries: Vec<(u64, Option<Bitmap>)>,
}

impl Icons {
    pub fn lookup(&mut self, path: &str) -> (String, Option<&Bitmap>) {
        self.lookup_with(path, extract_icon)
    }

    fn lookup_with(
        &mut self,
        path: &str,
        load: impl FnOnce(&str) -> Option<Bitmap>,
    ) -> (String, Option<&Bitmap>) {
        let name = path.rsplit(['\\', '/', ':']).next().unwrap_or_default();
        if path.contains('\0')
            || !name
                .rsplit_once('.')
                .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case("exe"))
        {
            return (String::new(), None);
        }
        if name.eq_ignore_ascii_case("opaste.exe") || !drive_absolute(path) {
            return (name.to_owned(), None);
        }

        let key = self.hasher.hash_one(path);
        if let Some(index) = self.entries.iter().position(|entry| entry.0 == key) {
            return (name.to_owned(), self.entries[index].1.as_ref());
        }
        // 无图标或无法加载也要缓存，避免同一应用每次复制都发生磁盘访问。
        if self.entries.len() == CAPACITY {
            self.entries.remove(0);
        }
        self.entries.push((key, load(path)));
        (name.to_owned(), self.entries.last().unwrap().1.as_ref())
    }
}

fn drive_absolute(path: &str) -> bool {
    // 在调用任何文件系统 API 之前排除 UNC、设备命名空间和相对路径。
    let [drive, b':', b'\\' | b'/', ..] = path.as_bytes() else {
        return false;
    };
    if !drive.is_ascii_alphabetic() || path[3..].contains([':', '%']) {
        return false;
    }
    path[3..]
        .split(['\\', '/'])
        .all(|part| !part.is_empty() && !part.ends_with(['.', ' ']))
}

fn extract_icon(path: &str) -> Option<Bitmap> {
    const DRIVE_FIXED: u32 = 3;
    let root = [path.as_bytes()[0] as u16, b':' as u16, b'\\' as u16, 0];
    if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
        return None;
    }
    // 固定盘上的目录链接也可能指向共享路径；逐级检查，遇到重解析点就停止。
    let mut current = PathBuf::from(&path[..3]);
    for part in path[3..].split(['\\', '/']) {
        current.push(part);
        let metadata = std::fs::symlink_metadata(&current).ok()?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return None;
        }
    }

    let wide_path = wide(path);
    let mut icon = null_mut();
    unsafe {
        // 按显示尺寸的数倍提取，避免把 16 像素小图标放大后发虚。
        PrivateExtractIconsW(
            wide_path.as_ptr(),
            0,
            SIZE,
            SIZE,
            &mut icon,
            null_mut(),
            1,
            0,
        );
        if icon.is_null() {
            ExtractIconExW(wide_path.as_ptr(), 0, &mut icon, null_mut(), 1);
        }
    }
    if icon.is_null() {
        return None;
    }
    let result = draw_icon(icon);
    unsafe { DestroyIcon(icon) };
    result
}

fn draw_icon(icon: HICON) -> Option<Bitmap> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE,
            biHeight: -SIZE,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut result = None;
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() {
            return None;
        }
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if !bitmap.is_null()
            && !bits.is_null()
            && !SelectObject(dc, bitmap).is_null()
            && PatBlt(dc, 0, 0, SIZE, SIZE, WHITENESS) != 0
            && DrawIconEx(dc, 0, 0, icon, SIZE, SIZE, 0, null_mut(), DI_NORMAL) != 0
            && GdiFlush() != 0
        {
            // GDI 已经将透明部分合成到白底，第四字节不一定由 GDI 填写。
            let len = (SIZE * SIZE * 4) as usize;
            let mut pixels = std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec();
            for pixel in pixels.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
            result = Some(Bitmap {
                width: SIZE as u32,
                height: SIZE as u32,
                pixels,
            });
        }
        // 先释放临时 DC，解除选入关系后再删除位图。
        DeleteDC(dc);
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::CreateIcon;

    #[test]
    fn only_drive_absolute_executables_reach_the_loader() {
        let mut icons = Icons::default();
        assert_eq!(icons.lookup(""), (String::new(), None));
        assert_eq!(icons.lookup("opaste.exe"), ("opaste.exe".into(), None));
        for (path, name) in [
            (r"\\server\dir\Word.EXE", "Word.EXE"),
            ("//server/share/应用.exe", "应用.exe"),
            (r"\\?\UNC\host\share\a.exe", "a.exe"),
            (r"\\.\C:\temp\a.exe", "a.exe"),
            (r"relative\foo.exe", "foo.exe"),
            (r"C:foo.exe", "foo.exe"),
            (r"C:\..\foo.exe", "foo.exe"),
            (r"C:\tools\file.dll", ""),
            ("C:\\a\0b.exe", ""),
        ] {
            assert_eq!(
                icons.lookup_with(path, |_| panic!()),
                (name.to_owned(), None)
            );
        }
    }

    #[test]
    fn cache_separates_same_named_apps_and_evicts_old_failures() {
        let mut icons = Icons::default();
        let first = r"C:\one\应用.exe";
        let second = r"C:\two\应用.exe";
        assert_eq!(
            icons.lookup_with(first, |_| None),
            ("应用.exe".into(), None)
        );
        assert!(icons.lookup_with(first, |_| panic!()).1.is_none());
        let icon = Bitmap {
            width: 24,
            height: 24,
            pixels: vec![255; 24 * 24 * 4],
        };
        assert!(icons.lookup_with(second, |_| Some(icon)).1.is_some());
        assert!(icons.lookup_with(second, |_| panic!()).1.is_some());
        for id in 0..15 {
            icons.lookup_with(&format!(r"C:\{id}\app.exe"), |_| None);
        }
        assert_eq!(icons.entries.len(), 16);
        let mut reloaded = false;
        icons.lookup_with(first, |_| {
            reloaded = true;
            None
        });
        assert!(reloaded);
    }

    #[test]
    fn synthetic_icon_uses_opaque_white_background() {
        // 单色图标左半透明、右半黑色，不读取任何桌面或磁盘内容。
        let mask = [255u8, 0].repeat(16);
        let xor = [0u8; 32];
        let icon = unsafe { CreateIcon(null_mut(), 16, 16, 1, 1, mask.as_ptr(), xor.as_ptr()) };
        assert!(!icon.is_null());
        let result = draw_icon(icon);
        unsafe { DestroyIcon(icon) };
        let bitmap = result.unwrap();
        assert_eq!((bitmap.width, bitmap.height), (SIZE as u32, SIZE as u32));
        assert_eq!(bitmap.pixels.len(), (SIZE * SIZE * 4) as usize);
        assert!(bitmap.pixels.chunks_exact(4).all(|pixel| pixel[3] == 255));
        assert_eq!(&bitmap.pixels[..4], &[255, 255, 255, 255]);
        let right = ((SIZE - 1) * 4) as usize;
        assert_eq!(&bitmap.pixels[right..right + 4], &[0, 0, 0, 255]);
    }
}
