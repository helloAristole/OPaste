#[path = "../src/settings.rs"]
mod settings;

use opaste::Limits;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn with_temp_dir(test: impl FnOnce(&Path)) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("opaste-settings-{}-{id}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let temp = TempDir(dir);
    test(&temp.0);
}

#[test]
fn line_size_survives_restart_and_rejects_invalid_values() {
    with_temp_dir(|dir| {
        assert_eq!(settings::load_line_size(dir), 3);
        for size in [1, 50, 12] {
            settings::save_line_size(dir, size).unwrap();
            assert_eq!(settings::load_line_size(dir), size);
        }
        assert!(settings::save_line_size(dir, 0).is_err());
        assert_eq!(settings::load_line_size(dir), 12);
        for invalid in ["0", "-1", "51", "损坏"] {
            fs::write(dir.join("line-size.txt"), invalid).unwrap();
            assert_eq!(settings::load_line_size(dir), 3);
        }
    });
}

#[test]
fn text_size_survives_restart_and_rejects_invalid_values() {
    with_temp_dir(|dir| {
        assert_eq!(settings::load_text_size(dir), settings::DEFAULT_TEXT_SIZE);
        for size in [1, 400, 28] {
            settings::save_text_size(dir, size).unwrap();
            assert_eq!(settings::load_text_size(dir), size);
        }
        assert!(settings::save_text_size(dir, 0).is_err());
        assert!(settings::save_text_size(dir, 401).is_err());
        assert_eq!(settings::load_text_size(dir), 28);
        for invalid in ["0", "-1", "401", "损坏"] {
            fs::write(dir.join("text-size.txt"), invalid).unwrap();
            assert_eq!(settings::load_text_size(dir), settings::DEFAULT_TEXT_SIZE);
        }
    });
}

#[test]
fn arrow_size_survives_restart_and_rejects_invalid_values() {
    with_temp_dir(|dir| {
        assert_eq!(settings::load_arrow_size(dir), 3);
        for size in [1, 50, 12] {
            settings::save_arrow_size(dir, size).unwrap();
            assert_eq!(settings::load_arrow_size(dir), size);
        }
        assert!(settings::save_arrow_size(dir, 51).is_err());
        assert_eq!(settings::load_arrow_size(dir), 12);
        for invalid in ["0", "-1", "51", "损坏"] {
            fs::write(dir.join("arrow-size.txt"), invalid).unwrap();
            assert_eq!(settings::load_arrow_size(dir), 3);
        }
    });
}

#[test]
fn first_load_creates_readable_defaults() {
    with_temp_dir(|dir| {
        let first = settings::load(dir).unwrap();
        let template = fs::read_to_string(dir.join("settings.ini")).unwrap();
        assert!(template.contains("不限"));
        assert!(template.contains("Alt"));
        let defaults = Limits::default();
        for config in [first, settings::load(dir).unwrap()] {
            assert_eq!(config.limits.text_days, defaults.text_days);
            assert_eq!(config.limits.image_days, defaults.image_days);
            assert_eq!(config.limits.file_days, defaults.file_days);
            assert_eq!(config.limits.per_kind, defaults.per_kind);
            assert_eq!(config.limits.bytes, defaults.bytes);
            assert_eq!(config.keys, *b"VSP");
            for name in [
                "KeePass.exe",
                "KeePassXC.exe",
                "1Password.exe",
                "Bitwarden.exe",
            ] {
                assert!(config.excluded.iter().any(|entry| entry == name));
            }
        }
    });
}

#[test]
fn partial_config_keeps_missing_defaults_without_writing_them_back() {
    with_temp_dir(|dir| {
        let path = dir.join("settings.ini");
        fs::write(&path, "history_key=z").unwrap();
        let config = settings::load(dir).unwrap();
        assert_eq!(config.keys, *b"ZSP");
        assert_eq!(config.limits.bytes, Limits::default().bytes);
        assert!(config.excluded.iter().any(|name| name == "KeePass.exe"));
        assert_eq!(fs::read_to_string(path).unwrap(), "history_key=z");
    });
}

