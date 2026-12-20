//! 可丢弃的单区 SQLite 查询投影。缓存只接收已校验过的本区记录。

use super::{CancelToken, DocumentStore, File, LocalVault, Path, PathBuf, Shelf, io};
use gitspace_application::documents::Library;
use rusqlite::{Connection, OpenFlags, params};
use std::collections::BTreeMap;

/// 索引故障只影响投影。禁止把正文或 SQL 参数写入诊断。
fn sql<T>(value: rusqlite::Result<T>) -> io::Result<T> {
    value.map_err(|e| io::Error::other(format!("SQLite 索引异常 · {:?}", e.sqlite_error_code())))
}

/// 绝不连接用户配置指定的库，拒绝 URI、链接和未知身份。
fn open(path: &Path, read: bool) -> io::Result<Connection> {
    let mode = if read {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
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
    let conn = sql(Connection::open_with_flags(
        path,
        mode | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ))?;
    sql(conn.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-16000;",
    ))?;
    Ok(conn)
}

/// 在空临时库中创建全部派生表，FTS5 的 trigram 分词适用于没有空格的中文。
fn initialize(db: &Connection, key: &str) -> io::Result<()> {
    sql(db.execute_batch("
        CREATE TABLE scope (workspace TEXT PRIMARY KEY, version INTEGER NOT NULL, digest TEXT NOT NULL);
        CREATE TABLE docs (id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, digest TEXT NOT NULL, title TEXT NOT NULL);
        CREATE VIRTUAL TABLE contents USING fts5(id UNINDEXED, text, tokenize='trigram');
        CREATE TABLE edges (src TEXT, dst TEXT, kind TEXT, PRIMARY KEY(src,dst,kind));
        CREATE INDEX backlinks ON edges(dst);
        CREATE TABLE tombstones (path TEXT PRIMARY KEY, id TEXT NOT NULL, digest TEXT NOT NULL);
    "))?;
    sql(db.execute("INSERT INTO scope VALUES (?1,1,'')", [key]))?;
    Ok(())
}

/// 缓存版本或工作区不符时，旧表不能被当作当前记录。
fn revision(db: &Connection, key: &str) -> io::Result<String> {
    sql(db.query_row(
        "SELECT digest FROM scope WHERE workspace=?1 AND version=1",
        [key],
        |row| row.get(0),
    ))
}

/// 返回 ID、相对路径、原文字节摘要，供改名和删除对账。
fn records(db: &Connection) -> io::Result<BTreeMap<String, (String, String)>> {
    let mut stmt = sql(db.prepare("SELECT id,path,digest FROM docs"))?;
    let rows = sql(stmt.query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))))?;
    sql(rows.collect())
}

