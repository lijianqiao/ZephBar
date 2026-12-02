//! SQLite 统一持久化封装（WAL 模式：Frecency 排序记忆 + 剪贴板历史）
//!
//! 实现流程：
//! 1. 所有 SQLite 建表与读写收口在 `StorageDb` 单一模块中，启用 `WAL` 日志与 `NORMAL` 同步兼顾性能与安全；
//! 2. 维护 `frecency_stats`（查询前缀 × 目标 ID → 命中次数与最后使用时间戳），按 7 天半衰期给出加权分；
//! 3. 维护 `clipboard_items`（内容哈希去重、置顶保护、按条数/天数/图片总空间上限执行 LRU 淘汰）；
//! 4. 提供 `checkpoint_truncate()` 供目录安全迁移前合拢 WAL 日志。

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::error::{ZephError, ZephResult};

/// 剪贴板条目类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipKind {
    Text,
    Color,
    Files,
    Image,
}

impl ClipKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Color => "color",
            Self::Files => "files",
            Self::Image => "image",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "color" => Self::Color,
            "files" => Self::Files,
            "image" => Self::Image,
            _ => Self::Text,
        }
    }
}

/// 待写入剪贴板库的条目参数
#[derive(Debug, Clone)]
pub struct NewClipItem {
    pub kind: ClipKind,
    pub content_hash: String,
    pub text_content: Option<String>,
    pub preview_text: String,
    pub image_path: Option<String>,
    pub image_bytes: u64,
    pub color_hex: Option<String>,
}

/// 从数据库查询出的剪贴板历史条目
#[derive(Debug, Clone)]
pub struct ClipRecord {
    pub id: i64,
    pub kind: ClipKind,
    #[allow(dead_code)]
    pub content_hash: String,
    pub text_content: Option<String>,
    pub preview_text: String,
    pub image_path: Option<String>,
    #[allow(dead_code)]
    pub image_bytes: u64,
    pub color_hex: Option<String>,
    pub pinned: bool,
    #[allow(dead_code)]
    pub created_at: i64,
    #[allow(dead_code)]
    pub updated_at: i64,
}

/// 统一 SQLite 数据库句柄
pub struct StorageDb {
    conn: Connection,
}

