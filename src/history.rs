use opaste::{Bitmap, Clip, Filter, Limits, Summary};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, ErrorCode, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

// 单条安全上限独立于用户配置的历史总容量，避免损坏的数据触发超大分配。
const MAX_TEXT: usize = 16 * 1024 * 1024;
const MAX_FILES: usize = 16_384;
const MAX_IMAGE: usize = 64 * 1024 * 1024;
const PAGE_SIZE: i64 = 30;
const UNKNOWN_SOURCE: &str = "未知来源";
const ICON_SIZE: u32 = 96;
const LEGACY_ICON_SIZE: u32 = 24;
// 每页最多 30 张，未压缩预览合计不超过 6.6 MiB。
const THUMB_WIDTH: u32 = 320;
const THUMB_HEIGHT: u32 = 180;

pub struct Group {
    pub id: i64,
    pub name: String,
    pub icon: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImagePreview {
    pub scale: f64,
    pub x: i32,
    pub y: i32,
    // 图片超出窗口时，记录相对内边距的偏移，恢复之前看到的区域。
    pub offset_x: i32,
    pub offset_y: i32,
}

pub struct History {
    db: Connection,
    pub(crate) limits: Limits,
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// 旧记录里没有实际格式的 HTML 外壳改回纯文本，避免卡片继续显示 HTML。
fn drop_plain_html(tx: &Transaction) -> rusqlite::Result<()> {
    let mut stmt = tx.prepare(
        "SELECT c.id, c.data FROM contents c
         JOIN entries e ON e.id=c.id
         WHERE e.kind='text' AND c.data IS NOT NULL",
    )?;
    let rows = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(i64, Vec<u8>)>>>()?;
    drop(stmt);
    let mut changed = false;
    for (id, data) in rows {
        if opaste::html_has_formatting(&data) {
            continue;
        }
        let body_len: i64 = tx.query_row(
            "SELECT octet_length(body) FROM contents WHERE id=?",
            [id],
            |row| row.get(0),
        )?;
        tx.execute("UPDATE contents SET data=NULL WHERE id=?", [id])?;
        tx.execute(
            "UPDATE entries SET bytes=? WHERE id=?",
            params![body_len, id],
        )?;
        changed = true;
    }
    if changed {
        tx.execute_batch(
            "UPDATE byte_usage SET
                 total=(SELECT coalesce(sum(bytes), 0) FROM entries),
                 protected=(SELECT coalesce(sum(bytes), 0) FROM entries
                            WHERE favorite OR pinned)",
        )?;
    }
    Ok(())
}

impl History {
    pub fn open(dir: &Path, limits: Limits) -> Result<Self, String> {
        let mut db = Connection::open(dir.join("history.sqlite3")).map_err(error)?;
        let timeout = Duration::from_secs(5);
        db.busy_timeout(timeout).map_err(error)?;
        // 两个连接首次切换 WAL 时，锁升级可能跳过 busy_timeout。
        let start = Instant::now();
        while let Err(e) = db.execute_batch("PRAGMA journal_mode=WAL;") {
            if e.sqlite_error_code() != Some(ErrorCode::DatabaseBusy) || start.elapsed() >= timeout
            {
                return Err(format!("启用 WAL 失败：{e}"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA cache_size=-1024;")
            .map_err(error)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS entries (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 digest BLOB NOT NULL UNIQUE,
                 kind TEXT NOT NULL,
                 label TEXT NOT NULL,
                 saved INTEGER NOT NULL,
                 seq INTEGER NOT NULL UNIQUE,
                 bytes INTEGER NOT NULL,
                 favorite INTEGER NOT NULL DEFAULT 0,
                 pinned INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS by_position ON entries(pinned DESC, seq DESC);
             CREATE INDEX IF NOT EXISTS by_age ON entries(kind, saved);
             CREATE INDEX IF NOT EXISTS by_kind_seq ON entries(kind, seq)
                 WHERE NOT favorite AND NOT pinned;
             CREATE TABLE IF NOT EXISTS contents (
                 id INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
                 body TEXT NOT NULL,
                 data BLOB
             );",
        )
        .map_err(|e| format!("建表失败：{e}"))?;
        migrate_summaries(&tx).map_err(|e| format!("升级历史摘要失败：{e}"))?;
        // 旧库首次打开时汇总一次。之后由同一事务内的触发器维护，两个连接共享计数。
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS byte_usage AS
                 SELECT coalesce(sum(bytes), 0) AS total,
                        coalesce(sum(bytes) FILTER (WHERE favorite OR pinned), 0) AS protected
                 FROM entries;
             CREATE TRIGGER IF NOT EXISTS usage_insert AFTER INSERT ON entries BEGIN
                 UPDATE byte_usage SET total = total + NEW.bytes,
                     protected = protected + NEW.bytes * (NEW.favorite OR NEW.pinned);
             END;
             CREATE TRIGGER IF NOT EXISTS usage_delete AFTER DELETE ON entries BEGIN
                 UPDATE byte_usage SET total = total - OLD.bytes,
                     protected = protected - OLD.bytes * (OLD.favorite OR OLD.pinned);
             END;
             CREATE TRIGGER IF NOT EXISTS usage_update AFTER UPDATE OF favorite, pinned ON entries BEGIN
                 UPDATE byte_usage SET protected = protected
                     + NEW.bytes * ((NEW.favorite OR NEW.pinned) - (OLD.favorite OR OLD.pinned));
             END;",
        ).map_err(error)?;
        drop_plain_html(&tx).map_err(|e| format!("整理纯文本记录失败：{e}"))?;
        prune(&tx, limits).map_err(error)?;
        tx.commit().map_err(error)?;
        Ok(Self { db, limits })
    }

    pub fn save(&mut self, clip: &Clip) -> Result<(), String> {
        self.save_with_source(clip, "", None)
    }

    pub fn save_with_source(
        &mut self,
        clip: &Clip,
        source: &str,
        icon: Option<&Bitmap>,
    ) -> Result<(), String> {
        self.save_in_group(clip, source, icon, self.collection_id()?)
    }

    pub(crate) fn save_in_group(
        &mut self,
        clip: &Clip,
        source: &str,
        icon: Option<&Bitmap>,
        group: Option<i64>,
    ) -> Result<(), String> {
        // 只保留进程文件名；无来源时不能在不同程序之间共享图标。
        let mut source = source.rsplit(['\\', '/', ':']).next().unwrap_or("").trim();
        if source.is_empty()
            || source == "未知"
            || source.eq_ignore_ascii_case("unknown")
            || source.chars().any(char::is_control)
            || source.encode_utf16().count() > 255
        {
            source = UNKNOWN_SOURCE;
        }
        let icon = icon.filter(|icon| {
            source != UNKNOWN_SOURCE
                && icon.width == ICON_SIZE
                && icon.height == ICON_SIZE
                && icon.pixels.len() == (ICON_SIZE * ICON_SIZE * 4) as usize
                && icon.pixels.chunks_exact(4).all(|pixel| pixel[3] == 255)
        });
        let paths;
        let (kind, body, html): (&str, &str, Option<&[u8]>) = match clip {
            Clip::Text(text) => ("text", text, None),
            Clip::Rich { text, html } => ("text", text, Some(html)),
            Clip::Files(files) => {
                validate_paths(files.iter().map(String::as_str))?;
                paths = files.join("\n");
                ("files", &paths, None)
            }
            Clip::Image(_) => ("image", "", None),
        };
        if body.len().saturating_add(html.map_or(0, <[u8]>::len)) > MAX_TEXT {
            return Err("文本或富文本过大".into());
        }

        // 明确字段边界；位图按原始内容去重，不依赖 PNG 压缩器版本。
        let mut hash = Sha256::new();
        hash.update(kind);
        hash.update((body.len() as u64).to_le_bytes());
        hash.update(body);
        if let Some(bytes) = html {
            hash.update(b"html");
            hash.update(bytes);
        }
        let label = if let Clip::Image(bitmap) = clip {
            if image_size(bitmap.width, bitmap.height)? != bitmap.pixels.len() {
                return Err("位图数据长度错误".into());
            }
            hash.update(bitmap.width.to_le_bytes());
            hash.update(bitmap.height.to_le_bytes());
            hash.update(&bitmap.pixels);
            "图片".to_string()
        } else {
            body.chars()
                .take(160)
                .collect::<String>()
                .replace(['\r', '\n', '\t'], " ")
        };
        let digest: [u8; 32] = hash.finalize().into();

        // 压缩期间不占用写锁，去重仍在事务内判断。
        let (png, preview) = match clip {
            Clip::Image(bitmap) => (Some(encode_png(bitmap)?), Some(thumbnail(bitmap))),
            _ => (None, None),
        };
        let data = png.as_deref().or(html);
        // 保留旧版内容容量口径，派生的缩略图和共享图标不重复计费。
        let bytes = body.len() + data.map_or(0, <[u8]>::len);

        // 同一秒内也按复制顺序排列；重复复制不改变 id、收藏或置顶。
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        let seq: i64 = tx
            .query_row("SELECT coalesce(max(seq), 0) + 1 FROM entries", [], |row| {
                row.get(0)
            })
            .map_err(error)?;
        let updated = tx
            .execute(
                "UPDATE entries SET saved=unixepoch(), seq=?, source=? WHERE digest=?",
                params![seq, source, digest],
            )
            .map_err(error)?;
        if updated == 0 {
            tx.execute(
                "INSERT INTO entries(digest, kind, label, saved, seq, bytes, source)
                 VALUES (?, ?, ?, unixepoch(), ?, ?, ?)",
                params![digest, kind, label, seq, bytes, source],
            )
            .map_err(error)?;
        }
        if self.limits.bytes > 0 {
            // 清理前确保最新记录能留下；重复复制的保护项不新增占用。
            let required: u64 = tx
                .query_row(
                    "SELECT CASE WHEN favorite OR pinned THEN 0 ELSE protected + bytes END
                 FROM entries CROSS JOIN byte_usage WHERE seq=?",
                    [seq],
                    |row| row.get(0),
                )
                .map_err(error)?;
            if required > self.limits.bytes {
                return Err("历史容量不足：新内容与收藏、置顶记录无法同时保留".into());
            }
        }
        if updated == 0 {
            tx.execute(
                "INSERT INTO contents(id, body, data) VALUES (?, ?, ?)",
                params![tx.last_insert_rowid(), body, data],
            )
            .map_err(error)?;
        }
        // 已手动归组的内容不自动搬家；排队时若目标被删除，仍保留这条记录。
        if let Some(group) = group {
            tx.execute(
                "UPDATE entries SET group_id=(SELECT id FROM clip_groups WHERE id=?)
                 WHERE seq=? AND group_id IS NULL",
                params![group, seq],
            )
            .map_err(error)?;
        }
        if let Some(icon) = icon {
            tx.execute(
                "INSERT INTO source_icons(source, pixels) VALUES (?, ?)
                 ON CONFLICT(source) DO UPDATE SET pixels=excluded.pixels
                 WHERE pixels<>excluded.pixels",
                params![source, icon.pixels],
            )
            .map_err(error)?;
        }
        if let Some(preview) = preview {
            // 重复复制旧图片时也能补齐预览，不在迁移阶段读取原图。
            tx.execute(
                "INSERT INTO thumbnails(id, width, height, pixels, version)
                 SELECT id, ?, ?, ?, 1 FROM entries WHERE seq=?
                 ON CONFLICT(id) DO UPDATE SET width=excluded.width, height=excluded.height,
                     pixels=excluded.pixels, version=1 WHERE thumbnails.version=0",
                params![preview.width, preview.height, preview.pixels, seq],
            )
            .map_err(error)?;
        }
        prune(&tx, self.limits).map_err(error)?;
        tx.commit().map_err(error)
    }

    /// 同一批分页查询共享首次读取时的快照。回调结束即释放，不跨面板交互持有。
    pub fn snapshot<T>(&self, f: impl FnOnce(&Self) -> Result<T, String>) -> Result<T, String> {
        let tx = self.db.unchecked_transaction().map_err(error)?;
        let result = f(self)?;
        tx.commit().map_err(error)?;
        Ok(result)
    }

    pub fn count(&self, query: &str, filter: Filter) -> Result<usize, String> {
        let (selection, args) = matching_entries(query, filter);
        let sql = format!("SELECT count(*) {selection}");
        self.db
            .query_row(&sql, params_from_iter(args), |row| row.get(0))
            .map_err(error)
    }

    pub fn list(&self, query: &str, filter: Filter, page: usize) -> Result<Vec<Summary>, String> {
        let (mut rows, outdated) = self.cached_page(query, filter, page)?;
        for row in &mut rows {
            if outdated.contains(&row.id) {
                if let Ok(Some(preview)) = self.preview_from_original(row.id) {
                    row.thumbnail = Some(preview);
                }
            }
        }
        Ok(rows)
    }

    // 界面在只读快照内调用，先展示已有缓存，不在这里解码原图或升级写锁。
    pub fn cached_page(
        &self,
        query: &str,
        filter: Filter,
        page: usize,
    ) -> Result<(Vec<Summary>, Vec<i64>), String> {
        let Some(offset) = i64::try_from(page)
            .ok()
            .and_then(|p| p.checked_mul(PAGE_SIZE))
        else {
            return Ok((Vec::new(), Vec::new()));
        };
        let (selection, mut args) = matching_entries(query, filter);
        // 当前列表的置顶要参与分页，不能先按时间取一页再排序。
        args.push(Value::Text(pin_scope(filter)));
        args.extend([Value::Integer(PAGE_SIZE), Value::Integer(offset)]);
        let sql = format!(
            "WITH page AS (
                 SELECT id {selection}
                 ORDER BY EXISTS(
                     SELECT 1 FROM entry_pins WHERE entry_id=entries.id AND scope=:pin_scope
                 ) DESC, seq DESC
                 LIMIT ? OFFSET ?
             )
             SELECT e.id, e.label, e.kind, e.favorite,
                    EXISTS(SELECT 1 FROM entry_pins WHERE entry_id=e.id AND scope=:pin_scope),
                    CASE WHEN e.kind='text' THEN EXISTS(
                        SELECT 1 FROM contents WHERE id=e.id AND data IS NOT NULL
                    ) ELSE 0 END,
                    strftime(CASE WHEN date(e.saved, 'unixepoch', 'localtime')=date('now', 'localtime')
                                  THEN '%H:%M' ELSE '%m-%d %H:%M' END,
                             e.saved, 'unixepoch', 'localtime'),
                    e.source, e.note, e.group_id, i.pixels, t.width, t.height,
                    CASE WHEN typeof(t.width)='integer' AND typeof(t.height)='integer'
                         AND t.width BETWEEN 1 AND {THUMB_WIDTH} AND t.height BETWEEN 1 AND {THUMB_HEIGHT}
                         AND typeof(t.pixels)='blob' AND length(t.pixels)=t.width*t.height*4
                         THEN t.pixels END, coalesce(t.version, 0)=0
             FROM page JOIN entries e ON e.id=page.id
             LEFT JOIN source_icons i ON i.source=e.source
                 AND typeof(i.pixels)='blob'
                 AND length(i.pixels) IN ({ICON_SIZE}*{ICON_SIZE}*4, {LEGACY_ICON_SIZE}*{LEGACY_ICON_SIZE}*4)
             LEFT JOIN thumbnails t ON t.id=e.id AND e.kind='image'
             ORDER BY EXISTS(
                 SELECT 1 FROM entry_pins WHERE entry_id=e.id AND scope=:pin_scope
             ) DESC, e.seq DESC"
        );
        let mut stmt = self.db.prepare(&sql).map_err(error)?;
        let mut outdated = Vec::new();
        let rows = stmt
            .query_map(params_from_iter(args), |row| {
                let kind = match row.get::<_, String>(2)?.as_str() {
                    "text" => Filter::Text,
                    "files" => Filter::Files,
                    "image" => Filter::Images,
                    _ => return Err(rusqlite::Error::InvalidQuery),
                };
                let icon = row.get::<_, Option<Vec<u8>>>(10)?.map(|pixels| {
                    let side = if pixels.len() == (LEGACY_ICON_SIZE * LEGACY_ICON_SIZE * 4) as usize
                    {
                        LEGACY_ICON_SIZE
                    } else {
                        ICON_SIZE
                    };
                    Bitmap {
                        width: side,
                        height: side,
                        pixels,
                    }
                });
                let thumbnail = match row.get(13)? {
                    Some(pixels) => Some(Bitmap {
                        width: row.get(11)?,
                        height: row.get(12)?,
                        pixels,
                    }),
                    None => None,
                };
                let id = row.get(0)?;
                if kind == Filter::Images && row.get::<_, bool>(14)? {
                    outdated.push(id);
                }
                Ok(Summary {
                    id,
                    label: row.get(1)?,
                    kind,
                    favorite: row.get(3)?,
                    pinned: row.get(4)?,
                    html: row.get(5)?,
                    time: row.get(6)?,
                    source: row.get(7)?,
                    note: row.get(8)?,
                    group_id: row.get(9)?,
                    icon,
                    thumbnail,
                })
            })
            .map_err(error)?;
        let rows = rows.collect::<rusqlite::Result<Vec<_>>>().map_err(error)?;
        Ok((rows, outdated))
    }

    // 旧库才会按页启动。最多排队一张小图，避免与剪贴板写入争用同一队列。
    pub fn rebuild_previews(dir: &Path, ids: Vec<i64>) -> std::io::Result<Receiver<(i64, Bitmap)>> {
        let path = dir.join("history.sqlite3");
        let (send, results) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("preview-cache".into())
            .spawn(move || {
                let Ok(db) = Connection::open(path) else {
                    return;
                };
                if db
                    .execute_batch(
                        "PRAGMA foreign_keys=ON; PRAGMA cache_size=-512; PRAGMA busy_timeout=100;",
                    )
                    .is_err()
                {
                    return;
                }
                // 使用独立连接，不能再次执行启动时的迁移或历史清理。
                let history = History {
                    db,
                    limits: Limits::default(),
                };
                for id in ids {
                    if let Ok(Some(preview)) = history.preview_from_original(id) {
                        if send.send((id, preview)).is_err() {
                            break;
                        }
                    }
                }
            })?;
        Ok(results)
    }

    fn preview_from_original(&self, id: i64) -> Result<Option<Bitmap>, String> {
        let Clip::Image(bitmap) = self.get(id)? else {
            return Ok(None);
        };
        let preview = thumbnail(&bitmap);
        self.db
            .execute(
                "INSERT INTO thumbnails(id, width, height, pixels, version) VALUES (?1, ?2, ?3, ?4, 1)
                 ON CONFLICT(id) DO UPDATE SET
                     width=excluded.width, height=excluded.height, pixels=excluded.pixels, version=1",
                params![id, preview.width, preview.height, &preview.pixels],
            )
            .map_err(error)?;
        Ok(Some(preview))
    }

    pub fn collection_id(&self) -> Result<Option<i64>, String> {
        self.db
            .query_row(
                "SELECT (SELECT group_id FROM collection_target WHERE slot=1)",
                [],
                |row| row.get(0),
            )
            .map_err(error)
    }

    pub fn collection_name(&self) -> Result<Option<String>, String> {
        self.db.query_row(
            "SELECT (SELECT name FROM clip_groups JOIN collection_target ON group_id=id WHERE slot=1)",
            [], |row| row.get(0)
        ).map_err(error)
    }

    pub fn set_collection(&self, group: Option<i64>) -> Result<(), String> {
        self.db
            .execute(
                "INSERT INTO collection_target(slot, group_id) VALUES(1, ?)
             ON CONFLICT(slot) DO UPDATE SET group_id=excluded.group_id",
                [group],
            )
            .map_err(error)?;
        Ok(())
    }

    pub fn groups(&self) -> Result<Vec<(i64, String)>, String> {
        Ok(self
            .group_details()?
            .into_iter()
            .map(|g| (g.id, g.name))
            .collect())
    }

    pub fn group_details(&self) -> Result<Vec<Group>, String> {
        let mut stmt = self
            .db
            .prepare("SELECT id, name, coalesce(icon, id % 8) FROM clip_groups ORDER BY id")
            .map_err(error)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(Group {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    icon: row.get(2)?,
                })
            })
            .map_err(error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(error)
    }

    pub fn create_configured_group(
        &mut self,
        name: &str,
        move_entry: Option<i64>,
        collect: bool,
    ) -> Result<i64, String> {
        // 输入期间原记录可能已被清理，移入失败时一并撤销新分组和收集设置。
        let tx = self.db.unchecked_transaction().map_err(error)?;
        let id = self.create_group(name)?;
        if let Some(entry) = move_entry {
            self.assign(entry, Some(id))?;
        }
        if collect {
            self.set_collection(Some(id))?;
        }
        tx.commit().map_err(error)?;
        Ok(id)
    }

    fn group_name(name: &str) -> Result<&str, String> {
        let name = name.trim();
        if name.is_empty() || name.chars().any(char::is_control) || name.chars().count() > 128 {
            return Err("分组名应为 1 至 128 个可显示字符".into());
        }
        Ok(name)
    }

    pub fn rename_group(&mut self, id: i64, name: &str) -> Result<(), String> {
        let name = Self::group_name(name)?;
        let changed = self
            .db
            .execute(
                "UPDATE OR IGNORE clip_groups SET name=? WHERE id=?",
                params![name, id],
            )
            .map_err(error)?;
        if changed == 0 {
            return Err("分组名已存在或分组已删除".into());
        }
        Ok(())
    }

    pub fn set_group_icon(&mut self, id: i64, icon: u8) -> Result<(), String> {
        if icon >= 8 {
            return Err("无效的分组图标".into());
        }
        let changed = self
            .db
            .execute(
                "UPDATE clip_groups SET icon=? WHERE id=?",
                params![icon, id],
            )
            .map_err(error)?;
        if changed == 0 {
            return Err("分组已删除".into());
        }
        Ok(())
    }

    pub fn create_group(&self, name: &str) -> Result<i64, String> {
        let name = Self::group_name(name)?;
        let inserted = self
            .db
            .execute(
                "INSERT INTO clip_groups(name) VALUES (?) ON CONFLICT(name) DO NOTHING",
                [name],
            )
            .map_err(error)?;
        if inserted == 0 {
            return Err("分组名已存在".into());
        }
        Ok(self.db.last_insert_rowid())
    }

    pub fn delete_group(&mut self, group: i64) -> Result<(), String> {
        // 外键只清空归属，记录本身及其内容保留。
        self.db
            .execute("DELETE FROM clip_groups WHERE id=?", [group])
            .map_err(error)?;
        Ok(())
    }

    pub fn assign(&self, id: i64, group: Option<i64>) -> Result<(), String> {
        let changed = self
            .db
            .execute(
                "UPDATE entries SET group_id=? WHERE id=?",
                params![group, id],
            )
            .map_err(error)?;
        if changed == 0 {
            return Err("记录不存在".into());
        }
        Ok(())
    }

    /// 改这一条文本本身。富文本会改成纯文本；内容与另一条完全相同时不覆盖。
    pub fn replace_text(&mut self, id: i64, text: &str) -> Result<(), String> {
        if text.is_empty() || text.len() > MAX_TEXT {
            return Err("文本为空或过大".into());
        }
        let mut hash = Sha256::new();
        hash.update(b"text");
        hash.update((text.len() as u64).to_le_bytes());
        hash.update(text.as_bytes());
        let digest: [u8; 32] = hash.finalize().into();
        let label = text
            .chars()
            .take(160)
            .collect::<String>()
            .replace(['\r', '\n', '\t'], " ");
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        let found = tx
            .query_row(
                "SELECT kind, bytes, favorite OR pinned FROM entries WHERE id=?",
                [id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .map_err(|_| "记录不存在".to_string())?;
        if found.0 != "text" {
            return Err("只能修改文本记录".into());
        }
        let clash: i64 = tx
            .query_row(
                "SELECT count(*) FROM entries WHERE digest=? AND id<>?",
                params![digest, id],
                |row| row.get(0),
            )
            .map_err(error)?;
        if clash > 0 {
            return Err("历史里已经有相同内容".into());
        }
        let delta = text.len() as i64 - found.1;
        tx.execute("UPDATE contents SET body=?, data=NULL WHERE id=?", params![text, id])
            .map_err(error)?;
        tx.execute(
            "UPDATE entries SET digest=?, label=?, bytes=? WHERE id=?",
            params![digest, label, text.len() as i64, id],
        )
        .map_err(error)?;
        tx.execute(
            "UPDATE byte_usage SET total=total+?, protected=protected+?",
            params![delta, if found.2 == 0 { 0 } else { delta }],
        )
        .map_err(error)?;
        tx.commit().map_err(error)
    }

    pub fn set_note(&mut self, id: i64, note: &str) -> Result<(), String> {
        if note.contains('\0') || note.chars().count() > 4096 {
            return Err("备注不能包含空字符或超过 4096 个字符".into());
        }
        let changed = self
            .db
            .execute("UPDATE entries SET note=? WHERE id=?", params![note, id])
            .map_err(error)?;
        if changed == 0 {
            return Err("记录不存在".into());
        }
        Ok(())
    }

    pub fn image_preview(&self, id: i64) -> Result<Option<ImagePreview>, String> {
        let mut stmt = self.db.prepare(
            "SELECT scale, x, y, offset_x, offset_y FROM image_previews WHERE id=?",
        ).map_err(error)?;
        let mut rows = stmt.query([id]).map_err(error)?;
        let Some(row) = rows.next().map_err(error)? else {
            return Ok(None);
        };
        Ok(Some(ImagePreview {
            scale: row.get(0).map_err(error)?,
            x: row.get(1).map_err(error)?,
            y: row.get(2).map_err(error)?,
            offset_x: row.get(3).map_err(error)?,
            offset_y: row.get(4).map_err(error)?,
        }))
    }

    pub fn save_image_preview(&self, id: i64, preview: ImagePreview) -> Result<(), String> {
        // 预览期间记录可能已被自动清理，此时不再写入。
        self.db.execute(
            "INSERT INTO image_previews(id, scale, x, y, offset_x, offset_y)
             SELECT id, ?, ?, ?, ?, ? FROM entries WHERE id=? AND kind='image'
             ON CONFLICT(id) DO UPDATE SET scale=excluded.scale, x=excluded.x, y=excluded.y,
                 offset_x=excluded.offset_x, offset_y=excluded.offset_y",
            params![preview.scale, preview.x, preview.y, preview.offset_x, preview.offset_y, id],
        ).map_err(error)?;
        Ok(())
    }

    pub fn get(&self, id: i64) -> Result<Clip, String> {
        let sql = "SELECT kind, body, data FROM entries JOIN contents USING(id)
             WHERE id=? AND octet_length(body) + coalesce(length(data), 0)
                   <= CASE WHEN kind='image' THEN ? ELSE ? END";
        let mut stmt = self.db.prepare(sql).map_err(error)?;
        let mut rows = stmt
            .query(params![id, MAX_IMAGE, MAX_TEXT])
            .map_err(error)?;
        let row = rows.next().map_err(error)?.ok_or("记录不存在或内容过大")?;
        let body = row.get_ref(1).map_err(error)?.as_str().map_err(error)?;
        let data = row
            .get_ref(2)
            .map_err(error)?
            .as_blob_or_null()
            .map_err(error)?;
        match (row.get::<_, String>(0).map_err(error)?.as_str(), data) {
            ("text", None) => Ok(Clip::Text(body.into())),
            ("text", Some(html)) => Ok(Clip::Rich {
                text: body.into(),
                html: html.into(),
            }),
            ("files", None) => {
                validate_paths(body.split('\n'))?;
                Ok(Clip::Files(body.split('\n').map(String::from).collect()))
            }
            ("image", Some(png)) => decode_png(png).map(Clip::Image),
            _ => Err("历史记录格式错误".into()),
        }
    }

    pub fn toggle(&mut self, id: i64, pin: bool) -> Result<(), String> {
        self.toggle_scoped(id, pin, Filter::All)
    }

    /// 收藏在所有列表里相同。置顶按当前列表分开：全部、收藏、每个分组互不影响。
    pub fn toggle_scoped(&mut self, id: i64, pin: bool, filter: Filter) -> Result<(), String> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        if pin {
            let scope = pin_scope(filter);
            let removed = tx
                .execute(
                    "DELETE FROM entry_pins WHERE entry_id=? AND scope=?",
                    params![id, scope],
                )
                .map_err(error)?;
            if removed == 0 {
                let added = tx
                    .execute(
                        "INSERT INTO entry_pins(entry_id, scope)
                         SELECT id, ?2 FROM entries WHERE id=?1",
                        params![id, scope],
                    )
                    .map_err(error)?;
                if added == 0 {
                    return Err("记录不存在".into());
                }
            }
            // entries.pinned 只表示“任一列表置顶”，供清理时保护，不决定当前列表的图标。
            tx.execute(
                "UPDATE entries SET pinned=EXISTS(
                     SELECT 1 FROM entry_pins WHERE entry_id=?
                 ) WHERE id=?",
                [id, id],
            )
            .map_err(error)?;
        } else if tx
            .execute("UPDATE entries SET favorite=NOT favorite WHERE id=?", [id])
            .map_err(error)?
            == 0
        {
            return Err("记录不存在".into());
        }
        prune(&tx, self.limits).map_err(error)?;
        tx.commit().map_err(error)
    }

    pub fn delete(&mut self, id: i64) -> Result<(), String> {
        self.db
            .execute("DELETE FROM entries WHERE id=?", [id])
            .map_err(error)?;
        Ok(())
    }

    /// 只删除当前列表里的记录。全部、收藏、分组和类型筛选各自独立。
    pub fn clear_filter(&mut self, filter: Filter) -> Result<(), String> {
        let (selection, args) = matching_entries("", filter);
        let sql = format!("DELETE {selection}");
        self.db
            .execute(&sql, params_from_iter(args))
            .map_err(error)?;
        Ok(())
    }

    pub fn clear(&mut self) -> Result<(), String> {
        self.db
            .execute("DELETE FROM entries WHERE NOT favorite AND NOT pinned", [])
            .map_err(error)?;
        Ok(())
    }
}

// 统计和分页使用同一套条件。只有搜索且摘要未命中时才匹配正文，跳过图片和 HTML。
/// 文本、图片、文件都是“全部”的筛选，和全部共用置顶。
fn pin_scope(filter: Filter) -> String {
    match filter {
        Filter::Favorites => "favorites".to_owned(),
        Filter::Group(id) => format!("group:{id}"),
        Filter::All | Filter::Text | Filter::Images | Filter::Files => "all".to_owned(),
    }
}

fn matching_entries(query: &str, filter: Filter) -> (String, Vec<Value>) {
    let mut conditions = Vec::new();
    let mut args = Vec::new();
    match filter {
        Filter::All => {}
        Filter::Text => conditions.push("kind='text'"),
        Filter::Images => conditions.push("kind='image'"),
        Filter::Files => conditions.push("kind='files'"),
        Filter::Favorites => conditions.push("favorite=1"),
        Filter::Group(id) => {
            conditions.push("group_id=?");
            args.push(Value::Integer(id));
        }
    }
    if !query.is_empty() {
        // 内置 lower 只处理 ASCII 字母。纯中文、数字和符号无需逐行转换整段正文。
        let predicate = if query.bytes().any(|c| c.is_ascii_alphabetic()) {
            "(instr(lower(label), lower(:query)) > 0
              OR instr(lower(note), lower(:query)) > 0
              OR instr(lower(source), lower(:query)) > 0
              OR (kind<>'image' AND EXISTS (
                  SELECT 1 FROM contents WHERE contents.id=entries.id
                  AND instr(lower(body), lower(:query)) > 0
              )))"
        } else {
            "(instr(label, :query) > 0
              OR instr(note, :query) > 0
              OR instr(source, :query) > 0
              OR (kind<>'image' AND EXISTS (
                  SELECT 1 FROM contents WHERE contents.id=entries.id
                  AND instr(body, :query) > 0
              )))"
        };
        conditions.push(predicate);
        args.push(Value::Text(query.to_owned()));
    }
    let mut sql = String::from("FROM entries");
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    (sql, args)
}

// 在同一个 IMMEDIATE 事务内检查并加列，避免两个窗口首次打开旧库时重复迁移。
fn migrate_summaries(tx: &Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS clip_groups (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             name TEXT NOT NULL UNIQUE COLLATE NOCASE
         );
         CREATE TABLE IF NOT EXISTS source_icons (
             source TEXT PRIMARY KEY COLLATE NOCASE,
             pixels BLOB NOT NULL
         );
         CREATE TABLE IF NOT EXISTS collection_target (
             slot INTEGER PRIMARY KEY CHECK(slot=1),
             group_id INTEGER REFERENCES clip_groups(id) ON DELETE SET NULL
         );
         CREATE TABLE IF NOT EXISTS image_previews (
             id INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
             scale REAL NOT NULL CHECK(scale > 0 AND scale <= 8),
             x INTEGER NOT NULL,
             y INTEGER NOT NULL,
             offset_x INTEGER NOT NULL,
             offset_y INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS thumbnails (
             id INTEGER PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
             width INTEGER NOT NULL,
             height INTEGER NOT NULL,
             pixels BLOB NOT NULL
         );",
    )?;
    // 小原图更新前后尺寸相同，不能仅靠宽高判断是否需要重新采样。
    let versioned: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('thumbnails') WHERE name='version')",
        [],
        |row| row.get(0),
    )?;
    // 旧分组未指定图标时仍按原来的 ID 规则绘制。
    let has_icon: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('clip_groups') WHERE name='icon')",
        [],
        |row| row.get(0),
    )?;
    if !has_icon {
        tx.execute_batch(
            "ALTER TABLE clip_groups ADD COLUMN icon INTEGER CHECK(icon BETWEEN 0 AND 7)",
        )?;
    }
    if !versioned {
        tx.execute_batch("ALTER TABLE thumbnails ADD COLUMN version INTEGER NOT NULL DEFAULT 0")?;
    }
    for (name, definition) in [
        ("source", "TEXT COLLATE NOCASE NOT NULL DEFAULT '未知来源'"),
        ("note", "TEXT NOT NULL DEFAULT ''"),
        (
            "group_id",
            "INTEGER REFERENCES clip_groups(id) ON DELETE SET NULL",
        ),
    ] {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('entries') WHERE name=?)",
            [name],
            |row| row.get(0),
        )?;
        if !exists {
            tx.execute_batch(&format!(
                "ALTER TABLE entries ADD COLUMN {name} {definition}"
            ))?;
        }
    }
    let pins_exist: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='entry_pins')",
        [],
        |row| row.get(0),
    )?;
    if !pins_exist {
        tx.execute_batch(
            "CREATE TABLE entry_pins (
                 entry_id INTEGER NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
                 scope TEXT NOT NULL,
                 PRIMARY KEY (entry_id, scope)
             );
             INSERT INTO entry_pins(entry_id, scope)
             SELECT id, 'all' FROM entries WHERE pinned=1;",
        )?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS by_kind_position ON entries(kind, pinned DESC, seq DESC);
         CREATE INDEX IF NOT EXISTS by_favorite_position ON entries(pinned DESC, seq DESC)
             WHERE favorite=1;
         CREATE INDEX IF NOT EXISTS by_group_position ON entries(group_id, pinned DESC, seq DESC)
             WHERE group_id IS NOT NULL;
         CREATE INDEX IF NOT EXISTS by_source ON entries(source);
         CREATE TRIGGER IF NOT EXISTS remove_unused_icon AFTER DELETE ON entries BEGIN
             DELETE FROM source_icons WHERE source=OLD.source
                 AND NOT EXISTS(SELECT 1 FROM entries WHERE source=OLD.source);
         END;
         CREATE TRIGGER IF NOT EXISTS replace_unused_icon AFTER UPDATE OF source ON entries
         WHEN OLD.source<>NEW.source BEGIN
             DELETE FROM source_icons WHERE source=OLD.source
                 AND NOT EXISTS(SELECT 1 FROM entries WHERE source=OLD.source);
         END;",
    )
}

