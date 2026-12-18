#[path = "../src/history.rs"]
mod history;

use history::History;
use opaste::{Bitmap, Clip, Filter, Limits};
use rusqlite::Connection;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "opaste-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn open(&self, limits: Limits) -> History {
        History::open(&self.0, limits).unwrap()
    }

    fn db(&self) -> Connection {
        Connection::open(self.0.join("history.sqlite3")).unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn image() -> Clip {
    Clip::Image(Bitmap {
        width: 2,
        height: 2,
        pixels: vec![1, 2, 3, 255, 9, 8, 7, 255, 5, 6, 7, 255, 0, 0, 0, 255],
    })
}

#[test]
fn concurrent_upgrade_keeps_legacy_rows_and_recognizes_html() {
    let dir = TempDir::new();
    dir.db()
        .execute_batch(
            "CREATE TABLE entries (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, digest BLOB NOT NULL UNIQUE,
                 kind TEXT NOT NULL, label TEXT NOT NULL, saved INTEGER NOT NULL,
                 seq INTEGER NOT NULL UNIQUE, bytes INTEGER NOT NULL,
                 favorite INTEGER NOT NULL DEFAULT 0, pinned INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE contents (
                 id INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
                 body TEXT NOT NULL, data BLOB
             );
             INSERT INTO entries VALUES
                 (42, x'01', 'text', 'old', unixepoch('2020-03-04 12:34', 'utc'), 1, 4, 1, 1),
                 (43, x'02', 'image', '图片',
                  unixepoch('now', 'localtime', 'start of day', '+12 hours', '+34 minutes', 'utc'),
                  2, 1, 0, 0);
             INSERT INTO contents VALUES (42, 'old', x'01'), (43, '', x'00');",
        )
        .unwrap();
    let start = std::sync::Barrier::new(2);
    let open = || {
        start.wait();
        dir.open(Limits::default())
    };
    let (mut writer, reader) = std::thread::scope(|scope| {
        let worker = scope.spawn(open);
        (open(), worker.join().unwrap())
    });
    let rows = reader.list("", Filter::All, 0).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, 42);
    let old = &rows[0];
    assert!(old.favorite && old.pinned && old.html);
    assert_eq!(old.time, "03-04 12:34");
    assert!(!old.source.is_empty());
    assert!(old.note.is_empty() && old.group_id.is_none() && old.icon.is_none());
    assert_eq!(
        reader.get(old.id).unwrap(),
        Clip::Rich {
            text: "old".into(),
            html: vec![1]
        }
    );
    let image_row = rows.iter().find(|row| row.id == 43).unwrap();
    assert!(!image_row.html && image_row.thumbnail.is_none());
    assert_eq!(image_row.time, "12:34");
    writer.set_note(old.id, "迁移后").unwrap();
    assert_eq!(reader.count("迁移后", Filter::Favorites).unwrap(), 1);
}

#[test]
fn duplicate_changes_source_and_preserves_user_metadata() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    let clip = Clip::Text("abc".into());
    let icon = Bitmap {
        width: 96,
        height: 96,
        pixels: [1, 2, 3, 255].repeat(96 * 96),
    };
    db.save_with_source(&clip, "before.exe", None).unwrap();
    let id = db.list("", Filter::All, 0).unwrap()[0].id;
    db.toggle(id, true).unwrap();
    db.toggle(id, false).unwrap();
    db.set_note(id, "备注%_").unwrap();
    let group = db.create_group("项目").unwrap();
    db.assign(id, Some(group)).unwrap();
    db.save_with_source(&clip, r"C:\private\Editor.exe", Some(&icon))
        .unwrap();
    db.save_with_source(&image(), "editor.exe", None).unwrap();
    drop(db);
    let mut db = dir.open(Limits::default());
    let rows = db.list("EDITOR.EXE", Filter::All, 0).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, id);
    let kept = &rows[0];
    assert_eq!(kept.source, "Editor.exe");
    assert!(kept.favorite && kept.pinned);
    assert_eq!(kept.note, "备注%_");
    assert_eq!(kept.group_id, Some(group));
    assert!(rows.iter().all(|row| row.icon.as_ref() == Some(&icon)));
    assert_eq!(db.count("private", Filter::All).unwrap(), 0);
    assert_eq!(db.count("before", Filter::All).unwrap(), 0);
    db.save(&clip).unwrap();
    let unknown = &db.list("", Filter::Group(group), 0).unwrap()[0];
    assert!(!unknown.source.is_empty() && unknown.icon.is_none());
    assert_eq!(db.count("editor.exe", Filter::All).unwrap(), 1);
    assert_eq!(
        db.list("", Filter::Images, 0).unwrap()[0].icon.as_ref(),
        Some(&icon)
    );
    db.clear().unwrap();
    let icon_count: i64 = dir
        .db()
        .query_row("SELECT count(*) FROM source_icons", [], |row| row.get(0))
        .unwrap();
    assert_eq!(icon_count, 0);
}

