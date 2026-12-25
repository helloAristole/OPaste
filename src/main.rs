#![windows_subsystem = "windows"]

mod capture;
mod clipboard;
mod history;
mod panel;
mod pin;
mod preferences;
mod recognition;
mod recorder;
mod settings;
mod source;
mod startup;
mod tray;
mod update;

use history::History;
use opaste::{Bitmap, Clip, Filter};
use panel::Action;
use pin::selection;
use recognition::Recognition;
use recorder::{Watch, Writer};
use std::fs;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{Receiver, TryRecvError};
use windows_sys::core::w;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const RETRY: usize = 1;
const OCR: usize = 2;
const FINISH_PROBE: usize = 3;
const THUMBNAILS: usize = 4;
const CONSENT: &str = "是否开启剪贴板历史？\n\n将从现在开始把文本、富文本、图片、文件路径及来源程序名和小图标保存在本机用户目录，数据库未加密。可随时从托盘暂停或清空。\n\n选择“否”仍可截图和贴图。";

fn main() -> std::process::ExitCode {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let arg = std::env::args_os().nth(1);
    let mode = arg.as_deref().and_then(|s| s.to_str());
    let result = match mode {
        Some("--smoke-test") => isolated(50, true),
        Some("--probe") => isolated(68_000, false),
        Some("--panel-probe") => isolated(12_000, true),
        Some("--after-update") => run(true),
        None => run(false),
        _ => Err("参数无效".into()),
    };
    if let Err(error) = result {
        if arg.is_none() || mode == Some("--after-update") {
            tray::message(&error, MB_ICONERROR);
        }
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

fn data_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or("找不到本地应用数据目录")?;
    let dir = PathBuf::from(base).join("OPaste");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn recording_enabled(dir: &Path) -> Result<bool, String> {
    let path = dir.join("recording.txt");
    match fs::read_to_string(&path) {
        Ok(value) => Ok(value.trim() == "on"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let enabled = tray::confirm(CONSENT);
            fs::write(path, if enabled { "on" } else { "off" }).map_err(|e| e.to_string())?;
            Ok(enabled)
        }
        Err(e) => Err(e.to_string()),
    }
}

fn run(after_update: bool) -> Result<(), String> {
    let Some(instance) = single_instance(after_update)? else {
        return Ok(());
    };
    if let Ok(path) = std::env::current_exe() {
        update::remove_retired(&path);
    }

    let dir = data_dir()?;
    let mut app = App::open(&dir)?;
    let enabled = recording_enabled(&dir)?;
    app.tray.listen(enabled)?;
    app.watch = Watch::new(enabled, sequence());
    app.tray.display(true)?;
    app.tray.register_keys();
    update::check_later(app.tray.hwnd);
    let (result, relaunch) = shutdown(app);
    drop(instance);
    if let Some(path) = relaunch {
        let _ = std::process::Command::new(path).arg("--after-update").spawn();
    }
    result
}

fn shutdown(mut app: App) -> (Result<(), String>, Option<PathBuf>) {
    let pump = app.pump(false);
    let relaunch = app.relaunch.take();
    let finished = app.writer.finish();
    let result = match (pump, finished) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), _) | (_, Err(error)) => Err(error),
    };
    (result, relaunch)
}

