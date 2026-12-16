//! 窗口只产生请求。识别、保存和写剪贴板交给主循环，排队时不持有原图。
use super::*;
use opaste::OcrWord;
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;

pub enum Request {
    Text(String),
    Image(Target),
    Save(Target),
    Detect(Target),
    Edit(Target),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Intent {
    Detect,
    SelectAll,
    CopyText(u32),
}

thread_local! {
    static REQUESTS: RefCell<VecDeque<Request>> = const { RefCell::new(VecDeque::new()) };
}

fn enqueue(request: Request) {
    REQUESTS.with_borrow_mut(|queue| queue.push_back(request));
    unsafe { PostMessageW(null_mut(), WM_NULL, 0, 0) };
}

pub(super) fn request_edit(pin: &Rc<Pin>) {
    enqueue(Request::Edit(Target(Rc::downgrade(pin))));
}

pub fn next_request() -> Option<Request> {
    REQUESTS.with_borrow_mut(VecDeque::pop_front)
}

pub struct Target(Weak<Pin>);

impl Target {
    fn live(&self) -> Option<Rc<Pin>> {
        self.0.upgrade().filter(|pin| !pin.closed.get())
    }

    pub fn closed(&self) -> bool {
        self.live().is_none()
    }

    pub fn replace_image(&self, image: Bitmap) -> Result<(), String> {
        let pin = self.live().ok_or("贴图已关闭")?;
        let Content::Picture(picture) = &pin.content else {
            return Err("不是图片贴图".into());
        };
        if image.width as i32 != picture.original.0 || image.height as i32 != picture.original.1 {
            return Err("编辑结果尺寸不一致".into());
        }
        // 旧缩略图任务即使稍后完成，也不能覆盖编辑结果。
        unsafe { KillTimer(pin.hwnd.get(), RESAMPLE) };
        drop(picture.task.take());
        picture.display.replace(Arc::new(image));
        picture.enlarged.replace(None);
        picture.source.replace(None);
        picture.selection.replace(None);
        unsafe {
            InvalidateRect(pin.hwnd.get(), null(), 0);
            UpdateWindow(pin.hwnd.get());
        }
        Ok(())
    }

    pub fn placement(&self) -> Result<(HWND, RECT, f64, (i32, i32)), String> {
        let pin = self.live().ok_or("贴图已关闭")?;
        let Content::Picture(picture) = &pin.content else {
            return Err("不是图片贴图".into());
        };
        let mut rect = RECT::default();
        unsafe {
            if GetWindowRect(pin.hwnd.get(), &mut rect) == 0 {
                return Err("无法读取贴图位置".into());
            }
        }
        Ok((pin.hwnd.get(), rect, pin.zoom.get(), picture.pan.get()))
    }

    pub fn image(&self) -> Result<Arc<Bitmap>, String> {
        let pin = self.live().ok_or("贴图已关闭")?;
        let Content::Picture(picture) = &pin.content else {
            return Err("不是图片贴图".into());
        };
        picture.full_image()
    }

    pub fn retry(&self) {
        let Some(pin) = self.live() else { return };
        if let Content::Picture(picture) = &pin.content {
            picture.detecting.set(false);
            unsafe {
                SetTimer(pin.hwnd.get(), DETECT, 500, None);
            }
        }
    }

    pub fn cancel(&self) {
        if let Some(pin) = self.live() {
            if let Content::Picture(picture) = &pin.content {
                picture.detecting.set(false);
                picture.intent.set(Intent::Detect);
            }
        }
    }

    /// 自动识别只设置文字层。仅显式复制命令能产生待写入的文本和剪贴板序号。
    pub fn complete(
        &self,
        result: Result<Vec<OcrWord>, String>,
    ) -> Result<Option<(String, u32)>, String> {
        let Some(pin) = self.live() else {
            return Ok(None);
        };
        let Content::Picture(picture) = &pin.content else {
            return Ok(None);
        };
        picture.detecting.set(false);
        let intent = picture.intent.replace(Intent::Detect);
        let words = match result {
            Ok(words) => words,
            Err(_) if intent == Intent::Detect => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut selection = Selection::new(words, picture.original);
        if intent == Intent::SelectAll {
            selection.select_all();
            if !selection.has_selection() {
                return Err("未识别到文字".into());
            }
        }
        let copy = match intent {
            Intent::CopyText(sequence) => Some((selection.all_text(), sequence)),
            _ => None,
        };
        picture.selection.replace(Some(selection));
        // 自动检测只更新命中区域，只有全选才需要重绘高亮。
        if intent == Intent::SelectAll {
            unsafe {
                InvalidateRect(pin.hwnd.get(), null(), 0);
            }
        }
        Ok(copy)
    }
}

impl Pin {
    pub(super) fn detect(self: &Rc<Self>, intent: Intent) {
        let Content::Picture(picture) = &self.content else {
            return;
        };
        if intent != Intent::Detect {
            picture.intent.set(intent);
        }
        if picture.selection.borrow().is_some() || picture.detecting.replace(true) {
            return;
        }
        enqueue(Request::Detect(Target(Rc::downgrade(self))));
    }

    pub(super) fn save(self: &Rc<Self>) {
        enqueue(Request::Save(Target(Rc::downgrade(self))));
    }

    pub(super) fn copy_image(self: &Rc<Self>) {
        enqueue(Request::Image(Target(Rc::downgrade(self))));
    }

    pub(super) unsafe fn copy(self: &Rc<Self>, text_only: bool) {
        match &self.content {
            Content::Note(note) => enqueue(Request::Text(note.selected_or_all())),
            Content::Picture(pic) => {
                let selection = pic.selection.borrow();
                if text_only || pic.intent.get() == Intent::SelectAll {
                    if let Some(text) = selection.as_ref().map(Selection::all_text) {
                        enqueue(Request::Text(text));
                    } else {
                        self.detect(Intent::CopyText(GetClipboardSequenceNumber()));
                    }
                } else if let Some(text) = selection.as_ref().and_then(Selection::selected) {
                    enqueue(Request::Text(text));
                } else {
                    self.copy_image();
                }
            }
        }
    }

    pub(super) unsafe fn select_all(self: &Rc<Self>) {
        match &self.content {
            Content::Note(note) => {
                note.focus();
                note.select_all();
            }
            Content::Picture(pic) => {
                pic.selectable.set(true);
                if pic.selection.borrow().is_none() {
                    self.detect(Intent::SelectAll);
                    return;
                }
                if let Some(selection) = pic.selection.borrow_mut().as_mut() {
                    selection.select_all();
                }
                InvalidateRect(self.hwnd.get(), null(), 0);
            }
        }
    }
}