#[test]
fn invalid_cache_rows_do_not_hide_readable_content() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    let icon = Bitmap {
        width: 96,
        height: 96,
        pixels: vec![255; 96 * 96 * 4],
    };
    db.save_with_source(&image(), "unknown", Some(&icon))
        .unwrap();
    let row = &db.list("", Filter::Images, 0).unwrap()[0];
    assert!(row.icon.is_none());
    db.save_with_source(&image(), "Photos.exe", Some(&icon))
        .unwrap();
    dir.db()
        .execute_batch(
            "UPDATE thumbnails SET width=1.5, height=2, pixels=zeroblob(12);
             UPDATE source_icons SET pixels=zeroblob(2305);",
        )
        .unwrap();
    let rows = db.list("", Filter::All, 0).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].thumbnail.is_none() && rows[0].icon.is_none());
    assert_eq!(db.get(rows[0].id).unwrap(), image());
}

#[test]
fn count_matches_all_pages_for_body_note_source_and_group() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    let group = db.create_group("资料").unwrap();
    for i in 0..31 {
        let text = "长".repeat(300) + &format!("尾部{i}");
        db.save_with_source(&Clip::Text(text), "Test.exe", None)
            .unwrap();
    }
    db.save(&image()).unwrap();
    let id = db.list("", Filter::Images, 0).unwrap()[0].id;
    db.set_note(id, "尾部%_Test").unwrap();
    db.assign(id, Some(group)).unwrap();
    db.toggle(id, false).unwrap();
    for (query, filter, expected) in [
        ("", Filter::All, 32),
        ("尾部", Filter::Text, 31),
        ("test", Filter::All, 32),
        ("test.exe", Filter::Images, 0),
        ("%_", Filter::Favorites, 1),
        ("test", Filter::Group(group), 1),
        ("尾部", Filter::Files, 0),
    ] {
        let first = db.list(query, filter, 0).unwrap();
        let last = db.list(query, filter, 1).unwrap();
        assert_eq!(db.count(query, filter).unwrap(), expected);
        assert_eq!(first.len() + last.len(), expected);
    }
}

#[test]
fn deleting_group_only_unassigns_its_entries() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    let other = dir.open(Limits::default());
    assert!(db.create_group("  ").is_err());
    let group = db.create_group(" 参考 ").unwrap();
    assert!(db.create_group("参考").is_err());
    assert_eq!(other.groups().unwrap(), [(group, "参考".into())]);
    let clip = Clip::Text("保留正文".into());
    db.save(&clip).unwrap();
    let id = db.list("", Filter::All, 0).unwrap()[0].id;
    db.set_note(id, "保留备注").unwrap();
    db.assign(id, Some(group)).unwrap();
    db.assign(id, None).unwrap();
    assert_eq!(other.count("", Filter::Group(group)).unwrap(), 0);
    db.assign(id, Some(group)).unwrap();
    db.delete_group(group).unwrap();
    assert!(other.groups().unwrap().is_empty());
    assert!(db.assign(id, Some(group)).is_err());
    assert_eq!(other.get(id).unwrap(), clip);
    let row = &other.list("", Filter::All, 0).unwrap()[0];
    assert_eq!(row.group_id, None);
    assert_eq!(row.note, "保留备注");
    db.set_note(id, "").unwrap();
    assert_eq!(other.count("备注", Filter::All).unwrap(), 0);
}

#[test]
fn group_edits_survive_restart_without_changing_membership_or_collection() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    let id = db.create_group("常用语").unwrap();
    db.create_group("资料").unwrap();
    db.set_collection(Some(id)).unwrap();
    db.save(&Clip::Text("你好".into())).unwrap();
    assert_eq!(db.group_details().unwrap()[0].icon, (id % 8) as u8);
    assert!(db.rename_group(id, "  ").is_err());
    assert!(db.rename_group(id, "资料").is_err());
    assert!(db.set_group_icon(id, 8).is_err());
    db.rename_group(id, "  工作  ").unwrap();
    db.set_group_icon(id, 7).unwrap();
    drop(db);
    let mut db = dir.open(Limits::default());
    let group = &db.group_details().unwrap()[0];
    assert_eq!((group.id, group.name.as_str(), group.icon), (id, "工作", 7));
    assert_eq!(db.collection_name().unwrap().as_deref(), Some("工作"));
    assert_eq!(db.count("", Filter::Group(id)).unwrap(), 1);
    db.delete_group(id).unwrap();
    assert!(db.rename_group(id, "旧草稿").is_err());
    assert!(db.set_group_icon(id, 3).is_err());
    assert_eq!(db.collection_id().unwrap(), None);
    assert_eq!(db.count("", Filter::All).unwrap(), 1);
}