/// 提交前核对每个 ID、路径、摘要、链接和 FTS 行。出错放弃整次事务。
fn verify(db: &Connection, library: &Library) -> io::Result<()> {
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
    let mut stmt = sql(db.prepare("SELECT src,dst,kind FROM edges ORDER BY src,dst,kind"))?;
    let stored: Vec<(String, String, String)> =
        sql(sql(stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?.collect())?;
    let mut expected = library
        .edges
        .iter()
        .map(|e| (e.from.clone(), e.to.clone(), format!("{:?}", e.kind)))
        .collect::<Vec<_>>();
    expected.sort();
    if stored != expected {
        return Err(io::Error::other("索引与原文关系不一致"));
    }
    let count: i64 = sql(db.query_row("SELECT count(*) FROM contents", [], |r| r.get(0)))?;
    let matches: i64 = sql(db.query_row(
        "SELECT count(*) FROM docs JOIN contents ON docs.rowid=contents.rowid AND docs.id=contents.id",
        [],
        |r| r.get(0),
    ))?;
    if usize::try_from(count).ok() != Some(actual.len()) || matches != count {
        return Err(io::Error::other("全文索引缺少记录"));
    }
    Ok(())
}

impl LocalVault {
    /// 缓存与主记录、恢复前像不在同一位置。
    pub fn cache_path(&self) -> PathBuf {
        self.data().join("documents-index.sqlite3")
    }

    /// 增量对账先删除旧路径，再插入新路径。支持取消令牌与预编译语句缓存，取消时事务自动回滚。
    fn sync_index_cancellable(
        &self,
        db: &mut Connection,
        shelf: &Shelf,
        cancel: &CancelToken,
    ) -> io::Result<()> {
        let key = self.workspace().0.to_string();
        let tx = sql(db.transaction())?;
        let current = revision(&tx, &key)?;
        if current == shelf.revision.0 {
            return verify(&tx, &shelf.library);
        }
        let old = records(&tx)?;
        let pages = &shelf.library.pages;
        let mut unchanged = std::collections::BTreeSet::new();
        {
            let mut ins_tomb = sql(tx.prepare_cached(
                "INSERT OR REPLACE INTO tombstones VALUES (?1,?2,?3)",
            ))?;
            let mut del_fts = sql(tx.prepare_cached(
                "DELETE FROM contents WHERE rowid=(SELECT rowid FROM docs WHERE id=?1)",
            ))?;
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
                sql(ins_tomb.execute(params![path, id, digest]))?;
                sql(del_fts.execute([id]))?;
                sql(del_doc.execute([id]))?;
            }
        }
        {
            let mut ins_doc = sql(tx.prepare_cached("INSERT INTO docs VALUES (?1,?2,?3,?4)"))?;
            let mut ins_fts = sql(
                tx.prepare_cached("INSERT INTO contents(rowid,id,text) VALUES (?1,?2,?3)"),
            )?;
            let mut del_tomb = sql(tx.prepare_cached("DELETE FROM tombstones WHERE path=?1"))?;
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
                sql(ins_doc.execute(params![id, path, page.version.0, page.document.title]))?;
                sql(ins_fts.execute(params![
                    tx.last_insert_rowid(),
                    id,
                    page.raw.to_lowercase()
                ]))?;
                sql(del_tomb.execute([path]))?;
            }
        }
        // 标题或路径的修改会改变其他文档双链的解析，始终以新关系集合为准。
        sql(tx.execute("DELETE FROM edges", []))?;
        {
            let mut ins_edge = sql(tx.prepare_cached("INSERT INTO edges VALUES (?1,?2,?3)"))?;
            for (idx, e) in shelf.library.edges.iter().enumerate() {
                if idx.is_multiple_of(256) && cancel.is_cancelled() {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
                }
                sql(ins_edge.execute(params![e.from, e.to, format!("{:?}", e.kind)]))?;
            }
        }
        sql(tx.execute("UPDATE scope SET digest=?1", [&shelf.revision.0]))?;
        verify(&tx, &shelf.library)?;
        self.check()?;
        sql(tx.commit())
    }

    /// 全量重建使用同目录临时新库。支持取消令牌，只有再次核实磁盘记录及绑定后才切换。
    pub(super) fn project_cancellable(
        &self,
        shelf: &Shelf,
        rebuild: bool,
        cancel: &CancelToken,
    ) -> io::Result<()> {
        let path = self.cache_path();
        match path.symlink_metadata() {
            Ok(meta) if !meta.is_file() => {
                return Err(io::Error::other("请核对索引路径，不能替换链接或目录"));
            }
            Ok(_) if !rebuild => {
                return self.sync_index_cancellable(&mut open(&path, false)?, shelf, cancel);
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let pending = tempfile::NamedTempFile::new_in(self.data())?;
        {
            let mut db = open(pending.path(), false)?;
            initialize(&db, &self.workspace().0.to_string())?;
            self.sync_index_cancellable(&mut db, shelf, cancel)?;
            sql(db.execute(
                "INSERT INTO contents(contents) VALUES('integrity-check')",
                [],
            ))?;
        }
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
        }
        let (sources, _, _, _) = self.collect_cancellable(Some(shelf), None, cancel)?;
        let verified = Library::assemble(self.workspace(), &sources);
        if !verified.issues.is_empty() || verified.fingerprint()? != shelf.revision {
            return Err(io::Error::other("重建期间原文已变化，请重新核对"));
        }
        pending.as_file().sync_all()?;
        self.check()?;
        pending.persist(path).map_err(|e| e.error)?;
        #[cfg(unix)]
        File::open(self.data())?.sync_all()?;
        Ok(())
    }

    /// 使用参数绑定和 FTS 字面短语，不把查询解释为 SQL 或 FTS 表达式。
    fn query(&self, shelf: &Shelf, text: &str) -> io::Result<Vec<String>> {
        let db = open(&self.cache_path(), true)?;
        if revision(&db, &self.workspace().0.to_string())? != shelf.revision.0 {
            return Err(io::Error::other("索引版本已变化"));
        }
        let needle = text.trim().to_lowercase();
        let (query, param) = if needle.chars().count() < 3 {
            (
                "SELECT id FROM contents WHERE instr(text,?1)>0 ORDER BY id",
                needle,
            )
        } else {
            (
                "SELECT id FROM contents WHERE contents MATCH ?1 ORDER BY id",
                format!("\"{}\"", needle.replace('"', "\"\"")),
            )
        };
        let mut stmt = sql(db.prepare(query))?;
        let ids: Vec<String> = sql(sql(stmt.query_map([param], |row| row.get(0)))?.collect())?;
        if ids.iter().any(|id| !shelf.library.pages.contains_key(id)) {
            return Err(io::Error::other("索引记录已过期"));
        }
        self.check()?;
        Ok(ids)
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
        if shelf.warning.is_none()
            && let Ok(ids) = self.query(shelf, text)
        {
            return Ok((ids, false));
        }
        Ok((shelf.library.search_raw(text), true))
    }
}
