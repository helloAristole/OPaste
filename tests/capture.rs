mod clipboard {
    use opaste::Clip;
    use windows_sys::Win32::Foundation::HWND;

    pub fn write(_hwnd: HWND, _clip: &Clip) -> Result<(), String> {
        Ok(())
    }
}

mod recognition {
    use opaste::{Bitmap, OcrWord};
    use std::sync::Arc;

    pub struct Recognition;

    impl Recognition {
        pub fn start_layout(_image: Arc<Bitmap>) -> Result<Self, String> {
            Err("测试不启动识别".into())
        }

        pub fn poll_layout(&mut self) -> Option<Result<Vec<OcrWord>, String>> {
            None
        }
    }
}

#[path = "../src/capture.rs"]
mod capture;

use capture::{Action, Area, Editor, Output, Point, Tool};
use opaste::Bitmap;

#[test]
fn modal_entry_has_expected_signature() {
    // 只检查类型，不启动窗口。
    let _: fn(capture::Options) -> Result<Option<Output>, String> = capture::run;
}

#[test]
fn negative_monitor_origin_and_signed_mouse_coordinates() {
    let origin = Point::new(-1920, -1080);
    assert_eq!(
        Point::new(-1, -1).relative_to(origin),
        Point::new(1919, 1079)
    );
    assert_eq!(
        Point::from_mouse(0xfffd_fffe_u32 as isize),
        Point::new(-2, -3)
    );
}

#[test]
fn reverse_drag_clamps_and_includes_last_pixel() {
    let mut editor = Editor::new(8, 6);
    editor.begin(Point::new(7, 5));
    editor.drag(Point::new(2, 1));
    assert_eq!(editor.selection(), Some(Area::new(2, 1, 8, 6)));
    editor.end(Point::new(-9, -4));
    assert_eq!(editor.selection(), Some(Area::new(0, 0, 8, 6)));
}

#[test]
fn click_selects_exactly_one_pixel() {
    let mut editor = Editor::new(4, 3);
    editor.begin(Point::new(3, 2));
    editor.end(Point::new(3, 2));
    assert_eq!(editor.selection(), Some(Area::new(3, 2, 4, 3)));
}

#[test]
fn crop_preserves_stride_order_and_forces_opaque_alpha() {
    let pixels = [
        0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 9, 10, 11, 12, 13, 14, 15, 16,
    ];
    let area = Area::new(1, 0, 3, 2);
    assert_eq!(
        area.crop(&pixels, 3).unwrap(),
        Bitmap {
            width: 2,
            height: 2,
            pixels: vec![1, 2, 3, 255, 5, 6, 7, 255, 9, 10, 11, 255, 13, 14, 15, 255],
        }
    );
    assert_eq!(Point::new(1, 1).color(&pixels, 3), "#0B0A09");
}

#[test]
fn annotations_stay_in_selection_and_undo_one_gesture() {
    let mut editor = Editor::new(100, 80);
    editor.begin(Point::new(10, 10));
    editor.end(Point::new(49, 39));
    for tool in [Tool::Rectangle, Tool::Arrow, Tool::Pen, Tool::Mosaic] {
        editor.apply(Action::Tool(tool));
        editor.begin(Point::new(20, 20));
        editor.drag(Point::new(25, 25));
        editor.end(Point::new(150, 90));
        assert_eq!(editor.marks.last().unwrap().end, Point::new(49, 39));
    }
    assert_eq!(editor.marks.len(), 4);
    editor.apply(Action::Undo);
    assert_eq!(editor.marks.len(), 3);
    assert_eq!(editor.marks.last().unwrap().tool, Tool::Pen);
    editor.apply(Action::Full);
    assert!(editor.marks.is_empty());
    assert_eq!(editor.selection(), Some(Area::new(0, 0, 100, 80)));
}

#[test]
fn every_pixel_weight_is_available_on_new_and_selected_marks() {
    let mut editor = Editor::new(240, 100);
    editor.apply(Action::Full);
    editor.apply(Action::Tool(Tool::Pen));
    let p = Point::new(40, 40);
    editor.apply(Action::Weight(2));
    editor.begin(p);
    editor.end(Point::new(200, 40));
    assert_eq!(editor.marks[0].weight, 2);
    editor.begin(p);
    editor.end(p);
    for width in 1..=50 {
        editor.apply(Action::Weight(width));
        assert_eq!(editor.marks[0].weight, width);
    }
    editor.apply(Action::Undo);
    assert!(editor.marks.is_empty());
    editor.apply(Action::Redo);
    assert_eq!(editor.marks[0].weight, 50);
}