#[test]
fn group_submission_keeps_original_entry_after_capture_and_rolls_back_if_missing() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    db.save(&Clip::Text("原记录".into())).unwrap();
    let entry = db.list("", Filter::All, 0).unwrap()[0].id;
    db.save(&image()).unwrap();
    let group = db
        .create_configured_group("资料", Some(entry), true)
        .unwrap();
    let rows = db.list("", Filter::Group(group), 0).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, entry);
    assert!(db
        .create_configured_group("未完成", Some(-1), true)
        .is_err());
    assert_eq!(db.groups().unwrap(), [(group, "资料".into())]);
    assert_eq!(db.collection_id().unwrap(), Some(group));
}

#[test]
fn collection_persists_and_does_not_steal_records_from_other_groups() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    let work = db.create_group("工作").unwrap();
    let personal = db.create_group("个人").unwrap();
    let text = Clip::Text("已有内容".into());
    db.save(&text).unwrap();
    db.set_collection(Some(work)).unwrap();
    drop(db);

    let mut db = dir.open(Limits::default());
    assert_eq!(db.collection_name().unwrap().as_deref(), Some("工作"));
    assert_eq!(db.count("", Filter::Group(work)).unwrap(), 0);
    db.save(&text).unwrap();
    db.save(&image()).unwrap();
    assert_eq!(db.count("", Filter::Group(work)).unwrap(), 2);
    db.set_collection(Some(personal)).unwrap();
    db.save(&text).unwrap();
    assert_eq!(db.count("", Filter::Group(work)).unwrap(), 2);
    db.save(&Clip::Text("仅个人".into())).unwrap();
    assert_eq!(db.count("", Filter::Group(personal)).unwrap(), 1);
    db.set_collection(None).unwrap();
    db.save(&Clip::Text("普通内容".into())).unwrap();
    assert_eq!(db.count("", Filter::Group(personal)).unwrap(), 1);
    db.set_collection(Some(work)).unwrap();
    db.delete_group(work).unwrap();
    assert_eq!(db.collection_id().unwrap(), None);
    db.save_in_group(&Clip::Text("排队中的内容".into()), "", None, Some(work))
        .unwrap();
    assert_eq!(db.count("", Filter::All).unwrap(), 5);
    assert_eq!(db.list("", Filter::All, 0).unwrap()[0].group_id, None);
}

#[test]
fn panel_reads_old_cache_without_writing_and_background_worker_upgrades_it() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    db.save(&image()).unwrap();
    let sql = dir.db();
    sql.execute_batch("UPDATE thumbnails SET version=0, pixels=zeroblob(16);")
        .unwrap();
    let (page, ids) = db
        .snapshot(|db| db.cached_page("", Filter::Images, 0))
        .unwrap();
    assert_eq!(ids, vec![page[0].id]);
    assert_eq!(page[0].thumbnail.as_ref().unwrap().pixels[0], 0);
    let results = History::rebuild_previews(&dir.0, ids).unwrap();
    let (id, updated) = results
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    assert_eq!(id, page[0].id);
    assert_eq!(updated.pixels[0], 1);
    assert!(results.recv().is_err());
    assert!(db.cached_page("", Filter::Images, 0).unwrap().1.is_empty());
}