/// 更新交接时旧进程可能还握着锁。新进程稍等一下，避免刚打开就因为“已在运行”退出。
fn single_instance(wait: bool) -> Result<Option<OwnedHandle>, String> {
    let attempts = if wait { 50 } else { 1 };
    for _ in 0..attempts {
        let mutex = unsafe { CreateMutexW(null(), 0, w!("Local\\OPaste.SingleInstance")) };
        if mutex.is_null() {
            return Err("无法检查程序是否已启动".into());
        }
        let already_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if !already_running {
            return Ok(Some(unsafe { OwnedHandle::from_raw_handle(mutex) }));
        }
        unsafe { windows_sys::Win32::Foundation::CloseHandle(mutex) };
        if !wait {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    tray::message("OPaste 已运行，请从系统托盘打开。", MB_ICONINFORMATION);
    Ok(None)
}

/// 复用正式的窗口、数据库、工作线程和消息循环，不读取用户目录、桌面或剪贴板。
fn isolated(milliseconds: u32, panel: bool) -> Result<(), String> {
    let path = std::env::temp_dir().join(format!("opaste-probe-{}", std::process::id()));
    fs::create_dir(&path).map_err(|e| e.to_string())?;
    let result = (|| {
        let mut app = App::open(&path)?;
        app.writer.save(Clip::Text("OPaste 自检".into()))?;
        app.writer.flush()?;
        let (width, height) = if milliseconds > 1000 {
            (3840, 2160)
        } else {
            (320, 180)
        };
        app.writer.save(Clip::Image(Bitmap {
            width,
            height,
            pixels: vec![255; (width * height * 4) as usize],
        }))?;
        app.writer.flush()?;
        if app.history.list("", Filter::All, 0)?.len() != 2 {
            return Err("历史读写自检失败".into());
        }
        if milliseconds <= 1000 {
            // 只操作临时目录的副本，不注册全局快捷键，也不显示设置窗口。
            let mut draft = app.config.clone();
            draft.pin_ocr = false;
            app.preferences = Some(preferences::Window::hidden(&draft, false)?);
            app.settings_event(preferences::Action::Save)?;
            if app.preferences.is_some() || app.config != draft || settings::load(&path)? != draft {
                return Err("设置保存自检失败".into());
            }
        }
        if panel {
            for n in 0..30 {
                app.history.save(&Clip::Text(format!("面板自检 {n}")))?;
            }
            app.panel = Some(panel::Window::hidden(&app.history, null_mut())?);
        }
        app.timer(FINISH_PROBE, milliseconds)?;
        let result = app.pump(true);
        app.writer.finish()?;
        result
    })();
    fs::remove_dir_all(path).map_err(|e| e.to_string())?;
    result
}

fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

struct PendingOcr {
    job: Recognition,
    target: OcrTarget,
}

enum OcrTarget {
    Clipboard {
        clipboard_sequence: u32,
        session: u64,
    },
    Pin(pin::Target),
    Preview(panel::PreviewTarget),
}

struct App {
    panel: Option<panel::Window>,
    preferences: Option<preferences::Window>,
    tray: tray::Tray,
    history: History,
    writer: Writer,
    watch: Watch,
    config: settings::Settings,
    arrow_size: i32,
    text_size: i32,
    line_size: i32,
    dir: PathBuf,
    recognition: Option<PendingOcr>,
    thumbnails: Option<Receiver<(i64, Bitmap)>>,
    update_offer: Option<update::Offer>,
    relaunch: Option<PathBuf>,
}

impl App {
    fn open(dir: &Path) -> Result<Self, String> {
        let config = settings::load(dir)?;
        opaste::set_dark_mode(config.dark_mode);
        let tray = tray::Tray::create(config.keys)?;
        let history = History::open(dir, config.limits)?;
        let writer = Writer::start(History::open(dir, config.limits)?, tray.hwnd)?;
        panel::load_panel_size(dir);
        Ok(Self {
            panel: None,
            preferences: None,
            tray,
            history,
            writer,
            config,
            arrow_size: settings::load_arrow_size(dir),
            text_size: settings::load_text_size(dir),
            line_size: settings::load_line_size(dir),
            dir: dir.to_owned(),
            watch: Watch::new(false, 0),
            recognition: None,
            thumbnails: None,
            update_offer: None,
            relaunch: None,
        })
    }

    fn timer(&self, id: usize, millis: u32) -> Result<(), String> {
        if unsafe { SetTimer(self.tray.hwnd, id, millis, None) } == 0 {
            return Err("无法创建计时器".into());
        }
        Ok(())
    }

    // 仅在有任务时创建计时器。两类任务各自最多一份，快速切换页面不会堆积原图。
    fn start_panel_tasks(&mut self) {
        let Some(panel) = &mut self.panel else { return };
        // 面板和预览窗口都能接收滚轮，在消息处理结束后统一保存。
        if let Err(error) = panel.save_preview_layout(&self.history) {
            self.tray.notify(&format!("保存图片预览位置失败：{error}"));
        }
        let thumbnails = self
            .thumbnails
            .is_none()
            .then(|| panel.pending_thumbnails());
        let request = if self.recognition.is_none() {
            panel.preview_request()
        } else {
            None
        };
        if let Some(ids) = thumbnails.filter(|ids| !ids.is_empty()) {
            if let Ok(results) = History::rebuild_previews(&self.dir, ids) {
                if self.timer(THUMBNAILS, 60).is_ok() {
                    self.thumbnails = Some(results);
                }
            }
        }
        let Some((target, image)) = request else {
            return;
        };
        let result = Recognition::start_layout(image).and_then(|job| {
            self.timer(OCR, 100)?;
            Ok(job)
        });
        match result {
            Ok(job) => {
                self.recognition = Some(PendingOcr {
                    job,
                    target: OcrTarget::Preview(target),
                })
            }
            Err(error) => target.complete(Err(error)),
        }
    }

    fn pump(&mut self, isolated: bool) -> Result<(), String> {
        let mut msg = MSG::default();
        loop {
            // 先接收窗口过程产生的请求，避免在窗口回调里开文件对话框或写剪贴板。
            if !isolated {
                while let Some(request) = pin::next_request() {
                    if let Err(error) = self.pin_request(request) {
                        self.tray.notify(&error);
                    }
                }
                self.start_panel_tasks();
            }
            match unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } {
                -1 => return Err(std::io::Error::last_os_error().to_string()),
                0 => return Ok(()),
                _ => {}
            }
            if let Some(action) = self
                .preferences
                .as_ref()
                .and_then(|window| window.handle(&msg))
            {
                if let Err(error) = self.settings_event(action) {
                    if let Some(window) = &self.preferences {
                        window.error(&error);
                    } else {
                        self.tray.notify(&error);
                    }
                }
                continue;
            }
            if !isolated && self.panel.as_ref().is_some_and(|p| p.owns(&msg)) {
                match self.panel_event(&msg) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(error) => {
                        self.tray.notify(&error);
                        continue;
                    }
                }
            } else if msg.hwnd == self.tray.hwnd {
                if isolated && msg.message == WM_TIMER && msg.wParam == FINISH_PROBE {
                    return Ok(());
                }
                if !isolated {
                    if let Err(error) = self.event(&msg) {
                        self.tray.notify(&error);
                    }
                    if let Some(error) = self.writer.error() {
                        self.tray.notify(&error);
                    }
                }
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn event(&mut self, msg: &MSG) -> Result<(), String> {
        match msg.message {
            WM_CLIPBOARDUPDATE => self.record_change(),
            tray::SAVED => self.refresh_panel(),
            WM_TIMER if msg.wParam == RETRY => {
                unsafe { KillTimer(self.tray.hwnd, RETRY) };
                if self.watch.retry(sequence()) {
                    self.read_current()?;
                }
                Ok(())
            }
            WM_TIMER if msg.wParam == OCR => self.poll_ocr(),
            msg if msg == update::FOUND => {
                if let Some(offer) = update::take() {
                    let version = offer.version.clone();
                    self.update_offer = Some(offer);
                    self.tray
                        .notify(&format!("发现新版本 {version}，可在托盘菜单中更新"));
                }
                Ok(())
            }
            WM_TIMER if msg.wParam == THUMBNAILS => {
                if let (Some(panel), Some(results)) = (&mut self.panel, &self.thumbnails) {
                    match results.try_recv() {
                        Ok((id, image)) => {
                            panel.update_thumbnail(id, image);
                            return Ok(());
                        }
                        Err(TryRecvError::Empty) => return Ok(()),
                        Err(TryRecvError::Disconnected) => {}
                    }
                }
                self.thumbnails = None;
                unsafe { KillTimer(self.tray.hwnd, THUMBNAILS) };
                Ok(())
            }
            WM_HOTKEY | tray::EVENT => {
                let target = unsafe { GetForegroundWindow() };
                let mut command = msg.wParam;
                if msg.message == WM_HOTKEY {
                    let Some(mapped) = self.tray.hotkey_command(command) else {
                        return Ok(());
                    };
                    command = mapped;
                } else if command == tray::MENU {
                    command = self.tray.menu(
                        self.recognition.is_some(),
                        self.update_offer.as_ref().map(|offer| offer.version.as_str()),
                    );
                }
                let result = self.command(command, target);
                // 截图和系统菜单会临时接管消息循环，返回时核对最后一次复制。
                self.record_change()?;
                result
            }
            id if id != 0 && id == self.tray.restored => self.tray.display(true),
            _ => Ok(()),
        }
    }

    fn capture(&mut self) -> Result<Option<capture::Output>, String> {
        let previous_arrow = self.arrow_size;
        let previous_text = self.text_size;
        let previous_line = self.line_size;
        let result = capture::run(capture::Options {
            windows_only: self.config.windows_only,
            show_lens: self.config.show_lens,
            arrow_size: &mut self.arrow_size,
            text_size: &mut self.text_size,
            line_size: &mut self.line_size,
        });
        // 滚轮连续调节只写一次，偏好保存失败也不能丢弃截图。
        if self.arrow_size != previous_arrow {
            if let Err(error) = settings::save_arrow_size(&self.dir, self.arrow_size) {
                self.tray
                    .notify(&format!("箭头粗细仅在本次运行有效：{error}"));
            }
        }
        if self.text_size != previous_text {
            if let Err(error) = settings::save_text_size(&self.dir, self.text_size) {
                self.tray.notify(&format!("字号仅在本次运行有效：{error}"));
            }
        }
        if self.line_size != previous_line {
            if let Err(error) = settings::save_line_size(&self.dir, self.line_size) {
                self.tray.notify(&format!("线宽仅在本次运行有效：{error}"));
            }
        }
        result
    }

    fn install_update(&mut self) -> Result<(), String> {
        if self.update_offer.is_none() {
            match update::available() {
                Ok(offer) => self.update_offer = offer,
                Err(error) => {
                    tray::message(
                        &format!("暂时无法检查更新：{error}"),
                        MB_ICONWARNING,
                    );
                    return Ok(());
                }
            }
        }
        let Some(offer) = self.update_offer.clone() else {
            tray::message(
                &format!(
                    "没有发现新版本。当前是 v{}。",
                    env!("CARGO_PKG_VERSION")
                ),
                MB_ICONINFORMATION,
            );
            return Ok(());
        };
        let question = format!(
            "发现新版本 {}。更新会关闭 OPaste，完成后自动重新打开，本机历史会保留。是否现在更新？",
            offer.version
        );
        if !tray::confirm(&question) {
            return Ok(());
        }
        match update::stage(&offer) {
            Ok(path) => {
                self.relaunch = Some(path);
                unsafe { PostQuitMessage(0) };
            }
            Err(error) => {
                tray::message(
                    &format!("更新没有完成：{error}\n当前版本可以继续使用。"),
                    MB_ICONWARNING,
                );
            }
        }
        Ok(())
    }

    fn command(&mut self, command: usize, target: HWND) -> Result<(), String> {
        match command {
            tray::HISTORY => self.panel(target)?,
            tray::CAPTURE => match self.capture()? {
                Some(capture::Output::Copy(bitmap)) => {
                    self.copy_new(Clip::Image(bitmap), self.watch.session())?
                }
                Some(capture::Output::Long(bitmap)) => self.finish_long(bitmap)?,
                Some(capture::Output::Color(text)) => {
                    self.copy_new(Clip::Text(text), self.watch.session())?
                }
                Some(capture::Output::Stick(bitmap, overlay)) => {
                    let anchor = overlay.as_ref().map(|window| window.anchor);
                    let hwnd = pin::show_at(Clip::Image(bitmap), anchor, self.config.pin_ocr)?;
                    drop(overlay);
                    pin::raise(hwnd);
                }
                Some(capture::Output::Ocr(bitmap)) => self.start_ocr(bitmap)?,
                None => {}
            },
            tray::STICK => {
                // 主动贴图允许使用刚由 OPaste 复制的内容，自动记录仍跳过自身。
                let clip = clipboard::read(null_mut(), &self.config.excluded)?
                    .ok_or("当前内容不支持贴图，或已被隐私规则排除")?;
                pin::show(clip, self.config.pin_ocr)?;
            }
            tray::CANCEL_OCR => {
                if let Some(OcrTarget::Pin(target)) =
                    self.recognition.take().map(|pending| pending.target)
                {
                    target.cancel();
                }
                unsafe { KillTimer(self.tray.hwnd, OCR) };
            }
            tray::TOGGLE => self.toggle()?,
            tray::CLEAR
                if tray::confirm("清空未收藏且未置顶的历史？此操作不可撤销，不会删除原文件。") =>
            {
                self.writer.flush()?;
                self.history.clear()?;
                self.refresh_panel()?;
                unsafe { KillTimer(self.tray.hwnd, RETRY) };
                self.watch.reset(self.watch.enabled, sequence());
            }
            tray::SETTINGS => {
                if let Some(window) = &self.preferences {
                    window.activate();
                } else {
                    let mut window = preferences::Window::hidden(&self.config, self.watch.enabled)?;
                    match startup::read() {
                        Ok(command) => window.load_startup(command),
                        Err(error) => self.tray.notify(&error),
                    }
                    window.activate();
                    self.preferences = Some(window);
                }
            }
            tray::UPDATE => self.install_update()?,
            tray::EXIT => unsafe { PostQuitMessage(0) },
            _ => {}
        }
        Ok(())
    }

    fn settings_event(&mut self, action: preferences::Action) -> Result<(), String> {
        match action {
            preferences::Action::Handled => return Ok(()),
            preferences::Action::Toggle => return self.toggle(),
            preferences::Action::Close => {
                self.preferences = None;
                return Ok(());
            }
            preferences::Action::Save => {}
        }
        let Some(window) = &self.preferences else {
            return Ok(());
        };
        let next = window.read()?;
        if !window.confirm_changes(&self.config, &next) {
            return Ok(());
        }
        self.tray.update_keys(next.keys, || {
            startup::save(
                window.startup_command.as_deref(),
                window.startup_enabled(),
                || tray::confirm("开机自启目前指向另一个位置的 OPaste。\n\n是否改用当前版本？选择“否”会保留原路径，其他设置照常保存。"),
                || next.save(&self.dir, &self.config),
            )
        })?;
        let limits_changed = self.config.limits != next.limits;
        self.config = next;
        opaste::set_dark_mode(self.config.dark_mode);
        if let Some(panel) = &self.panel {
            panel.redraw();
        }
        self.preferences = None;
        if limits_changed {
            self.history.limits = self.config.limits;
            self.writer.set_limits(self.config.limits)?;
        }
        Ok(())
    }

    fn toggle(&mut self) -> Result<(), String> {
        let enabled = !self.watch.enabled;
        if enabled && !tray::confirm(CONSENT) {
            return Ok(());
        }
        let path = self.dir.join("recording.txt");
        self.tray.listen(enabled)?;
        self.watch.reset(enabled, sequence());
        if let Some(panel) = &mut self.panel {
            panel.set_recording(enabled);
        }
        if let Some(window) = &self.preferences {
            window.set_recording(enabled);
        }
        unsafe { KillTimer(self.tray.hwnd, RETRY) };
        let saved = fs::write(path, if enabled { "on" } else { "off" });
        self.tray.display(false)?;
        if let Err(e) = saved {
            tray::message(
                &format!("记录开关只在本次启动生效，无法保存：{e}"),
                MB_ICONWARNING,
            );
        }
        Ok(())
    }

    fn record_change(&mut self) -> Result<(), String> {
        if self.watch.enabled && self.watch.changed(sequence()) {
            unsafe { KillTimer(self.tray.hwnd, RETRY) };
            self.read_current()?;
        }
        Ok(())
    }

    fn read_current(&self) -> Result<(), String> {
        match clipboard::read_with_source(self.tray.hwnd, &self.config.excluded) {
            Ok(Some((clip, path))) => {
                self.writer
                    .save_from(clip, path, self.history.collection_id()?)
            }
            Ok(None) => Ok(()),
            Err(e) if e == "剪贴板正忙" => self.timer(RETRY, 45),
            Err(e) => Err(e),
        }
    }

    fn copy_new(&self, clip: Clip, session: u64) -> Result<(), String> {
        clipboard::write(self.tray.hwnd, &clip)?;
        if self.watch.can_record(session) {
            self.writer
                .save_from(clip, "opaste.exe".into(), self.history.collection_id()?)?;
        }
        Ok(())
    }

    fn finish_long(&self, image: Bitmap) -> Result<(), String> {
        let copied = clipboard::write_image(self.tray.hwnd, &image);
        // 只有启用历史时才给异步写入线程一份独立像素。复制失败也保留原图供预览和另存。
        let recorded = if copied.is_ok() && self.watch.enabled {
            let mut pixels = Vec::new();
            pixels
                .try_reserve_exact(image.pixels.len())
                .map_err(|_| "内存不足，长截图未写入历史")?;
            pixels.extend_from_slice(&image.pixels);
            self.writer.save_from(
                Clip::Image(Bitmap {
                    width: image.width,
                    height: image.height,
                    pixels,
                }),
                "opaste.exe".into(),
                self.history.collection_id()?,
            )
        } else {
            Ok(())
        };
        // 完成预览不启动整张长图的自动 OCR。
        let preview = pin::show(Clip::Image(image), false);
        copied.and(recorded).and(preview)
    }

    fn panel(&mut self, target: HWND) -> Result<(), String> {
        // 热键消息可能先于剪贴板通知到达，先完成已接受的写入。
        self.record_change()?;
        self.writer.flush()?;
        if let Some(window) = &mut self.panel {
            window.refresh(&self.history)?;
            window.activate(target);
        } else {
            let mut window = panel::Window::hidden(&self.history, target)?;
            window.set_recording(self.watch.enabled);
            window.activate(target);
            self.panel = Some(window);
        }
        Ok(())
    }

    fn refresh_panel(&mut self) -> Result<(), String> {
        if let Some(window) = &mut self.panel {
            window.refresh(&self.history)?;
        }
        Ok(())
    }

    fn panel_event(&mut self, msg: &MSG) -> Result<bool, String> {
        let Some(window) = &mut self.panel else {
            return Ok(false);
        };
        let action = window.handle(msg, &mut self.history)?;
        let target = window.target;
        let pinned = window.pinned();
        match action {
            Action::Dispatch => return Ok(false),
            Action::Handled => {}
            Action::Close => self.panel = None,
            Action::CopySelection => {
                if let Some(text) = window.selected_text() {
                    self.copy_selected_text(text)?;
                }
            }
            Action::Settings => self.command(tray::SETTINGS, target)?,
            Action::Pin(id) => {
                let scope = window.current_filter();
                self.history.toggle_scoped(id, true, scope)?;
                self.refresh_panel()?;
            }
            Action::Favorite(id) => {
                self.history.toggle(id, false)?;
                self.refresh_panel()?;
            }
            Action::Delete(id) => window.request_delete(id),
            Action::ConfirmedDelete(id) => {
                self.history.delete(id)?;
                self.refresh_panel()?;
            }
            _ => {
                if !pinned {
                    self.panel = None;
                }
                self.output(action, target)?;
            }
        }
        if matches!(
            msg.message,
            WM_RBUTTONDOWN | WM_RBUTTONUP | WM_LBUTTONDOWN | WM_KEYDOWN
        ) {
            self.record_change()?;
        }
        Ok(true)
    }

    fn output(&mut self, action: Action, target: HWND) -> Result<(), String> {
        match action {
            Action::Stick(id) => pin::show(self.history.get(id)?, self.config.pin_ocr),
            Action::Ocr(id) => {
                let Clip::Image(bitmap) = self.history.get(id)? else {
                    return Err("只能识别图片".into());
                };
                self.start_ocr(bitmap)
            }
            Action::Paste(id) | Action::Plain(id) | Action::Copy(id) => {
                let mut clip = self.history.get(id)?;
                if matches!(action, Action::Plain(_)) {
                    clip = match clip {
                        Clip::Rich { text, .. } => Clip::Text(text),
                        Clip::Files(paths) => Clip::Text(paths.join("\r\n")),
                        Clip::Text(_) => clip,
                        Clip::Image(_) => return Err("请先对图片执行文字识别".into()),
                    };
                }
                if let Clip::Files(files) = &clip {
                    if files.iter().any(|p| !Path::new(p).exists()) {
                        return Err("部分文件已移动或不可访问".into());
                    }
                }
                clipboard::write(self.tray.hwnd, &clip)?;
                if !matches!(action, Action::Copy(_)) {
                    clipboard::paste(target)?;
                }
                Ok(())
            }
            _ => Err("无效的输出操作".into()),
        }
    }

    fn pin_request(&mut self, request: pin::Request) -> Result<(), String> {
        match request {
            pin::Request::Text(text) => self.copy_selected_text(text),
            pin::Request::Image(target) => {
                let image = target.image()?;
                clipboard::write_image(self.tray.hwnd, &image)
            }
            pin::Request::Save(target) => {
                let image = target.image()?;
                capture::save::save_as(&image)
            }
            pin::Request::Edit(target) => {
                let image = target.image()?;
                let (owner, place, zoom, pan) = target.placement()?;
                let (arrow, text, line) = (self.arrow_size, self.text_size, self.line_size);
                let edited = capture::edit_image(
                    &image,
                    owner,
                    place,
                    zoom,
                    pan,
                    &mut self.arrow_size,
                    &mut self.text_size,
                    &mut self.line_size,
                )?;
                // 新图同步画到原贴图后，再关闭覆盖在上面的编辑窗口。
                let result = if let Some((image, overlay)) = edited {
                    let result = target.replace_image(image);
                    drop(overlay);
                    result
                } else {
                    Ok(())
                };
                if self.arrow_size != arrow {
                    let _ = settings::save_arrow_size(&self.dir, self.arrow_size);
                }
                if self.text_size != text {
                    let _ = settings::save_text_size(&self.dir, self.text_size);
                }
                if self.line_size != line {
                    let _ = settings::save_line_size(&self.dir, self.line_size);
                }
                result
            }
            pin::Request::Detect(target) => {
                if target.closed() {
                    return Ok(());
                }
                if self.recognition.is_some() {
                    target.retry();
                    return Ok(());
                }
                let start = target.image().and_then(Recognition::start_layout);
                let job = match start {
                    Ok(job) => job,
                    Err(error) => return target.complete(Err(error)).map(|_| ()),
                };
                if let Err(error) = self.timer(OCR, 100) {
                    target.cancel();
                    return Err(error);
                }
                self.recognition = Some(PendingOcr {
                    job,
                    target: OcrTarget::Pin(target),
                });
                Ok(())
            }
        }
    }

    fn copy_selected_text(&self, text: String) -> Result<(), String> {
        if text.is_empty() {
            return Err("未识别到可复制的文字".into());
        }
        clipboard::write(self.tray.hwnd, &Clip::Text(text))
    }

    fn start_ocr(&mut self, bitmap: Bitmap) -> Result<(), String> {
        // 用户主动发起的截图识别优先于贴图后台检测。
        if self
            .recognition
            .as_ref()
            .is_some_and(|pending| !matches!(pending.target, OcrTarget::Clipboard { .. }))
        {
            if let Some(OcrTarget::Pin(target)) =
                self.recognition.take().map(|pending| pending.target)
            {
                target.retry();
            }
            unsafe { KillTimer(self.tray.hwnd, OCR) };
        }
        if self.recognition.is_some() {
            return Err("已有识别任务，可在托盘菜单取消".into());
        }
        let job = Recognition::start(bitmap)?;
        self.timer(OCR, 100)?;
        self.recognition = Some(PendingOcr {
            job,
            target: OcrTarget::Clipboard {
                clipboard_sequence: sequence(),
                session: self.watch.session(),
            },
        });
        Ok(())
    }

    fn poll_ocr(&mut self) -> Result<(), String> {
        let Some(pending) = &mut self.recognition else {
            return Ok(());
        };
        if let OcrTarget::Preview(target) = &pending.target {
            if !target.closed() {
                let Some(result) = pending.job.poll_layout() else {
                    return Ok(());
                };
                target.complete(result);
            }
            unsafe { KillTimer(self.tray.hwnd, OCR) };
            self.recognition = None;
            return Ok(());
        }
        if let OcrTarget::Pin(target) = &pending.target {
            let result = if target.closed() {
                Ok(None)
            } else {
                let Some(words) = pending.job.poll_layout() else {
                    return Ok(());
                };
                target.complete(words)
            };
            unsafe { KillTimer(self.tray.hwnd, OCR) };
            self.recognition = None;
            if let Some((text, original)) = result? {
                if original != sequence()
                    && !tray::confirm("识别期间剪贴板已变化。要用贴图文字替换当前内容吗？")
                {
                    return Ok(());
                }
                self.copy_selected_text(text)?;
                self.tray.notify("贴图文字已复制");
            }
            return Ok(());
        }
        let Some(result) = pending.job.poll() else {
            return Ok(());
        };
        let OcrTarget::Clipboard {
            clipboard_sequence: original,
            session,
        } = pending.target
        else {
            unreachable!()
        };
        unsafe { KillTimer(self.tray.hwnd, OCR) };
        self.recognition = None;
        let text = result?;
        if text.trim().is_empty() {
            return Err("没有识别到文字".into());
        }
        if sequence() != original
            && !tray::confirm("识别期间剪贴板已变化。要用识别结果替换当前内容吗？")
        {
            return Ok(());
        }
        self.copy_new(Clip::Text(text), session)?;
        self.tray.notify("识别结果已复制");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_applies_limits_in_queue_order_without_restart() {
        let dir = std::env::temp_dir().join(format!("opaste-writer-limits-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let mut limits = opaste::Limits::default();
        let history = History::open(&dir, limits).unwrap();
        let writer = Writer::start(History::open(&dir, limits).unwrap(), null_mut()).unwrap();
        writer.save(Clip::Text("旧记录".into())).unwrap();
        limits.per_kind = 1;
        writer.set_limits(limits).unwrap();
        writer.flush().unwrap();
        assert_eq!(history.list("", Filter::All, 0).unwrap().len(), 1);
        writer.save(Clip::Text("新记录".into())).unwrap();
        writer.flush().unwrap();
        let rows = history.list("", Filter::All, 0).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(matches!(history.get(rows[0].id).unwrap(), Clip::Text(s) if s == "新记录"));
        writer.finish().unwrap();
        drop(history);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn screenshot_survives_clipboard_roundtrip() {
        let frame = capture::Frame::synthetic(2, 1, &[1, 2, 3, 255, 4, 5, 6, 255]).unwrap();
        let mut editor = capture::Editor::new(2, 1);
        editor.apply(capture::Action::Full);
        editor.apply(capture::Action::Copy);
        let Some(capture::Output::Copy(image)) = frame.finish(&editor).unwrap() else {
            panic!("全屏复制必须返回位图");
        };
        let bytes = clipboard::formats::encode_dib(&image).unwrap();
        assert_eq!(clipboard::formats::decode_dib(&bytes).unwrap(), image);
    }

    #[test]
    fn clearing_or_pausing_invalidates_pending_work() {
        let mut watch = Watch::new(true, 1);
        assert!(watch.changed(2));
        let before_clear = watch.session();
        watch.reset(true, 2);
        assert!(!watch.retry(2));
        assert!(!watch.changed(2));
        assert!(!watch.can_record(before_clear));
        assert!(watch.can_record(watch.session()));
        watch.reset(false, 3);
        let during_pause = watch.session();
        watch.reset(true, 4);
        assert!(!watch.can_record(during_pause));
        assert!(watch.changed(5));
    }

    #[test]
    fn pause_and_resume_must_not_backfill() {
        let mut watch = Watch::new(true, 12);
        assert!(!watch.changed(12));
        assert!(watch.changed(13));
        assert!(!watch.changed(13));
        watch = Watch::new(false, 13);
        assert!(!watch.changed(14));
        watch = Watch::new(true, 14);
        assert!(!watch.changed(14));
        assert!(watch.changed(15));
    }

    #[test]
    fn old_retry_must_not_read_new_clipboard() {
        let mut watch = Watch::new(true, 7);
        assert!(watch.changed(8));
        assert!(watch.retry(8));
        assert!(!watch.retry(9));
        assert!(watch.changed(9));
        for _ in 0..3 {
            assert!(watch.retry(9));
        }
        assert!(!watch.retry(9));
    }
}