#[test]
fn mosaic_box_and_brush_use_the_selected_block_size() {
    use windows_sys::Win32::Graphics::Gdi::GetPixel;
    let pixels = [0, 0, 0, 255, 255, 255, 255, 255].repeat(80 * 40 / 2);
    let frame = capture::Frame::synthetic(80, 40, &pixels).unwrap();
    let mut editor = Editor::new(80, 40);
    editor.apply(Action::Full);
    editor.apply(Action::Tool(Tool::Mosaic));
    editor.apply(Action::MosaicBlock(16));
    editor.begin(Point::new(4, 4));
    editor.end(Point::new(60, 32));
    frame.render_sample(&editor, |dc| unsafe {
        assert_eq!(GetPixel(dc, 20, 12), 0x808080);
        assert_ne!(GetPixel(dc, 70, 4), GetPixel(dc, 71, 4));
    });
    editor.apply(Action::Undo);
    editor.apply(Action::MosaicBrush(true));
    editor.begin(Point::new(8, 20));
    editor.drag(Point::new(70, 20));
    editor.end(Point::new(70, 20));
    frame.render_sample(&editor, |dc| unsafe {
        for x in 8..=70 {
            assert_eq!(GetPixel(dc, x, 20), 0x808080, "x={x}");
        }
        assert_ne!(GetPixel(dc, 30, 2), GetPixel(dc, 31, 2));
    });
    assert_eq!(editor.marks[0].weight, 16);
    assert!(!editor.marks[0].path.is_empty());
}

#[test]
fn mosaic_fast_drag_covers_the_gap_between_mouse_events() {
    use windows_sys::Win32::Graphics::Gdi::GetPixel;
    let pixels = [0, 0, 0, 255, 255, 255, 255, 255].repeat(80 * 40 / 2);
    let frame = capture::Frame::synthetic(80, 40, &pixels).unwrap();
    let mut editor = Editor::new(80, 40);
    editor.apply(Action::Full);
    editor.apply(Action::Tool(Tool::Mosaic));
    editor.apply(Action::MosaicBrush(true));
    editor.begin(Point::new(8, 8));
    editor.end(Point::new(72, 32));
    frame.render_sample(&editor, |dc| unsafe {
        assert_eq!(GetPixel(dc, 40, 20), GetPixel(dc, 41, 20));
        assert_ne!(GetPixel(dc, 40, 8), GetPixel(dc, 41, 8));
    });
}

#[test]
fn undo_removes_each_resized_arrow_and_redo_restores_every_one() {
    let mut editor = Editor::new(320, 200);
    editor.apply(Action::Full);
    editor.apply(Action::Tool(Tool::Arrow));
    for (y, turns) in [(40, 1), (80, 4), (120, 2)] {
        editor.begin(Point::new(20, y));
        editor.end(Point::new(220, y));
        for _ in 0..turns {
            editor.wheel(240, false);
        }
    }
    assert_eq!(
        editor
            .marks
            .iter()
            .map(|mark| mark.weight)
            .collect::<Vec<_>>(),
        vec![5, 13, 17]
    );
    for _ in 0..3 {
        editor.apply(Action::Undo);
    }
    assert!(editor.marks.is_empty());
    for _ in 0..3 {
        editor.apply(Action::Redo);
    }
    assert_eq!(
        editor
            .marks
            .iter()
            .map(|mark| mark.weight)
            .collect::<Vec<_>>(),
        vec![5, 13, 17]
    );
}

#[test]
fn wheel_accumulates_partial_steps_and_keeps_layer_size_and_opacity_separate() {
    let mut editor = Editor::new(400, 200);
    assert_eq!(editor.wheel(60, false), 0);
    assert_eq!(editor.wheel(300, false), 3);
    assert_eq!(editor.wheel(-300, false), -2);
    editor.apply(Action::Full);
    for tool in [Tool::Select, Tool::Picker, Tool::Mosaic] {
        editor.apply(Action::Tool(tool));
        assert_eq!(editor.wheel(240, false), 0);
        editor.wheel(-240, true);
        assert_eq!((editor.weight, editor.opacity), (3, 100));
    }
    for (tool, initial) in [
        (Tool::Rectangle, 3),
        (Tool::Ellipse, 3),
        (Tool::Arrow, 3),
        (Tool::Pen, 3),
        (Tool::Number, 15),
        (Tool::Text, 20),
    ] {
        editor.apply(Action::Tool(tool));
        editor.wheel(60, false);
        editor.wheel(-60, true);
        assert_eq!((editor.size(), editor.opacity), (initial, 100));
        editor.wheel(180, false);
        editor.wheel(-60, true);
        assert_eq!((editor.size(), editor.opacity), (initial + 2, 95));
        editor.wheel(i16::MAX, false);
        editor.wheel(i16::MIN, true);
        let ceiling = if tool == Tool::Text {
            let room = editor.selection().unwrap().height() - 16;
            assert!(room > 50, "文字应能超过 50px");
            room
        } else {
            50
        };
        assert_eq!((editor.size(), editor.opacity), (ceiling, 5));
        editor.wheel(i16::MIN, false);
        editor.wheel(i16::MAX, true);
        assert_eq!((editor.size(), editor.opacity), (1, 100));
        editor.apply(Action::Weight(initial));
    }
}

