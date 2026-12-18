#![allow(dead_code)]
// 面板集成测试不能覆盖用户的系统剪贴板。
mod clipboard {
    use windows_sys::Win32::Foundation::HWND;

    pub fn write(_hwnd: HWND, _clip: &opaste::Clip) -> Result<(), String> {
        panic!("面板测试未预期写入剪贴板")
    }

    pub fn paste(_hwnd: HWND) -> Result<(), String> {
        panic!("面板测试未预期粘贴")
    }
}

#[path = "../src/history.rs"]
mod history;
#[path = "../src/panel.rs"]
mod panel;
#[path = "../src/pin/selection.rs"]
mod selection;

use history::History;
use opaste::{Bitmap, Clip, Filter, Limits};
use panel::{Action, View};
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

// 隐藏窗口测试会在同一进程注册并注销同名的 Win32 窗口类。
static PANEL_WINDOW: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn database(test: impl FnOnce(&mut History)) {
    let dir = std::env::temp_dir().join(format!(
        "opaste-panel-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir(&dir).unwrap();
    let mut db = History::open(&dir, Limits::default()).unwrap();
    test(&mut db);
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn image_preview_follows_the_record_across_restarts_and_deletion() {
    use history::ImagePreview;
    let dir = std::env::temp_dir().join(format!("opaste-preview-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let mut db = History::open(&dir, Limits::default()).unwrap();
    let image = |color| Clip::Image(Bitmap {
        width: 2,
        height: 2,
        pixels: [color, 0, 0, 255].repeat(4),
    });
    db.save(&image(10)).unwrap();
    db.save(&image(20)).unwrap();
    let mut view = View::default();
    view.load(&db, "", Filter::Images, 0).unwrap();
    let a = view.rows[1].id;
    let b = view.rows[0].id;
    let saved = ImagePreview { scale: 1.5, x: -500, y: 80, offset_x: -120, offset_y: 0 };
    db.save_image_preview(a, saved).unwrap();
    assert_eq!(db.image_preview(b).unwrap(), None);
    let other = ImagePreview { scale: 0.6, x: 50, ..saved };
    db.save_image_preview(b, other).unwrap();
    db.save(&image(10)).unwrap();
    drop(db);
    let mut db = History::open(&dir, Limits::default()).unwrap();
    view.load(&db, "", Filter::Images, 0).unwrap();
    assert_eq!(view.rows[0].id, a);
    assert_eq!(db.image_preview(a).unwrap(), Some(saved));
    assert_eq!(db.image_preview(b).unwrap(), Some(other));
    db.delete(a).unwrap();
    assert_eq!(db.image_preview(a).unwrap(), None);
    db.clear().unwrap();
    assert_eq!(db.image_preview(b).unwrap(), None);
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn search_filter_and_paging_use_real_totals() {
    database(|db| {
        for n in 0..60 {
            db.save(&Clip::Text(format!("中文 {n}"))).unwrap();
        }
        let mut view = View::default();
        view.load(db, "", Filter::All, 0).unwrap();
        assert_eq!((view.total, view.rows.len()), (60, 30));
        view.load(db, "", Filter::All, 2).unwrap();
        assert_eq!(view.page, 1);
        assert_eq!(view.rows[29].label, "中文 0");
        db.toggle(view.rows[0].id, false).unwrap();
        view.load(db, "中文", Filter::Favorites, 0).unwrap();
        assert_eq!((view.page, view.total), (0, 1));
        view.load(db, "不存在", Filter::Text, 0).unwrap();
        assert_eq!(view.action(panel::PASTE), None);
    });
}

#[test]
fn moving_across_a_page_and_deleting_last_record_does_not_leave_an_empty_page() {
    database(|db| {
        for n in 0..31 {
            db.save(&Clip::Text(n.to_string())).unwrap();
        }
        let mut view = View::default();
        view.load(db, "", Filter::All, 0).unwrap();
        view.navigate(db, 29, 6).unwrap();
        assert_eq!((view.first, view.selected), (24, 29));
        view.navigate(db, 1, 6).unwrap();
        assert_eq!((view.page, view.selected), (1, 0));
        view.navigate(db, -1, 6).unwrap();
        assert_eq!((view.page, view.first, view.selected), (0, 24, 29));
        view.navigate(db, 1, 6).unwrap();
        db.delete(view.rows[0].id).unwrap();
        view.refresh(db, 6).unwrap();
        assert_eq!(view.page, 0);
        assert_eq!(view.total, 30);
    });
}

#[test]
fn actions_keep_selected_id_on_refresh_and_reject_invalid_targets() {
    database(|db| {
        db.save(&Clip::Text("示例".into())).unwrap();
        let mut view = View::default();
        view.load(db, "", Filter::All, 0).unwrap();
        let id = view.rows[0].id;
        db.save(&Clip::Image(Bitmap {
            width: 1,
            height: 1,
            pixels: vec![255; 4],
        }))
        .unwrap();
        view.refresh(db, 6).unwrap();
        for (cmd, expected) in [
            (panel::PASTE, Action::Paste(id)),
            (panel::PLAIN, Action::Plain(id)),
            (panel::STICK, Action::Stick(id)),
            (panel::DELETE, Action::Delete(id)),
            (panel::FAVORITE, Action::Favorite(id)),
            (panel::COPY, Action::Copy(id)),
            (panel::PIN, Action::Pin(id)),
        ] {
            assert_eq!(view.action(cmd), Some(expected));
        }
        assert_eq!(view.action(panel::OCR), None);
        assert_eq!(view.action(999), None);
        view.selected = 0;
        assert_eq!(view.action(panel::PLAIN), None);
        assert_eq!(view.action(panel::OCR), Some(Action::Ocr(view.rows[0].id)));
        view.selected = usize::MAX;
        assert_eq!(view.action(panel::DELETE), None);
    });
}

#[test]
fn pinning_suppresses_auto_dismiss_but_not_close() {
    for (msg, wp) in [
        (WM_ACTIVATE, WA_INACTIVE as usize),
        (WM_ACTIVATE, 1 << 16),
        (WM_ACTIVATEAPP, 0),
    ] {
        assert!(panel::dismisses(msg, wp, false));
        assert!(!panel::dismisses(msg, wp, true));
    }
    assert!(panel::dismisses(WM_CLOSE, 0, true));
    assert!(!panel::dismisses(WM_ACTIVATE, WA_ACTIVE as usize, false));
    assert!(!panel::dismisses(WM_ACTIVATEAPP, 1, false));
}

#[test]
fn deleting_requires_explicit_confirmation_for_the_same_record() {
    let _guard = PANEL_WINDOW.lock().unwrap();
    database(|db| {
        db.save(&Clip::Text("待确认".into())).unwrap();
        let id = db.list("", Filter::All, 0).unwrap()[0].id;
        let mut window = panel::Window::hidden(db, std::ptr::null_mut()).unwrap();
        window.simulate_delete(db, id);
        assert_eq!(db.count("", Filter::All).unwrap(), 2);
    });
}

#[test]
fn reopening_the_panel_returns_to_favorites() {
    let _guard = PANEL_WINDOW.lock().unwrap();
    let dir = std::env::temp_dir().join(format!("opaste-filter-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    panel::load_panel_size(&dir);
    std::fs::write(dir.join("panel-filter.txt"), "favorites\n").unwrap();
    database(|db| {
        db.save(&Clip::Text("常用".into())).unwrap();
        let id = db.list("", Filter::All, 0).unwrap()[0].id;
        db.toggle(id, false).unwrap();
        let window = panel::Window::hidden(db, std::ptr::null_mut()).unwrap();
        assert_eq!(window.current_filter(), Filter::Favorites);
        drop(window);
    });
    panel::clear_panel_size();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn short_text_and_preview_edit_survive_focus_and_refresh() {
    let _guard = PANEL_WINDOW.lock().unwrap();
    database(|db| {
        db.save(&Clip::Text("短文\t测试".into())).unwrap();
        let id = db.list("", Filter::All, 0).unwrap()[0].id;
        let mut window = panel::Window::hidden(db, std::ptr::null_mut()).unwrap();
        window.simulate_text_edit(db, id);
        assert!(matches!(db.get(id).unwrap(), Clip::Text(text) if text == "修改后\n第二行"));
        assert_eq!(db.list("", Filter::All, 0).unwrap()[0].label, "新复制的内容");
    });
}

#[test]
fn note_survives_panel_deactivation_and_capture_refresh() {
    let _guard = PANEL_WINDOW.lock().unwrap();
    database(|db| {
        db.save(&Clip::Text("原记录".into())).unwrap();
        let id = db.list("", Filter::All, 0).unwrap()[0].id;
        let mut window = panel::Window::hidden(db, std::ptr::null_mut()).unwrap();
        window.simulate_note_during_capture(db, id);
        let rows = db.list("", Filter::All, 0).unwrap();
        assert!(rows[0].note.is_empty());
        assert_eq!(rows[1].id, id);
        assert_eq!(rows[1].note, "草稿");
    });
}

#[test]
fn hidden_window_releases_resources_and_guards_against_reentry() {
    let _guard = PANEL_WINDOW.lock().unwrap();
    database(|db| {
        for _ in 0..3 {
            let window = panel::Window::hidden(db, std::ptr::null_mut()).unwrap();
            assert!(panel::Window::hidden(db, std::ptr::null_mut()).is_err());
            drop(window);
        }
    });
}

#[test]
fn placement_handles_negative_monitor_coordinates_and_small_work_areas() {
    panel::clear_panel_size();
    let work = RECT {
        left: -1920,
        top: -100,
        right: 0,
        bottom: 980,
    };
    let cursor = POINT { x: -5, y: 970 };
    let normal = panel::placement(work, cursor, 96);
    let large = panel::placement(work, cursor, 144);
    assert!(large.right - large.left > normal.right - normal.left);
    assert!(large.left >= work.left && large.right <= work.right);
    assert!(large.top >= work.top && large.bottom <= work.bottom);
    let small = RECT {
        left: -800,
        top: 0,
        right: 0,
        bottom: 600,
    };
    let fitted = panel::placement(small, cursor, 192);
    assert!(fitted.left >= small.left && fitted.right <= small.right);
    assert!(fitted.top >= small.top && fitted.bottom <= small.bottom);
}

#[test]
fn remembered_size_scales_and_stays_inside_the_work_area() {
    panel::clear_panel_size();
    panel::remember_panel_size(500, 800, 96);
    let work = RECT {
        left: 0,
        top: 0,
        right: 2000,
        bottom: 1200,
    };
    let cursor = POINT { x: 1000, y: 600 };
    let placed = panel::placement(work, cursor, 192);
    assert_eq!(placed.right - placed.left, 1000);
    assert_eq!(placed.bottom - placed.top, 1200);
    panel::clear_panel_size();
    let restored = panel::placement(work, cursor, 96);
    assert_eq!(
        (
            restored.right - restored.left,
            restored.bottom - restored.top
        ),
        (440, 760)
    );
}

#[test]
fn panel_size_survives_restart_and_invalid_preferences_fall_back() {
    let _guard = PANEL_WINDOW.lock().unwrap();
    let dir = std::env::temp_dir().join(format!("opaste-panel-size-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("panel-size.txt");
    std::fs::write(&path, "2147483647 800 0").unwrap();
    panel::load_panel_size(&dir);
    let work = RECT {
        right: 4000,
        bottom: 4000,
        ..Default::default()
    };
    let default = panel::placement(work, POINT::default(), 96);
    assert_eq!((default.right, default.bottom), (440, 760));
    database(|db| {
        let window = panel::Window::hidden(db, std::ptr::null_mut()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "2147483647 800 0");
        window.resize_to(700, 900);
    });
    panel::clear_panel_size();
    panel::load_panel_size(&dir);
    let saved = std::fs::read_to_string(&path).unwrap();
    let dpi = saved.split_whitespace().last().unwrap().parse().unwrap();
    let restored = panel::placement(work, POINT::default(), dpi);
    assert_eq!((restored.right, restored.bottom), (700, 900));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn edges_resize_the_frame() {
    let _guard = PANEL_WINDOW.lock().unwrap();
    database(|db| {
        let window = panel::Window::hidden(db, std::ptr::null_mut()).unwrap();
        let (before_w, before_h) = window.frame_size();
        window.resize_to(700, 900);
        let (width, height) = window.frame_size();
        assert!(width > before_w && height > before_h);
        assert_eq!((width, height), (700, 900));
        assert_eq!(window.hit_at(1, height / 2), HTLEFT as isize);
        assert_eq!(window.hit_at(width / 2, height / 2), HTCLIENT as isize);
        assert_eq!(window.hit_at(width - 2, height - 2), HTBOTTOMRIGHT as isize);
    });
    panel::clear_panel_size();
}
