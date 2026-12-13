//! 窗口只产生请求。识别、保存和写剪贴板交给主循环，排队时不持有原图。
use super::*;
use opaste::OcrWord;
use std::collections::VecDeque;
use std::rc::Weak;
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;

pub enum Request {
    Text(String),
    Image(Target),
    Save(Target),
    Detect(Target),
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