#[test]
fn diagonal_arrow_softens_the_stair_steps() {
    let frame = capture::Frame::synthetic(80, 80, &[255; 80 * 80 * 4]).unwrap();
    let mut editor = Editor::new(80, 80);
    editor.apply(Action::Full);
    editor.apply(Action::Tool(Tool::Arrow));
    editor.apply(Action::Color(0x0000ff));
    editor.apply(Action::Weight(4));
    editor.begin(Point::new(10, 62));
    editor.end(Point::new(62, 10));
    let image = frame.render_sample(&editor, |_| {});
    let pixel = |x: i32, y: i32| {
        let index = ((y * 80 + x) * 4) as usize;
        u32::from(image.pixels[index])
            | (u32::from(image.pixels[index + 1]) << 8)
            | (u32::from(image.pixels[index + 2]) << 16)
    };
    let mut colors = std::collections::BTreeSet::new();
    for step in 0..36 {
        let x = 18 + step;
        let y = 54 - step;
        colors.insert(pixel(x, y));
        colors.insert(pixel(x + 2, y + 2));
    }
    assert!(colors.len() > 2, "斜边应有过渡色，实际只有 {colors:?}");
    assert_eq!(
        pixel(36, 36),
        0x00ff_0000,
        "纯红箭身的 BGRA 字节应为 0,0,255,255"
    );
}

#[test]
fn arrow_palette_colors_match_preview_and_export() {
    for (color, bgra) in [
        (0x4643ff, [70, 67, 255, 255]),
        (0xff801e, [255, 128, 30, 255]),
    ] {
        let frame = capture::Frame::synthetic(160, 80, &[255; 160 * 80 * 4]).unwrap();
        let mut editor = Editor::new(160, 80);
        editor.apply(Action::Full);
        editor.apply(Action::Tool(Tool::Arrow));
        editor.apply(Action::Color(color));
        editor.apply(Action::Weight(3));
        editor.begin(Point::new(10, 30));
        editor.end(Point::new(150, 30));
        let preview = frame.render_sample(&editor, |dc| unsafe {
            assert_eq!(
                windows_sys::Win32::Graphics::Gdi::GetPixel(dc, 50, 30),
                color
            );
        });
        for y in 28..=32 {
            let offset = (y * 160 + 50) * 4;
            let expected = if (29..=31).contains(&y) {
                bgra
            } else {
                [255; 4]
            };
            assert_eq!(&preview.pixels[offset..offset + 4], &expected);
        }
        editor.apply(Action::Copy);
        let Some(Output::Copy(export)) = frame.finish(&editor).unwrap() else {
            panic!("未导出箭头");
        };
        assert!(preview == export);
    }
}

#[test]
fn shallow_red_arrow_blends_edges_without_blue_fringe() {
    for transparent in [false, true] {
        let frame = capture::Frame::synthetic(640, 100, &vec![255; 640 * 100 * 4]).unwrap();
        let mut editor = Editor::new(640, 100);
        editor.apply(Action::Full);
        editor.apply(Action::Tool(Tool::Arrow));
        editor.apply(Action::Color(0xff));
        editor.apply(Action::Weight(3));
        if transparent {
            editor.wheel(-1200, true);
        }
        editor.begin(Point::new(10, 20));
        editor.end(Point::new(620, 61));
        let image = frame.render_sample(&editor, |_| {});
        let mut shades = std::collections::BTreeSet::new();
        for row in image.pixels.chunks_exact(640 * 4) {
            for pixel in row[40 * 4..550 * 4].chunks_exact(4) {
                assert_eq!(pixel[2], 255);
                assert_eq!(pixel[0], pixel[1]);
                shades.insert(pixel[1]);
            }
        }
        assert!(shades.len() > 6, "浅斜线缺少过渡色：{shades:?}");
    }
}

#[test]
fn wheel_resizes_the_shape_just_drawn() {
    let mut editor = Editor::new(320, 200);
    editor.apply(Action::Full);
    let frame = capture::Frame::synthetic(320, 200, &[255; 320 * 200 * 4]).unwrap();
    for tool in [Tool::Rectangle, Tool::Ellipse, Tool::Pen, Tool::Number] {
        editor.apply(Action::Tool(tool));
        let before = editor.marks.len();
        editor.begin(Point::new(24, 30));
        editor.end(Point::new(180, 90));
        assert_eq!(editor.marks.len(), before + 1);
        let index = editor.marks.len() - 1;
        let weight = editor.marks[index].weight;
        let initial = frame.render_sample(&editor, |_| {});
        editor.wheel(120, false);
        assert_eq!(editor.marks[index].weight, weight + 1);
        assert!(editor.styled_outline().is_some());
        assert!(frame.render_sample(&editor, |_| {}) != initial);
        editor.begin(Point::new(40, 120));
        editor.end(Point::new(200, 160));
        editor.wheel(120, false);
        assert_eq!(editor.marks[index].weight, weight + 1);
        assert_eq!(editor.marks[index + 1].weight, weight + 2);
    }
}

