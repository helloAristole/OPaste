//! 每个贴图独占窗口状态，复用调用线程的消息循环。
#[path = "pin/actions.rs"]
mod actions;
#[path = "pin/glow.rs"]
mod glow;
#[path = "pin/note.rs"]
mod note;
#[path = "pin/selection.rs"]
pub(crate) mod selection;

use actions::Intent;
pub(crate) use actions::{next_request, Request, Target};
use note::Note;
use opaste::{wide, Bitmap, Clip};
use selection::Selection;
use std::cell::{Cell, RefCell};
use std::io::{Cursor, Write};
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{Builder, JoinHandle};
use windows_sys::core::w;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*};

type Size = (i32, i32);
const STYLE: u32 = WS_POPUP | WS_CLIPCHILDREN;
const EX_STYLE: u32 = WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
const RESAMPLE: usize = 1;
const DETECT: usize = 2;
const ZOOM_BADGE: usize = 3;

#[cfg(test)]
#[path = "pin/tests.rs"]
mod tests;

struct Pin {
    hwnd: Cell<HWND>,
    glow: glow::Glow,
    content: Content,
    zoom: Cell<f64>,
    opacity: Cell<i32>,
    zoom_until: Cell<Option<std::time::Instant>>,
    selecting: Cell<bool>,
    panning: Cell<bool>,
    /// 拖动开始时的客户区坐标和当时的平移量。
    pan_anchor: Cell<(i32, i32, i32, i32)>,
    closed: Cell<bool>,
}

enum Content {
    Picture(Picture),
    Note(Note),
}

/// 在有消息循环的 UI 线程调用。创建成功后立即返回，不接管主程序的退出流程。
pub fn show(clip: Clip, auto_ocr: bool) -> Result<(), String> {
    show_at(clip, None, auto_ocr).map(|_| ())
}

pub fn show_at(clip: Clip, anchor: Option<POINT>, auto_ocr: bool) -> Result<HWND, String> {
    let pin = create_hidden(clip, anchor, auto_ocr)?;
    let hwnd = pin.hwnd.get();
    unsafe {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        // 在撤下截图浮层前完成首帧，避免短暂露出桌面或白色底板。
        if RedrawWindow(
            hwnd,
            null(),
            null_mut(),
            RDW_INVALIDATE | RDW_UPDATENOW | RDW_NOERASE | RDW_ALLCHILDREN,
        ) == 0
            || pin.closed.get()
        {
            if !pin.closed.get() {
                DestroyWindow(hwnd);
            }
            return Err("贴图首帧绘制失败".into());
        }
        if matches!(pin.content, Content::Picture(_)) {
            pin.glow.attach(hwnd);
            pin.glow.sync(hwnd, pin.opacity.get(), glow_edge(&pin));
            if auto_ocr {
                SetTimer(hwnd, DETECT, 70, None);
            }
        }
    }
    Ok(hwnd)
}