#[test]
fn large_history_filters_and_paginates_one_hundred_thousand_records() {
    let dir = TempDir::new();
    let db = dir.open(Limits::default());
    dir.db()
        .execute_batch(
            "BEGIN;
         WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<100000)
         INSERT INTO entries(id, digest, kind, label, saved, seq, bytes)
         SELECT i, CAST(i AS BLOB), 'text', '笔记 ' || i, unixepoch(), i, 32 FROM n;
         INSERT INTO contents(id, body)
         SELECT id, label || CASE WHEN id%1000=0 THEN ' 会议纪要' ELSE ' 普通记录' END FROM entries;
         COMMIT;",
        )
        .unwrap();
    for (query, page, total, size) in [
        ("", 0, 100000, 30),
        ("", 3333, 100000, 10),
        ("会议纪要", 0, 100, 30),
    ] {
        let start = std::time::Instant::now();
        db.snapshot(|db| {
            assert_eq!(db.count(query, Filter::All)?, total);
            let (rows, pending) = db.cached_page(query, Filter::All, page)?;
            assert_eq!(rows.len(), size);
            assert!(pending.is_empty());
            Ok(())
        })
        .unwrap();
        eprintln!(
            "100k: query={query:?}, page={page}, count + summaries: {:?}",
            start.elapsed()
        );
    }
}

#[test]
fn thumbnail_preserves_thin_strokes_without_changing_the_original() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    // 每四列只有一列黑线，单点采样会漏掉整条线。
    let mut pixels = vec![255; 1280 * 320 * 4];
    for block in pixels.chunks_exact_mut(16) {
        block[..3].fill(0);
    }
    let image = Clip::Image(Bitmap {
        width: 1280,
        height: 320,
        pixels,
    });
    db.save(&image).unwrap();
    let rows = db.list("", Filter::Images, 0).unwrap();
    let preview = rows[0].thumbnail.as_ref().unwrap();
    assert_eq!((preview.width, preview.height), (320, 80));
    assert!(preview
        .pixels
        .chunks_exact(4)
        .all(|p| p == [191, 191, 191, 255]));
    assert_eq!(db.get(rows[0].id).unwrap(), image);
}

#[test]
fn thumbnail_is_bounded_and_independent_of_original_and_content_budget() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    let image = Clip::Image(Bitmap {
        width: 320,
        height: 80,
        pixels: [5, 6, 7, 255].repeat(320 * 80),
    });
    db.save(&image).unwrap();
    drop(db);
    let sql = dir.db();
    let bytes = sql
        .query_row("SELECT length(data) FROM contents", [], |row| row.get(0))
        .unwrap();
    let mut db = dir.open(Limits {
        bytes,
        ..Limits::default()
    });
    db.save(&image).unwrap();
    sql.execute("UPDATE contents SET data=x'00'", []).unwrap();
    let rows = db.list("图片", Filter::Images, 0).unwrap();
    assert_eq!(rows.len(), 1);
    let preview = rows[0].thumbnail.as_ref().unwrap();
    assert_eq!((preview.width, preview.height), (320, 80));
    assert_eq!(preview.pixels, [5, 6, 7, 255].repeat(320 * 80));
    assert!(db.get(rows[0].id).is_err());
}

#[test]
fn old_thumbnail_is_rebuilt_from_the_original_once() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    let image = Clip::Image(Bitmap {
        width: 320,
        height: 80,
        pixels: [5, 6, 7, 255].repeat(320 * 80),
    });
    db.save(&image).unwrap();
    let id = db.list("", Filter::Images, 0).unwrap()[0].id;
    dir.db()
        .execute(
            "UPDATE thumbnails SET width=200, height=50, pixels=?, version=0 WHERE id=?",
            ([1u8, 2, 3, 255].repeat(200 * 50), id),
        )
        .unwrap();
    let first = db.list("", Filter::Images, 0).unwrap();
    let preview = first[0].thumbnail.as_ref().unwrap();
    assert_eq!((preview.width, preview.height), (320, 80));
    assert_eq!(preview.pixels, [5, 6, 7, 255].repeat(320 * 80));
    drop(db);
    let db = dir.open(Limits::default());
    dir.db()
        .execute(
            "UPDATE thumbnails SET width=80, height=32, pixels=? WHERE id=?",
            ([9u8, 9, 9, 255].repeat(80 * 32), id),
        )
        .unwrap();
    let second = db.list("", Filter::Images, 0).unwrap();
    assert_eq!(second[0].thumbnail.as_ref().unwrap().pixels[0], 9);
}

