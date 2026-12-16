// 只在悬浮条打开期间，按选区采集用户手动向下滚动的页面。
use std::hash::{DefaultHasher, Hasher};
use std::ptr::{null, null_mut};

use super::Output;
use opaste::{wide, Bitmap};
use windows_sys::core::w;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::{Dwm::DwmFlush, Gdi::*};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*};

const READY: &str = "框内下滚，自动拼接";
const JOINED: &str = "已拼接，可继续下滚";
const UNMATCHED: &str = "未能拼接，请稍往回滚";
const PARTIAL: &str = "末段未拼上，再点完成保留已拼部分";
const FULL: &str = "已达上限，请完成";

pub(crate) fn run(rect: RECT) -> Result<Option<Output>, String> {
    let stitch = Stitch::new(rect)?;
    unsafe {
        let class = WNDCLASSW {
            hInstance: GetModuleHandleW(null()),
            lpszClassName: w!("OPaste.Scroll"),
            lpfnWndProc: Some(window_proc),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err("无法注册长截图窗口".into());
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class.lpszClassName,
            w!("长截图 · 框内下滚，自动拼接"),
            WS_POPUP,
            rect.left,
            rect.top,
            1,
            1,
            null_mut(),
            null_mut(),
            class.hInstance,
            null(),
        );
        if hwnd.is_null() {
            return Err("无法创建长截图窗口".into());
        }
        let result = session(hwnd, rect, stitch);
        if IsWindow(hwnd) != 0 {
            KillTimer(hwnd, 1);
            DestroyWindow(hwnd);
        }
        result
    }
}

fn place(rect: RECT, work: RECT, w: i32, h: i32) -> (i32, i32) {
    let right = work.right - w;
    let bottom = work.bottom - h;
    let x = (rect.right - w).clamp(work.left, right);
    let y = rect.top.clamp(work.top, bottom);
    if rect.bottom <= bottom {
        (x, (rect.bottom + 6).clamp(work.top, bottom))
    } else if rect.top - h >= work.top {
        (x, (rect.top - h - 6).clamp(work.top, bottom))
    } else if rect.right <= right {
        ((rect.right + 6).clamp(work.left, right), y)
    } else if rect.left - w >= work.left {
        ((rect.left - w - 6).clamp(work.left, right), y)
    } else {
        (right, bottom)
    }
}

// 用四条独立的窄边框代替全屏冻图，选区内部留给原窗口接收滚轮和拖动。
fn borders(r: RECT, thickness: i32) -> [RECT; 4] {
    let outer = RECT {
        left: r.left - thickness,
        top: r.top - thickness,
        right: r.right + thickness,
        bottom: r.bottom + thickness,
    };
    [
        RECT {
            bottom: r.top,
            ..outer
        },
        RECT {
            top: r.bottom,
            ..outer
        },
        RECT {
            left: outer.left,
            right: r.left,
            ..r
        },
        RECT {
            left: r.right,
            right: outer.right,
            ..r
        },
    ]
}

unsafe fn show_borders(owner: HWND, rect: RECT, monitor: RECT, dpi: i32) -> Result<(), String> {
    let thickness = (2 * dpi / 96).max(2);
    for mut edge in borders(rect, thickness) {
        // 贴到屏幕边缘时把线移入屏幕；系统无法排除捕获时宁可省略这条线。
        let dx = (monitor.left - edge.left).max(0) + (monitor.right - edge.right).min(0);
        let dy = (monitor.top - edge.top).max(0) + (monitor.bottom - edge.bottom).min(0);
        if edge.bottom - edge.top == thickness {
            edge.top += dy;
            edge.bottom += dy;
            edge.left = edge.left.max(monitor.left);
            edge.right = edge.right.min(monitor.right);
        } else {
            edge.left += dx;
            edge.right += dx;
        }
        // 附属窗口随悬浮条一起销毁，包括初始化失败和取消路径。
        let line = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            w!("OPaste.Scroll"),
            null(),
            WS_POPUP,
            edge.left,
            edge.top,
            edge.right - edge.left,
            edge.bottom - edge.top,
            owner,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if line.is_null() || SetLayeredWindowAttributes(line, 0, 255, LWA_ALPHA) == 0 {
            return Err("无法显示长截图选框".into());
        }
        let mut overlap = RECT::default();
        if IntersectRect(&mut overlap, &rect, &edge) != 0 && !exclude_from_capture(line) {
            continue;
        }
        ShowWindow(line, SW_SHOWNOACTIVATE);
        UpdateWindow(line);
    }
    Ok(())
}