fn prune(tx: &Transaction, limits: Limits) -> rusqlite::Result<()> {
    for (kind, days) in [
        ("text", limits.text_days),
        ("files", limits.file_days),
        ("image", limits.image_days),
    ] {
        if days > 0 {
            tx.execute(
                "DELETE FROM entries WHERE kind=? AND saved < unixepoch() - ? * 86400
                 AND NOT favorite AND NOT pinned",
                params![kind, days],
            )?;
        }
        if limits.per_kind > 0 {
            tx.execute(
                "DELETE FROM entries WHERE id IN (
                     SELECT id FROM entries WHERE kind=? AND NOT favorite AND NOT pinned
                     ORDER BY seq DESC LIMIT -1 OFFSET ?
                 )",
                params![kind, limits.per_kind],
            )?;
        }
    }
    if limits.bytes > 0 {
        // 保护项占用总容量，但只从最旧的普通记录开始淘汰。
        let total: u64 = tx.query_row("SELECT total FROM byte_usage", [], |row| row.get(0))?;
        if total > limits.bytes {
            // 找到足够释放空间的最早截止点即停止；保护项本身超额时清空普通项。
            tx.execute(
                "DELETE FROM entries WHERE NOT favorite AND NOT pinned AND seq <= coalesce((
                     SELECT seq FROM (
                         SELECT seq, bytes, sum(bytes) OVER (ORDER BY seq) AS freed
                         FROM entries WHERE NOT favorite AND NOT pinned
                     ) WHERE freed - bytes < ?1 AND freed >= ?1 LIMIT 1
                 ), (SELECT max(seq) FROM entries))",
                [total - limits.bytes],
            )?;
        }
    }
    Ok(())
}

