#[path = "../src/clipboard.rs"]
mod clipboard;
#[path = "../src/source.rs"]
mod source;

use clipboard::allowed_source;
use clipboard::formats::*;
use opaste::{Bitmap, Clip};
use std::ptr::{null_mut, without_provenance_mut};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};

#[test]
fn public_api_is_checked_without_calling_windows() {
    let _: fn(HWND, &[String]) -> Result<Option<Clip>, String> = clipboard::read;
    type Captured = Result<Option<(Clip, String)>, String>;
    let _: fn(HWND, &[String]) -> Captured = clipboard::read_with_source;
    let _: fn(HWND, &Clip) -> Result<(), String> = clipboard::write;
    let _: fn(HWND) -> Result<(), String> = clipboard::paste;
}

#[test]
fn skip_own_window_and_excluded_or_unknown_sources() {
    let own = without_provenance_mut(1);
    let other = without_provenance_mut(2);
    let excluded = vec!["SeCrEt.ExE".to_owned(), "Ä.exe".to_owned()];
    for with_source in [false, true] {
        assert_eq!(
            allowed_source(own, own, &[], with_source, |_| panic!()),
            None
        );
        assert_eq!(
            allowed_source(own, null_mut(), &excluded, with_source, |_| panic!()),
            None
        );
        assert_eq!(
            allowed_source(own, other, &excluded, with_source, |_| None),
            None
        );
        for path in [r"C:\apps\secret.EXE", r"D:\ä.exe", ""] {
            assert_eq!(
                allowed_source(own, other, &excluded, with_source, |_| Some(path.into())),
                None
            );
        }
    }
}

#[test]
fn source_reuses_the_checked_path_and_preserves_unknown_owner_policy() {
    let own = without_provenance_mut(1);
    let other = without_provenance_mut(2);
    let path = r"C:\secret.exe\notsecret.exe";
    for excluded in [vec![], vec!["secret.exe".to_owned()]] {
        let accepted = allowed_source(own, other, &excluded, true, |window| {
            assert_eq!(window, other);
            Some(path.to_owned())
        });
        assert_eq!(accepted.as_deref(), Some(path));
    }
    assert_eq!(
        allowed_source(own, other, &[], false, |_| panic!()).as_deref(),
        Some("")
    );
    assert_eq!(
        allowed_source(own, null_mut(), &[], true, |_| panic!()).as_deref(),
        Some("")
    );
    assert_eq!(
        allowed_source(own, other, &[], true, |_| None).as_deref(),
        Some("")
    );
}

#[test]
fn exclusion_marker_wins_and_history_permission_fails_closed() {
    assert!(!clipboard::allows_history(true, || panic!()));
    assert!(clipboard::allows_history(false, || None));
    assert!(clipboard::allows_history(false, || Some(1)));
    assert!(!clipboard::allows_history(false, || Some(0)));
    assert!(!clipboard::allows_history(false, || Some(2)));
}

#[test]
fn paste_needs_original_foreground_and_released_keys() {
    let target = without_provenance_mut(1);
    assert!(!clipboard::can_paste(null_mut(), null_mut(), |_| false));
    assert!(!clipboard::can_paste(
        target,
        without_provenance_mut(2),
        |_| false
    ));
    for held in [VK_SHIFT, VK_MENU, VK_CONTROL, VK_LWIN, VK_RWIN, VK_V] {
        assert!(!clipboard::can_paste(target, target, |key| key == held));
    }
    assert!(clipboard::can_paste(target, target, |_| false));
}

#[test]
fn utf16_stops_at_first_terminator_and_rejects_broken_data() {
    let text = "剪贴板 🦀\r\n第二行";
    let mut data = encode_text(text).unwrap();
    assert_eq!(decode_text(&data).unwrap(), text);
    assert!(decode_text(&data[..data.len() - 1]).is_err());
    data.extend_from_slice(&[0, 0xd8, 42]);
    assert_eq!(decode_text(&data).unwrap(), text);
    assert!(decode_text(&[0, 0xd8, 0, 0]).is_err());
    assert!(encode_text("a\0b").is_err());
    assert!(encode_text(&"a".repeat(16 * 1024 * 1024)).is_err());
}

#[test]
fn html_offsets_count_bytes_and_only_selected_fragment_is_kept() {
    let fragment = "<b>中文🦀</b>";
    let expected = html_format(fragment).unwrap();
    let mut raw = expected.clone();
    raw.extend_from_slice(b"ignored");
    assert_eq!(normalize_html(&raw, "中文🦀").unwrap(), expected);
    let source = format!("Version:1.0\r\nStartHTML:-1\r\nEndHTML:-1\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\nSourceURL:file:///private\r\nbefore{fragment}after\0");
    let start = source.find(fragment).unwrap();
    let source = source
        .replacen("0000000000", &format!("{start:010}"), 1)
        .replacen("0000000000", &format!("{:010}", start + fragment.len()), 1);
    assert_eq!(
        normalize_html(source.as_bytes(), "中文🦀").unwrap(),
        expected
    );
    assert!(normalize_html(&expected[..expected.len() / 2], "text").is_err());
    assert!(normalize_html(b"StartFragment:1\nEndFragment:9999999999\n", "text").is_err());
    assert!(normalize_html(&expected, &"a".repeat(16 * 1024 * 1024)).is_err());
}

