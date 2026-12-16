//! 只在隐藏窗口上派发消息，截取操作请求，不打开系统剪贴板。
use super::*;
use opaste::OcrWord;

#[test]
fn a_capture_stays_in_place_and_has_no_system_caption() {
    assert_eq!(
        STYLE & WS_CAPTION,
        0,
        "贴图不应在选区上方再加一条系统标题栏"
    );
    let work = RECT {
        left: -1920,
        top: 0,
        right: 0,
        bottom: 1040,
    };
    let rect = place(POINT { x: -923, y: 188 }, (131, 53), work);
    assert_eq!(
        (rect.left, rect.top, rect.right, rect.bottom),
        (-923, 188, -792, 241)
    );
}

fn hidden_picture() -> Rc<Pin> {
    let image = Bitmap {
        width: 128,
        height: 64,
        pixels: [15, 35, 85, 255].repeat(128 * 64),
    };
    let pin = create_hidden(Clip::Image(image), Some(POINT { x: 120, y: 120 }), true).unwrap();
    let mut area = RECT::default();
    unsafe {
        assert_eq!(IsWindowVisible(pin.hwnd.get()), 0);
        GetClientRect(pin.hwnd.get(), &mut area);
    }
    assert_eq!((area.right, area.bottom), (128, 64));
    pin
}

fn words() -> Vec<OcrWord> {
    ["Hello", "World"]
        .into_iter()
        .enumerate()
        .map(|(i, s)| {
            let left = 4 + 60 * i as i32;
            OcrWord {
                line: 0,
                left,
                top: 5,
                right: left + 48,
                bottom: 25,
                text: s.into(),
            }
        })
        .collect()
}

fn detection() -> Target {
    let Some(Request::Detect(target)) = next_request() else {
        panic!("未收到识别请求")
    };
    target
}

#[test]
fn replacing_pixels_preserves_the_pin_and_its_viewport() {
    let pin = hidden_picture();
    let hwnd = pin.hwnd.get();
    unsafe { SendMessageW(hwnd, WM_TIMER, DETECT, 0) };
    let target = detection();
    let Content::Picture(picture) = &pin.content else { unreachable!() };
    pin.zoom.set(2.0);
    picture.pan.set((30, 16));
    let (_, before, _, _) = target.placement().unwrap();
    let mut image = (*target.image().unwrap()).clone();
    image.pixels[0] = 123;
    target.replace_image(image).unwrap();
    let (owner, after, zoom, pan) = target.placement().unwrap();
    assert_eq!(owner, hwnd);
    assert_eq!((before.left, before.top), (after.left, after.top));
    assert_eq!((zoom, pan), (2.0, (30, 16)));
    assert_eq!(target.image().unwrap().pixels[0], 123);
    unsafe {
        assert_eq!(IsWindowVisible(hwnd), 0);
        DestroyWindow(hwnd);
    }
}

#[test]
fn first_frame_covers_all_corners_and_highlight_stays_out_of_original() {
    let pin = hidden_picture();
    let Content::Picture(pic) = &pin.content else {
        unreachable!()
    };
    let area = RECT {
        left: 0,
        top: 0,
        right: 128,
        bottom: 64,
    };
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 128,
            biHeight: -64,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let mut bits = null_mut();
        let buffer = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        assert!(!dc.is_null() && !buffer.is_null());
        SelectObject(dc, buffer);
        PatBlt(dc, 0, 0, 128, 64, WHITENESS);
        paint_picture(dc, area, pic, 1.0, false);
        let color = 0x0f2355;
        for (x, y) in [(0, 0), (127, 0), (0, 63), (127, 63), (18, 16)] {
            assert_eq!(GetPixel(dc, x, y), color);
        }
        let mut text = Selection::new(words(), pic.original);
        text.begin(POINT { x: 18, y: 16 }, area);
        pic.selection.replace(Some(text));
        paint_picture(dc, area, pic, 1.0, false);
        assert_ne!(GetPixel(dc, 18, 16), color);
        assert_eq!(GetPixel(dc, 90, 16), color);
        assert_eq!(
            pic.full_image().unwrap().pixels,
            [15, 35, 85, 255].repeat(128 * 64)
        );
        DeleteDC(dc);
        DeleteObject(buffer);
        DestroyWindow(pin.hwnd.get());
    }
}

#[test]
fn automatic_detection_never_copies_and_ctrl_c_uses_selected_words() {
    let pin = hidden_picture();
    let hwnd = pin.hwnd.get();
    unsafe {
        SendMessageW(hwnd, WM_TIMER, DETECT, 0);
    }
    let target = detection();
    assert_eq!(target.complete(Ok(words())).unwrap(), None);
    assert!(next_request().is_none());
    let Content::Picture(pic) = &pin.content else {
        unreachable!()
    };
    let area = RECT {
        left: 0,
        top: 0,
        right: 128,
        bottom: 64,
    };
    assert!(pic
        .selection
        .borrow_mut()
        .as_mut()
        .unwrap()
        .begin(POINT { x: 72, y: 12 }, area));
    unsafe {
        SendMessageW(hwnd, WM_COPY, 0, 0);
    }
    assert!(matches!(next_request(),Some(Request::Text(text)) if text=="World"));
    unsafe {
        pin.select_all();
        pin.copy(false);
    }
    assert!(matches!(next_request(),Some(Request::Text(text)) if text=="Hello World"));
    unsafe {
        DestroyWindow(hwnd);
    }
    assert!(target.closed());
}