unsafe fn exclude_from_capture(hwnd: HWND) -> bool {
    let mut affinity = 0;
    SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) != 0
        && GetWindowDisplayAffinity(hwnd, &mut affinity) != 0
        && affinity == WDA_EXCLUDEFROMCAPTURE
}

unsafe fn session(hwnd: HWND, rect: RECT, mut stitch: Stitch) -> Result<Option<Output>, String> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(MonitorFromRect(&rect, MONITOR_DEFAULTTONULL), &mut info) == 0 {
        return Err("找不到长截图选区所在屏幕".into());
    }
    let monitor = info.rcMonitor;
    if rect.left < monitor.left
        || rect.right > monitor.right
        || rect.top < monitor.top
        || rect.bottom > monitor.bottom
    {
        return Err("请在同一块显示器内选择长截图区域".into());
    }
    let work = info.rcWork;
    let dpi = GetDpiForWindow(hwnd).max(96) as i32;
    let w = (496 * dpi / 96).min(work.right - work.left);
    let h = (42 * dpi / 96).min(work.bottom - work.top);
    let (x, y) = place(rect, work, w, h);
    let mut bar = RECT::default();
    // 使用不透明的分层窗口，以便重叠时能回读系统实际采用的捕获排除策略。
    if SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0
        || SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE) == 0
        || GetWindowRect(hwnd, &mut bar) == 0
    {
        return Err("无法定位长截图窗口".into());
    }
    let mut intersection = RECT::default();
    if IntersectRect(&mut intersection, &rect, &bar) != 0 && !exclude_from_capture(hwnd) {
        return Err("系统无法隐藏悬浮条，请在选区上方或下方留出空隙".into());
    }
    let mut frame = Frame::new(rect)?;
    if SetTimer(hwnd, 1, 80, None) == 0 {
        return Err("无法启动长截图计时器".into());
    }
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    show_borders(hwnd, rect, monitor, dpi)?;
    UpdateWindow(hwnd);
    DwmFlush();
    if IsWindowVisible(hwnd) == 0 {
        return Ok(None);
    }
    let mut status = stitch.observe(frame.capture()?)?;
    update_status(hwnd, status, stitch.image.height);
    let mut msg = MSG::default();
    let mut pressed = None;
    loop {
        match GetMessageW(&mut msg, null_mut(), 0, 0) {
            -1 => return Err("无法读取长截图消息".into()),
            0 => {
                PostQuitMessage(msg.wParam as i32);
                return Ok(None);
            }
            _ => {}
        }
        if IsWindowVisible(hwnd) == 0 {
            return Ok(None);
        }
        let mut finish = false;
        if msg.hwnd == hwnd && matches!(msg.message, WM_LBUTTONDOWN | WM_LBUTTONUP) {
            let x = msg.lParam as i16 as i32;
            let cancel = x >= w - w / 8;
            // 启动长截图的那次鼠标松开不能误触刚出现的悬浮条。
            if msg.message == WM_LBUTTONDOWN {
                pressed = (x >= w - 2 * (w / 8)).then_some(cancel);
                continue;
            }
            if pressed.take() != Some(cancel) || x < w - 2 * (w / 8) {
                continue;
            }
            if cancel {
                return Ok(None);
            }
            finish = true;
        }
        if finish || (msg.hwnd == hwnd && msg.message == WM_TIMER && msg.wParam == 1) {
            if finish && status == FULL {
                return Ok(stitch.finish());
            }
            let height = stitch.image.height;
            // 点击完成也采一次，避免漏掉最后一次滚动到计时器之间的内容。
            let mut next = stitch.observe(frame.capture()?)?;
            if finish && (next != UNMATCHED || status == PARTIAL) {
                return Ok(stitch.finish());
            }
            if next == UNMATCHED && (finish || status == PARTIAL) {
                next = PARTIAL;
            }
            if next != status || stitch.image.height != height {
                status = next;
                update_status(hwnd, status, stitch.image.height);
            }
            continue;
        }
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

unsafe fn update_status(hwnd: HWND, status: &str, height: u32) {
    let text = format!("长截图  ·  {height} px  ·  {status}");
    SetWindowTextW(hwnd, wide(&text).as_ptr());
    InvalidateRect(hwnd, null(), 0);
    if status == FULL {
        KillTimer(hwnd, 1);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_CLOSE | WM_RBUTTONUP => {
            ShowWindow(hwnd, SW_HIDE);
            PostMessageW(hwnd, WM_NULL, 0, 0);
            return 0;
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut r = RECT::default();
            GetClientRect(hwnd, &mut r);
            if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT != 0 {
                SetDCBrushColor(dc, 0x00ff7919);
                FillRect(dc, &r, GetStockObject(DC_BRUSH));
                EndPaint(hwnd, &ps);
                return 0;
            }
            let button = r.right / 8;
            let mut text = [0; 96];
            GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32);
            let font = CreateFontW(
                -r.bottom / 3,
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
                w!("Microsoft YaHei UI"),
            );
            let old = SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00fffaf5);
            r.right -= 2 * button;
            for (label, color) in [
                (text.as_ptr(), 0x00271f18),
                (w!("完成"), 0x00856b16),
                (w!("取消"), 0x00443830),
            ] {
                SetDCBrushColor(dc, color);
                FillRect(dc, &r, GetStockObject(DC_BRUSH));
                DrawTextW(
                    dc,
                    label,
                    -1,
                    &mut r,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                r.left = r.right;
                r.right += button;
            }
            SelectObject(dc, old);
            DeleteObject(font);
            EndPaint(hwnd, &ps);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

// 同一张自顶向下的 DIB 反复使用；借出的切片存活期间不能再次采样。
struct Frame {
    rect: RECT,
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u8,
}

impl Frame {
    unsafe fn new(rect: RECT) -> Result<Self, String> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: rect.right - rect.left,
                biHeight: rect.top - rect.bottom,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() {
            return Err("无法创建长截图内存 DC".into());
        }
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bitmap.is_null() {
            DeleteDC(dc);
            return Err("无法分配长截图采样位图".into());
        }
        let previous = SelectObject(dc, bitmap);
        if previous.is_null() {
            DeleteObject(bitmap);
            DeleteDC(dc);
            return Err("无法选择长截图采样位图".into());
        }
        Ok(Self {
            rect,
            dc,
            bitmap,
            previous,
            bits: bits.cast(),
        })
    }

    unsafe fn capture(&mut self) -> Result<&[u8], String> {
        let r = self.rect;
        let width = r.right - r.left;
        let height = r.bottom - r.top;
        let screen = GetDC(null_mut());
        if screen.is_null() {
            return Err("无法获取桌面 DC".into());
        }
        let ok = BitBlt(
            self.dc,
            0,
            0,
            width,
            height,
            screen,
            r.left,
            r.top,
            SRCCOPY | CAPTUREBLT,
        );
        ReleaseDC(null_mut(), screen);
        if ok == 0 || GdiFlush() == 0 {
            return Err("无法读取长截图选区".into());
        }
        Ok(std::slice::from_raw_parts(
            self.bits,
            (width * height * 4) as usize,
        ))
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

const STRIPS: usize = 7;
type Row = [u64; STRIPS];

struct Stitch {
    image: Bitmap,
    limit: usize,
    // 只保存上次成功帧的行指纹，不缓存整张历史帧。
    accepted: Vec<Row>,
}

impl Stitch {
    fn new(rect: RECT) -> Result<Self, String> {
        let width = rect.right.saturating_sub(rect.left);
        let height = rect.bottom.saturating_sub(rect.top);
        if !(32..=65_536).contains(&width) || !(64..=65_536).contains(&height) {
            return Err("长截图选区至少 32 × 64，单边不能超过 65536 像素".into());
        }
        // 按未压缩像素计。窄选区可以拼得更长，宽选区仍受内存上限约束。
        let limit = (256 * 1024 * 1024 / (width as usize * 4)).min(65_536);
        if height as usize > limit {
            return Err("选区已超过 64 MiB，请缩小选区".into());
        }
        Ok(Self {
            image: Bitmap {
                width: width as u32,
                height: 0,
                pixels: Vec::new(),
            },
            limit,
            accepted: Vec::new(),
        })
    }

    fn finish(self) -> Option<Output> {
        if self.image.height == 0 {
            return None;
        }
        Some(Output::Long(self.image))
    }

    fn observe(&mut self, pixels: &[u8]) -> Result<&'static str, String> {
        let stride = self.image.width as usize * 4;
        let height = pixels.len() / stride;
        let old_height = self.image.height as usize;
        if old_height == self.limit {
            return Ok(FULL);
        }
        // 略过两侧的滚动条。连续滚动时每帧都不同，直接验证与上次成功帧的重叠。
        let width = self.image.width as usize;
        let margin = width / 32;
        let boundary = |i| (margin + (width - 2 * margin) * i / STRIPS) * 4;
        let mut rows = Vec::with_capacity(height);
        for row in pixels.chunks_exact(stride) {
            rows.push(std::array::from_fn(|i| {
                let mut hash = DefaultHasher::new();
                hash.write(&row[boundary(i)..boundary(i + 1)]);
                hash.finish()
            }));
        }
        let shift = if self.accepted.is_empty() {
            height
        } else {
            match scroll_distance(&self.accepted, &rows) {
                Some(0) => return Ok(if old_height == height { READY } else { JOINED }),
                Some(distance) => distance,
                None => return Ok(UNMATCHED),
            }
        };

        // 在重叠区中间接缝，上一帧的固定页脚和新帧的固定页眉都不会重复。
        let added = shift.min(self.limit - old_height);
        let overlap = height - shift;
        let seam = overlap / 2;
        let dst = (old_height - (overlap - seam)) * stride;
        let end = (overlap + added) * stride;
        self.image
            .pixels
            .try_reserve_exact(added * stride)
            .map_err(|_| "长截图内存不足")?;
        self.image.pixels.truncate(dst);
        self.image
            .pixels
            .extend_from_slice(&pixels[seam * stride..end]);
        for pixel in self.image.pixels[dst..].chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        self.image.height += added as u32;
        self.accepted = rows;
        if self.image.height as usize == self.limit {
            return Ok(FULL);
        }
        Ok(if old_height == 0 { READY } else { JOINED })
    }
}

fn scroll_distance(old: &[Row], new: &[Row]) -> Option<usize> {
    if old == new {
        return Some(0);
    }
    // 优先按整行严格匹配，保留窄列文字和小选区的识别能力。
    if let Some(distance) = offset(old, new, 5) {
        return Some(distance);
    }

    // 固定侧栏、滚动条和悬停背景可能破坏整行。逐列验证，至少两列独立支持同一位移。
    let mut votes = [0; STRIPS];
    let mut before = Vec::with_capacity(old.len());
    let mut after = Vec::with_capacity(new.len());
    for (column, vote) in votes.iter_mut().enumerate() {
        before.clear();
        after.clear();
        before.extend(old.iter().map(|row| row[column]));
        after.extend(new.iter().map(|row| row[column]));
        if before == after {
            continue;
        }
        if let Some(distance) = offset(&before, &after, 25) {
            *vote = distance;
        }
    }
    let mut agreed = None;
    for (index, &distance) in votes.iter().enumerate() {
        if distance == 0 || !votes[..index].contains(&distance) {
            continue;
        }
        if agreed.is_some_and(|previous| previous != distance) {
            return None;
        }
        agreed = Some(distance);
    }
    if agreed.is_some() {
        return agreed;
    }
    // 滚动条或一小段悬停高亮变化不等于页面滚动，继续保留原基准帧。
    let mut changed = old
        .iter()
        .zip(new)
        .enumerate()
        .filter(|(_, (a, b))| a[1..STRIPS - 1] != b[1..STRIPS - 1]);
    let Some((first, _)) = changed.next() else {
        return Some(0);
    };
    let last = changed.next_back().map_or(first, |(y, _)| y);
    if last - first < old.len() / 10 {
        return Some(0);
    }
    None
}

// 只接受唯一可信的位移。至少保留 1/3 重叠，并要求确实有移动的纹理，避免白边误匹配。
fn offset<T: Eq>(old: &[T], new: &[T], miss_percent: usize) -> Option<usize> {
    let h = old.len();
    // 浏览器工具栏可能超过选区的 10%。仅在固定边缘连续相同时放宽裁剪，
    // 且两端各不超过重叠区的四分之一，确保接缝仍在滚动内容内。
    let fixed_top = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let fixed_bottom = old
        .iter()
        .zip(new)
        .rev()
        .take_while(|(a, b)| a == b)
        .count();
    let mut found = None;
    for shift in 1..=h * 2 / 3 {
        let overlap = h - shift;
        let start = fixed_top.max(h / 10).min(overlap / 4);
        let end = overlap - fixed_bottom.max(h / 10).min(overlap / 4);
        let span = end - start;
        let mut misses = 0;
        let mut detail = 0;
        let step = span.div_ceil(128);
        let samples = span.div_ceil(step);
        for y in (start..end).step_by(step) {
            if old[y + shift] != new[y] {
                misses += 1;
                if misses > samples * miss_percent / 100 {
                    break;
                }
            } else if new[y] != old[y] && new[y] != new[y - 1] {
                detail += 1;
            }
        }
        if misses > samples * miss_percent / 100 || detail < (samples / 20).max(4) {
            continue;
        }
        // 抽样只做初筛。周期性内容可能恰巧在所有抽样行一致。
        if step > 1 {
            let mismatched = (start..end).filter(|&y| old[y + shift] != new[y]).count();
            if mismatched > span * miss_percent / 100 {
                continue;
            }
        }
        if found.is_some() {
            return None;
        }
        found = Some(shift);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: usize = 96;
    const STRIDE: usize = WIDTH * 4;
    const HEIGHT: usize = 180;

    fn area(w: i32, h: i32) -> RECT {
        RECT {
            left: -2048,
            top: -320,
            right: w - 2048,
            bottom: h - 320,
        }
    }

    fn page(start: usize, height: usize) -> Vec<u8> {
        let mut pixels = Vec::new();
        for y in start..start + height {
            for x in 0..WIDTH {
                pixels.extend_from_slice(&[x as u8, y as u8, (y >> 8) as u8, 0]);
            }
        }
        pixels
    }

    fn stable(stitch: &mut Stitch, frame: &[u8]) -> &'static str {
        stitch.observe(frame).unwrap();
        stitch.observe(frame).unwrap()
    }

    #[test]
    fn place_bar_on_negative_monitor_outside_capture_when_possible() {
        let work = area(1920, 1080);
        let (_, y) = place(area(1400, 700), work, 440, 42);
        assert!(y >= 380 && y + 42 <= work.bottom);
        let (x, y) = place(area(1400, 1080), work, 440, 42);
        assert!(x >= -648 && x + 440 <= work.right);
        assert!((work.top..=work.bottom - 42).contains(&y));
        let (x, y) = place(work, work, 440, 42);
        assert!((work.left..=work.right - 440).contains(&x));
        assert!((work.top..=work.bottom - 42).contains(&y));
    }

    #[test]
    fn selection_border_leaves_the_entire_scroll_area_open() {
        let r = area(1200, 900);
        for edge in borders(r, 3) {
            assert!(
                edge.right <= r.left
                    || edge.left >= r.right
                    || edge.bottom <= r.top
                    || edge.top >= r.bottom
            );
        }
    }

    #[test]
    fn scrolling_below_a_tall_fixed_header_keeps_it_once() {
        let mut stitch = Stitch::new(area(WIDTH as i32, 900)).unwrap();
        for start in [0, 300, 600] {
            let mut frame = page(start, 900);
            frame[..120 * STRIDE].fill(80);
            stitch.observe(&frame).unwrap();
        }
        let mut expected = page(0, 1500);
        expected[..120 * STRIDE].fill(80);
        for alpha in expected.iter_mut().skip(3).step_by(4) {
            *alpha = 255;
        }
        assert!(stitch.image.pixels == expected);
    }

    #[test]
    fn continuous_scroll_keeps_the_first_and_last_frame_without_a_pause() {
        let mut stitch = Stitch::new(area(WIDTH as i32, HEIGHT as i32)).unwrap();
        for start in [0, 20, 44, 44, 127, 128, 204, 300] {
            stitch.observe(&page(start, HEIGHT)).unwrap();
            assert_eq!(stitch.image.height as usize, HEIGHT + start);
        }
        let mut expected = page(0, HEIGHT + 300);
        for alpha in expected.iter_mut().skip(3).step_by(4) {
            *alpha = 255;
        }
        let Some(Output::Long(image)) = stitch.finish() else {
            panic!("完成长截图应返回可复制并预览的整张长图");
        };
        assert_eq!(image.pixels, expected);
    }

    #[test]
    fn fixed_sidebar_hover_and_scrollbar_do_not_block_the_moving_body() {
        let mut stitch = Stitch::new(area(WIDTH as i32, HEIGHT as i32)).unwrap();
        for start in [0, 40, 95, 168] {
            let mut frame = page(start, HEIGHT);
            for (y, row) in frame.chunks_exact_mut(STRIDE).enumerate() {
                row[..24 * 4].fill(y as u8);
                row[86 * 4..].fill((y + 2 * start) as u8);
                if (45..60).contains(&y) {
                    row[24 * 4..86 * 4].fill(203);
                }
            }
            stitch.observe(&frame).unwrap();
            assert_eq!(stitch.image.height as usize, HEIGHT + start);
        }
        // 检查拼接后未遮挡的正文像素，而不只检查累计高度。
        for y in [10, 100, 160, 265, 340] {
            let pos = y * STRIDE + 48 * 4;
            assert_eq!(
                &stitch.image.pixels[pos..pos + 4],
                &[48, y as u8, (y >> 8) as u8, 255]
            );
        }
    }

    #[test]
    fn scrollbar_and_hover_changes_do_not_request_a_rollback() {
        let mut stitch = Stitch::new(area(WIDTH as i32, HEIGHT as i32)).unwrap();
        let mut frame = page(0, HEIGHT);
        stitch.observe(&frame).unwrap();
        for row in frame.chunks_exact_mut(STRIDE) {
            row[86 * 4..].fill(29);
        }
        assert_eq!(stitch.observe(&frame).unwrap(), READY);
        frame[40 * STRIDE..55 * STRIDE].fill(24);
        assert_eq!(stitch.observe(&frame).unwrap(), READY);
        assert_eq!(stitch.image.height, HEIGHT as u32);
        assert_eq!(stitch.observe(&page(35, HEIGHT)).unwrap(), JOINED);
        assert_eq!(stitch.image.height, (HEIGHT + 35) as u32);
    }

    #[test]
    fn competing_scroll_distances_are_not_joined() {
        let mut stitch = Stitch::new(area(WIDTH as i32, HEIGHT as i32)).unwrap();
        stitch.observe(&page(0, HEIGHT)).unwrap();
        let mut frame = page(32, HEIGHT);
        let other = page(63, HEIGHT);
        for (row, second) in frame
            .chunks_exact_mut(STRIDE)
            .zip(other.chunks_exact(STRIDE))
        {
            row[STRIDE / 2..].copy_from_slice(&second[STRIDE / 2..]);
        }
        assert_eq!(stitch.observe(&frame).unwrap(), UNMATCHED);
        assert_eq!(stitch.image.height, HEIGHT as u32);
    }

    #[test]
    fn failed_or_reverse_scroll_does_not_lose_last_good_frame() {
        let mut stitch = Stitch::new(area(WIDTH as i32, HEIGHT as i32)).unwrap();
        stable(&mut stitch, &page(50, HEIGHT));
        for start in [0, 200, 600] {
            assert_eq!(stable(&mut stitch, &page(start, HEIGHT)), UNMATCHED);
        }
        stable(&mut stitch, &page(106, HEIGHT));
        assert_eq!(stitch.image.height, (HEIGHT + 56) as u32);
    }

    #[test]
    fn ignore_fixed_edges_and_reject_ambiguous_patterns() {
        let mut stitch = Stitch::new(area(WIDTH as i32, HEIGHT as i32)).unwrap();
        for start in [0, 60] {
            let mut frame = page(start, HEIGHT);
            frame[..10 * STRIDE].fill(80);
            frame[(HEIGHT - 10) * STRIDE..].fill(90);
            stable(&mut stitch, &frame);
        }
        assert_eq!(stitch.image.height, 240);
        assert_eq!(stitch.image.pixels[179 * STRIDE + 1], 179);
        let repeating: Vec<_> = (0..HEIGHT).map(|y| (y % 12) as u64).collect();
        let mut shifted = repeating.clone();
        shifted.rotate_left(5);
        assert_eq!(offset(&repeating, &shifted, 5), None);
        assert_eq!(offset(&repeating, &shifted, 25), None);
        assert_eq!(offset(&[0; HEIGHT], &[0; HEIGHT], 5), None);
    }

    #[test]
    fn matching_sample_lines_alone_cannot_prove_overlap() {
        let old: Vec<u64> = (0..640).collect();
        let mut new = vec![0; 640];
        for y in (64..448).step_by(3) {
            new[y] = old[y + 128];
        }
        assert_eq!(offset(&old, &new, 5), None);
        assert_eq!(offset(&old, &new, 25), None);
    }

    #[test]
    fn enforce_dimension_and_byte_limits_before_allocating() {
        for (w, h) in [
            (0, 100),
            (128, -2),
            (65537, 100),
            (200, 65537),
            (16384, 4097),
        ] {
            assert!(Stitch::new(area(w, h)).is_err());
        }
        assert_eq!(Stitch::new(area(4096, 4096)).unwrap().limit, 16384);
        let mut stitch = Stitch::new(area(WIDTH as i32, HEIGHT as i32)).unwrap();
        assert_eq!(stitch.limit, 65536);
        stitch.limit = HEIGHT + 5;
        stable(&mut stitch, &page(0, HEIGHT));
        assert_eq!(stable(&mut stitch, &page(40, HEIGHT)), FULL);
        assert_eq!(stitch.image.pixels.len(), (HEIGHT + 5) * STRIDE);
        assert_eq!(stitch.image.pixels[184 * STRIDE + 1], 184);
    }
}