#[test]
fn wheel_resizes_the_just_finished_arrow_without_another_click() {
    let mut editor = Editor::new(320, 200);
    editor.apply(Action::Full);
    editor.apply(Action::Tool(Tool::Arrow));
    let frame = capture::Frame::synthetic(320, 200, &[255; 320 * 200 * 4]).unwrap();
    editor.begin(Point::new(20, 40));
    editor.end(Point::new(220, 40));
    let initial = frame.render_sample(&editor, |_| {});
    for (delta, weight) in [(120, 4), (120, 5), (240, 7), (-120, 6)] {
        editor.wheel(delta, false);
        assert_eq!(editor.marks[0].weight, weight);
        assert!(editor.styled_outline().is_some());
    }
    assert!(frame.render_sample(&editor, |_| {}) != initial);
    editor.wheel(-360, false);
    assert!(frame.render_sample(&editor, |_| {}) == initial);

    editor.begin(Point::new(20, 130));
    editor.end(Point::new(220, 130));
    editor.wheel(240, false);
    assert_eq!((editor.marks[0].weight, editor.marks[1].weight), (3, 5));
    editor.apply(Action::Undo);
    assert_eq!(editor.marks.len(), 1);
    assert_eq!(editor.marks[0].weight, 3);
    editor.apply(Action::Redo);
    assert_eq!(editor.marks[1].weight, 5);
}

#[test]
fn wheel_styles_drafts_and_moves_without_splitting_the_gesture() {
    let mut editor = Editor::new(320, 200);
    editor.apply(Action::Full);
    editor.apply(Action::Tool(Tool::Arrow));
    let p = Point::new(20, 20);
    editor.begin(p);
    let thin = editor.styled_outline().unwrap();
    editor.wheel(240, false);
    editor.wheel(-240, true);
    let draft = editor.draft.as_ref().unwrap();
    assert_eq!((draft.weight, draft.opacity), (5, 90));
    let thick = editor.styled_outline().unwrap();
    assert!(thick.width() > thin.width() && thick.height() > thin.height());
    editor.end(Point::new(120, 20));
    editor.apply(Action::Undo);
    assert!(editor.marks.is_empty());
    editor.apply(Action::Redo);
    editor.apply(Action::Weight(9));
    editor.begin(p);
    editor.wheel(-120, false);
    editor.wheel(-120, true);
    editor.cancel_drag();
    assert_eq!((editor.marks[0].weight, editor.marks[0].opacity), (5, 90));
    editor.begin(p);
    editor.wheel(120, false);
    let moved = Point::new(40, 40);
    editor.end(moved);
    assert_eq!((editor.marks[0].start, editor.marks[0].weight), (moved, 6));
    editor.wheel(-360, true);
    assert_eq!(editor.marks[0].opacity, 75);
    editor.apply(Action::Undo);
    assert_eq!(editor.marks[0].opacity, 90);
    editor.apply(Action::Undo);
    assert_eq!((editor.marks[0].start, editor.marks[0].weight), (p, 5));
    editor.apply(Action::Redo);
    assert_eq!((editor.marks[0].start, editor.marks[0].weight), (moved, 6));
}

#[test]
fn shift_constrains_new_marks_but_not_moves_or_selection() {
    let mut editor = Editor::new(120, 100);
    editor.set_shift(true);
    editor.begin(Point::new(5, 5));
    editor.end(Point::new(104, 84));
    assert_eq!(editor.selection(), Some(Area::new(5, 5, 105, 85)));
    let p = Point::new(65, 55);
    for tool in [Tool::Rectangle, Tool::Ellipse] {
        editor.apply(Action::Tool(tool));
        editor.begin(p);
        editor.drag(Point::new(10, 70));
        assert_eq!(editor.draft.as_ref().unwrap().end, Point::new(36, 84));
        editor.set_shift(false);
        assert_eq!(editor.draft.as_ref().unwrap().end, Point::new(10, 70));
        editor.set_shift(true);
        editor.end(Point::new(25, 35));
        let mark = editor.marks.last().unwrap();
        assert_eq!(mark.end, Point::new(25, 15));
        // 拖框线中段是移动；缩放点在角和边的中点上。
        editor.begin(Point::new(35, 15));
        editor.end(Point::new(40, 25));
        assert_eq!(editor.marks.last().unwrap().end, Point::new(30, 25));
    }
    editor.apply(Action::Tool(Tool::Arrow));
    editor.begin(p);
    editor.drag(Point::new(25, 50));
    assert_eq!(editor.draft.as_ref().unwrap().end, Point::new(25, 55));
    editor.end(Point::new(80, 75));
    let delta = editor.marks.last().unwrap().end.relative_to(p);
    assert!(delta.x > 0 && delta.x == delta.y);
    editor.apply(Action::Tool(Tool::Pen));
    editor.begin(p);
    editor.drag(Point::new(10, 80));
    editor.end(Point::new(80, 75));
    let mark = editor.marks.last().unwrap();
    assert_eq!(mark.path.len(), 2);
    assert_eq!((mark.path[1].x, mark.path[1].y), (80, 75));
}