#[test]
fn copy_after_select_all_waits_for_pending_text_instead_of_copying_image() {
    let pin = hidden_picture();
    pin.detect(Intent::Detect);
    let pending = detection();
    unsafe {
        pin.select_all();
        pin.copy(false);
    }
    assert!(next_request().is_none());
    let (text, _) = pending.complete(Ok(words())).unwrap().unwrap();
    assert_eq!(text, "Hello World");
    unsafe {
        DestroyWindow(pin.hwnd.get());
    }
}

#[test]
fn zoom_opacity_and_highlights_never_change_copied_or_saved_pixels() {
    let pin = hidden_picture();
    let Content::Picture(pic) = &pin.content else {
        unreachable!()
    };
    let original = pic.full_image().unwrap();
    let png = encode(&original, &pic.cancel).unwrap();
    let small = preview(&png, (32, 16), &pic.cancel).unwrap();
    pic.display.replace(Arc::new(small));
    pic.source.replace(Some(Arc::new(png)));
    pin.zoom.set(0.25);
    pin.opacity.set(35);
    unsafe {
        pin.copy(false);
    }
    let Some(Request::Image(target)) = next_request() else {
        panic!("应复制图片")
    };
    assert_eq!(target.image().unwrap(), original);
    pin.save();
    let Some(Request::Save(target)) = next_request() else {
        panic!("应保存图片")
    };
    assert_eq!(target.image().unwrap(), original);
    unsafe {
        DestroyWindow(pin.hwnd.get());
    }
    assert!(target.image().is_err());
}

#[test]
fn detection_reuses_running_job_and_closed_pin_ignores_late_results() {
    let pin = hidden_picture();
    pin.detect(Intent::Detect);
    let target = detection();
    target.retry();
    pin.detect(Intent::Detect);
    let pending = detection();
    pin.detect(Intent::CopyText(92));
    assert!(next_request().is_none());
    assert_eq!(
        pending.complete(Ok(words())).unwrap(),
        Some(("Hello World".into(), 92))
    );
    target.cancel();
    unsafe {
        DestroyWindow(pin.hwnd.get());
    }
    assert_eq!(target.complete(Ok(words())).unwrap(), None);
    assert!(next_request().is_none());
}

#[test]
fn disabled_automatic_ocr_still_allows_manual_selection() {
    let clip = Clip::Image(Bitmap {
        width: 128,
        height: 64,
        pixels: vec![255; 128 * 64 * 4],
    });
    let pin = create_hidden(clip, Some(POINT { x: 120, y: 120 }), false).unwrap();
    unsafe {
        SendMessageW(pin.hwnd.get(), WM_TIMER, DETECT, 0);
        assert!(next_request().is_none());
        pin.select_all();
        detection().complete(Ok(words())).unwrap();
        pin.copy(false);
        assert!(matches!(next_request(), Some(Request::Text(text)) if text == "Hello World"));
        DestroyWindow(pin.hwnd.get());
    }
}

#[test]
fn zooming_in_restores_the_original_instead_of_stretching_the_preview() {
    let original = Bitmap {
        width: 4,
        height: 2,
        pixels: vec![
            10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255, 1, 2, 3, 255, 4,
            5, 6, 255, 7, 8, 9, 255, 11, 12, 13, 255,
        ],
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let png = encode(&original, &cancel).unwrap();
    let thumb = preview(&png, (2, 1), &cancel).unwrap();
    let picture = Picture {
        original: (4, 2),
        display: RefCell::new(Arc::new(thumb)),
        enlarged: RefCell::new(None),
        pan: Cell::new((0, 0)),
        source: RefCell::new(Some(Arc::new(png))),
        task: RefCell::new(None),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        selection: RefCell::new(None),
        selectable: Cell::new(false),
        detecting: Cell::new(false),
        intent: Cell::new(Intent::Detect),
    };
    let area = RECT {
        left: 0,
        top: 0,
        right: 4,
        bottom: 2,
    };
    assert!(picture.enlarging(area, 1.0));
    picture.restore_original();
    assert_eq!(picture.display_size(), (4, 2));
    assert_eq!(picture.display.borrow().pixels, original.pixels);
    assert!(picture.source.borrow().is_none());
}

#[test]
fn note_child_routes_copy_to_the_parent() {
    let pin = create_hidden(
        Clip::Text("先复制一段文字".into()),
        Some(POINT { x: 120, y: 120 }),
        false,
    )
    .unwrap();
    unsafe {
        let edit = GetWindow(pin.hwnd.get(), GW_CHILD);
        assert!(!edit.is_null());
        SendMessageW(edit, windows_sys::Win32::UI::Controls::EM_SETSEL, 1, 3);
        SendMessageW(edit, WM_COPY, 0, 0);
        assert!(matches!(next_request(),Some(Request::Text(text)) if text=="复制"));
        DestroyWindow(pin.hwnd.get());
    }
}
