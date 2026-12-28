//! 可丢弃的单区 SQLite FTS5 v2 查询投影。缓存只接收已校验过的本区记录，
//! 支持 BM25 多字段加权排序、标题段落级切片检索与跨进程 `FileStamp` 复用。

use super::{CancelToken, DocumentStore, File, FileStamp, LocalVault, Path, PathBuf, Shelf, io};
use gitspace_application::documents::{Library, SearchHit, SearchQuery};
use rusqlite::{Connection, OpenFlags, params};
use std::collections::{BTreeMap, BTreeSet};

/// 当前 SQLite 索引结构版本（v1/v2/v3 旧库会自动经临时新库平滑重建为 v4）。
pub(super) const SCOPE_VERSION: i64 = 4;

/// SQLite 派生索引的只读状态摘要（供设置页与 MCP `doc_config_get` 独立展示）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexStats {
    /// 索引文件绝对路径。
    pub path: PathBuf,
    /// 索引文件是否存在。
    pub exists: bool,
    /// 索引文件大小（字节）。
    pub bytes: u64,
    /// 实际结构版本号（不存在或损坏时为 `0`）。
    pub schema_version: u32,
    /// 已索引文档总数。
    pub doc_count: usize,
    /// 已索引章节切片总数。
    pub section_count: usize,
    /// 已索引引用边总数。
    pub edge_count: usize,
}

/// 索引故障只影响投影。禁止把正文或 SQL 参数写入诊断；严格区分 `SQLITE_BUSY`/`LOCKED` 为 `WouldBlock`。
fn sql<T>(value: rusqlite::Result<T>) -> io::Result<T> {
    value.map_err(|e| {
        let code = e.sqlite_error_code();
        if matches!(
            code,
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        ) {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("SQLite 索引正忙 · {code:?}"),
            )
        } else {
            io::Error::other(format!("SQLite 索引异常 · {code:?}"))
        }
    })
}

/// 进程内有界连接缓存项，按 `(dev, ino)` 与最小长度核验物理文件未被替换或原地截断损坏。
struct CachedConn {
    path: PathBuf,
    dev: u64,
    ino: u64,
    read_only: bool,
    conn: Connection,
}

fn conn_pool() -> &'static std::sync::Mutex<Vec<CachedConn>> {
    static POOL: std::sync::OnceLock<std::sync::Mutex<Vec<CachedConn>>> =
        std::sync::OnceLock::new();
    POOL.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// 逐出指定路径的全部缓存连接（重建或替换库文件前调用）。
pub(crate) fn evict_workspace_index_conns(path: &Path) {
    if let Ok(mut pool) = conn_pool().lock() {
        pool.retain(|c| c.path != path);
    }
}

/// 逐出指定路径的全部缓存连接（模块内别名）。
fn evict_cached_conns(path: &Path) {
    evict_workspace_index_conns(path);
}

fn file_dev_ino(meta: &std::fs::Metadata) -> (u64, u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    }
    #[cfg(not(unix))]
    {
        (0, meta.len())
    }
}

/// 绝不连接用户配置指定的库，拒绝 URI、链接和未知身份；支持启用 WAL + mmap + 8 MiB 页缓存。
fn open_raw(path: &Path, read: bool, enable_wal: bool) -> io::Result<(Connection, u64, u64)> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("索引必须是普通文件"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(io::Error::other("索引有其他硬链接，已停用缓存"));
        }
    }
    let (dev, ino) = file_dev_ino(&meta);
    // WAL 并发读优先使用 READ_WRITE + query_only=ON，失败或无 WAL 时回退 READ_ONLY。
    let flags = if read && !enable_wal {
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW
    };
    let conn = match Connection::open_with_flags(path, flags) {
        Ok(c) => c,
        Err(_) if read => sql(Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        ))?,
        Err(e) => return sql(Err(e)),
    };
    let pragmas = if read {
        "PRAGMA trusted_schema=OFF; PRAGMA busy_timeout=1000; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-8000; PRAGMA mmap_size=67108864; PRAGMA query_only=ON;"
    } else if enable_wal {
        "PRAGMA trusted_schema=OFF; PRAGMA busy_timeout=1000; PRAGMA temp_store=MEMORY; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-8000; PRAGMA mmap_size=67108864; PRAGMA journal_mode=WAL; PRAGMA journal_size_limit=16777216;"
    } else {
        "PRAGMA trusted_schema=OFF; PRAGMA busy_timeout=1000; PRAGMA temp_store=MEMORY; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-8000;"
    };
    sql(conn.execute_batch(pragmas))?;
    Ok((conn, dev, ino))
}

/// 从连接池借用或打开带 WAL、`(dev, ino)` 与最小 SQLite 头长度（≥100 字节）校验的连接。
/// 仅在回调返回 `Ok` 且未检测到损坏时归还连接；出错时直接丢弃连接避免污染池。
fn with_conn<T>(
    path: &Path,
    read: bool,
    f: impl FnOnce(&mut Connection) -> io::Result<T>,
) -> io::Result<T> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("索引必须是普通文件"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(io::Error::other("索引有其他硬链接，已停用缓存"));
        }
    }
    let (dev, ino) = file_dev_ino(&meta);
    let can_reuse = meta.len() >= 100;
    let cached = if can_reuse {
        conn_pool().lock().ok().and_then(|mut pool| {
            let pos = pool.iter().position(|c| {
                c.path == path && c.dev == dev && c.ino == ino && c.read_only == read
            })?;
            Some(pool.swap_remove(pos))
        })
    } else {
        evict_cached_conns(path);
        None
    };
    let (mut conn, dev, ino) = match cached {
        Some(c) => (c.conn, c.dev, c.ino),
        None => open_raw(path, read, true)?,
    };
    let result = f(&mut conn);
    if result.is_ok()
        && let Ok(post_meta) = path.symlink_metadata()
        && post_meta.is_file()
        && post_meta.len() >= 100
        && file_dev_ino(&post_meta) == (dev, ino)
        && let Ok(mut pool) = conn_pool().lock()
    {
        if pool.len() >= 8 {
            pool.remove(0);
        }
        pool.push(CachedConn {
            path: path.to_path_buf(),
            dev,
            ino,
            read_only: read,
            conn,
        });
    }
    result
}