#[test]
fn releasing_shift_restores_the_freehand_preview() {
    let mut editor = Editor::new(120, 100);
    editor.apply(Action::Full);
    editor.apply(Action::Tool(Tool::Pen));
    editor.begin(Point::new(15, 20));
    editor.drag(Point::new(45, 75));
    editor.drag(Point::new(75, 20));
    let frame = capture::Frame::synthetic(120, 100, &[255; 120 * 100 * 4]).unwrap();
    let preview = frame.render_sample(&editor, |_| {});
    editor.set_shift(true);
    assert!(preview != frame.render_sample(&editor, |_| {}));
    editor.set_shift(false);
    assert!(preview == frame.render_sample(&editor, |_| {}));
    editor.end(Point::new(75, 20));
    assert_eq!(editor.marks[0].path.len(), 3);
}

#[test]
fn shift_number_shortcuts_keep_the_existing_letter_bindings() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    for (key, old_key, tool) in [
        (VK_1, VK_R, Tool::Rectangle),
        (VK_3, VK_A, Tool::Arrow),
        (VK_4, VK_N, Tool::Number),
        (VK_5, VK_B, Tool::Pen),
        (VK_7, VK_M, Tool::Mosaic),
        (VK_8, VK_T, Tool::Text),
    ] {
        assert_eq!(capture::shift_shortcut(key), Some(Action::Tool(tool)));
        assert_eq!(capture::shortcut(old_key, false), Some(Action::Tool(tool)));
        assert_eq!(capture::shortcut(key, false), None);
    }
}

#[test]
fn translucent_strokes_cross_tiles_once_and_never_weaken_mosaic() {
    let (w, h) = (1300, 100);
    let mut editor = Editor::new(w, h);
    editor.apply(Action::Full);
    editor.apply(Action::Color(0));
    editor.apply(Action::Tool(Tool::Pen));
    editor.wheel(-1200, true);
    editor.begin(Point::new(8, 24));
    editor.drag(Point::new(1290, 24));
    editor.end(Point::new(8, 24));
    editor.apply(Action::Tool(Tool::Mosaic));
    editor.begin(Point::new(20, 55));
    editor.wheel(-1200, true);
    editor.end(Point::new(1250, 90));
    assert_eq!(editor.marks[1].opacity, 100);
    let mut pixels = [251, 251, 251, 255].repeat((w * h) as usize);
    for p in pixels[(w * 50 * 4) as usize..].chunks_exact_mut(8) {
        p[..3].fill(0);
    }
    let frame = capture::Frame::synthetic(w, h, &pixels).unwrap();
    let preview = frame.render_sample(&editor, |_| {});
    for x in 10..1280 {
        assert!((124..=127).contains(&preview.pixels[((24 * w + x) * 4) as usize]));
    }
    let sample = ((70 * w + 60) * 4) as usize;
    assert_eq!(preview.pixels[sample], preview.pixels[sample + 4]);
    assert_eq!(preview.pixels[(23 * w * 4) as usize], 251);
    editor.apply(Action::Copy);
    let Some(Output::Copy(bitmap)) = frame.finish(&editor).unwrap() else {
        panic!("未导出半透明标注");
    };
    assert_eq!(bitmap, preview);
}