impl StorageDb {
    /// 打开磁盘数据库并自动初始化表结构
    pub fn open(path: &Path) -> ZephResult<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| ZephError::Init(format!("创建数据库目录失败: {e}")))?;
        }
        let conn = Connection::open(path)
            .map_err(|e| ZephError::Init(format!("打开 SQLite 失败: {e}")))?;
        let db = Self { conn };
        db.init_schema()?;
        Ok(db)
    }

    /// 打开内存数据库（供单元测试使用）
    #[cfg(test)]
    pub fn open_in_memory() -> ZephResult<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|e| ZephError::Init(format!("创建内存 SQLite 失败: {e}")))?;
        let db = Self { conn };
        db.init_schema()?;
        Ok(db)
    }

    fn init_schema(&self) -> ZephResult<()> {
        self.conn
            .execute_batch(
                "
                PRAGMA journal_mode = WAL;
                PRAGMA synchronous = NORMAL;

                CREATE TABLE IF NOT EXISTS frecency_stats (
                    query_prefix TEXT NOT NULL,
                    target_id    TEXT NOT NULL,
                    hit_count    INTEGER NOT NULL,
                    last_used_ts INTEGER NOT NULL,
                    PRIMARY KEY (query_prefix, target_id)
                );

                CREATE TABLE IF NOT EXISTS clipboard_items (
                    id           INTEGER PRIMARY KEY AUTOINCREMENT,
                    kind         TEXT NOT NULL,
                    content_hash TEXT NOT NULL UNIQUE,
                    text_content TEXT,
                    preview_text TEXT NOT NULL,
                    image_path   TEXT,
                    image_bytes  INTEGER NOT NULL DEFAULT 0,
                    color_hex    TEXT,
                    pinned       INTEGER NOT NULL DEFAULT 0,
                    created_at   INTEGER NOT NULL,
                    updated_at   INTEGER NOT NULL
                );

                CREATE INDEX IF NOT EXISTS idx_clip_order
                    ON clipboard_items (pinned DESC, updated_at DESC);
                ",
            )
            .map_err(|e| ZephError::Init(format!("初始化数据库结构失败: {e}")))?;
        Ok(())
    }

    /// 迁移目录前合拢 WAL 日志，避免落盘不一致
    #[allow(dead_code)]
    pub fn checkpoint_truncate(&self) -> ZephResult<()> {
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(|e| ZephError::Init(format!("WAL 检查点失败: {e}")))?;
        Ok(())
    }

    /// 记录一次用户选中目标，累计 Frecency 权重
    pub fn record_frecency(
        &self,
        query_prefix: &str,
        target_id: &str,
        now_ts: i64,
    ) -> ZephResult<()> {
        let norm_prefix = query_prefix.trim().to_lowercase();
        self.conn
            .execute(
                "
                INSERT INTO frecency_stats (query_prefix, target_id, hit_count, last_used_ts)
                VALUES (?1, ?2, 1, ?3)
                ON CONFLICT(query_prefix, target_id) DO UPDATE SET
                    hit_count = hit_count + 1,
                    last_used_ts = excluded.last_used_ts
                ",
                params![norm_prefix, target_id, now_ts],
            )
            .map_err(|e| ZephError::Init(format!("写入 Frecency 失败: {e}")))?;
        Ok(())
    }

    /// 查询某前缀下全部目标的 Frecency 加权分（用于排序叠加）
    pub fn load_frecency_scores(&self, query_prefix: &str, now_ts: i64) -> HashMap<String, i32> {
        let norm_prefix = query_prefix.trim().to_lowercase();
        let mut map = HashMap::new();
        let Ok(mut stmt) = self.conn.prepare(
            "SELECT target_id, hit_count, last_used_ts FROM frecency_stats WHERE query_prefix = ?1",
        ) else {
            return map;
        };

        let Ok(rows) = stmt.query_map(params![norm_prefix], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        }) else {
            return map;
        };

        for row in rows.flatten() {
            let (target_id, hits, last_ts) = row;
            let age_secs = (now_ts - last_ts).max(0);
            map.insert(target_id, compute_frecency_bonus(hits, age_secs));
        }
        map
    }

    /// 写入或去重刷新剪贴板条目，返回其行 ID
    pub fn upsert_clipboard_item(&self, item: &NewClipItem, now_ts: i64) -> ZephResult<i64> {
        self.conn
            .execute(
                "
                INSERT INTO clipboard_items
                    (kind, content_hash, text_content, preview_text, image_path, image_bytes, color_hex, pinned, created_at, updated_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?8)
                ON CONFLICT(content_hash) DO UPDATE SET
                    preview_text = excluded.preview_text,
                    updated_at = excluded.updated_at
                ",
                params![
                    item.kind.as_str(),
                    item.content_hash,
                    item.text_content,
                    item.preview_text,
                    item.image_path,
                    item.image_bytes as i64,
                    item.color_hex,
                    now_ts,
                ],
            )
            .map_err(|e| ZephError::Init(format!("写入剪贴板条目失败: {e}")))?;

        let id: i64 = self
            .conn
            .query_row(
                "SELECT id FROM clipboard_items WHERE content_hash = ?1",
                params![item.content_hash],
                |row| row.get(0),
            )
            .map_err(|e| ZephError::Init(format!("查询剪贴板 ID 失败: {e}")))?;
        Ok(id)
    }

    /// 按置顶优先 + 更新时间倒序搜索剪贴板历史
    pub fn query_clipboard_items(&self, keyword: &str, limit: usize) -> Vec<ClipRecord> {
        let kw = keyword.trim().to_lowercase();
        let sql = if kw.is_empty() {
            "SELECT id, kind, content_hash, text_content, preview_text, image_path, image_bytes, color_hex, pinned, created_at, updated_at
             FROM clipboard_items
             ORDER BY pinned DESC, updated_at DESC
             LIMIT ?1"
        } else {
            "SELECT id, kind, content_hash, text_content, preview_text, image_path, image_bytes, color_hex, pinned, created_at, updated_at
             FROM clipboard_items
             WHERE lower(preview_text) LIKE ?1 OR lower(COALESCE(text_content, '')) LIKE ?1
             ORDER BY pinned DESC, updated_at DESC
             LIMIT ?2"
        };

        let Ok(mut stmt) = self.conn.prepare(sql) else {
            return Vec::new();
        };

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ClipRecord> {
            let kind_s: String = row.get(1)?;
            let pinned_i: i64 = row.get(8)?;
            let img_bytes_i: i64 = row.get(6)?;
            Ok(ClipRecord {
                id: row.get(0)?,
                kind: ClipKind::from_db(&kind_s),
                content_hash: row.get(2)?,
                text_content: row.get(3)?,
                preview_text: row.get(4)?,
                image_path: row.get(5)?,
                image_bytes: img_bytes_i.max(0) as u64,
                color_hex: row.get(7)?,
                pinned: pinned_i != 0,
                created_at: row.get(9)?,
                updated_at: row.get(10)?,
            })
        };

        if kw.is_empty() {
            let Ok(rows) = stmt.query_map(params![limit as i64], map_row) else {
                return Vec::new();
            };
            rows.flatten().collect()
        } else {
            let pattern = format!("%{kw}%");
            let Ok(rows) = stmt.query_map(params![pattern, limit as i64], map_row) else {
                return Vec::new();
            };
            rows.flatten().collect()
        }
    }

    pub fn toggle_clipboard_pin(&self, id: i64) -> ZephResult<bool> {
        let current: Option<i64> = self
            .conn
            .query_row(
                "SELECT pinned FROM clipboard_items WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| ZephError::Init(format!("读取置顶状态失败: {e}")))?;

        let Some(prev) = current else {
            return Ok(false);
        };
        let next = if prev == 0 { 1 } else { 0 };
        self.conn
            .execute(
                "UPDATE clipboard_items SET pinned = ?1 WHERE id = ?2",
                params![next, id],
            )
            .map_err(|e| ZephError::Init(format!("更新置顶失败: {e}")))?;
        Ok(next != 0)
    }

    pub fn delete_clipboard_item(&self, id: i64) -> ZephResult<Option<String>> {
        let img: Option<String> = self
            .conn
            .query_row(
                "SELECT image_path FROM clipboard_items WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| ZephError::Init(format!("查询图片路径失败: {e}")))?
            .flatten();

        self.conn
            .execute("DELETE FROM clipboard_items WHERE id = ?1", params![id])
            .map_err(|e| ZephError::Init(format!("删除剪贴板条目失败: {e}")))?;
        Ok(img)
    }

    /// 清空全部未置顶剪贴板历史，并返回需一并清理的关联图片路径
    pub fn clear_unpinned_clipboard(&self) -> ZephResult<Vec<String>> {
        let mut imgs = Vec::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT image_path FROM clipboard_items WHERE pinned = 0 AND image_path IS NOT NULL")
                .map_err(|e| ZephError::Init(format!("查询未置顶图片失败: {e}")))?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| ZephError::Init(format!("读取未置顶图片失败: {e}")))?;
            for p in rows.flatten() {
                imgs.push(p);
            }
        }
        self.conn
            .execute("DELETE FROM clipboard_items WHERE pinned = 0", [])
            .map_err(|e| ZephError::Init(format!("清空未置顶剪贴板失败: {e}")))?;
        Ok(imgs)
    }

    /// 按最大天数、最大总条数、最大图片空间上限执行 LRU 清理（严格保护置顶项），返回待删除的图片文件路径
    pub fn prune_clipboard(
        &self,
        now_ts: i64,
        max_items: usize,
        max_days: u32,
        max_image_bytes: u64,
    ) -> ZephResult<Vec<String>> {
        let mut removed_images = Vec::new();

        // 1. 删除超出保留天数的未置顶条目
        if max_days > 0 {
            let cutoff = now_ts - (max_days as i64) * 86_400;
            self.collect_and_delete(
                "SELECT id, image_path FROM clipboard_items WHERE pinned = 0 AND updated_at < ?1",
                params![cutoff],
                &mut removed_images,
            )?;
        }

        // 2. 删除超出最大总条数的最旧未置顶条目
        let total: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM clipboard_items", [], |r| r.get(0))
            .unwrap_or(0);
        if total as usize > max_items {
            let overflow = total - max_items as i64;
            self.collect_and_delete(
                "SELECT id, image_path FROM clipboard_items WHERE pinned = 0 ORDER BY updated_at ASC LIMIT ?1",
                params![overflow],
                &mut removed_images,
            )?;
        }

        // 3. 若图片总空间超限，按最旧优先逐条删除未置顶图片条目
        let mut total_img_bytes: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(image_bytes), 0) FROM clipboard_items WHERE kind = 'image'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if total_img_bytes as u64 > max_image_bytes {
            let mut candidates = Vec::new();
            {
                let mut stmt = self
                    .conn
                    .prepare("SELECT id, image_path, image_bytes FROM clipboard_items WHERE pinned = 0 AND kind = 'image' ORDER BY updated_at ASC")
                    .map_err(|e| ZephError::Init(format!("查询图片 LRU 失败: {e}")))?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, i64>(2)?,
                        ))
                    })
                    .map_err(|e| ZephError::Init(format!("迭代图片 LRU 失败: {e}")))?;
                for row in rows.flatten() {
                    candidates.push(row);
                }
            }
            for (id, img, bytes) in candidates {
                if total_img_bytes as u64 <= max_image_bytes {
                    break;
                }
                self.conn
                    .execute("DELETE FROM clipboard_items WHERE id = ?1", params![id])
                    .map_err(|e| ZephError::Init(format!("删除超限图片记录失败: {e}")))?;
                if let Some(p) = img {
                    removed_images.push(p);
                }
                total_img_bytes = (total_img_bytes - bytes).max(0);
            }
        }

        Ok(removed_images)
    }

    fn collect_and_delete<P: rusqlite::Params>(
        &self,
        select_sql: &str,
        p: P,
        removed_images: &mut Vec<String>,
    ) -> ZephResult<()> {
        let mut ids = Vec::new();
        {
            let mut stmt = self
                .conn
                .prepare(select_sql)
                .map_err(|e| ZephError::Init(format!("准备清理查询失败: {e}")))?;
            let rows = stmt
                .query_map(p, |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
                })
                .map_err(|e| ZephError::Init(format!("执行清理查询失败: {e}")))?;
            for (id, img) in rows.flatten() {
                ids.push(id);
                if let Some(path) = img {
                    removed_images.push(path);
                }
            }
        }
        for id in ids {
            self.conn
                .execute("DELETE FROM clipboard_items WHERE id = ?1", params![id])
                .map_err(|e| ZephError::Init(format!("清理过期记录失败: {e}")))?;
        }
        Ok(())
    }
}