/// 在空临时库中创建全部 v2 派生表，FTS5 的 trigram 分词适用于没有空格的中文。
fn initialize(db: &Connection, key: &str) -> io::Result<()> {
    sql(db.execute_batch(
        "
        CREATE TABLE scope (workspace TEXT PRIMARY KEY, version INTEGER NOT NULL, digest TEXT NOT NULL);
        CREATE TABLE docs (
            id TEXT PRIMARY KEY,
            path TEXT UNIQUE NOT NULL,
            origin TEXT NOT NULL,
            kind TEXT NOT NULL,
            format TEXT NOT NULL,
            readonly INTEGER NOT NULL,
            title TEXT NOT NULL,
            aliases_text TEXT NOT NULL,
            tags_text TEXT NOT NULL,
            digest TEXT NOT NULL,
            size INTEGER NOT NULL,
            mtime_ns TEXT NOT NULL,
            inode INTEGER NOT NULL,
            has_health_warn INTEGER NOT NULL
        );
        CREATE TABLE sections (
            section_id INTEGER PRIMARY KEY,
            doc_id TEXT NOT NULL,
            heading_path TEXT NOT NULL,
            anchor TEXT NOT NULL,
            start_line INTEGER NOT NULL,
            end_line INTEGER NOT NULL,
            body_text TEXT NOT NULL
        );
        CREATE INDEX sections_doc_idx ON sections(doc_id);
        CREATE VIRTUAL TABLE docs_fts USING fts5(
            id UNINDEXED,
            title,
            aliases_text,
            tags_text,
            headings_text,
            body_text,
            tokenize='trigram'
        );
        CREATE VIRTUAL TABLE sections_fts USING fts5(
            heading_path,
            body_text,
            content='sections',
            content_rowid='section_id',
            tokenize='trigram'
        );
        CREATE TABLE edges (
            src TEXT NOT NULL,
            dst TEXT NOT NULL,
            kind TEXT NOT NULL,
            anchor TEXT NOT NULL,
            snippet TEXT NOT NULL,
            line INTEGER NOT NULL,
            PRIMARY KEY(src, dst, kind, line)
        );
        CREATE INDEX backlinks ON edges(dst);
        ",
    ))?;
    sql(db.execute(
        "INSERT INTO scope VALUES (?1, ?2, '')",
        params![key, SCOPE_VERSION],
    ))?;
    Ok(())
}

/// 缓存版本或工作区不符时，旧表不能被当作当前记录。
fn revision(db: &Connection, key: &str) -> io::Result<String> {
    sql(db.query_row(
        "SELECT digest FROM scope WHERE workspace=?1 AND version=?2",
        params![key, SCOPE_VERSION],
        |row| row.get(0),
    ))
}

/// 返回 ID、相对路径、原文字节摘要，供改名和删除对账。
fn records(db: &Connection) -> io::Result<BTreeMap<String, (String, String)>> {
    let mut stmt = sql(db.prepare("SELECT id, path, digest FROM docs"))?;
    let rows = sql(stmt.query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))))?;
    sql(rows.collect())
}

/// 提交前核对每个 ID、路径、摘要、边集和 FTS 行数。出错放弃整次事务；仅在显式重建时执行耗时的 FTS5 `integrity-check`。
fn verify(db: &Connection, library: &Library, run_integrity_check: bool) -> io::Result<()> {
    let actual = records(db)?;
    if actual.len() != library.pages.len()
        || library.pages.iter().any(|(id, p)| {
            !actual
                .get(id)
                .is_some_and(|(path, digest)| Path::new(path) == p.path && *digest == p.version.0)
        })
    {
        return Err(io::Error::other("索引与原文清单不一致"));
    }
    let mut stmt =
        sql(db.prepare("SELECT DISTINCT src, dst, kind FROM edges ORDER BY src, dst, kind"))?;
    let stored: Vec<(String, String, String)> =
        sql(sql(stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?.collect())?;
    let mut expected = library
        .edges
        .iter()
        .map(|e| (e.from.clone(), e.to.clone(), format!("{:?}", e.kind)))
        .collect::<Vec<_>>();
    expected.sort();
    expected.dedup();
    if stored != expected {
        return Err(io::Error::other("索引与原文关系不一致"));
    }
    let fts_count: i64 = sql(db.query_row("SELECT count(*) FROM docs_fts", [], |r| r.get(0)))?;
    if usize::try_from(fts_count).ok() != Some(actual.len()) {
        return Err(io::Error::other("全文索引缺少记录"));
    }
    let expected_sections: usize = library
        .pages
        .values()
        .map(|p| p.document.sections.len())
        .sum();
    let sec_count: i64 = sql(db.query_row("SELECT count(*) FROM sections", [], |r| r.get(0)))?;
    if usize::try_from(sec_count).ok() != Some(expected_sections) {
        return Err(io::Error::other("章节索引数量不一致"));
    }
    if run_integrity_check {
        sql(db.execute(
            "INSERT INTO sections_fts(sections_fts) VALUES('integrity-check')",
            [],
        ))?;
    }
    Ok(())
}

/// 将 `Kind` 映射为稳定索引键。
fn kind_key(kind: gitspace_domain::documents::Kind) -> &'static str {
    match kind {
        gitspace_domain::documents::Kind::Requirement => "requirement",
        gitspace_domain::documents::Kind::Knowledge => "knowledge",
        gitspace_domain::documents::Kind::Project => "project",
    }
}