// Windows 文件名不能包含换行，路径原样保存，不打开或删除原文件。
fn validate_paths<'a>(paths: impl Iterator<Item = &'a str>) -> Result<(), String> {
    let mut size = 0;
    for (index, path) in paths.enumerate() {
        if index >= MAX_FILES || path.is_empty() || path.contains(['\0', '\r', '\n']) {
            return Err("文件路径无效或数量过多".into());
        }
        size += path.len() + 1;
        if size > MAX_TEXT {
            return Err("文件路径过长".into());
        }
    }
    if size == 0 {
        return Err("文件列表为空".into());
    }
    Ok(())
}

fn image_size(width: u32, height: u32) -> Result<usize, String> {
    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        return Err("位图尺寸无效".into());
    }
    let bytes = width as usize * height as usize * 4;
    if bytes > MAX_IMAGE {
        return Err("位图过大".into());
    }
    Ok(bytes)
}

// 按覆盖面积混合颜色。用目标宽高作为坐标单位，非整数缩放时边缘像素也按比例计入。
fn thumbnail(bitmap: &Bitmap) -> Bitmap {
    let scale = (THUMB_WIDTH as f64 / bitmap.width as f64)
        .min(THUMB_HEIGHT as f64 / bitmap.height as f64)
        .min(1.0);
    let width = ((bitmap.width as f64 * scale).round() as u32).max(1);
    let height = ((bitmap.height as f64 * scale).round() as u32).max(1);
    if (width, height) == (bitmap.width, bitmap.height) {
        return Bitmap {
            width,
            height,
            pixels: bitmap.pixels.clone(),
        };
    }
    let area = u64::from(bitmap.width) * u64::from(bitmap.height);
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        let top = y * bitmap.height;
        let bottom = top + bitmap.height;
        for x in 0..width {
            let left = x * bitmap.width;
            let right = left + bitmap.width;
            let mut sums = [0u64; 3];
            for sy in top / height..bottom.div_ceil(height) {
                let dy = bottom.min((sy + 1) * height) - top.max(sy * height);
                for sx in left / width..right.div_ceil(width) {
                    let dx = right.min((sx + 1) * width) - left.max(sx * width);
                    let weight = u64::from(dx * dy);
                    let offset = ((sy * bitmap.width + sx) * 4) as usize;
                    for (channel, sum) in sums.iter_mut().enumerate() {
                        *sum += u64::from(bitmap.pixels[offset + channel]) * weight;
                    }
                }
            }
            pixels.extend_from_slice(&sums.map(|sum| ((sum + area / 2) / area) as u8));
            pixels.push(255);
        }
    }
    Bitmap {
        width,
        height,
        pixels,
    }
}