#[test]
fn round_trip_and_filter_all_formats() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    let text = "示例\r\n100%_原文";
    let clips = [
        Clip::Text(text.into()),
        Clip::Rich {
            text: text.into(),
            html: b"Version:1.0\r\n<b>One</b>\0".to_vec(),
        },
        Clip::Rich {
            text: text.into(),
            html: b"Version:1.0\r\n<i>One</i>\0".to_vec(),
        },
        Clip::Files(vec![r"C:\测试\a.txt".into(), r"D:\foo bar\b.jpg".into()]),
        image(),
    ];
    for clip in &clips {
        db.save(clip).unwrap();
    }
    drop(db);
    let db = dir.open(Limits::default());
    let rows = db.list("", Filter::All, 0).unwrap();
    assert_eq!(rows.len(), clips.len());
    for (row, clip) in rows.iter().zip(clips.iter().rev()) {
        assert_eq!(&db.get(row.id).unwrap(), clip);
    }
    assert_eq!(db.list("%_", Filter::Text, 0).unwrap().len(), 3);
    assert_eq!(db.list("%_", Filter::All, 0).unwrap().len(), 3);
    assert_eq!(
        db.list("B.JPG", Filter::Files, 0).unwrap()[0].kind,
        Filter::Files
    );
    assert_eq!(
        db.list("", Filter::Images, 0).unwrap()[0].kind,
        Filter::Images
    );
    assert!(db.list("One", Filter::All, 0).unwrap().is_empty());
}

#[test]
fn plain_html_wrapper_becomes_text_and_real_markup_stays() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    let plain = "修改需求走审批";
    let wrapper = format!(
        "Version:1.0\r\n<html><body><!--StartFragment-->{plain}<!--EndFragment--></body></html>\0"
    );
    db.save(&Clip::Rich {
        text: plain.into(),
        html: wrapper.into_bytes(),
    })
    .unwrap();
    let styled = format!(
        "Version:1.0\r\n<html><body><!--StartFragment--><b>重点</b>{plain}<!--EndFragment--></body></html>\0"
    );
    db.save(&Clip::Rich {
        text: plain.into(),
        html: styled.clone().into_bytes(),
    })
    .unwrap();
    drop(db);
    let db = dir.open(Limits::default());
    let rows = db.list("", Filter::All, 0).unwrap();
    assert!(rows[0].html);
    assert!(!rows[1].html);
    assert_eq!(db.get(rows[1].id).unwrap(), Clip::Text(plain.into()));
    assert_eq!(
        db.get(rows[0].id).unwrap(),
        Clip::Rich {
            text: plain.into(),
            html: styled.into_bytes(),
        }
    );
}

#[test]
fn duplicate_moves_to_front_without_losing_id_or_flags() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    let first = Clip::Text("甲".into());
    db.save(&first).unwrap();
    let id = db.list("", Filter::All, 0).unwrap()[0].id;
    db.toggle(id, false).unwrap();
    db.save(&image()).unwrap();
    db.save(&first).unwrap();
    let rows = db.list("", Filter::All, 0).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, id);
    assert_eq!(db.list("", Filter::Favorites, 0).unwrap(), rows[..1]);
    db.toggle(id, true).unwrap();
    db.save(&first).unwrap();
    db.save(&image()).unwrap();
    let rows = db.list("", Filter::All, 0).unwrap();
    assert_eq!(rows[0].id, id);
    assert!(rows[0].pinned && rows[0].favorite);
    db.toggle(id, false).unwrap();
    db.clear().unwrap();
    assert_eq!(db.get(id).unwrap(), first);
    db.toggle(id, true).unwrap();
    db.clear().unwrap();
    assert!(db.get(id).is_err());
}

#[test]
fn stable_pages_and_bounded_preview() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    for i in 0..30 {
        db.save(&Clip::Text(i.to_string())).unwrap();
    }
    let long = Clip::Text("中🙂".repeat(5000) + "尾部");
    db.save(&long).unwrap();
    let page = db.list("", Filter::All, 0).unwrap();
    assert_eq!(page.len(), 30);
    assert!(page[0].label.chars().count() <= 256);
    assert_eq!(db.get(page[0].id).unwrap(), long);
    assert_eq!(db.list("尾部", Filter::Text, 0).unwrap(), page[..1]);
    assert_eq!(page[29].label, "1");
    let last = db.list("", Filter::All, 1).unwrap();
    assert_eq!(last.len(), 1);
    assert_eq!(last[0].label, "0");
    assert!(db.list("", Filter::All, 2).unwrap().is_empty());
    assert!(db.list("", Filter::All, usize::MAX).unwrap().is_empty());
}

#[test]
fn expiry_uses_individual_days_and_keeps_protected_rows() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    db.save(&Clip::Text("已收藏".into())).unwrap();
    let id = db.list("", Filter::All, 0).unwrap()[0].id;
    db.toggle(id, false).unwrap();
    db.save(&Clip::Text("已过期".into())).unwrap();
    db.save(&Clip::Files(vec!["a".into()])).unwrap();
    db.save(&image()).unwrap();
    drop(db);
    dir.db()
        .execute("UPDATE entries SET saved = unixepoch() - 172800", [])
        .unwrap();
    let db = dir.open(Limits {
        text_days: 1,
        file_days: 0,
        image_days: 3,
        ..Limits::default()
    });
    assert_eq!(db.list("", Filter::All, 0).unwrap().len(), 3);
    assert_eq!(db.list("", Filter::Text, 0).unwrap()[0].id, id);
}