#[test]
fn opacity_preserves_untouched_pixels_and_uses_the_previous_layer() {
    let mut editor = Editor::new(520, 100);
    editor.apply(Action::Full);
    editor.apply(Action::Tool(Tool::Rectangle));
    editor.apply(Action::Color(0xff));
    editor.begin(Point::new(3, 10));
    editor.end(Point::new(516, 80));
    editor.apply(Action::Tool(Tool::Pen));
    editor.apply(Action::Color(0));
    editor.wheel(-840, true);
    editor.begin(Point::new(2, 30));
    editor.drag(Point::new(2, 15));
    editor.drag(Point::new(510, 15));
    editor.end(Point::new(510, 70));
    let pixels: Vec<_> = (0..520 * 100)
        .flat_map(|i| [i as u8, (i / 2) as u8, (i / 3) as u8, 255])
        .collect();
    let frame = capture::Frame::synthetic(520, 100, &pixels).unwrap();
    let preview = frame.render_sample(&editor, |_| {});
    let inside = Area::new(10, 20, 500, 60);
    assert_eq!(inside.crop(&preview.pixels, 520), inside.crop(&pixels, 520));
    let cross = (22 * 520 + 3) * 4;
    assert_eq!(&preview.pixels[cross..cross + 2], &[0, 0]);
    assert!((88..=90).contains(&preview.pixels[cross + 2]));
}

#[test]
fn all_styled_tools_render_the_same_partial_opacity_in_preview_and_export() {
    let (w, h) = (640, 120);
    let pixels = vec![255; (w * h * 4) as usize];
    for tool in [
        Tool::Rectangle,
        Tool::Ellipse,
        Tool::Pen,
        Tool::Arrow,
        Tool::Text,
        Tool::Number,
    ] {
        let mut editor = Editor::new(w, h);
        editor.apply(Action::Full);
        editor.apply(Action::Tool(tool));
        editor.apply(Action::Color(0));
        editor.wheel(-1200, true);
        editor.wheel(6000, false);
        let start = Point::new(60, 40);
        editor.begin(start);
        if tool == Tool::Text {
            editor.add_text(start, "验证跨分块文字 1234567890".into());
        } else {
            editor.end(Point::new(580, 80));
        }
        let frame = capture::Frame::synthetic(w, h, &pixels).unwrap();
        let preview = frame.render_sample(&editor, |_| {});
        let darkest = preview.pixels.iter().min().copied().unwrap();
        assert!((127..=129).contains(&darkest), "{tool:?}: {darkest}");
        editor.apply(Action::Copy);
        let Some(Output::Copy(bitmap)) = frame.finish(&editor).unwrap() else {
            panic!("未导出 {tool:?}");
        };
        assert!(preview == bitmap, "{tool:?}");
    }
}

#[test]
fn cancel_drag_restores_previous_selection_and_marks() {
    let mut editor = Editor::new(100, 80);
    editor.apply(Action::Full);
    editor.apply(Action::Tool(Tool::Arrow));
    editor.begin(Point::new(1, 2));
    editor.end(Point::new(50, 60));
    editor.apply(Action::Tool(Tool::Select));
    editor.begin(Point::new(10, 10));
    editor.cancel_drag();
    assert_eq!(editor.selection(), Some(Area::new(0, 0, 100, 80)));
    assert_eq!(editor.marks.len(), 1);
}

#[test]
fn shortcuts_do_not_export_an_empty_selection() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    let mut editor = Editor::new(8, 6);
    for key in [VK_RETURN, VK_P, VK_O] {
        editor.apply(capture::shortcut(key, false).unwrap());
        assert!(editor.result.is_none());
    }
    editor.apply(capture::shortcut(VK_A, true).unwrap());
    editor.apply(capture::shortcut(VK_A, false).unwrap());
    assert_eq!(editor.tool, Tool::Arrow);
    editor.apply(capture::shortcut(VK_C, true).unwrap());
    assert_eq!(editor.result, Some(Action::Copy));
}

#[test]
fn memory_dib_exports_only_committed_annotations() {
    for tool in [Tool::Rectangle, Tool::Arrow, Tool::Pen, Tool::Mosaic] {
        let mut editor = Editor::new(64, 48);
        editor.apply(Action::Full);
        editor.apply(Action::Tool(tool));
        editor.begin(Point::new(8, 8));
        editor.end(Point::new(46, 33));
        editor.apply(Action::Copy);
        // 仅使用内存 DC 和合成棋盘格；不读取桌面。
        let pixels: Vec<u8> = (0..64 * 48)
            .flat_map(|i| {
                let v = if (i + i / 64) % 2 == 0 { 0 } else { 255 };
                [v, v, v, 255]
            })
            .collect();
        let frame = capture::Frame::synthetic(64, 48, &pixels).unwrap();
        let Some(Output::Copy(bitmap)) = frame.finish(&editor).unwrap() else {
            panic!("没有返回复制位图");
        };
        assert_ne!(bitmap.pixels, pixels, "{tool:?}");
        assert_eq!(&bitmap.pixels[..64 * 4], &pixels[..64 * 4]);
        assert!(bitmap.pixels.chunks_exact(4).all(|pixel| pixel[3] == 255));
    }
}