/// 计算 Frecency 排序加权分（命中数对数增益 + 7 天指数半衰期衰减）
pub fn compute_frecency_bonus(hit_count: i64, age_secs: i64) -> i32 {
    let hits = (hit_count.max(1) as f64).ln_1p();
    let half_life_secs = 7.0 * 86_400.0;
    let decay = (0.5_f64).powf(age_secs.max(0) as f64 / half_life_secs);
    (220.0 * hits * (0.35 + 0.65 * decay)).round() as i32
}

/// 获取当前 Unix 秒级时间戳
pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frecency_should_boost_frequent_and_recent_targets() {
        let db = StorageDb::open_in_memory().unwrap();
        let now = 1_700_000_000;

        db.record_frecency("wx", "app:wechat", now - 60).unwrap();
        db.record_frecency("wx", "app:wechat", now - 30).unwrap();
        db.record_frecency("wx", "app:wechat", now).unwrap();
        db.record_frecency("wx", "app:wxdevtools", now - 14 * 86_400)
            .unwrap();

        let scores = db.load_frecency_scores("WX", now);
        assert!(scores["app:wechat"] > scores["app:wxdevtools"]);
    }

    #[test]
    fn clipboard_upsert_should_dedup_and_prune_should_protect_pinned() {
        let db = StorageDb::open_in_memory().unwrap();
        let t0 = 1_700_000_000;

        let id1 = db
            .upsert_clipboard_item(
                &NewClipItem {
                    kind: ClipKind::Text,
                    content_hash: "h1".into(),
                    text_content: Some("pinned secret note".into()),
                    preview_text: "pinned secret note".into(),
                    image_path: None,
                    image_bytes: 0,
                    color_hex: None,
                },
                t0,
            )
            .unwrap();
        assert!(db.toggle_clipboard_pin(id1).unwrap());

        let id2 = db
            .upsert_clipboard_item(
                &NewClipItem {
                    kind: ClipKind::Image,
                    content_hash: "h2".into(),
                    text_content: None,
                    preview_text: "[图片 100x100]".into(),
                    image_path: Some("img2.png".into()),
                    image_bytes: 500,
                    color_hex: None,
                },
                t0 + 10,
            )
            .unwrap();
        let _id3 = db
            .upsert_clipboard_item(
                &NewClipItem {
                    kind: ClipKind::Text,
                    content_hash: "h3".into(),
                    text_content: Some("latest".into()),
                    preview_text: "latest".into(),
                    image_path: None,
                    image_bytes: 0,
                    color_hex: None,
                },
                t0 + 20,
            )
            .unwrap();
        // 重复哈希应刷新时间而非新增行
        let id2_dup = db
            .upsert_clipboard_item(
                &NewClipItem {
                    kind: ClipKind::Image,
                    content_hash: "h2".into(),
                    text_content: None,
                    preview_text: "[图片 100x100]".into(),
                    image_path: Some("img2.png".into()),
                    image_bytes: 500,
                    color_hex: None,
                },
                t0 + 30,
            )
            .unwrap();
        assert_eq!(id2, id2_dup);

        // 限制只留 2 条，h3 最旧未置顶应被淘汰，h1 置顶仍安全保留
        let removed = db.prune_clipboard(t0 + 35, 2, 30, 10_000).unwrap();
        assert!(removed.is_empty());

        let items = db.query_clipboard_items("", 10);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, id1);
        assert_eq!(items[1].id, id2);
    }
}