#[test]
fn count_is_per_kind_and_byte_budget_includes_protected_content() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits {
        per_kind: 1,
        bytes: 0,
        ..Limits::default()
    });
    db.save(&Clip::Text("原文".into())).unwrap();
    db.save(&Clip::Rich {
        text: "abc".into(),
        html: vec![1, 2],
    })
    .unwrap();
    db.save(&Clip::Files(vec!["a".into()])).unwrap();
    assert_eq!(db.list("", Filter::All, 0).unwrap().len(), 2);
    assert!(db.list("原文", Filter::All, 0).unwrap().is_empty());
    let rich = db.list("", Filter::Text, 0).unwrap()[0].id;
    db.toggle(rich, true).unwrap();
    drop(db);
    let mut db = dir.open(Limits {
        bytes: 8,
        ..Limits::default()
    });
    db.save(&Clip::Text("中".into())).unwrap();
    assert_eq!(db.list("", Filter::All, 0).unwrap().len(), 2);
    assert!(db.list("", Filter::Files, 0).unwrap().is_empty());
    drop(db);
    let db = dir.open(Limits {
        bytes: 1,
        ..Limits::default()
    });
    assert_eq!(db.list("", Filter::All, 0).unwrap().len(), 1);
    assert_eq!(db.list("", Filter::All, 0).unwrap()[0].id, rich);
}

#[test]
fn oversized_save_does_not_evict_existing_history() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits {
        bytes: 6,
        per_kind: 2,
        ..Limits::default()
    });
    db.save(&Clip::Text("one".into())).unwrap();
    db.save(&Clip::Text("two".into())).unwrap();
    let before = db.list("", Filter::All, 0).unwrap();
    let result = db.save(&Clip::Rich {
        text: "abc".into(),
        html: vec![1, 2, 3, 4],
    });
    assert_eq!(db.list("", Filter::All, 0).unwrap(), before);
    assert!(result.unwrap_err().contains("容量"));
    assert_eq!(db.get(before[1].id).unwrap(), Clip::Text("one".into()));
}

#[test]
fn protected_content_reduces_available_budget_without_sacrificing_ordinary_rows() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits {
        bytes: 8,
        ..Limits::default()
    });
    db.save(&Clip::Text("abc".into())).unwrap();
    db.save(&Clip::Text("def".into())).unwrap();
    let saved = db.list("", Filter::All, 0).unwrap();
    db.toggle(saved[0].id, true).unwrap();
    db.toggle(saved[1].id, false).unwrap();
    db.save(&Clip::Text("xy".into())).unwrap();
    let before = db.list("", Filter::All, 0).unwrap();
    let result = db.save(&Clip::Text("123".into()));
    assert_eq!(db.list("", Filter::All, 0).unwrap(), before);
    assert!(result.unwrap_err().contains("容量"));
    db.delete(saved[0].id).unwrap();
    db.save(&Clip::Text("123".into())).unwrap();
    assert_eq!(db.list("", Filter::All, 0).unwrap().len(), 3);
    db.clear().unwrap();
    db.save(&Clip::Text("12345".into())).unwrap();
    assert_eq!(db.list("", Filter::All, 0).unwrap().len(), 2);
}

#[test]
fn byte_eviction_stops_after_enough_unprotected_rows() {
    let dir = TempDir::new();
    let limits = Limits {
        bytes: 10,
        ..Limits::default()
    };
    let mut a = dir.open(limits);
    let mut b = dir.open(limits);
    a.save(&Clip::Text("aa".into())).unwrap();
    a.save(&Clip::Text("pin".into())).unwrap();
    let pinned = b.list("", Filter::All, 0).unwrap()[0].id;
    b.toggle(pinned, true).unwrap();
    b.save(&Clip::Text("bbb".into())).unwrap();
    a.save(&Clip::Text("cc".into())).unwrap();
    b.save(&Clip::Text("1234".into())).unwrap();
    let rows = a.list("", Filter::All, 0).unwrap();
    let labels: Vec<_> = rows.iter().map(|row| row.label.as_str()).collect();
    assert_eq!(labels, ["pin", "1234", "cc"]);
}