#[test]
fn toolbar_clicks_never_reset_selection_and_tab_allows_drawing_under_it() {
    for (width, dpi) in [(1920, 96), (1024, 144)] {
        let toolbar = capture::Toolbar::new(dpi, width);
        let mut editor = Editor::new(width, 720);
        editor.apply(Action::Full);
        let panel = toolbar.bounds(&editor).unwrap();
        assert!(panel.left >= 0 && panel.right <= width && panel.bottom <= 720);
        let title = Point::new(panel.left + 20, panel.top + 15);
        toolbar.mouse_down(&mut editor, title);
        assert!(editor.draft.is_none());
        let copy = Point::new(panel.right - 28, panel.bottom - 24);
        assert_eq!(toolbar.hit_test(&editor, copy), Some(Action::Copy));
        editor.apply(Action::ToggleBar);
        assert!(toolbar.bounds(&editor).is_none());
        toolbar.mouse_down(&mut editor, copy);
        assert!(editor.draft.is_some());
    }
}

#[test]
fn picked_color_matches_the_pixel_channels() {
    for (pixels, text, color) in [
        ([0u8, 0, 255, 255], "#FF0000", 0x0000_00ff),
        ([255, 0, 0, 255], "#0000FF", 0x00ff_0000),
        ([0x12, 0xab, 0x0f, 255], "#0FAB12", 0x0012_ab0f),
    ] {
        let frame = capture::Frame::synthetic(1, 1, &pixels).unwrap();
        assert_eq!(
            frame.sample_color(Point::new(0, 0)),
            Some((text.to_owned(), color))
        );
    }
}

#[test]
fn output_routes_share_crop_and_picker_uses_original_pixels() {
    let pixels = [0, 0, 0, 0, 0x12, 0xab, 0x0f, 0];
    for action in [Action::Stick, Action::Ocr, Action::Cancel, Action::Pick] {
        let mut editor = Editor::new(2, 1);
        let point = Point::new(1, 0);
        editor.begin(point);
        editor.end(point);
        editor.result = Some(action);
        let frame = capture::Frame::synthetic(2, 1, &pixels).unwrap();
        match (action, frame.finish(&editor).unwrap()) {
            (Action::Stick, Some(Output::Stick(bitmap, None)))
            | (Action::Ocr, Some(Output::Ocr(bitmap))) => {
                assert_eq!(bitmap.pixels, [0x12, 0xab, 0x0f, 255]);
            }
            (Action::Cancel, None) => {}
            (Action::Pick, Some(Output::Color(color))) => assert_eq!(color, "#0FAB12"),
            _ => panic!("返回类型不匹配：{action:?}"),
        }
    }
}

#[test]
fn handles_and_exits_take_priority_over_copying() {
    let mut editor = Editor::new(1024, 640);
    let toolbar = capture::Toolbar::new(96, 1024);
    editor.select_area(Area::new(80, 80, 900, 340));
    assert!(capture::can_copy_at(
        &editor,
        &toolbar,
        Point::new(450, 180)
    ));
    assert!(!capture::can_copy_at(&editor, &toolbar, Point::new(10, 10)));
    editor.apply(Action::Full);
    let bar = toolbar.bounds(&editor).unwrap();
    assert!(!capture::can_copy_at(
        &editor,
        &toolbar,
        Point::new(bar.left + 15, bar.top + 15)
    ));
    editor.apply(Action::Tool(Tool::Number));
    assert!(!capture::can_copy_at(
        &editor,
        &toolbar,
        Point::new(450, 180)
    ));
}

#[test]
fn picking_keeps_the_screenshot_open_for_another_sample() {
    let mut editor = Editor::new(80, 40);
    editor.select_area(Area::new(10, 10, 70, 30));
    editor.apply(Action::Tool(Tool::Rectangle));
    editor.begin(Point::new(12, 12));
    editor.end(Point::new(40, 24));
    editor.apply(Action::Tool(Tool::Picker));
    editor.begin(Point::new(20, 16));
    assert_eq!(editor.result, None);
    assert_eq!(editor.sample, Some(Point::new(20, 16)));
    assert_eq!(editor.selection(), Some(Area::new(10, 10, 70, 30)));
    assert_eq!(editor.marks.len(), 1);
    assert_eq!(editor.tool, Tool::Picker);
    editor.sample = None;
    editor.cursor = Point::new(48, 22);
    editor.apply(Action::Pick);
    assert_eq!(editor.result, None);
    assert_eq!(editor.sample, Some(Point::new(48, 22)));
    assert_eq!(editor.marks.len(), 1);
    assert!(editor.leave_picker());
    assert_eq!(editor.tool, Tool::Select);
    assert!(editor.pick_notice.is_none());
    assert!(!editor.leave_picker());
}