#[test]
fn html_respects_document_and_selection_boundaries() {
    let data = html_format("<b>hello</b>").unwrap();
    let mut invalid = String::from_utf8(data).unwrap();
    let end = invalid.find("EndHTML:").unwrap() + "EndHTML:".len();
    invalid.replace_range(end..end + 10, "0000000001");
    assert!(normalize_html(invalid.as_bytes(), "hello").is_err());

    let header = |start, end, first, last| {
        format!(
            "Version:1.0\r\nStartHTML:-1\r\nEndHTML:-1\r\n\
         StartFragment:{start:010}\r\nEndFragment:{end:010}\r\n\
         StartSelection:{first:010}\r\nEndSelection:{last:010}\r\n"
        )
    };
    let start = header(0, 0, 0, 0).len();
    let source = header(start, start + 7, start + 1, start + 6) + "XhelloY";
    assert_eq!(
        normalize_html(source.as_bytes(), "hello").unwrap(),
        html_format("hello").unwrap()
    );
    assert_eq!(
        formatted_html(
            html_format("修改需求走审批").unwrap().as_slice(),
            "修改需求走审批"
        )
        .unwrap(),
        None
    );
    assert!(formatted_html(
        html_format("<b>修改</b>需求").unwrap().as_slice(),
        "修改需求"
    )
    .unwrap()
    .is_some());
    assert!(!opaste::html_has_formatting(
        &html_format("第一行<br>第二行").unwrap()
    ));
    assert!(!opaste::html_has_formatting(
        &html_format(r#"<a href="https://example.com">链接</a>"#).unwrap()
    ));
    assert!(!opaste::html_has_formatting(
        &html_format("<code>evaluationservice</code>").unwrap()
    ));
    assert!(opaste::html_has_formatting(
        &html_format(r#"<img src="shot.png">说明"#).unwrap()
    ));
    let plain_span = r#"<span style="font-weight: 400; color: rgb(36, 36, 36); text-decoration-color: rgb(36, 36, 36)">合法授权</span>"#;
    assert!(!opaste::html_has_formatting(
        &html_format(plain_span).unwrap()
    ));
    assert!(!opaste::html_has_formatting(
        &html_format(r#"<span style="font-weight: 700">重点</span>"#).unwrap()
    ));
    assert!(opaste::html_has_formatting(
        &html_format(r#"<span style="font-weight: 700">重点</span> 后面"#).unwrap()
    ));
}

#[test]
fn dropfiles_round_trip_paths_only_and_require_double_terminator() {
    let paths = vec![r"C:\项目\a.txt".to_owned(), r"\\share\dir\🦀".to_owned()];
    let mut data = encode_files(&paths).unwrap();
    assert_eq!(decode_files(&data).unwrap(), paths);
    assert!(decode_files(&data[..data.len() - 2]).is_err());
    data.extend_from_slice(&encode_text("ignored").unwrap());
    assert_eq!(decode_files(&data).unwrap(), paths);
    data[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(decode_files(&data).is_err());
    assert!(encode_files(&[]).is_err());
    assert!(encode_files(&["a\0b".into()]).is_err());
    assert!(encode_files(&["a\nb".into()]).is_err());
    assert!(encode_files(&vec!["x".into(); 16_385]).is_err());
}

fn bitmap() -> Bitmap {
    Bitmap {
        width: 1,
        height: 2,
        pixels: vec![1, 2, 3, 255, 4, 5, 6, 255],
    }
}

#[test]
fn dib_32_round_trip_ignores_alpha_and_trailing_bytes() {
    let mut source = bitmap();
    source.pixels[3] = 0;
    let mut data = encode_dib(&source).unwrap();
    assert_eq!(decode_dib(&data).unwrap(), bitmap());
    data[43] = 42;
    data.extend_from_slice(b"ignored");
    assert_eq!(decode_dib(&data).unwrap(), bitmap());
}

#[test]
fn dib_24_handles_bottom_up_top_down_and_row_padding() {
    let mut data = encode_dib(&bitmap()).unwrap();
    data[14..16].copy_from_slice(&24u16.to_le_bytes());
    data[8..12].copy_from_slice(&2i32.to_le_bytes());
    data[40..].copy_from_slice(&[4, 5, 6, 99, 1, 2, 3, 88]);
    assert_eq!(decode_dib(&data).unwrap(), bitmap());
    data[8..12].copy_from_slice(&(-2i32).to_le_bytes());
    data[40..].copy_from_slice(&[1, 2, 3, 88, 4, 5, 6, 99]);
    assert_eq!(decode_dib(&data).unwrap(), bitmap());
}

#[test]
fn dib_32_bitfields_require_bgr_masks_and_skip_mask_bytes() {
    let mut data = encode_dib(&bitmap()).unwrap();
    data[16..20].copy_from_slice(&3u32.to_le_bytes());
    let masks = [0xff0000u32, 0xff00, 0xff];
    data.splice(40..40, masks.into_iter().flat_map(u32::to_le_bytes));
    assert_eq!(decode_dib(&data).unwrap(), bitmap());
    data[40] = 0xff;
    assert!(decode_dib(&data).is_err());
    assert!(decode_dib(&data[..44]).is_err());
}

#[test]
fn dib_rejects_truncation_overflow_and_unsupported_layouts() {
    let data = encode_dib(&bitmap()).unwrap();
    for len in 0..data.len() {
        assert!(decode_dib(&data[..len]).is_err());
    }
    for (offset, value) in [
        (0, 39),
        (4, -1),
        (4, 0),
        (8, i32::MIN),
        (12, 2),
        (16, 1),
        (32, -1),
    ] {
        let mut bad = data.clone();
        bad[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        assert!(decode_dib(&bad).is_err());
    }
    assert_eq!(pixel_bytes(4096, 4096).unwrap(), 64 * 1024 * 1024);
    assert!(pixel_bytes(4096, 4097).is_err());
    assert!(pixel_bytes(u32::MAX, u32::MAX).is_err());
    let mut bad = bitmap();
    bad.pixels.pop();
    assert!(encode_dib(&bad).is_err());
}