#[test]
fn clearing_a_list_does_not_remove_other_lists() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    db.save(&Clip::Text("全部".into())).unwrap();
    db.save(&Clip::Text("收藏".into())).unwrap();
    let favorite = db.list("", Filter::All, 0).unwrap()[0].id;
    db.toggle(favorite, false).unwrap();
    db.clear_filter(Filter::Favorites).unwrap();
    let rows = db.list("", Filter::All, 0).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].favorite);
    db.clear_filter(Filter::All).unwrap();
    assert_eq!(db.count("", Filter::All).unwrap(), 0);
}

#[test]
fn pins_stay_in_place_and_belong_to_one_list() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    db.save(&Clip::Text("旧".into())).unwrap();
    db.save(&Clip::Text("新".into())).unwrap();
    let rows = db.list("", Filter::All, 0).unwrap();
    let (newer, older) = (rows[0].id, rows[1].id);
    db.toggle(older, false).unwrap();
    db.toggle_scoped(older, true, Filter::Favorites).unwrap();
    let all = db.list("", Filter::All, 0).unwrap();
    assert_eq!((all[0].id, all[1].id), (newer, older));
    assert!(!all.iter().any(|row| row.pinned));
    let favorites = db.list("", Filter::Favorites, 0).unwrap();
    assert_eq!(favorites.len(), 1);
    assert!(favorites[0].pinned);
    let group = db.create_group("常用").unwrap();
    db.assign(older, Some(group)).unwrap();
    db.toggle_scoped(older, true, Filter::Group(group)).unwrap();
    assert!(db.list("", Filter::Group(group), 0).unwrap()[0].pinned);
    assert!(!db.list("", Filter::All, 0).unwrap()[1].pinned);
    db.toggle_scoped(older, true, Filter::All).unwrap();
    let pinned = db.list("", Filter::All, 0).unwrap();
    assert_eq!(pinned[0].id, older);
    assert!(pinned[0].pinned && !pinned[1].pinned);
    db.toggle_scoped(older, true, Filter::All).unwrap();
    let restored = db.list("", Filter::All, 0).unwrap();
    assert_eq!((restored[0].id, restored[1].id), (newer, older));
    assert!(restored.iter().all(|row| !row.pinned));
    db.toggle_scoped(older, true, Filter::Favorites).unwrap();
    assert!(!db.list("", Filter::Favorites, 0).unwrap()[0].pinned);
    assert!(db.list("", Filter::Group(group), 0).unwrap()[0].pinned);
}

#[test]
fn protected_duplicates_survive_a_smaller_budget_after_upgrade() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    let clip = Clip::Text("abcdef".into());
    db.save(&clip).unwrap();
    let id = db.list("", Filter::All, 0).unwrap()[0].id;
    db.toggle(id, true).unwrap();
    db.toggle(id, false).unwrap();
    drop(db);
    // 模拟还没有容量统计表的旧库。
    dir.db()
        .execute_batch(
            "DROP TRIGGER usage_insert; DROP TRIGGER usage_delete; DROP TRIGGER usage_update;
         DROP TABLE byte_usage;",
        )
        .unwrap();
    let mut db = dir.open(Limits {
        bytes: 4,
        ..Limits::default()
    });
    db.save(&clip).unwrap();
    db.toggle(id, true).unwrap();
    assert!(db.save(&Clip::Text("a".into())).is_err());
    assert_eq!(db.get(id).unwrap(), clip);
    db.toggle(id, false).unwrap();
    db.save(&Clip::Text("1234".into())).unwrap();
    assert_eq!(db.list("", Filter::All, 0).unwrap()[0].label, "1234");
}

#[test]
fn deleting_a_file_reference_never_touches_the_file() {
    let dir = TempDir::new();
    let path = dir.0.join("sample.txt");
    fs::write(&path, "sample").unwrap();
    let mut db = dir.open(Limits::default());
    let files = Clip::Files(vec![path.to_str().unwrap().into()]);
    db.save(&files).unwrap();
    let id = db.list("", Filter::All, 0).unwrap()[0].id;
    db.delete(id).unwrap();
    db.save(&files).unwrap();
    assert!(db.get(id).is_err());
    db.clear().unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), "sample");
}