#[test]
fn magnifier_tracks_the_pointer_without_covering_the_sample() {
    let mut editor = Editor::new(1280, 720);
    for p in [
        Point::new(0, 0),
        Point::new(640, 360),
        Point::new(1279, 719),
    ] {
        editor.drag(p);
        let rect = capture::lens_bounds(&editor, 144).unwrap();
        assert!(rect.left >= 0 && rect.top >= 0 && rect.right <= 1280 && rect.bottom <= 720);
        assert!(!Area::new(rect.left, rect.top, rect.right, rect.bottom).contains(p));
    }
    editor.apply(Action::Full);
    assert!(capture::lens_bounds(&editor, 144).is_none());
    editor.apply(Action::Tool(Tool::Picker));
    assert!(capture::lens_bounds(&editor, 144).is_some());
}

#[test]
fn toolbar_and_lens_stay_on_the_shorter_display() {
    let mut editor = Editor::new(4480, 1440);
    let left = Area::new(0, 0, 1920, 1080);
    editor.monitors = vec![left, Area::new(1920, 0, 4480, 1440)];
    editor.drag(Point::new(1900, 1060));
    let lens = capture::lens_bounds(&editor, 96).unwrap();
    assert!(lens.bottom <= 1080 && lens.right <= 1920);
    editor.select_area(left);
    let bar = capture::Toolbar::new(96, 4480);
    assert!(bar.bounds(&editor).unwrap().bottom <= 1080);
}

#[test]
fn pressing_inside_a_selection_keeps_the_toolbar_and_does_not_flash_the_lens() {
    let mut editor = Editor::new(1024, 768);
    let bar = capture::Toolbar::new(96, 1024);
    editor.select_area(Area::new(50, 40, 952, 456));
    editor.begin(Point::new(400, 300));
    assert!(bar.bounds(&editor).is_some());
    assert!(capture::lens_bounds(&editor, 96).is_none());
    editor.drag(Point::new(420, 300));
    assert!(bar.bounds(&editor).is_none());
    assert!(capture::lens_bounds(&editor, 96).is_some());
}

#[test]
fn pressing_a_highlight_does_not_flash_a_one_pixel_selection() {
    let mut editor = Editor::new(900, 520);
    let area = Area::new(90, 40, 800, 370);
    editor.hover = Some(area);
    editor.begin(Point::new(145, 92));
    assert_eq!(editor.visible_area(), Some(area));
    editor.drag(Point::new(155, 103));
    assert_eq!(editor.visible_area(), Some(Area::new(145, 92, 156, 104)));
}

#[test]
fn toolbar_and_palette_render_but_never_enter_exported_pixels() {
    let (w, h) = (940, 398);
    let mut editor = Editor::new(w, h);
    let toolbar = capture::Toolbar::new(120, w);
    let pixels = [249, 247, 244, 255].repeat((w * h) as usize);
    let frame = capture::Frame::synthetic(w, h, &pixels).unwrap();
    editor.select_area(Area::new(68, 62, 871, 240));
    editor.apply(Action::Color(0x503321));
    editor.apply(Action::Weight(5));
    editor.add_text(Point::new(110, 95), "OPaste    /    截图标注".into());
    editor.apply(Action::Weight(1));
    editor.add_text(
        Point::new(110, 158),
        "双击复制     ·     中键贴图     ·     Ctrl + S 保存".into(),
    );
    editor.apply(Action::Color(0x4643ff));
    editor.apply(Action::Weight(3));
    for (tool, from, to) in [
        (Tool::Rectangle, (101, 147), (445, 187)),
        (Tool::Number, (615, 119), (615, 119)),
        (Tool::Arrow, (590, 125), (457, 165)),
    ] {
        editor.apply(Action::Tool(tool));
        editor.begin(Point::new(from.0, from.1));
        editor.end(Point::new(to.0, to.1));
    }
    let preview = frame.render_sample(&editor, |dc| unsafe { toolbar.paint(dc, &editor, &frame) });
    let panel = toolbar.bounds(&editor).unwrap();
    let start = (panel.top * w * 4) as usize;
    let end = (panel.bottom * w * 4) as usize;
    assert!(preview.pixels[start..end]
        .chunks_exact(4)
        .any(|p| p[..3] == [255; 3]));
    editor.apply(Action::Copy);
    let Some(Output::Copy(image)) = frame.finish(&editor).unwrap() else {
        panic!("缺少截图");
    };
    assert_eq!((image.width, image.height), (803, 178));
    assert_eq!(&image.pixels[..4], &pixels[..4]);
    if std::env::var_os("OPASTE_RENDER_PREVIEW").is_some() {
        let mut rgba = preview.pixels;
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        let output = std::fs::File::create("target/opaste-toolbar.png").unwrap();
        let mut png = png::Encoder::new(output, preview.width, preview.height);
        png.set_color(png::ColorType::Rgba);
        png.write_header().unwrap().write_image_data(&rgba).unwrap();
    }
}