/// 将 `DocFormat` 映射为稳定索引键。
fn format_key(format: &gitspace_domain::documents::DocFormat) -> &'static str {
    match format {
        gitspace_domain::documents::DocFormat::Markdown => "markdown",
        gitspace_domain::documents::DocFormat::Script(_) => "script",
        gitspace_domain::documents::DocFormat::Image(_) => "image",
    }
}

/// 转义 FTS5 字面短语，防止用户输入被解释为查询语法或因 `\0` 触发解析失败。
fn fts_literal(needle: &str) -> String {
    format!("\"{}\"", needle.replace('\0', "").replace('"', "\"\""))
}

/// 从匹配文本中提取包含关键词的首行摘要。
fn make_snippet(text: &str, needle_lower: &str) -> String {
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && trimmed.to_lowercase().contains(needle_lower) {
            return truncate_chars(trimmed, 140);
        }
    }
    truncate_chars(text.trim(), 140)
}

/// 按 Unicode 标量数安全截断摘要。
fn truncate_chars(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_owned();
    }
    let mut out = String::new();
    for ch in input.chars().take(max_chars) {
        out.push(ch);
    }
    out.push('…');
    out
}

impl LocalVault {
    /// 缓存与主记录、恢复前像不在同一位置。
    pub fn cache_path(&self) -> PathBuf {
        self.data().join("documents-index.sqlite3")
    }

    /// 读取当前派生索引文件状态（零扫描，独立于桌面 `Desk` 是否打开）。
    pub fn index_stats(&self) -> IndexStats {
        let path = self.cache_path();
        let Ok(meta) = path.symlink_metadata() else {
            return IndexStats {
                path,
                exists: false,
                bytes: 0,
                schema_version: 0,
                doc_count: 0,
                section_count: 0,
                edge_count: 0,
            };
        };
        if !meta.is_file() {
            return IndexStats {
                path,
                exists: false,
                bytes: 0,
                schema_version: 0,
                doc_count: 0,
                section_count: 0,
                edge_count: 0,
            };
        }
        let Ok(stats) = with_conn(&path, true, |db| {
            let key = self.workspace().0.to_string();
            let schema_version: u32 = db
                .query_row(
                    "SELECT version FROM scope WHERE workspace=?1",
                    [&key],
                    |r| r.get::<_, i64>(0),
                )
                .ok()
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let doc_count: usize = db
                .query_row("SELECT count(*) FROM docs", [], |r| r.get::<_, i64>(0))
                .ok()
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(0);
            let section_count: usize = db
                .query_row("SELECT count(*) FROM sections", [], |r| r.get::<_, i64>(0))
                .ok()
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(0);
            let edge_count: usize = db
                .query_row("SELECT count(*) FROM edges", [], |r| r.get::<_, i64>(0))
                .ok()
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(0);
            Ok((schema_version, doc_count, section_count, edge_count))
        }) else {
            return IndexStats {
                path,
                exists: true,
                bytes: meta.len(),
                schema_version: 0,
                doc_count: 0,
                section_count: 0,
                edge_count: 0,
            };
        };
        IndexStats {
            path,
            exists: true,
            bytes: meta.len(),
            schema_version: stats.0,
            doc_count: stats.1,
            section_count: stats.2,
            edge_count: stats.3,
        }
    }

    /// 从 v2 索引读取 `(path -> (id, digest, FileStamp))` 供 MCP 与保存前校验快速比对。
    pub(crate) fn load_index_entries(
        &self,
    ) -> Option<BTreeMap<PathBuf, (String, String, FileStamp)>> {
        with_conn(&self.cache_path(), true, |db| {
            let _ = revision(db, &self.workspace().0.to_string())?;
            let mut stmt =
                sql(db.prepare("SELECT path, id, digest, size, mtime_ns, inode FROM docs"))?;
            let rows = sql(stmt.query_map([], |r| {
                let path: String = r.get(0)?;
                let id: String = r.get(1)?;
                let digest: String = r.get(2)?;
                let size: i64 = r.get(3)?;
                let mtime_s: String = r.get(4)?;
                let inode: i64 = r.get(5)?;
                Ok((path, id, digest, size, mtime_s, inode))
            }))?;
            let mut map = BTreeMap::new();
            for row in rows {
                let (path, id, digest, size, mtime_s, inode) = sql(row)?;
                let modified_ns = mtime_s.parse::<i128>().unwrap_or(0);
                map.insert(
                    PathBuf::from(path),
                    (
                        id,
                        digest,
                        FileStamp {
                            size: size.max(0) as u64,
                            modified_ns,
                            inode: inode.max(0) as u64,
                        },
                    ),
                );
            }
            Ok(map)
        })
        .ok()
    }