#[test]
fn snapshot_keeps_pages_stable_while_another_connection_reorders_history() {
    let dir = TempDir::new();
    let reader = dir.open(Limits::default());
    let mut writer = dir.open(Limits::default());
    for i in 0..31 {
        writer.save(&Clip::Text(i.to_string())).unwrap();
    }

    let last = reader
        .snapshot(|view| {
            let first = view.list("", Filter::All, 0)?;
            assert_eq!(first.last().unwrap().label, "1");
            writer.save(&Clip::Text("0".into()))?;
            writer.save(&Clip::Text("new".into()))?;
            assert_eq!(view.list("", Filter::All, 0)?, first);
            view.list("", Filter::All, 1)
        })
        .unwrap();
    assert_eq!(last.len(), 1);
    assert_eq!(last[0].label, "0");
    assert_eq!(reader.list("", Filter::All, 0).unwrap()[0].label, "new");

    let failed: Result<(), String> = reader.snapshot(|view| {
        view.list("", Filter::All, 0)?;
        Err("取消读取".into())
    });
    assert_eq!(failed.unwrap_err(), "取消读取");
    writer.clear().unwrap();
    assert!(reader
        .snapshot(|view| view.list("", Filter::All, 0))
        .unwrap()
        .is_empty());
}

#[test]
fn independent_connections_see_commits_and_share_deduplication() {
    let dir = TempDir::new();
    let start = std::sync::Barrier::new(2);
    let copy = || {
        start.wait();
        let mut db = dir.open(Limits::default());
        for i in 0..10 {
            db.save(&Clip::Text(i.to_string())).unwrap();
            assert!(!db.list("", Filter::All, 0).unwrap().is_empty());
        }
        db
    };
    let (a, b) = std::thread::scope(|scope| {
        let worker = scope.spawn(copy);
        let a = copy();
        (a, worker.join().unwrap())
    });
    let rows = a.list("", Filter::All, 0).unwrap();
    assert_eq!(rows.len(), 10);
    assert_eq!(b.list("", Filter::All, 0).unwrap(), rows);
}

#[test]
fn failed_insert_rolls_back_metadata_and_bad_png_does_not_break_listing() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    let sql = dir.db();
    sql.execute_batch(
        "CREATE TRIGGER fail_insert BEFORE INSERT ON contents
         BEGIN SELECT RAISE(ABORT, '模拟写入失败'); END;",
    )
    .unwrap();
    assert!(db.save(&image()).is_err());
    assert!(db.list("", Filter::All, 0).unwrap().is_empty());
    sql.execute_batch("DROP TRIGGER fail_insert").unwrap();
    db.save(&image()).unwrap();
    let data: Vec<u8> = sql
        .query_row("SELECT data FROM contents", [], |row| row.get(0))
        .unwrap();
    assert!(data.starts_with(b"\x89PNG\r\n\x1a\n"));
    sql.execute("UPDATE contents SET data=x'00'", []).unwrap();
    let id = db.list("", Filter::All, 0).unwrap()[0].id;
    assert!(db.get(id).is_err());
    db.delete(id).unwrap();
    let count: i64 = sql
        .query_row("SELECT count(*) FROM contents", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn invalid_sizes_and_paths_are_rejected_before_storage() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    for (width, height) in [(0, 0), (1, 1), (u32::MAX, u32::MAX)] {
        assert!(db
            .save(&Clip::Image(Bitmap {
                width,
                height,
                pixels: vec![]
            }))
            .is_err());
    }
    assert!(db.save(&Clip::Files(vec![])).is_err());
    assert!(db.save(&Clip::Files(vec!["a\0b".into()])).is_err());
    assert!(db.list("", Filter::All, 0).unwrap().is_empty());
}

#[test]
fn replacing_text_keeps_the_record_and_drops_stale_formatting() {
    let dir = TempDir::new();
    let mut db = dir.open(Limits::default());
    db.save(&Clip::Rich {
        text: "原文".into(),
        html: b"<html><b>original</b></html>".to_vec(),
    })
    .unwrap();
    db.save(&Clip::Text("另一条".into())).unwrap();
    let rows = db.list("", Filter::All, 0).unwrap();
    let original = rows.iter().find(|row| row.label == "原文").unwrap().id;
    let other = rows.iter().find(|row| row.label == "另一条").unwrap().id;
    db.replace_text(original, "改过的原文").unwrap();
    assert!(matches!(db.get(original).unwrap(), Clip::Text(text) if text == "改过的原文"));
    assert_eq!(db.list("", Filter::All, 0).unwrap().iter().find(|row| row.id == original).unwrap().label, "改过的原文");
    assert!(db.replace_text(original, "另一条").is_err());
    assert!(matches!(db.get(other).unwrap(), Clip::Text(text) if text == "另一条"));
    assert!(db.replace_text(other, "").is_err());
}