#[test]
fn reads_windows_utf8_config_without_rewriting_it() {
    with_temp_dir(|dir| {
        let path = dir.join("settings.ini");
        let input = "\u{feff}; 保留注释\r\n# 注释\r\n\r\n text_days = 1\r\nimage_days=2\r\n\
                     file_days=3\r\nper_kind=400\r\ntotal_mib=8192\r\n\
                     history_key=s\r\nscreenshot_key=v\r\npaste_key=X\r\n\
                     excluded= 工具.exe, My App.EXE \r\n";
        fs::write(&path, input).unwrap();
        let config = settings::load(dir).unwrap();
        assert_eq!(config.limits.text_days, 1);
        assert_eq!(config.limits.image_days, 2);
        assert_eq!(config.limits.file_days, 3);
        assert_eq!(config.limits.per_kind, 400);
        assert_eq!(config.limits.bytes, 8192 * 1024 * 1024);
        assert_eq!(config.keys, *b"SVX");
        assert_eq!(config.excluded, ["工具.exe", "My App.EXE"]);
        assert_eq!(fs::read_to_string(path).unwrap(), input);
    });
}

#[test]
fn accepts_unlimited_values_and_explicitly_empty_exclusions() {
    with_temp_dir(|dir| {
        let input = "text_days=0\nimage_days=0\nfile_days=0\nper_kind=0\ntotal_mib=0\nexcluded=";
        fs::write(dir.join("settings.ini"), input).unwrap();
        let config = settings::load(dir).unwrap();
        assert_eq!(config.limits.text_days, 0);
        assert_eq!(config.limits.image_days, 0);
        assert_eq!(config.limits.file_days, 0);
        assert_eq!(config.limits.per_kind, 0);
        assert_eq!(config.limits.bytes, 0);
        assert!(config.excluded.is_empty());
        assert_eq!(config.keys, *b"VSP");
    });
}

#[test]
fn rejects_invalid_lines_without_disclosing_or_replacing_input() {
    with_temp_dir(|dir| {
        let path = dir.join("settings.ini");
        for line in [
            "private=private",
            "private",
            "text_days=private",
            "image_days=-1",
            "file_days=4294967296",
            "per_kind=",
            "total_mib=17592186044416",
            "history_key=VV",
            "screenshot_key=9",
            "paste_key=中",
            "history_key=s",
            "paste_key=a\nscreenshot_key=A",
            "per_kind=4\nper_kind=5",
            "excluded=C:\\private.exe",
            "excluded=private.txt",
            "excluded=private.exe,,other.exe",
        ] {
            let input = format!("# 注释\n\n{line}");
            fs::write(&path, &input).unwrap();
            let error = settings::load(dir).expect_err(line);
            assert!(
                error.contains(&format!("第 {} 行", input.lines().count())),
                "{error}"
            );
            assert!(!error.contains("private"));
            assert_eq!(fs::read_to_string(&path).unwrap(), input);
        }
    });
}

#[test]
fn reports_invalid_encoding_at_the_affected_line() {
    with_temp_dir(|dir| {
        let path = dir.join("settings.ini");
        let bytes = b"text_days=10\r\nexcluded=private\xff";
        fs::write(&path, bytes).unwrap();
        let error = settings::load(dir).unwrap_err();
        assert!(error.contains("第 2 行"));
        assert!(!error.contains("private"));
        assert_eq!(fs::read(path).unwrap(), bytes);
    });
}

#[test]
fn old_files_keep_defaults_and_window_edits_round_trip() {
    with_temp_dir(|dir| {
        let path = dir.join("settings.ini");
        fs::write(&path, "\u{feff}# 我的设置\r\nhistory_key=X\r\n").unwrap();
        let old = settings::load(dir).unwrap();
        assert!(old.show_lens && old.pin_ocr && !old.windows_only);
        let mut next = old.clone();
        next.show_lens = false;
        next.pin_ocr = false;
        next.windows_only = true;
        next.keys.swap(0, 2);
        next.excluded = vec!["密码管理器.exe".into()];
        next.limits.image_days = 12;
        next.save(dir, &old).unwrap();
        assert_eq!(settings::load(dir).unwrap(), next);
        assert!(fs::read_to_string(path).unwrap().contains("# 我的设置"));
    });
}

#[test]
fn cannot_overwrite_external_edits_or_save_invalid_values() {
    with_temp_dir(|dir| {
        let old = settings::load(dir).unwrap();
        let mut next = old.clone();
        next.keys = *b"SSP";
        assert!(next.save(dir, &old).is_err());
        assert_eq!(settings::load(dir).unwrap(), old);
        let path = dir.join("settings.ini");
        fs::write(&path, "excluded=Private.exe").unwrap();
        assert!(old.save(dir, &old).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "excluded=Private.exe");
        fs::write(path, "pin_ocr=maybe").unwrap();
        assert!(settings::load(dir).is_err());
    });
}