    /// 增量对账先删除旧路径与对应切片，再插入新记录与段落切片。
    fn sync_index_cancellable(
        &self,
        db: &mut Connection,
        shelf: &Shelf,
        run_integrity_check: bool,
        cancel: &CancelToken,
    ) -> io::Result<()> {
        let key = self.workspace().0.to_string();
        // 快速路径：摘要一致且全部文档 `FileStamp` 一致时零写事务直接返回。
        if !run_integrity_check && revision(db, &key)? == shelf.revision.0 {
            let mut stamps_match = true;
            let mut count = 0usize;
            {
                let mut stmt =
                    sql(db.prepare_cached("SELECT id, size, mtime_ns, inode FROM docs"))?;
                let rows = sql(stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                }))?;
                for row in rows {
                    let (id, size, mtime_ns, inode) = sql(row)?;
                    count += 1;
                    let Some(page) = shelf.library.pages.get(&id) else {
                        stamps_match = false;
                        break;
                    };
                    if let Some(st) = shelf.stamps.get(&page.path)
                        && (size != st.size.min(i64::MAX as u64) as i64
                            || mtime_ns != st.modified_ns.to_string()
                            || inode != st.inode.min(i64::MAX as u64) as i64)
                    {
                        stamps_match = false;
                        break;
                    }
                }
            }
            if stamps_match && count == shelf.library.pages.len() {
                return Ok(());
            }
        }
        let tx = sql(db.transaction())?;
        let current = revision(&tx, &key)?;
        if current == shelf.revision.0 {
            // 摘要未变时仍检查并回写因 `git checkout` / `touch` 变更的 `FileStamp`，避免快速路径失效。
            let mut upd_stamp = sql(tx.prepare_cached(
                "UPDATE docs SET size=?1, mtime_ns=?2, inode=?3 WHERE id=?4 AND (size!=?1 OR mtime_ns!=?2 OR inode!=?3)",
            ))?;
            for (id, page) in &shelf.library.pages {
                if let Some(stamp) = shelf.stamps.get(&page.path) {
                    sql(upd_stamp.execute(params![
                        stamp.size.min(i64::MAX as u64) as i64,
                        stamp.modified_ns.to_string(),
                        stamp.inode.min(i64::MAX as u64) as i64,
                        id,
                    ]))?;
                }
            }
            drop(upd_stamp);
            if run_integrity_check {
                verify(&tx, &shelf.library, true)?;
            }
            return sql(tx.commit());
        }
        let old = records(&tx)?;
        let pages = &shelf.library.pages;
        let mut unchanged = BTreeSet::new();
        {
            let mut del_docs_fts = sql(tx.prepare_cached(
                "DELETE FROM docs_fts WHERE rowid=(SELECT rowid FROM docs WHERE id=?1)",
            ))?;
            let mut del_sec_fts = sql(tx.prepare_cached(
                "INSERT INTO sections_fts(sections_fts, rowid, heading_path, body_text) \
                 SELECT 'delete', section_id, heading_path, body_text FROM sections WHERE doc_id=?1",
            ))?;
            let mut del_sec = sql(tx.prepare_cached("DELETE FROM sections WHERE doc_id=?1"))?;
            let mut del_doc = sql(tx.prepare_cached("DELETE FROM docs WHERE id=?1"))?;
            for (idx, (id, (path, digest))) in old.iter().enumerate() {
                if idx.is_multiple_of(256) && cancel.is_cancelled() {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
                }
                if pages
                    .get(id)
                    .is_some_and(|p| p.path == Path::new(path) && p.version.0 == *digest)
                {
                    unchanged.insert(id);
                    continue;
                }
                sql(del_docs_fts.execute([id]))?;
                sql(del_sec_fts.execute([id]))?;
                sql(del_sec.execute([id]))?;
                sql(del_doc.execute([id]))?;
            }
        }
        {
            let mut ins_doc = sql(tx.prepare_cached(
                "INSERT INTO docs VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            ))?;
            let mut ins_docs_fts = sql(tx.prepare_cached(
                "INSERT INTO docs_fts(rowid, id, title, aliases_text, tags_text, headings_text, body_text) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            ))?;
            let mut ins_sec = sql(tx.prepare_cached(
                "INSERT INTO sections(doc_id, heading_path, anchor, start_line, end_line, body_text) VALUES (?1,?2,?3,?4,?5,?6)",
            ))?;
            let mut ins_sec_fts = sql(tx.prepare_cached(
                "INSERT INTO sections_fts(rowid, heading_path, body_text) VALUES (?1,?2,?3)",
            ))?;
            for (idx, (id, page)) in pages.iter().enumerate() {
                if idx.is_multiple_of(256) && cancel.is_cancelled() {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
                }
                if unchanged.contains(id) {
                    continue;
                }
                let path = page
                    .path
                    .to_str()
                    .ok_or_else(|| io::Error::other("路径无法表示"))?;
                let aliases_text = page.document.aliases.join(" ");
                let tags_text = page.document.tags.join(" ");
                let headings_text = page
                    .document
                    .outline
                    .iter()
                    .map(|h| h.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                let stamp = shelf.stamps.get(&page.path).copied().unwrap_or(FileStamp {
                    size: page.raw.len() as u64,
                    modified_ns: 0,
                    inode: 0,
                });
                let has_warn = i64::from(!page.document.health_warnings.is_empty());
                sql(ins_doc.execute(params![
                    id,
                    path,
                    page.document.origin.key(),
                    kind_key(page.document.kind),
                    format_key(&page.document.format),
                    i64::from(page.document.write_policy.is_readonly()),
                    page.document.title,
                    aliases_text,
                    tags_text,
                    page.version.0,
                    stamp.size.min(i64::MAX as u64) as i64,
                    stamp.modified_ns.to_string(),
                    stamp.inode.min(i64::MAX as u64) as i64,
                    has_warn,
                ]))?;
                let doc_rowid = tx.last_insert_rowid();
                sql(ins_docs_fts.execute(params![
                    doc_rowid,
                    id,
                    page.document.title.to_lowercase(),
                    aliases_text.to_lowercase(),
                    tags_text.to_lowercase(),
                    headings_text.to_lowercase(),
                    page.raw.to_lowercase(),
                ]))?;
                for sec in &page.document.sections {
                    sql(ins_sec.execute(params![
                        id,
                        sec.heading_path,
                        sec.anchor,
                        sec.start_line as i64,
                        sec.end_line as i64,
                        sec.text,
                    ]))?;
                    let sec_id = tx.last_insert_rowid();
                    sql(ins_sec_fts.execute(params![sec_id, sec.heading_path, sec.text]))?;
                }
            }
        }
        // 标题或路径变更会改变其他文档双链的解析，始终以新关系集合为准；预分组反链避免 O(E*M)。
        sql(tx.execute("DELETE FROM edges", []))?;
        {
            let mut mentions_by_edge: BTreeMap<
                (&str, &str, gitspace_domain::documents::Relation),
                Vec<&gitspace_application::documents::BacklinkMention>,
            > = BTreeMap::new();
            let mut seen_targets: BTreeSet<&str> = BTreeSet::new();
            for e in &shelf.library.edges {
                if seen_targets.insert(e.to.as_str()) {
                    for m in shelf
                        .library
                        .backlink_mentions(&gitspace_domain::documents::DocKey {
                            workspace: self.workspace(),
                            id: e.to.clone(),
                        })
                    {
                        mentions_by_edge
                            .entry((m.from.as_str(), e.to.as_str(), m.kind))
                            .or_default()
                            .push(m);
                    }
                }
            }
            let mut ins_edge =
                sql(tx.prepare_cached("INSERT OR REPLACE INTO edges VALUES (?1,?2,?3,?4,?5,?6)"))?;
            let mut inserted = 0usize;
            for e in &shelf.library.edges {
                if inserted.is_multiple_of(256) && cancel.is_cancelled() {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
                }
                let kind_str = format!("{:?}", e.kind);
                if let Some(ms) = mentions_by_edge.get(&(e.from.as_str(), e.to.as_str(), e.kind)) {
                    for m in ms {
                        sql(ins_edge.execute(params![
                            e.from,
                            e.to,
                            kind_str,
                            m.anchor.as_deref().unwrap_or(""),
                            m.context,
                            m.line.unwrap_or(0) as i64,
                        ]))?;
                        inserted += 1;
                    }
                } else {
                    sql(ins_edge.execute(params![e.from, e.to, kind_str, "", "", 0i64]))?;
                    inserted += 1;
                }
            }
        }
        sql(tx.execute(
            "UPDATE scope SET digest=?1 WHERE workspace=?2 AND version=?3",
            params![shelf.revision.0, key, SCOPE_VERSION],
        ))?;
        verify(&tx, &shelf.library, run_integrity_check)?;
        self.check()?;
        sql(tx.commit())
    }

    /// 全量重建使用同目录临时新库；若磁盘存在旧版 v1/v2/v3 索引则自动平滑升级至 v4（WAL）。
    pub(super) fn project_cancellable(
        &self,
        shelf: &Shelf,
        rebuild: bool,
        cancel: &CancelToken,
    ) -> io::Result<()> {
        let path = self.cache_path();
        let needs_fresh = match path.symlink_metadata() {
            Ok(meta) if !meta.is_file() => {
                return Err(io::Error::other("请核对索引路径，不能替换链接或目录"));
            }
            Ok(_) if !rebuild => {
                // 损坏/截断库或旧版索引自动落入临时新库重建自愈；SQLITE_BUSY/LOCKED 与取消信号严格向上传播。
                match with_conn(&path, false, |existing| {
                    match revision(existing, &self.workspace().0.to_string()) {
                        Ok(_) => self.sync_index_cancellable(existing, shelf, false, cancel),
                        Err(e) => Err(e),
                    }
                }) {
                    Ok(()) => return Ok(()),
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) =>
                    {
                        return Err(e);
                    }
                    Err(e)
                        if e.to_string().contains("普通文件")
                            || e.to_string().contains("硬链接") =>
                    {
                        return Err(e);
                    }
                    Err(_) => {}
                }
                true
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => true,
        };
        if !needs_fresh {
            return Ok(());
        }
        evict_cached_conns(&path);
        let pending = tempfile::NamedTempFile::new_in(self.data())?;
        {
            let (mut db, _, _) = open_raw(pending.path(), false, false)?;
            initialize(&db, &self.workspace().0.to_string())?;
            self.sync_index_cancellable(&mut db, shelf, true, cancel)?;
            sql(db.execute(
                "INSERT INTO docs_fts(docs_fts) VALUES('integrity-check')",
                [],
            ))?;
        }
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
        }
        pending.as_file().sync_all()?;
        self.check()?;
        // 清理可能残留的旧 WAL 伴生文件，防止新 DELETE 模式库被旧 WAL 污染。
        for suffix in ["-wal", "-shm"] {
            let sidecar = PathBuf::from(format!("{}{}", path.display(), suffix));
            let _ = std::fs::remove_file(&sidecar);
        }
        pending.persist(&path).map_err(|e| e.error)?;
        // 替换完成后以 WAL 模式初始化，支持后续 Desktop/MCP 并发读。
        let _ = with_conn(&path, false, |_| Ok(()));
        #[cfg(unix)]
        File::open(self.data())?.sync_all()?;
        Ok(())
    }

    /// 执行 SQLite FTS5 v2 加权检索（BM25 多字段权重 + 章节切片 + 1–2 字短词元数据优先）。
    fn query_ranked(&self, shelf: &Shelf, query: &SearchQuery) -> io::Result<Vec<SearchHit>> {
        with_conn(&self.cache_path(), true, |db| {
            self.query_ranked_on_conn(db, shelf, query)
        })
    }

    fn query_ranked_on_conn(
        &self,
        db: &Connection,
        shelf: &Shelf,
        query: &SearchQuery,
    ) -> io::Result<Vec<SearchHit>> {
        if revision(db, &self.workspace().0.to_string())? != shelf.revision.0 {
            return Err(io::Error::other("索引版本已变化"));
        }
        let needle = query.text.trim().replace('\0', "").to_lowercase();
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let limit = if query.limit == 0 {
            50
        } else {
            query.limit.clamp(1, 100)
        };
        let char_len = needle.chars().count();
        let origin_sql = query
            .origin
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let kind_sql = query.kind.map(kind_key);
        let format_sql = query
            .format
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let ro_sql = i64::from(query.writable_only);
        let mut hits: Vec<SearchHit> = Vec::new();
        let sql_limit = (limit.saturating_mul(4)).clamp(64, 512) as i64;
        if query.section_mode && char_len >= 3 {
            let mut stmt = sql(db.prepare(
                "SELECT s.doc_id, s.heading_path, s.anchor, s.start_line, s.body_text,
                        -bm25(sections_fts, 6.0, 1.0) AS score
                 FROM sections_fts
                 JOIN sections s ON s.section_id = sections_fts.rowid
                 JOIN docs d ON d.id = s.doc_id
                 WHERE sections_fts MATCH ?1
                   AND (?2 IS NULL OR d.origin = ?2)
                   AND (?3 IS NULL OR d.kind = ?3)
                   AND (?4 IS NULL OR d.format = ?4)
                   AND (?5 = 0 OR d.readonly = 0)
                 ORDER BY score DESC, s.doc_id, s.start_line
                 LIMIT ?6",
            ))?;
            let rows = sql(stmt.query_map(
                params![
                    fts_literal(&needle),
                    origin_sql,
                    kind_sql,
                    format_sql,
                    ro_sql,
                    sql_limit
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, f64>(5)?,
                    ))
                },
            ))?;
            let mut seen_docs = BTreeSet::new();
            for row in rows {
                let (doc_id, heading_path, anchor, start_line, body_text, score) = sql(row)?;
                let Some(page) = shelf.library.pages.get(&doc_id) else {
                    return Err(io::Error::other("索引记录已过期"));
                };
                if !query.matches_page(page) {
                    continue;
                }
                seen_docs.insert(doc_id.clone());
                hits.push(SearchHit {
                    doc_id,
                    score,
                    heading_path,
                    anchor,
                    line: start_line.max(1) as usize,
                    snippet: make_snippet(&body_text, &needle),
                });
                if hits.len() >= limit {
                    break;
                }
            }
            // 无章节切片文档（如脚本文档）与仅命中元数据的文档补充文档级检索结果。
            if hits.len() < limit {
                let mut fb_stmt = sql(db.prepare(
                    "SELECT d.id, -bm25(docs_fts, 0.0, 10.0, 6.0, 5.0, 4.0, 1.0) AS score
                     FROM docs_fts
                     JOIN docs d ON d.id = docs_fts.id
                     WHERE docs_fts MATCH ?1
                       AND NOT EXISTS (SELECT 1 FROM sections s WHERE s.doc_id = d.id)
                       AND (?2 IS NULL OR d.origin = ?2)
                       AND (?3 IS NULL OR d.kind = ?3)
                       AND (?4 IS NULL OR d.format = ?4)
                       AND (?5 = 0 OR d.readonly = 0)
                     ORDER BY score DESC, d.id",
                ))?;
                let fb_rows = sql(fb_stmt.query_map(
                    params![
                        fts_literal(&needle),
                        origin_sql,
                        kind_sql,
                        format_sql,
                        ro_sql
                    ],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)),
                ))?;
                for row in fb_rows {
                    let (doc_id, score) = sql(row)?;
                    if seen_docs.contains(&doc_id) {
                        continue;
                    }
                    let Some(page) = shelf.library.pages.get(&doc_id) else {
                        continue;
                    };
                    if !query.matches_page(page) {
                        continue;
                    }
                    hits.push(SearchHit {
                        doc_id,
                        score,
                        heading_path: String::new(),
                        anchor: String::new(),
                        line: 1,
                        snippet: make_snippet(page.body(), &needle),
                    });
                    if hits.len() >= limit {
                        break;
                    }
                }
            }
        } else if query.section_mode {
            let fallback_cap = (limit * 4).clamp(64, 512) as i64;
            // 1–2 字符短词章节切片检索：直接匹配 `sections` 列（external-content 不重复存储小写副本），并回退无章节脚本文档。
            let mut stmt = sql(db.prepare(
                "SELECT s.doc_id, s.heading_path, s.anchor, s.start_line, s.body_text,
                        (CASE WHEN instr(lower(s.heading_path), ?1)>0 THEN 8.0 ELSE 0.0 END + 1.0) AS score
                 FROM sections s
                 JOIN docs d ON d.id = s.doc_id
                 WHERE (instr(lower(s.heading_path), ?1)>0 OR instr(lower(s.body_text), ?1)>0)
                   AND (?2 IS NULL OR d.origin = ?2)
                   AND (?3 IS NULL OR d.kind = ?3)
                   AND (?4 IS NULL OR d.format = ?4)
                   AND (?5 = 0 OR d.readonly = 0)
                 ORDER BY score DESC, s.doc_id, s.start_line
                 LIMIT ?6",
            ))?;
            let rows = sql(stmt.query_map(
                params![
                    &needle,
                    origin_sql,
                    kind_sql,
                    format_sql,
                    ro_sql,
                    fallback_cap
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, f64>(5)?,
                    ))
                },
            ))?;
            let mut seen_docs = BTreeSet::new();
            for row in rows {
                let (doc_id, heading_path, anchor, start_line, body_text, score) = sql(row)?;
                let Some(page) = shelf.library.pages.get(&doc_id) else {
                    return Err(io::Error::other("索引记录已过期"));
                };
                if !query.matches_page(page) {
                    continue;
                }
                seen_docs.insert(doc_id.clone());
                hits.push(SearchHit {
                    doc_id,
                    score,
                    heading_path,
                    anchor,
                    line: start_line.max(1) as usize,
                    snippet: make_snippet(&body_text, &needle),
                });
                if hits.len() >= limit {
                    break;
                }
            }
            if hits.len() < limit {
                let mut fb_stmt = sql(db.prepare(
                    "SELECT d.id,
                            (CASE WHEN instr(f.title, ?1)>0 THEN 10.0 ELSE 0.0 END
                           + CASE WHEN instr(lower(d.id), ?1)>0 THEN 8.0 ELSE 0.0 END
                           + 1.0) AS score
                     FROM docs_fts f
                     JOIN docs d ON d.id = f.id
                     WHERE NOT EXISTS (SELECT 1 FROM sections s WHERE s.doc_id = d.id)
                       AND (instr(f.title, ?1)>0 OR instr(f.aliases_text, ?1)>0
                            OR instr(f.tags_text, ?1)>0 OR instr(lower(d.id), ?1)>0
                            OR instr(lower(d.path), ?1)>0 OR instr(f.body_text, ?1)>0)
                       AND (?2 IS NULL OR d.origin = ?2)
                       AND (?3 IS NULL OR d.kind = ?3)
                       AND (?4 IS NULL OR d.format = ?4)
                       AND (?5 = 0 OR d.readonly = 0)
                     ORDER BY score DESC, d.id
                     LIMIT ?6",
                ))?;
                let fb_rows = sql(fb_stmt.query_map(
                    params![
                        &needle,
                        origin_sql,
                        kind_sql,
                        format_sql,
                        ro_sql,
                        fallback_cap
                    ],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)),
                ))?;
                for row in fb_rows {
                    let (doc_id, score) = sql(row)?;
                    if seen_docs.contains(&doc_id) {
                        continue;
                    }
                    let Some(page) = shelf.library.pages.get(&doc_id) else {
                        continue;
                    };
                    if !query.matches_page(page) {
                        continue;
                    }
                    hits.push(SearchHit {
                        doc_id,
                        score,
                        heading_path: String::new(),
                        anchor: String::new(),
                        line: 1,
                        snippet: make_snippet(page.body(), &needle),
                    });
                    if hits.len() >= limit {
                        break;
                    }
                }
            }
        } else if char_len >= 3 {
            let mut stmt = sql(db.prepare(
                "SELECT d.id, -bm25(docs_fts, 0.0, 10.0, 6.0, 5.0, 4.0, 1.0) AS score
                 FROM docs_fts
                 JOIN docs d ON d.rowid = docs_fts.rowid
                 WHERE docs_fts MATCH ?1
                   AND (?2 IS NULL OR d.origin = ?2)
                   AND (?3 IS NULL OR d.kind = ?3)
                   AND (?4 IS NULL OR d.format = ?4)
                   AND (?5 = 0 OR d.readonly = 0)
                 ORDER BY score DESC, d.id
                 LIMIT ?6",
            ))?;
            let rows = sql(stmt.query_map(
                params![
                    fts_literal(&needle),
                    origin_sql,
                    kind_sql,
                    format_sql,
                    ro_sql,
                    sql_limit
                ],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)),
            ))?;
            let mut sec_stmt = sql(db.prepare(
                "SELECT s.heading_path, s.anchor, s.start_line, s.body_text
                 FROM sections s
                 WHERE s.doc_id=?1 AND (instr(lower(s.heading_path), ?2)>0 OR instr(lower(s.body_text), ?2)>0)
                 ORDER BY s.start_line LIMIT 1",
            ))?;
            for row in rows {
                let (doc_id, score) = sql(row)?;
                let Some(page) = shelf.library.pages.get(&doc_id) else {
                    return Err(io::Error::other("索引记录已过期"));
                };
                if !query.matches_page(page) {
                    continue;
                }
                let (heading_path, anchor, line, snippet) = sec_stmt
                    .query_row(params![&doc_id, &needle], |r| {
                        let hp: String = r.get(0)?;
                        let anc: String = r.get(1)?;
                        let ln: i64 = r.get(2)?;
                        let bt: String = r.get(3)?;
                        Ok((hp, anc, ln.max(1) as usize, make_snippet(&bt, &needle)))
                    })
                    .unwrap_or_else(|_| {
                        (
                            String::new(),
                            String::new(),
                            1,
                            make_snippet(page.body(), &needle),
                        )
                    });
                hits.push(SearchHit {
                    doc_id,
                    score,
                    heading_path,
                    anchor,
                    line,
                    snippet,
                });
                if hits.len() >= limit {
                    break;
                }
            }
        } else {
            // 1–2 字符短词：元数据列优先置顶（含 ID 与路径），全部使用预小写 FTS 列避免 SQLite `lower()` 仅折叠 ASCII。
            let mut stmt = sql(db.prepare(
                "SELECT f.id,
                        (CASE WHEN instr(f.title, ?1)>0 THEN 10.0 ELSE 0.0 END
                       + CASE WHEN instr(lower(d.id), ?1)>0 THEN 8.0 ELSE 0.0 END
                       + CASE WHEN instr(f.aliases_text, ?1)>0 THEN 6.0 ELSE 0.0 END
                       + CASE WHEN instr(f.tags_text, ?1)>0 THEN 5.0 ELSE 0.0 END
                       + CASE WHEN instr(lower(d.path), ?1)>0 THEN 4.0 ELSE 0.0 END
                       + 1.0) AS score
                 FROM docs_fts f
                 JOIN docs d ON d.id = f.id
                 WHERE (instr(f.title, ?1)>0
                    OR instr(f.aliases_text, ?1)>0
                    OR instr(f.tags_text, ?1)>0
                    OR instr(lower(d.id), ?1)>0
                    OR instr(lower(d.path), ?1)>0
                    OR instr(f.body_text, ?1)>0)
                   AND (?2 IS NULL OR d.origin = ?2)
                   AND (?3 IS NULL OR d.kind = ?3)
                   AND (?4 IS NULL OR d.format = ?4)
                   AND (?5 = 0 OR d.readonly = 0)
                 ORDER BY score DESC, f.id",
            ))?;
            let rows = sql(stmt.query_map(
                params![&needle, origin_sql, kind_sql, format_sql, ro_sql],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)),
            ))?;
            for row in rows {
                let (doc_id, score) = sql(row)?;
                let Some(page) = shelf.library.pages.get(&doc_id) else {
                    return Err(io::Error::other("索引记录已过期"));
                };
                if !query.matches_page(page) {
                    continue;
                }
                let (heading_path, anchor, line, snippet) = page
                    .document
                    .sections
                    .iter()
                    .find(|s| {
                        s.heading_path.to_lowercase().contains(&needle)
                            || s.text.to_lowercase().contains(&needle)
                    })
                    .map(|s| {
                        (
                            s.heading_path.clone(),
                            s.anchor.clone(),
                            s.start_line,
                            make_snippet(&s.text, &needle),
                        )
                    })
                    .unwrap_or_else(|| {
                        (
                            String::new(),
                            String::new(),
                            1,
                            make_snippet(page.body(), &needle),
                        )
                    });
                hits.push(SearchHit {
                    doc_id,
                    score,
                    heading_path,
                    anchor,
                    line,
                    snippet,
                });
                if hits.len() >= limit {
                    break;
                }
            }
        }
        self.check()?;
        Ok(hits)
    }

    /// 统一加权检索入口（支持 BM25、过滤条件与段落切片；索引失效时无感回退原文检索）。
    pub fn search_ranked(
        &self,
        shelf: &Shelf,
        query: &SearchQuery,
    ) -> io::Result<(Vec<SearchHit>, bool)> {
        if shelf.library.workspace != self.workspace() {
            return Err(io::Error::other("禁止跨区检索"));
        }
        self.check()?;
        if query.text.trim().is_empty() {
            let limit = if query.limit == 0 {
                shelf.library.pages.len().max(1)
            } else {
                query.limit.clamp(1, 500)
            };
            let mut q = query.clone();
            q.limit = limit;
            return Ok((shelf.library.search_hits(&q), false));
        }
        if shelf.warning.is_none()
            && let Ok(hits) = self.query_ranked(shelf, query)
        {
            return Ok((hits, false));
        }
        Ok((shelf.library.search_hits(query), true))
    }

    /// 索引丢失或损坏时使用打开版原文进行同区搜索。第二项表示使用了回退。
    pub fn search(&self, shelf: &Shelf, text: &str) -> io::Result<(Vec<String>, bool)> {
        if shelf.library.workspace != self.workspace() {
            return Err(io::Error::other("禁止跨区检索"));
        }
        self.check()?;
        if text.trim().is_empty() {
            return Ok((shelf.library.pages.keys().cloned().collect(), false));
        }
        let query = SearchQuery {
            text: text.to_owned(),
            limit: shelf.library.pages.len().max(50),
            ..SearchQuery::default()
        };
        let (hits, fallback) = self.search_ranked(shelf, &query)?;
        Ok((hits.into_iter().map(|h| h.doc_id).collect(), fallback))
    }
}