fn encode_png(bitmap: &Bitmap) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, bitmap.width, bitmap.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().map_err(error)?;
    let mut stream = writer.stream_writer().map_err(error)?;
    // 不透明 BGRA 逐行转 RGB，避免复制整张位图。
    let mut rgb = Vec::with_capacity(bitmap.width as usize * 3);
    for row in bitmap.pixels.chunks_exact(bitmap.width as usize * 4) {
        rgb.clear();
        for pixel in row.chunks_exact(4) {
            if pixel[3] != 255 {
                return Err("位图必须不透明".into());
            }
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
        stream.write_all(&rgb).map_err(error)?;
    }
    stream.finish().map_err(error)?;
    writer.finish().map_err(error)?;
    if bytes.len() > MAX_IMAGE {
        return Err("压缩图片过大".into());
    }
    Ok(bytes)
}

fn decode_png(bytes: &[u8]) -> Result<Bitmap, String> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_limits(png::Limits {
        bytes: 4 * 1024 * 1024,
    });
    let info = decoder.read_header_info().map_err(error)?;
    let (width, height) = (info.width, info.height);
    let size = image_size(width, height)?;
    if info.color_type != png::ColorType::Rgb
        || info.bit_depth != png::BitDepth::Eight
        || info.interlaced
    {
        return Err("图片格式错误".into());
    }
    let mut reader = decoder.read_info().map_err(error)?;
    let mut pixels = Vec::with_capacity(size);
    while let Some(row) = reader.next_row().map_err(error)? {
        for rgb in row.data().chunks_exact(3) {
            pixels.extend_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
        }
    }
    reader.finish().map_err(error)?;
    if pixels.len() != size {
        return Err("图片数据不完整".into());
    }
    Ok(Bitmap {
        width,
        height,
        pixels,
    })
}