/// 截图浮层关闭时会把原来的剪贴板面板重新激活，贴图需要再回到它前面。
pub fn raise(hwnd: HWND) {
    unsafe {
        if hwnd.is_null() || IsWindow(hwnd) == 0 {
            return;
        }
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

fn create_hidden(clip: Clip, anchor: Option<POINT>, auto_ocr: bool) -> Result<Rc<Pin>, String> {
    let content = match clip {
        Clip::Image(image) => {
            let len = (image.width as usize)
                .checked_mul(image.height as usize)
                .and_then(|n| n.checked_mul(4));
            if image.width == 0
                || image.height == 0
                || image.width > i32::MAX as u32
                || image.height > i32::MAX as u32
                || len != Some(image.pixels.len())
            {
                return Err("贴图尺寸或像素数据无效".into());
            }
            Content::Picture(Picture {
                original: (image.width as i32, image.height as i32),
                display: RefCell::new(Arc::new(image)),
                enlarged: RefCell::new(None),
                pan: Cell::new((0, 0)),
                source: RefCell::new(None),
                task: RefCell::new(None),
                cancel: Arc::new(AtomicBool::new(false)),
                selection: RefCell::new(None),
                selectable: Cell::new(auto_ocr),
                detecting: Cell::new(false),
                intent: Cell::new(Intent::Detect),
            })
        }
        Clip::Text(text) | Clip::Rich { text, .. } => Content::Note(Note::new(text)),
        Clip::Files(paths) => Content::Note(Note::new(paths.join("\r\n"))),
    };
    let pin = Rc::new(Pin {
        hwnd: Cell::new(null_mut()),
        glow: glow::Glow::default(),
        content,
        zoom: Cell::new(1.0),
        opacity: Cell::new(100),
        zoom_until: Cell::new(None),
        selecting: Cell::new(false),
        panning: Cell::new(false),
        pan_anchor: Cell::new((0, 0, 0, 0)),
        closed: Cell::new(false),
    });

    unsafe {
        let class = WNDCLASSW {
            style: CS_DBLCLKS | CS_DROPSHADOW,
            hInstance: GetModuleHandleW(null()),
            lpszClassName: w!("OPaste.Pin"),
            lpfnWndProc: Some(window_proc),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!(
                "注册贴图窗口失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        let mut point = anchor.unwrap_or_default();
        if anchor.is_none() {
            GetCursorPos(&mut point);
        }
        // 先在目标屏幕创建隐藏窗口，取得实际 DPI 后再计算位置。
        let hwnd = CreateWindowExW(
            EX_STYLE,
            class.lpszClassName,
            w!("OPaste"),
            STYLE,
            point.x,
            point.y,
            1,
            1,
            null_mut(),
            null_mut(),
            class.hInstance,
            null(),
        );
        if hwnd.is_null() {
            return Err(format!(
                "创建贴图窗口失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        // 创建失败时不转交所有权。窗口持有的一份引用只在 WM_NCDESTROY 释放。
        let raw = Rc::into_raw(pin.clone());
        SetLastError(0);
        if SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize) == 0 && GetLastError() != 0 {
            drop(Rc::from_raw(raw));
            DestroyWindow(hwnd);
            return Err("初始化贴图窗口失败".into());
        }
        pin.hwnd.set(hwnd);
        let disabled = 1i32;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            std::ptr::from_ref(&disabled).cast(),
            size_of::<i32>() as u32,
        );
        if let Content::Note(note) = &pin.content {
            if let Err(error) = note.attach(hwnd) {
                DestroyWindow(hwnd);
                return Err(error);
            }
        }
        if !layout(hwnd, &pin, None, anchor.is_none()) || pin.closed.get() {
            if !pin.closed.get() {
                DestroyWindow(hwnd);
            }
            return Err("无法定位贴图窗口".into());
        }
    }
    Ok(pin)
}

pub(super) fn scaled_extent((w, h): Size, zoom: f64) -> Size {
    let scaled = |n: i32| ((n as f64) * zoom.max(0.0)).round().max(1.0) as i32;
    (scaled(w), scaled(h))
}

pub(super) fn clamp_pan(pan: (i32, i32), scaled: Size, window: Size) -> (i32, i32) {
    (
        pan.0.clamp(0, (scaled.0 - window.0).max(0)),
        pan.1.clamp(0, (scaled.1 - window.1).max(0)),
    )
}

pub(super) fn zoom_size((w, h): Size, zoom: f64, limit: Size) -> Size {
    let scale = zoom
        .min(limit.0 as f64 / w as f64)
        .min(limit.1 as f64 / h as f64);
    let scaled = |n| ((n as f64 * scale).round() as i32).max(1);
    (scaled(w), scaled(h))
}

pub(super) fn place(point: POINT, size: Size, work: RECT) -> RECT {
    let w = size.0.min(work.right - work.left);
    let h = size.1.min(work.bottom - work.top);
    let left = point.x.clamp(work.left, work.right - w);
    let top = point.y.clamp(work.top, work.bottom - h);
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

unsafe fn layout(hwnd: HWND, pin: &Pin, suggested: Option<RECT>, initial: bool) -> bool {
    let mut current = RECT::default();
    if GetWindowRect(hwnd, &mut current) == 0 {
        return false;
    }
    let anchor = suggested.unwrap_or(current);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(
        MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST),
        &mut info,
    ) == 0
    {
        return false;
    }
    let work = info.rcWork;
    let dpi = GetDpiForWindow(hwnd).max(1);
    let dp = |n: i32| n * dpi as i32 / 96;
    let limit = (
        (work.right - work.left).max(1),
        (work.bottom - work.top).max(1),
    );
    let size = match &pin.content {
        Content::Picture(picture) => {
            let (w, h) = picture.original;
            let fit = (limit.0 as f64 / w as f64)
                .min(limit.1 as f64 / h as f64)
                .min(1.0);
            if initial {
                pin.zoom.set((fit * 0.65).clamp(0.1, 1.0));
                picture.pan.set((0, 0));
            }
            // 窗口停在工作区内，放大超过屏幕后在窗口里平移，不再把整张长图压进屏幕。
            let zoom = pin.zoom.get().clamp(0.1, 8.0);
            pin.zoom.set(zoom);
            let scaled = scaled_extent(picture.original, zoom);
            let size = (scaled.0.min(limit.0), scaled.1.min(limit.1));
            picture
                .pan
                .set(clamp_pan(picture.pan.get(), scaled, size));
            // 滚轮过程中只拉伸现有画面。松手后再重采样，避免窗口先变、图片后补。
            if initial {
                let target = zoom_size(picture.original, zoom, picture.original);
                if target != picture.display_size() || picture.task.borrow().is_some() {
                    SetTimer(hwnd, RESAMPLE, 100, None);
                }
            }
            size
        }
        Content::Note(_) => {
            pin.zoom.set(pin.zoom.get().clamp(0.5, 3.0));
            (dp(420), dp(280))
        }
    };
    let mut point = POINT {
        x: anchor.left,
        y: anchor.top,
    };
    if initial {
        point.x -= size.0 / 2;
        point.y -= size.1 / 2;
    } else if suggested.is_none()
        && current.right - current.left > 1
        && current.bottom - current.top > 1
    {
        // 缩放围绕鼠标位置，避免滚几格后贴图跑到指针外面。
        let mut cursor = POINT::default();
        if GetCursorPos(&mut cursor) != 0 && PtInRect(&current, cursor) != 0 {
            point.x = cursor.x
                - ((cursor.x - current.left) as f64 * size.0 as f64
                    / (current.right - current.left) as f64)
                    .round() as i32;
            point.y = cursor.y
                - ((cursor.y - current.top) as f64 * size.1 as f64
                    / (current.bottom - current.top) as f64)
                    .round() as i32;
        }
    }
    let rect = place(point, size, work);
    if SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
        SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_NOREDRAW,
    ) == 0
        || pin.closed.get()
    {
        return false;
    }
    if let Content::Note(note) = &pin.content {
        note.layout(hwnd, pin.zoom.get());
    }
    // 尺寸已经改完，但还没呈现。先把新画面画进窗口，再移动外发光。
    if RedrawWindow(
        hwnd,
        null(),
        null_mut(),
        RDW_INVALIDATE | RDW_UPDATENOW | RDW_NOERASE | RDW_ALLCHILDREN,
    ) != 0
        && !pin.closed.get()
    {
        pin.glow.sync(hwnd, pin.opacity.get(), glow_edge(&pin));
    }
    true
}

// 只在首次缩小后保存压缩原图。后台任务不持有 HWND，也不需要在退出时等待或删文件。
type Png = Arc<Vec<u8>>;
type PreviewTask = JoinHandle<Option<(Png, Bitmap)>>;

struct Picture {
    original: Size,
    display: RefCell<Arc<Bitmap>>,
    enlarged: RefCell<Option<Arc<Bitmap>>>,
    /// 放大后超出窗口的部分，从缩放后图像的左上角算起。
    pan: Cell<(i32, i32)>,
    source: RefCell<Option<Png>>,
    task: RefCell<Option<PreviewTask>>,
    cancel: Arc<AtomicBool>,
    selection: RefCell<Option<Selection>>,
    selectable: Cell<bool>,
    detecting: Cell<bool>,
    intent: Cell<Intent>,
}

impl Picture {
    fn full_image(&self) -> Result<Arc<Bitmap>, String> {
        if self.display_size() == self.original {
            return Ok(self.display.borrow().clone());
        }
        // 缩略图只参与显示。复制、保存和文字识别始终用无损原图。
        let source = self.source.borrow();
        let png = source.as_ref().ok_or("原图不可用")?;
        preview(png, self.original, &self.cancel)
            .map(Arc::new)
            .ok_or_else(|| "无法还原贴图".into())
    }

    fn display_size(&self) -> Size {
        let image = self.display.borrow();
        (image.width as i32, image.height as i32)
    }

    fn enlarging(&self, area: RECT, zoom: f64) -> bool {
        let current = self.display_size();
        if current == self.original {
            return false;
        }
        let scaled = scaled_extent(self.original, zoom);
        if scaled.0 <= area.right && scaled.1 <= area.bottom {
            return area.right > current.0 || area.bottom > current.1;
        }
        let (ox, _) = self.original;
        let src_w = ((area.right as f64 / zoom) * current.0 as f64 / ox as f64).ceil();
        src_w < area.right as f64
    }

    /// 当前显示图比窗口粗时，从保存的原图换回来。过期的缩小任务不能再覆盖它。
    fn restore_original(&self) {
        if self.display_size() == self.original {
            return;
        }
        let Some(png) = self.source.borrow().clone() else {
            return;
        };
        self.cancel.store(true, Ordering::Relaxed);
        let keep = AtomicBool::new(false);
        let Some(bitmap) = preview(&png, self.original, &keep) else {
            return;
        };
        self.display.replace(Arc::new(bitmap));
        self.source.replace(None);
        self.enlarged.replace(None);
        self.cancel.store(false, Ordering::Relaxed);
    }

    fn for_display(&self, width: i32, height: i32) -> Arc<Bitmap> {
        if width > self.display_size().0 || height > self.display_size().1 {
            self.restore_original();
        }
        let image = self.display.borrow().clone();
        if width <= image.width as i32 && height <= image.height as i32 {
            return image;
        }
        if self.display_size() != self.original {
            return image;
        }
        if let Some(cached) = self.enlarged.borrow().as_ref() {
            if cached.width == width as u32 && cached.height == height as u32 {
                return Arc::clone(cached);
            }
        }
        let scaled = Arc::new(image.smooth_enlarge(width as u32, height as u32));
        self.enlarged.replace(Some(Arc::clone(&scaled)));
        scaled
    }

    // 返回是否需要下次定时器继续检查。一次最多运行一个任务，不排队保存旧尺寸。
    fn refresh(&self, target: Size) -> bool {
        if let Some(job) = self.task.take() {
            if !job.is_finished() {
                self.task.replace(Some(job));
                return true;
            }
            let Ok(Some((source, bitmap))) = job.join() else {
                return false;
            };
            // 还原至原尺寸后，显示缓冲本身就是无损原图。
            let restored = (bitmap.width as i32, bitmap.height as i32) == self.original;
            let incoming = (bitmap.width as i32, bitmap.height as i32);
            let current = self.display_size();
            // 用户已经放大并换回原图时，丢掉还在路上的缩小结果。
            if incoming.0 < current.0 || incoming.1 < current.1 {
                return false;
            }
            self.source.replace((!restored).then_some(source));
            self.display.replace(Arc::new(bitmap));
            self.enlarged.replace(None);
        }
        if self.display_size() == target {
            return false;
        }
        let source = self.source.borrow().clone();
        let image = self.display.borrow().clone();
        let cancel = self.cancel.clone();
        let job = Builder::new().spawn(move || {
            let png = match source {
                Some(png) => png,
                None => Arc::new(encode(&image, &cancel)?),
            };
            drop(image);
            let bitmap = preview(&png, target, &cancel)?;
            Some((png, bitmap))
        });
        self.task.replace(job.ok());
        self.task.borrow().is_some()
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub(super) fn encode(image: &Bitmap, cancel: &AtomicBool) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, image.width, image.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().ok()?;
    let mut stream = writer.stream_writer().ok()?;
    let mut rgb = Vec::with_capacity(image.width as usize * 3);
    for row in image.pixels.chunks_exact(image.width as usize * 4) {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        rgb.clear();
        for pixel in row.chunks_exact(4) {
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
        stream.write_all(&rgb).ok()?;
    }
    stream.finish().ok()?;
    writer.finish().ok()?;
    bytes.shrink_to_fit();
    Some(bytes)
}

/// 逐行做区域平均，解码时只分配目标像素和一行累加器，不展开整张原图。
pub(super) fn preview(bytes: &[u8], target: Size, cancel: &AtomicBool) -> Option<Bitmap> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes)).read_info().ok()?;
    if decoder.output_color_type() != (png::ColorType::Rgb, png::BitDepth::Eight)
        || decoder.info().interlaced
    {
        return None;
    }
    let (width, height) = decoder.info().size();
    let (w, h) = (target.0 as u32, target.1 as u32);
    if w == 0 || h == 0 || w > width || h > height {
        return None;
    }
    let mut pixels = Vec::with_capacity(w as usize * h as usize * 4);
    if (w, h) == (width, height) {
        for _ in 0..height {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            for rgb in decoder.next_row().ok()??.data().chunks_exact(3) {
                pixels.extend_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
            }
        }
        decoder.finish().ok()?;
        return Some(Bitmap {
            width: w,
            height: h,
            pixels,
        });
    }
    let mut sums = vec![[0u64; 3]; w as usize];
    let mut y = 0;
    for out_y in 1..=h {
        let end_y = (out_y as u64 * height as u64 / h as u64) as u32;
        let rows = (end_y - y) as u64;
        sums.fill([0; 3]);
        while y < end_y {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let row = decoder.next_row().ok()??;
            let mut x = 0;
            for (i, sum) in sums.iter_mut().enumerate() {
                let end_x = ((i + 1) as u64 * width as u64 / w as u64) as usize;
                for rgb in row.data()[x * 3..end_x * 3].chunks_exact(3) {
                    sum[0] += rgb[2] as u64;
                    sum[1] += rgb[1] as u64;
                    sum[2] += rgb[0] as u64;
                }
                x = end_x;
            }
            y += 1;
        }
        let mut x = 0;
        for (i, sum) in sums.iter().enumerate() {
            let end_x = (i + 1) as u64 * width as u64 / w as u64;
            let count = rows * (end_x - x);
            pixels.extend_from_slice(&sum.map(|channel| (channel / count) as u8));
            pixels.push(255);
            x = end_x;
        }
    }
    decoder.finish().ok()?;
    Some(Bitmap {
        width: w,
        height: h,
        pixels,
    })
}

unsafe fn draw_visible(
    dc: HDC,
    area: RECT,
    image: &Bitmap,
    picture: &Picture,
    zoom: f64,
) {
    let scaled = scaled_extent(picture.original, zoom);
    if scaled.0 <= area.right && scaled.1 <= area.bottom {
        draw_image(dc, area, image);
        return;
    }
    // 只取窗口里看得到的原图区域，按当前比例绘制，避免把整张长图挤进屏幕。
    let (ox, oy) = picture.original;
    let (iw, ih) = (image.width as i32, image.height as i32);
    let pan = picture.pan.get();
    let src_x = ((pan.0 as f64 / zoom) * iw as f64 / ox as f64)
        .floor()
        .clamp(0.0, (iw - 1) as f64) as i32;
    let src_y = ((pan.1 as f64 / zoom) * ih as f64 / oy as f64)
        .floor()
        .clamp(0.0, (ih - 1) as f64) as i32;
    let src_w = ((area.right as f64 / zoom) * iw as f64 / ox as f64)
        .ceil()
        .clamp(1.0, (iw - src_x) as f64) as i32;
    let src_h = ((area.bottom as f64 / zoom) * ih as f64 / oy as f64)
        .ceil()
        .clamp(1.0, (ih - src_y) as f64) as i32;
    let crisp = zoom >= 1.0 && image.width as i32 == ox && image.height as i32 == oy;
    if crisp && src_w < area.right {
        let crop = crop_bitmap(image, src_x, src_y, src_w, src_h);
        let shown = crop.smooth_enlarge(area.right as u32, area.bottom as u32);
        draw_image(dc, area, &shown);
        return;
    }
    draw_source(dc, area, image, src_x, src_y, src_w, src_h);
}

fn crop_bitmap(image: &Bitmap, x: i32, y: i32, width: i32, height: i32) -> Bitmap {
    let stride = image.width as usize * 4;
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    for row in 0..height as usize {
        let start = (y as usize + row) * stride + x as usize * 4;
        pixels.extend_from_slice(&image.pixels[start..start + width as usize * 4]);
    }
    Bitmap {
        width: width as u32,
        height: height as u32,
        pixels,
    }
}

unsafe fn draw_source(
    dc: HDC,
    area: RECT,
    image: &Bitmap,
    src_x: i32,
    src_y: i32,
    src_w: i32,
    src_h: i32,
) {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: image.width as i32,
            biHeight: -(image.height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mode = HALFTONE;
    SetStretchBltMode(dc, mode);
    if mode == HALFTONE {
        SetBrushOrgEx(dc, 0, 0, null_mut());
    }
    StretchDIBits(
        dc,
        0,
        0,
        area.right,
        area.bottom,
        src_x,
        src_y,
        src_w,
        src_h,
        image.pixels.as_ptr().cast(),
        &info,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
}

unsafe fn draw_image(dc: HDC, area: RECT, image: &Bitmap) {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: image.width as i32,
            biHeight: -(image.height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let exact = area.right == image.width as i32 && area.bottom == image.height as i32;
    let mode = if exact { COLORONCOLOR } else { HALFTONE };
    SetStretchBltMode(dc, mode);
    if mode == HALFTONE {
        SetBrushOrgEx(dc, 0, 0, null_mut());
    }
    StretchDIBits(
        dc,
        0,
        0,
        area.right,
        area.bottom,
        0,
        0,
        image.width as i32,
        image.height as i32,
        image.pixels.as_ptr().cast(),
        &info,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
}

unsafe fn paint_picture(dc: HDC, area: RECT, picture: &Picture, zoom: f64, fast: bool) {
    let scaled = scaled_extent(picture.original, zoom);
    // 缩略图被拉大就会糊。先换回原图，停稳后再做一次平滑放大。
    if picture.enlarging(area, zoom) {
        picture.restore_original();
    }
    let image = if !fast && scaled.0 <= area.right && scaled.1 <= area.bottom {
        picture.for_display(area.right, area.bottom)
    } else {
        picture.display.borrow().clone()
    };
    let selection = picture.selection.borrow();
    let Some(text) = selection.as_ref().filter(|text| text.has_selection()) else {
        // 无标题栏和留白，整张图片直接覆盖客户区，绝不预先刷白。
        draw_visible(dc, area, &image, picture, zoom);
        return;
    };
    // 只有选词时才需要合成层，提交后立即释放，普通贴图不常驻第二份像素。
    let buffer = CreateCompatibleDC(dc);
    let bitmap = CreateCompatibleBitmap(dc, area.right, area.bottom);
    if buffer.is_null() || bitmap.is_null() || SelectObject(buffer, bitmap).is_null() {
        draw_visible(dc, area, &image, picture, zoom);
        text.paint(dc, area);
    } else {
        draw_visible(buffer, area, &image, picture, zoom);
        text.paint(buffer, area);
        BitBlt(dc, 0, 0, area.right, area.bottom, buffer, 0, 0, SRCCOPY);
    }
    if !buffer.is_null() {
        DeleteDC(buffer);
    }
    if !bitmap.is_null() {
        DeleteObject(bitmap);
    }
}

unsafe fn paint(hwnd: HWND, pin: &Pin) {
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(hwnd, &mut ps);
    let mut area = RECT::default();
    GetClientRect(hwnd, &mut area);
    if !dc.is_null() && area.right > 0 && area.bottom > 0 {
        match &pin.content {
            Content::Picture(picture) => {
                paint_picture(
                    dc,
                    area,
                    picture,
                    pin.zoom.get(),
                    pin.zoom_until.get().is_some(),
                );
                paint_zoom(dc, area, pin);
            }
            Content::Note(_) => {
                FillRect(dc, &area, GetSysColorBrush(COLOR_WINDOW));
            }
        }
    }
    EndPaint(hwnd, &ps);
}

fn show_zoom(hwnd: HWND, pin: &Pin) {
    pin.zoom_until
        .set(Some(std::time::Instant::now() + std::time::Duration::from_millis(900)));
    unsafe {
        SetTimer(hwnd, ZOOM_BADGE, 900, None);
    }
}

unsafe fn paint_zoom(dc: HDC, area: RECT, pin: &Pin) {
    let Some(until) = pin.zoom_until.get() else {
        return;
    };
    if std::time::Instant::now() >= until {
        return;
    }
    let label = format!("{}%", (pin.zoom.get() * 100.0).round() as i32);
    let wide = opaste::wide(&label);
    let saved = SaveDC(dc);
    let font = CreateFontW(
        -16,
        0,
        0,
        0,
        500,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        0,
        0,
        CLEARTYPE_QUALITY as u32,
        0,
        opaste::wide("Microsoft YaHei UI").as_ptr(),
    );
    if !font.is_null() {
        SelectObject(dc, font);
    }
    let width = 72;
    let height = 28;
    let left = (area.right - width) / 2;
    let top = 12.min((area.bottom - height).max(0));
    let mut badge = RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    };
    SelectObject(dc, GetStockObject(DC_BRUSH));
    SelectObject(dc, GetStockObject(NULL_PEN));
    SetDCBrushColor(dc, 0x30241c);
    RoundRect(dc, badge.left, badge.top, badge.right, badge.bottom, 14, 14);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, 0xffffff);
    DrawTextW(
        dc,
        wide.as_ptr(),
        -1,
        &mut badge,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    RestoreDC(dc, saved);
    if !font.is_null() {
        DeleteObject(font);
    }
}

fn glow_edge(pin: &Pin) -> u8 {
    let Content::Picture(picture) = &pin.content else {
        return 160;
    };
    let image = picture.display.borrow();
    glow::edge_luminance(image.width, image.height, &image.pixels)
}

unsafe fn opacity(hwnd: HWND, pin: &Pin, percent: i32) {
    let percent = percent.clamp(20, 100);
    let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    // 完全不透明时不保留分层窗口的额外表面。
    if percent == 100 {
        SetWindowLongW(hwnd, GWL_EXSTYLE, (style & !WS_EX_LAYERED) as i32);
    } else {
        if style & WS_EX_LAYERED == 0 {
            SetWindowLongW(hwnd, GWL_EXSTYLE, (style | WS_EX_LAYERED) as i32);
        }
        SetLayeredWindowAttributes(hwnd, 0, (percent * 255 / 100) as u8, LWA_ALPHA);
    }
    pin.opacity.set(percent);
    pin.glow.sync(hwnd, percent, glow_edge(pin));
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn scroll(pin: &Pin, lines: i32) {
    if let Content::Note(note) = &pin.content {
        note.scroll(lines);
    }
}

unsafe fn toggle_selection(pin: &Rc<Pin>) {
    if let Content::Picture(pic) = &pin.content {
        let enabled = !pic.selectable.get();
        pic.selectable.set(enabled);
        if enabled {
            pin.detect(Intent::Detect);
        } else {
            pic.intent.set(Intent::Detect);
            if let Some(text) = pic.selection.borrow_mut().as_mut() {
                text.clear();
            }
        }
        InvalidateRect(pin.hwnd.get(), null(), 0);
    }
}

unsafe fn menu(hwnd: HWND, pin: &Rc<Pin>) {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    match &pin.content {
        Content::Picture(pic) => {
            AppendMenuW(menu, MF_STRING, 16, w!("编辑图片"));
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            let selected = pic
                .selection
                .borrow()
                .as_ref()
                .is_some_and(Selection::has_selection);
            if selected {
                AppendMenuW(menu, MF_STRING, 10, w!("复制选中文字\tCtrl + C"));
                AppendMenuW(menu, MF_STRING, 11, w!("复制图像"));
            } else {
                AppendMenuW(menu, MF_STRING, 11, w!("复制图像\tCtrl + C"));
            }
            AppendMenuW(menu, MF_STRING, 12, w!("复制全部文字\tShift + C"));
            AppendMenuW(menu, MF_STRING, 13, w!("全选文字\tCtrl + A"));
            let checked = if pic.selectable.get() {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
            AppendMenuW(menu, MF_STRING | checked, 14, w!("文本可选择\tE"));
            AppendMenuW(menu, MF_STRING, 15, w!("保存图片…\tCtrl + S"));
            if pic.detecting.get() {
                AppendMenuW(menu, MF_GRAYED, 0, w!("正在本地识别文字…"));
            }
        }
        Content::Note(_) => {
            AppendMenuW(menu, MF_STRING, 10, w!("复制选中或全部文字\tCtrl + C"));
            AppendMenuW(menu, MF_STRING, 13, w!("全选文字\tCtrl + A"));
        }
    }
    AppendMenuW(menu, MF_GRAYED, 0, w!("移动贴图\tAlt + 拖动"));
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    AppendMenuW(menu, MF_STRING, 1, w!("放大\t滚轮向上"));
    AppendMenuW(menu, MF_STRING, 2, w!("缩小\t滚轮向下"));
    AppendMenuW(menu, MF_STRING, 3, w!("原始大小（不超出屏幕）\t0"));
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    let label = wide(&format!("不透明度 {}%\tCtrl + 滚轮", pin.opacity.get()));
    AppendMenuW(menu, MF_GRAYED, 0, label.as_ptr());
    AppendMenuW(menu, MF_STRING, 4, w!("更透明"));
    AppendMenuW(menu, MF_STRING, 5, w!("更不透明"));
    AppendMenuW(menu, MF_STRING, 6, w!("恢复不透明"));
    if matches!(pin.content, Content::Note(_)) {
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, 7, w!("向上翻页\tPage Up"));
        AppendMenuW(menu, MF_STRING, 8, w!("向下翻页\tPage Down"));
        AppendMenuW(menu, MF_GRAYED, 0, w!("滚动便签\tShift + 滚轮"));
    }
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    AppendMenuW(menu, MF_STRING, 9, w!("关闭\tEsc"));
    let mut point = POINT::default();
    GetCursorPos(&mut point);
    let choice = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON,
        point.x,
        point.y,
        0,
        hwnd,
        null(),
    );
    DestroyMenu(menu);
    // 菜单运行自己的消息循环，返回前窗口可能已经被关闭。
    if pin.closed.get() {
        return;
    }
    match choice {
        1..=3 => {
            let zoom = match choice {
                1 => pin.zoom.get() * 1.2,
                2 => pin.zoom.get() / 1.2,
                _ => 1.0,
            };
            pin.zoom.set(zoom);
            show_zoom(hwnd, pin);
            layout(hwnd, pin, None, false);
        }
        4 => opacity(hwnd, pin, pin.opacity.get() - 10),
        5 => opacity(hwnd, pin, pin.opacity.get() + 10),
        6 => opacity(hwnd, pin, 100),
        7 => scroll(pin, -10),
        8 => scroll(pin, 10),
        9 => {
            DestroyWindow(hwnd);
        }
        10 => pin.copy(false),
        11 => pin.copy_image(),
        12 => pin.copy(true),
        13 => pin.select_all(),
        14 => toggle_selection(pin),
        15 => pin.save(),
        16 => actions::request_edit(pin),
        _ => {}
    }
}

fn mouse(lp: LPARAM) -> POINT {
    POINT {
        x: lp as i16 as i32,
        y: (lp >> 16) as i16 as i32,
    }
}

fn picture_overflows(picture: &Picture, zoom: f64, area: RECT) -> bool {
    let scaled = scaled_extent(picture.original, zoom);
    scaled.0 > area.right || scaled.1 > area.bottom
}

unsafe fn begin_drag(hwnd: HWND, pin: &Pin, point: POINT) {
    if let Content::Picture(pic) = &pin.content {
        let mut area = RECT::default();
        GetClientRect(hwnd, &mut area);
        if picture_overflows(pic, pin.zoom.get(), area) && GetKeyState(VK_MENU as i32) >= 0 {
            let pan = pic.pan.get();
            pin.pan_anchor.set((point.x, point.y, pan.0, pan.1));
            pin.panning.set(true);
            SetCapture(hwnd);
            return;
        }
        if pic.selectable.get() && GetKeyState(VK_MENU as i32) >= 0 {
            let selecting = pic
                .selection
                .borrow_mut()
                .as_mut()
                .is_some_and(|text| text.begin(point, area));
            InvalidateRect(hwnd, null(), 0);
            if selecting {
                pin.selecting.set(true);
                SetCapture(hwnd);
                return;
            }
        }
    }
    SendMessageW(
        hwnd,
        WM_NCLBUTTONDOWN,
        HTCAPTION as usize,
        GetMessagePos() as isize,
    );
}

unsafe fn text_cursor(hwnd: HWND, pin: &Pin) -> bool {
    let Content::Picture(pic) = &pin.content else {
        return false;
    };
    if !pic.selectable.get() || GetKeyState(VK_MENU as i32) < 0 {
        return false;
    }
    let mut point = POINT::default();
    let mut area = RECT::default();
    GetCursorPos(&mut point);
    ScreenToClient(hwnd, &mut point);
    GetClientRect(hwnd, &mut area);
    pin.selecting.get()
        || pic
            .selection
            .borrow()
            .as_ref()
            .is_some_and(|s| s.hit(point, area))
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Pin;
    if raw.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let pin = Rc::from_raw(raw);
        pin.closed.set(true);
        KillTimer(hwnd, RESAMPLE);
        KillTimer(hwnd, DETECT);
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    // 拖动、菜单、调整窗口位置都可能同步重入；每次分派持有独立引用。
    Rc::increment_strong_count(raw);
    let pin = Rc::from_raw(raw);
    match msg {
        WM_PAINT => paint(hwnd, &pin),
        WM_WINDOWPOSCHANGED => {
            let result = DefWindowProcW(hwnd, msg, wp, lp);
            // 缩放自己先画完再移动发光。拖动没有这面标志，发光仍要跟着走。
            let flags = unsafe { &*(lp as *const WINDOWPOS) }.flags;
            if !pin.closed.get() && flags & SWP_NOREDRAW == 0 {
                pin.glow.sync(hwnd, pin.opacity.get(), glow_edge(&pin));
            }
            return result;
        }
        WM_ERASEBKGND => return 1,
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            SetTextColor(wp as HDC, GetSysColor(COLOR_WINDOWTEXT));
            SetBkColor(wp as HDC, GetSysColor(COLOR_WINDOW));
            return GetSysColorBrush(COLOR_WINDOW) as isize;
        }
        WM_SETCURSOR if wp == hwnd as usize && text_cursor(hwnd, &pin) => {
            SetCursor(LoadCursorW(null_mut(), IDC_IBEAM));
            return 1;
        }
        WM_LBUTTONDOWN => begin_drag(hwnd, &pin, mouse(lp)),
        WM_LBUTTONDBLCLK if !text_cursor(hwnd, &pin) => {
            DestroyWindow(hwnd);
        }
        WM_MOUSEMOVE | WM_LBUTTONUP if pin.panning.get() => {
            if let Content::Picture(pic) = &pin.content {
                let (x, y, pan_x, pan_y) = pin.pan_anchor.get();
                let mut area = RECT::default();
                GetClientRect(hwnd, &mut area);
                let scaled = scaled_extent(pic.original, pin.zoom.get());
                let cursor = mouse(lp);
                pic.pan.set(clamp_pan(
                    (pan_x - (cursor.x - x), pan_y - (cursor.y - y)),
                    scaled,
                    (area.right, area.bottom),
                ));
                InvalidateRect(hwnd, null(), 0);
            }
            if msg == WM_LBUTTONUP {
                pin.panning.set(false);
                if GetCapture() == hwnd {
                    ReleaseCapture();
                }
            }
        }
        WM_MOUSEMOVE | WM_LBUTTONUP if pin.selecting.get() => {
            if let Content::Picture(pic) = &pin.content {
                let mut area = RECT::default();
                GetClientRect(hwnd, &mut area);
                if let Some(text) = pic.selection.borrow_mut().as_mut() {
                    text.drag(mouse(lp), area);
                }
                InvalidateRect(hwnd, null(), 0);
            }
            if msg == WM_LBUTTONUP {
                pin.selecting.set(false);
                if GetCapture() == hwnd {
                    ReleaseCapture();
                }
            }
        }
        WM_CAPTURECHANGED => {
            pin.selecting.set(false);
            pin.panning.set(false);
        }
        WM_COPY => pin.copy(false),
        WM_CONTEXTMENU if GetKeyState(VK_SHIFT as i32) < 0 => pin.copy(true),
        WM_CONTEXTMENU => menu(hwnd, &pin),
        WM_MOUSEWHEEL => {
            let steps = (wp >> 16) as i16 as f64 / WHEEL_DELTA as f64;
            if GetKeyState(VK_CONTROL as i32) < 0 {
                opacity(
                    hwnd,
                    &pin,
                    pin.opacity.get() + (steps * 10.0).round() as i32,
                );
            } else if GetKeyState(VK_SHIFT as i32) < 0 && matches!(pin.content, Content::Note(_)) {
                scroll(&pin, -(steps * 3.0).round() as i32);
            } else {
                let old = pin.zoom.get();
                let new = (old * 1.2f64.powf(steps)).clamp(0.1, 8.0);
                if let Content::Picture(pic) = &pin.content {
                    let mut cursor = POINT::default();
                    let mut window = RECT::default();
                    if GetCursorPos(&mut cursor) != 0
                        && ScreenToClient(hwnd, &mut cursor) != 0
                        && GetClientRect(hwnd, &mut window) != 0
                        && PtInRect(&window, cursor) != 0
                        && old > 0.0
                    {
                        let (px, py) = pic.pan.get();
                        let image_x = (px + cursor.x) as f64 / old;
                        let image_y = (py + cursor.y) as f64 / old;
                        pic.pan.set((
                            (image_x * new).round() as i32 - cursor.x,
                            (image_y * new).round() as i32 - cursor.y,
                        ));
                    }
                }
                pin.zoom.set(new);
                show_zoom(hwnd, &pin);
                layout(hwnd, &pin, None, false);
            }
        }
        WM_KEYDOWN => {
            let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
            let shift = GetKeyState(VK_SHIFT as i32) < 0;
            match wp as u16 {
                VK_ESCAPE => {
                    DestroyWindow(hwnd);
                }
                VK_PRIOR => scroll(&pin, -10),
                VK_NEXT => scroll(&pin, 10),
                _ if lp & (1 << 30) != 0 => {}
                VK_C if shift => pin.copy(true),
                VK_C | VK_INSERT if ctrl => pin.copy(false),
                VK_A if ctrl => pin.select_all(),
                VK_S if ctrl && matches!(pin.content, Content::Picture(_)) => pin.save(),
                VK_E if !ctrl => toggle_selection(&pin),
                VK_0 | VK_NUMPAD0 => {
                    pin.zoom.set(1.0);
                    show_zoom(hwnd, &pin);
                    layout(hwnd, &pin, None, false);
                    opacity(hwnd, &pin, 100);
                }
                _ => return DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
        WM_DPICHANGED if lp != 0 => {
            layout(hwnd, &pin, Some(*(lp as *const RECT)), false);
        }
        WM_EXITSIZEMOVE | WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            layout(hwnd, &pin, None, false);
        }
        WM_TIMER if wp == DETECT => {
            KillTimer(hwnd, DETECT);
            if let Content::Picture(pic) = &pin.content {
                if pic.selectable.get() || pic.intent.get() != Intent::Detect {
                    pin.detect(Intent::Detect);
                }
            }
        }
        WM_TIMER if wp == ZOOM_BADGE => {
            KillTimer(hwnd, ZOOM_BADGE);
            pin.zoom_until.set(None);
            if let Content::Picture(picture) = &pin.content {
                let target = zoom_size(picture.original, pin.zoom.get(), picture.original);
                if target != picture.display_size() || picture.task.borrow().is_some() {
                    SetTimer(hwnd, RESAMPLE, 1, None);
                }
            }
            InvalidateRect(hwnd, null(), 0);
            UpdateWindow(hwnd);
        }
        WM_TIMER if wp == RESAMPLE => {
            if let Content::Picture(picture) = &pin.content {
                let before = picture.display_size();
                let target = zoom_size(picture.original, pin.zoom.get(), picture.original);
                if !picture.refresh(target) {
                    KillTimer(hwnd, RESAMPLE);
                }
                if before != picture.display_size() {
                    InvalidateRect(hwnd, null(), 0);
                }
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}
