use std::ptr::null_mut;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;

use super::editor::*;
use super::Output;

#[path = "marks.rs"]
mod marks;

struct Dib {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl Dib {
    fn new(width: i32, height: i32) -> Result<Self, String> {
        // 窗口鼠标消息的两个坐标都是有符号 16 位。
        if !(1..=32767).contains(&width)
            || !(1..=32767).contains(&height)
            || i64::from(width) * i64::from(height) * 4 > isize::MAX as i64
        {
            return Err("不支持此显示器尺寸".into());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return Err("无法创建截图内存 DC".into());
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                return Err("无法分配截图位图".into());
            }
            let previous = SelectObject(dc, bitmap);
            if previous.is_null() {
                DeleteObject(bitmap);
                DeleteDC(dc);
                return Err("无法选择截图位图".into());
            }
            Ok(Self {
                dc,
                bitmap,
                previous,
                bits: bits.cast(),
                width,
                height,
            })
        }
    }

    // 只在 GdiFlush 后读取；借用期间不向这张 DIB 画图。
    fn pixels(&self) -> &[u8] {
        let len = self.width as usize * self.height as usize * 4;
        unsafe { std::slice::from_raw_parts(self.bits, len) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

// 遮罩、标注和浮层各自改变裁剪区或画具，失败时也要恢复复用的 DC。
unsafe fn with_saved_dc(dc: HDC, draw: impl FnOnce() -> bool) -> bool {
    let saved = SaveDC(dc);
    if saved == 0 {
        return false;
    }
    let ok = draw();
    RestoreDC(dc, saved) != 0 && ok
}

/// 截图期间原图只读；每次重绘仅更新离屏缓冲的脏区。
pub(crate) struct Frame {
    image: Dib,
    thumbnail: Dib,
    buffer: Dib,
    /// 冻屏左上角在虚拟桌面上的坐标，放大镜用它显示屏幕坐标。
    pub origin: Point,
}

impl Frame {
    pub fn capture(origin: Point, width: i32, height: i32, weight: i32) -> Result<Self, String> {
        let image = Dib::new(width, height)?;
        unsafe {
            let desktop = GetDC(null_mut());
            if desktop.is_null() {
                return Err("无法获取桌面 DC".into());
            }
            let ok = BitBlt(
                image.dc,
                0,
                0,
                width,
                height,
                desktop,
                origin.x,
                origin.y,
                SRCCOPY | CAPTUREBLT,
            );
            ReleaseDC(null_mut(), desktop);
            if ok == 0 || GdiFlush() == 0 {
                return Err("无法捕获当前显示器".into());
            }
        }
        let mut frame = Self::new(image, weight)?;
        frame.origin = origin;
        Ok(frame)
    }

    pub(crate) fn from_bitmap(bitmap: &opaste::Bitmap) -> Result<Self, String> {
        let width = bitmap.width as i32;
        let height = bitmap.height as i32;
        if bitmap.pixels.len() != width as usize * height as usize * 4 {
            return Err("图片数据无效".into());
        }
        let image = Dib::new(width, height)?;
        unsafe {
            image
                .bits
                .copy_from_nonoverlapping(bitmap.pixels.as_ptr(), bitmap.pixels.len());
        }
        Self::new(image, 3)
    }

    pub(crate) fn view_bitmap(&self, src: RECT, width: i32, height: i32) -> Result<opaste::Bitmap, String> {
        let dest = Dib::new(width, height)?;
        unsafe {
            SetStretchBltMode(dest.dc, if width > src.right - src.left { COLORONCOLOR } else { HALFTONE });
            SetBrushOrgEx(dest.dc, 0, 0, null_mut());
            if StretchBlt(
                dest.dc,
                0,
                0,
                width,
                height,
                self.image.dc,
                src.left,
                src.top,
                (src.right - src.left).max(1),
                (src.bottom - src.top).max(1),
                SRCCOPY,
            ) == 0
                || GdiFlush() == 0
            {
                return Err("无法准备编辑画面".into());
            }
        }
        Ok(opaste::Bitmap {
            width: width as u32,
            height: height as u32,
            pixels: dest.pixels().to_vec(),
        })
    }

    #[cfg(test)]
    pub fn synthetic(width: i32, height: i32, pixels: &[u8]) -> Result<Self, String> {
        let image = Dib::new(width, height)?;
        assert_eq!(pixels.len(), width as usize * height as usize * 4);
        unsafe {
            image
                .bits
                .copy_from_nonoverlapping(pixels.as_ptr(), pixels.len());
        }
        Self::new(image, 3)
    }

    fn new(image: Dib, weight: i32) -> Result<Self, String> {
        let block = weight * 4;
        let w = (image.width + block - 1) / block;
        let h = (image.height + block - 1) / block;
        // 最后一行留一个纯黑像素，供选区外的半透明遮罩拉伸使用。
        let thumbnail = Dib::new(w, h + 1)?;
        unsafe {
            SetStretchBltMode(thumbnail.dc, HALFTONE);
            SetBrushOrgEx(thumbnail.dc, 0, 0, null_mut());
            if StretchBlt(
                thumbnail.dc,
                0,
                0,
                w,
                h,
                image.dc,
                0,
                0,
                image.width,
                image.height,
                SRCCOPY,
            ) == 0
                || PatBlt(thumbnail.dc, 0, h, 1, 1, BLACKNESS) == 0
                || GdiFlush() == 0
            {
                return Err("无法生成截图预览".into());
            }
        }
        let buffer = Dib::new(image.width, image.height)?;
        Ok(Self {
            image,
            thumbnail,
            buffer,
            origin: Point::new(0, 0),
        })
    }

    pub fn color(&self, point: Point) -> String {
        point.color(self.image.pixels(), self.image.width as usize)
    }

    pub fn channels(&self, point: Point) -> (u8, u8, u8) {
        point.channels(self.image.pixels(), self.image.width as usize)
    }

    pub fn color_ref(&self, point: Point) -> u32 {
        point.color_ref(self.image.pixels(), self.image.width as usize)
    }

    pub fn sample_color(&self, point: Point) -> Option<(String, u32)> {
        if point.x < 0 || point.y < 0 || point.x >= self.image.width || point.y >= self.image.height
        {
            return None;
        }
        Some((self.color(point), self.color_ref(point)))
    }

    /// 只复制选区像素给识别进程，不改冻屏原图。
    pub fn export(&self, area: Area) -> Result<opaste::Bitmap, String> {
        let area = Area::new(
            area.left.max(0),
            area.top.max(0),
            area.right.min(self.image.width),
            area.bottom.min(self.image.height),
        );
        if area.left >= area.right || area.top >= area.bottom {
            return Err("请先选择要识别的区域".into());
        }
        unsafe { GdiFlush() };
        area.crop(self.image.pixels(), self.image.width as usize)
    }

    /// 仅供放大镜读取冻屏原图，不能在此 DC 上绘制或释放它。
    pub fn source_dc(&self) -> HDC {
        self.image.dc
    }

    pub fn finish(self, editor: &Editor) -> Result<Option<Output>, String> {
        let action = match editor.result {
            Some(Action::Pick) => return Ok(Some(Output::Color(self.color(editor.cursor)))),
            Some(action @ (Action::Copy | Action::Stick | Action::Ocr)) => action,
            _ => return Ok(None),
        };
        let area = editor.selection().ok_or("尚未选择截图区域")?;
        // 马赛克和预览一样只采样冻屏原图，避免前面的标注污染色块。
        let dc = self.buffer.dc;
        unsafe {
            if BitBlt(
                dc,
                area.left,
                area.top,
                area.width(),
                area.height(),
                self.image.dc,
                area.left,
                area.top,
                SRCCOPY,
            ) == 0
                || !marks::draw(&self.buffer, area, editor, &self.image)
                || GdiFlush() == 0
            {
                return Err("无法导出截图标注".into());
            }
        }
        drop(self.image);
        drop(self.thumbnail);
        let bitmap = area.crop(self.buffer.pixels(), self.buffer.width as usize)?;
        Ok(Some(match action {
            Action::Stick => Output::Stick(bitmap, None),
            Action::Ocr => Output::Ocr(bitmap),
            _ => Output::Copy(bitmap),
        }))
    }

    /// 浮层也画到离屏缓冲；所有步骤成功后才向窗口提交一次。
    pub unsafe fn present(
        &self,
        target: HDC,
        dirty: RECT,
        editor: &Editor,
        overlays: impl FnOnce(HDC),
    ) -> bool {
        let x = dirty.left.max(0);
        let y = dirty.top.max(0);
        let right = dirty.right.min(self.image.width);
        let bottom = dirty.bottom.min(self.image.height);
        if x >= right || y >= bottom {
            return true;
        }
        let (w, h) = (right - x, bottom - y);
        let dc = self.buffer.dc;
        let composed = with_saved_dc(dc, || {
            if IntersectClipRect(dc, x, y, right, bottom) == RGN_ERROR
                || BitBlt(dc, x, y, w, h, self.image.dc, x, y, SRCCOPY) == 0
            {
                return false;
            }
            // 贴图编辑不画截图遮罩和选区，避免画面出现缺口。
            if editor.editing {
                if !marks::draw(&self.buffer, editor.screen, editor, &self.image) {
                    return false;
                }
            } else {
                let visible = editor.visible_area();
                if !self.shade(visible) {
                    return false;
                }
                if let Some(area) = visible {
                    if !marks::draw(&self.buffer, area, editor, &self.image) {
                        return false;
                    }
                }
            }
            overlays(dc);
            true
        });
        composed && BitBlt(target, x, y, w, h, dc, x, y, SRCCOPY) != 0
    }

    unsafe fn shade(&self, visible: Option<Area>) -> bool {
        let dc = self.buffer.dc;
        with_saved_dc(dc, || {
            if let Some(a) = visible {
                if ExcludeClipRect(dc, a.left, a.top, a.right, a.bottom) == RGN_ERROR {
                    return false;
                }
            }
            // 脏区完全在亮区内时无需混合；否则只混合剩余裁剪区。
            let mut bounds = RECT::default();
            match GetClipBox(dc, &mut bounds) {
                RGN_ERROR => return false,
                NULLREGION => return true,
                _ => {}
            }
            let shade = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 102,
                AlphaFormat: 0,
            };
            GdiAlphaBlend(
                dc,
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                self.thumbnail.dc,
                0,
                self.thumbnail.height - 1,
                1,
                1,
                shade,
            ) != 0
        })
    }

    #[cfg(test)]
    pub fn render_sample(&self, editor: &Editor, overlays: impl FnOnce(HDC)) -> opaste::Bitmap {
        let (width, height) = (self.image.width, self.image.height);
        let target = Dib::new(width, height).unwrap();
        let full = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        unsafe {
            assert!(self.present(target.dc, full, editor, overlays));
            assert_ne!(GdiFlush(), 0);
        }
        Area::new(0, 0, width, height)
            .crop(target.pixels(), width as usize)
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_edit_first_frame_shows_the_panned_image_without_a_mask() {
        let mut image = opaste::Bitmap {
            width: 80,
            height: 800,
            pixels: vec![0; 80 * 800 * 4],
        };
        for pixel in image.pixels[80 * 640 * 4..].chunks_exact_mut(4) {
            pixel.copy_from_slice(&[25, 70, 190, 255]);
        }
        let src = RECT { left: 0, top: 640, right: 80, bottom: 800 };
        let view = Frame::from_bitmap(&image).unwrap().view_bitmap(src, 40, 80).unwrap();
        let frame = Frame::from_bitmap(&view).unwrap();
        let mut editor = Editor::new(40, 80);
        editor.select_area(editor.screen);
        editor.editing = true;
        editor.tool = Tool::Arrow;
        let target = Dib::new(40, 80).unwrap();
        let dirty = RECT { left: 0, top: 0, right: 40, bottom: 80 };
        unsafe {
            assert!(frame.present(target.dc, dirty, &editor, |_| {}));
            assert_ne!(GdiFlush(), 0);
        }
        assert!(target.pixels().chunks_exact(4).all(|p| p[..3] == [25, 70, 190]));
    }

    #[test]
    fn only_the_completed_dirty_region_reaches_the_target() {
        let frame = Frame::synthetic(16, 12, &[255; 16 * 12 * 4]).unwrap();
        let target = Dib::new(16, 12).unwrap();
        let mut editor = Editor::new(16, 12);
        editor.select_area(Area::new(5, 3, 13, 10));
        editor.apply(Action::Tool(Tool::Pen));
        editor.begin(Point::new(7, 6));
        editor.end(Point::new(12, 6));
        let dirty = RECT {
            left: 2,
            top: 2,
            right: 10,
            bottom: 9,
        };
        let mut buffer = null_mut();
        unsafe {
            assert_ne!(PatBlt(target.dc, 0, 0, 16, 12, BLACKNESS), 0);
            assert!(frame.present(target.dc, dirty, &editor, |dc| {
                buffer = dc;
                assert_ne!(dc, target.dc);
                assert_ne!(dc, frame.source_dc());
                assert_eq!(GetPixel(dc, 8, 6), editor.color);
                assert_eq!(GetPixel(frame.source_dc(), 8, 6), 0xffffff);
                assert_eq!(GetPixel(dc, 10, 6), CLR_INVALID);
                assert_eq!(SetPixel(dc, 5, 4, 0x123456), 0x123456);
                assert_eq!(GetPixel(target.dc, 5, 4), 0);
                assert_eq!(GetPixel(target.dc, 8, 6), 0);
            }));
            assert_eq!(GetPixel(target.dc, 5, 4), 0x123456);
            assert_eq!(GetPixel(target.dc, 8, 6), editor.color);
            assert_eq!(GetPixel(target.dc, 10, 6), 0);
            editor.apply(Action::Tool(Tool::Picker));
            frame.render_sample(&editor, |dc| {
                assert_eq!(dc, buffer);
                assert_eq!(GetPixel(dc, 8, 6), editor.color);
                assert_ne!(GetPixel(dc, 0, 0), 0xffffff);
            });
        }
    }

    #[test]
    fn export_crops_only_the_selection() {
        let frame = Frame::synthetic(
            2,
            2,
            &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
        )
        .unwrap();
        let bitmap = frame.export(Area::new(1, 0, 2, 1)).unwrap();
        assert_eq!((bitmap.width, bitmap.height), (1, 1));
        assert_eq!(bitmap.pixels, [5, 6, 7, 255]);
    }

    #[test]
    fn hover_highlights_only_the_visible_area() {
        let frame = Frame::synthetic(8, 6, &[255; 8 * 6 * 4]).unwrap();
        let mut editor = Editor::new(8, 6);
        editor.hover = Some(Area::new(-2, 1, 5, 5));
        frame.render_sample(&editor, |dc| unsafe {
            assert_eq!(GetPixel(dc, 0, 1), 0xffffff);
            assert_eq!(GetPixel(dc, 4, 4), 0xffffff);
            let shaded = GetPixel(dc, 5, 4);
            assert!((152..=154).contains(&(shaded & 255)));
        });
    }

    #[test]
    fn tiled_repaints_match_a_full_frame_with_clipped_mosaic_and_pen() {
        let pixels = [0, 0, 0, 255, 255, 255, 255, 255].repeat(48 * 24 / 2);
        let frame = Frame::synthetic(48, 24, &pixels).unwrap();
        let mut editor = Editor::new(48, 24);
        editor.apply(Action::Full);
        editor.apply(Action::Tool(Tool::Mosaic));
        editor.begin(Point::new(1, 1));
        editor.end(Point::new(37, 20));
        editor.apply(Action::Tool(Tool::Pen));
        editor.apply(Action::Weight(1));
        editor.begin(Point::new(18, 7));
        editor.end(Point::new(18, 7));
        editor.select_area(Area::new(10, 4, 40, 22));
        let preview = frame.render_sample(&editor, |dc| unsafe {
            assert_eq!(GetPixel(dc, 18, 7), editor.color);
            assert_eq!(GetPixel(dc, 14, 8), GetPixel(dc, 15, 8));
            assert_eq!(GetPixel(dc, 8, 8), 0);
        });
        let target = Dib::new(48, 24).unwrap();
        unsafe {
            for left in (-3..48).step_by(9) {
                let dirty = RECT {
                    left,
                    top: 0,
                    right: left + 9,
                    bottom: 24,
                };
                assert!(frame.present(target.dc, dirty, &editor, |_| {}));
            }
            assert_ne!(GdiFlush(), 0);
        }
        assert_eq!(editor.screen.crop(target.pixels(), 48).unwrap(), preview);
    }

    #[test]
    fn moving_the_selection_keeps_marks_and_moving_a_mark_leaves_no_ghost() {
        let frame = Frame::synthetic(100, 80, &[255; 100 * 80 * 4]).unwrap();
        let mut editor = Editor::new(100, 80);
        editor.select_area(Area::new(10, 10, 80, 70));
        editor.apply(Action::Tool(Tool::Rectangle));
        editor.begin(Point::new(20, 20));
        editor.end(Point::new(60, 45));
        editor.apply(Action::Tool(Tool::Select));
        editor.begin(Point::new(40, 30));
        editor.drag(Point::new(45, 32));
        frame.render_sample(&editor, |dc| unsafe {
            assert_eq!(GetPixel(dc, 30, 20), editor.color);
        });
        editor.end(Point::new(45, 32));
        editor.apply(Action::Tool(Tool::Rectangle));
        editor.begin(Point::new(30, 20));
        editor.drag(Point::new(30, 30));
        frame.render_sample(&editor, |dc| unsafe {
            assert_eq!(GetPixel(dc, 30, 20), 0xffffff);
            assert_eq!(GetPixel(dc, 30, 30), editor.color);
        });
    }

    #[test]
    fn exported_marks_match_the_preview_without_overlays() {
        let frame = Frame::synthetic(144, 80, &[255; 144 * 80 * 4]).unwrap();
        let mut editor = Editor::new(144, 80);
        editor.apply(Action::Full);
        editor.apply(Action::Color(0x0000ff));
        editor.apply(Action::Weight(5));
        editor.apply(Action::Tool(Tool::Ellipse));
        editor.begin(Point::new(8, 8));
        editor.end(Point::new(48, 48));
        // 刚画完的椭圆仍被选中，点一下空白再换色，下一笔才用新颜色。
        editor.begin(Point::new(70, 8));
        editor.end(Point::new(70, 8));
        editor.apply(Action::Color(0xff0000));
        editor.apply(Action::Tool(Tool::Number));
        editor.begin(Point::new(78, 25));
        editor.end(Point::new(78, 25));
        editor.add_text(Point::new(8, 52), "截图 & A".into());
        editor.apply(Action::Tool(Tool::Arrow));
        editor.begin(Point::new(90, 64));
        editor.end(Point::new(135, 64));
        let preview = frame.render_sample(&editor, |dc| unsafe {
            assert_eq!(GetPixel(dc, 28, 9), 0x0000ff);
            assert_eq!(GetPixel(dc, 28, 28), 0xffffff);
            assert_eq!(GetPixel(dc, 68, 25), 0xff0000);
            assert_eq!(GetPixel(dc, 110, 64), 0xff0000);
            assert!((52..76).any(|y| (8..52).any(|x| GetPixel(dc, x, y) != 0xffffff)));
        });
        frame.render_sample(&editor, |dc| unsafe {
            PatBlt(dc, 0, 0, 144, 80, BLACKNESS);
        });
        editor.apply(Action::Copy);
        let Some(Output::Copy(bitmap)) = frame.finish(&editor).unwrap() else {
            panic!("应导出含标注的截图");
        };
        assert_eq!(bitmap, preview);
    }
}
