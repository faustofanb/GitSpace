//! Incremental SQLite storage & multi-repo filesystem indexer for GitSpace CodeGraph.
//!
//! Stores indexes under `~/.gitspace/codegraph/<ws-id>-<hash>.db` so git repositories
//! are never polluted with untracked index files.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use anyhow::{Context, Result};
use chrono::Utc;
use gitspace_workspace::WorkspaceConfig;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::parser::{Language, extract_file};

const SCHEMA_VERSION: &str = "1";
const MAX_FILE_BYTES: u64 = 512 * 1024;

const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".worktrees",
    ".praxis",
    ".mnemon",
    ".archify",
    ".claude",
    ".codex",
    ".conductor",
    ".idea",
    ".vscode",
    ".pnpm-store",
    ".turbo",
    ".next",
    ".nuxt",
    ".cache",
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    "unpackage",
    "coverage",
    "__pycache__",
    ".gradle",
    ".mvn",
    "vendor",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexStats {
    pub workspace_id: String,
    pub db_path: String,
    pub total_files: usize,
    pub total_symbols: usize,
    pub total_edges: usize,
    pub total_endpoints: usize,
    pub total_tables: usize,
    pub indexed_files_this_run: usize,
    pub skipped_unchanged_files: usize,
    pub removed_files: usize,
    pub duration_ms: u64,
    pub last_indexed_at: Option<String>,
    pub external_codegraph_dirs: Vec<String>,
}

pub fn default_codegraph_db_path(workspace_id: &str, workspace_root: &Path) -> PathBuf {
    let base = std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
        .join(".gitspace")
        .join("codegraph");
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in workspace_root.to_string_lossy().as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let hex = format!("{hash:016x}");
    let safe_id: String = workspace_id
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    base.join(format!("{safe_id}-{}.db", &hex[..8]))
}

pub struct CodeGraphStore {
    conn: Connection,
    db_path: PathBuf,
}

impl CodeGraphStore {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create codegraph dir {}", parent.display()))?;
        }
        let conn = Connection::open(db_path)
            .with_context(|| format!("open codegraph db {}", db_path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS files (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 repo_id TEXT NOT NULL,
                 rel_path TEXT NOT NULL,
                 abs_path TEXT NOT NULL,
                 language TEXT NOT NULL,
                 mtime_secs INTEGER NOT NULL,
                 size_bytes INTEGER NOT NULL,
                 line_count INTEGER NOT NULL,
                 module_hint TEXT NOT NULL,
                 UNIQUE(repo_id, rel_path)
             );
             CREATE TABLE IF NOT EXISTS symbols (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
                 repo_id TEXT NOT NULL,
                 name TEXT NOT NULL,
                 qualified_name TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 start_line INTEGER NOT NULL,
                 end_line INTEGER NOT NULL,
                 signature TEXT NOT NULL,
                 route_path TEXT,
                 doc TEXT
             );
             CREATE TABLE IF NOT EXISTS edges (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 src_file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
                 src_repo_id TEXT NOT NULL,
                 src_symbol TEXT NOT NULL,
                 dst_name TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 line INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_files_repo ON files(repo_id);
             CREATE INDEX IF NOT EXISTS idx_symbols_name ON symbols(name);
             CREATE INDEX IF NOT EXISTS idx_symbols_file ON symbols(file_id);
             CREATE INDEX IF NOT EXISTS idx_symbols_route ON symbols(route_path);
             CREATE INDEX IF NOT EXISTS idx_edges_src ON edges(src_symbol);
             CREATE INDEX IF NOT EXISTS idx_edges_dst ON edges(dst_name);
             CREATE INDEX IF NOT EXISTS idx_edges_file ON edges(src_file_id);",
        )?;
        Ok(Self {
            conn,
            db_path: db_path.to_path_buf(),
        })
    }

    pub fn open_for_workspace(config: &WorkspaceConfig) -> Result<Self> {
        let path = default_codegraph_db_path(&config.id, &config.root_dir);
        Self::open(&path)
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn is_empty(&self) -> bool {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))
            .unwrap_or(0);
        count == 0
    }

    pub fn stats(&self, workspace_id: &str, config: Option<&WorkspaceConfig>) -> IndexStats {
        let total_files: usize = self
            .conn
            .query_row("SELECT COUNT(*) FROM files", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0) as usize;
        let total_symbols: usize = self
            .conn
            .query_row("SELECT COUNT(*) FROM symbols", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0) as usize;
        let total_edges: usize = self
            .conn
            .query_row("SELECT COUNT(*) FROM edges", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0) as usize;
        let total_endpoints: usize = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM symbols WHERE route_path IS NOT NULL AND route_path != ''",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize;
        let total_tables: usize = self
            .conn
            .query_row(
                "SELECT COUNT(DISTINCT name) FROM symbols WHERE kind IN ('table', 'table_alter')",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize;
        let last_indexed_at: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'last_indexed_at'",
                [],
                |r| r.get(0),
            )
            .ok();
        let duration_ms: u64 = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'last_duration_ms'",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);

        let mut external_codegraph_dirs = Vec::new();
        if let Some(cfg) = config {
            if cfg.root_dir.join(".codegraph").exists() {
                external_codegraph_dirs.push(cfg.root_dir.display().to_string());
            }
            for repo in &cfg.repositories {
                if repo.abs_path.join(".codegraph").exists() {
                    external_codegraph_dirs.push(repo.abs_path.display().to_string());
                }
            }
        }

        IndexStats {
            workspace_id: workspace_id.to_string(),
            db_path: self.db_path.display().to_string(),
            total_files,
            total_symbols,
            total_edges,
            total_endpoints,
            total_tables,
            indexed_files_this_run: 0,
            skipped_unchanged_files: 0,
            removed_files: 0,
            duration_ms,
            last_indexed_at,
            external_codegraph_dirs,
        }
    }

    /// Incrementally index all existing repositories in `config` (or single repo when `repo_filter` is set).
    pub fn index_workspace(
        &mut self,
        config: &WorkspaceConfig,
        repo_filter: Option<&str>,
        full_rebuild: bool,
    ) -> Result<IndexStats> {
        let start = Instant::now();
        if full_rebuild && repo_filter.is_none() {
            self.conn.execute_batch("DELETE FROM edges; DELETE FROM symbols; DELETE FROM files;")?;
        } else if full_rebuild {
            if let Some(rf) = repo_filter {
                self.conn
                    .execute("DELETE FROM files WHERE repo_id = ?1", params![rf])?;
            }
        }

        // Load existing (repo_id, rel_path) -> (id, mtime, size)
        let mut existing: HashMap<(String, String), (i64, i64, i64)> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT id, repo_id, rel_path, mtime_secs, size_bytes FROM files")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?;
            for row in rows.flatten() {
                existing.insert((row.1, row.2), (row.0, row.3, row.4));
            }
        }

        let mut seen_keys: HashSet<(String, String)> = HashSet::new();
        let mut indexed_this_run = 0usize;
        let mut skipped_unchanged = 0usize;

        let repos: Vec<_> = config
            .repositories
            .iter()
            .filter(|r| repo_filter.is_none_or(|rf| r.id == rf))
            .filter(|r| r.abs_path.exists())
            .collect();

        // Walk files outside the write lock, collect work items
        let mut to_parse: Vec<(String, String, PathBuf, Language, i64, i64)> = Vec::new();
        for repo in &repos {
            let mut stack = vec![repo.abs_path.clone()];
            while let Some(dir) = stack.pop() {
                let Ok(entries) = fs::read_dir(&dir) else { continue };
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Ok(ft) = entry.file_type() else { continue };
                    if ft.is_symlink() {
                        continue;
                    }
                    let fname = entry.file_name();
                    let fname_str = fname.to_string_lossy();
                    if ft.is_dir() {
                        if IGNORED_DIRS.iter().any(|&d| d == fname_str.as_ref()) {
                            continue;
                        }
                        stack.push(path);
                        continue;
                    }
                    if !ft.is_file() {
                        continue;
                    }
                    let Some(lang) = Language::from_path(&path) else { continue };
                    let Ok(meta) = entry.metadata() else { continue };
                    let size = meta.len();
                    if size == 0 || size > MAX_FILE_BYTES {
                        continue;
                    }
                    let mtime = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    let Ok(rel) = path.strip_prefix(&repo.abs_path) else { continue };
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    let key = (repo.id.clone(), rel_str.clone());
                    seen_keys.insert(key.clone());

                    if let Some(&(_, old_mtime, old_size)) = existing.get(&key) {
                        if old_mtime == mtime && old_size == size as i64 {
                            skipped_unchanged += 1;
                            continue;
                        }
                    }
                    to_parse.push((repo.id.clone(), rel_str, path, lang, mtime, size as i64));
                }
            }
        }

        // Write updated files + delete vanished files in a single transaction
        let tx = self.conn.transaction()?;
        let mut removed_files = 0usize;
        for (key, (id, _, _)) in &existing {
            if repo_filter.is_some_and(|rf| key.0 != rf) {
                continue;
            }
            if !seen_keys.contains(key) {
                tx.execute("DELETE FROM files WHERE id = ?1", params![id])?;
                removed_files += 1;
            }
        }

        for (repo_id, rel_path, abs_path, lang, mtime, size) in to_parse {
            let Ok(bytes) = fs::read(&abs_path) else { continue };
            // Skip binary files containing NUL
            if bytes.iter().take(4096).any(|&b| b == 0) {
                continue;
            }
            let content = String::from_utf8_lossy(&bytes);
            let extracted = extract_file(&rel_path, lang, &content);

            // Upsert file row (deleting previous cascaded symbols/edges if modified)
            tx.execute(
                "DELETE FROM files WHERE repo_id = ?1 AND rel_path = ?2",
                params![&repo_id, &rel_path],
            )?;
            tx.execute(
                "INSERT INTO files (repo_id, rel_path, abs_path, language, mtime_secs, size_bytes, line_count, module_hint)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    &repo_id,
                    &rel_path,
                    abs_path.to_string_lossy().as_ref(),
                    lang.as_str(),
                    mtime,
                    size,
                    extracted.line_count as i64,
                    &extracted.module_hint,
                ],
            )?;
            let file_id = tx.last_insert_rowid();

            {
                let mut sym_stmt = tx.prepare_cached(
                    "INSERT INTO symbols (file_id, repo_id, name, qualified_name, kind, start_line, end_line, signature, route_path, doc)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                )?;
                for sym in &extracted.symbols {
                    sym_stmt.execute(params![
                        file_id,
                        &repo_id,
                        &sym.name,
                        &sym.qualified_name,
                        &sym.kind,
                        sym.start_line as i64,
                        sym.end_line as i64,
                        &sym.signature,
                        sym.route_path.as_deref(),
                        sym.doc.as_deref(),
                    ])?;
                }
            }

            {
                let mut edge_stmt = tx.prepare_cached(
                    "INSERT INTO edges (src_file_id, src_repo_id, src_symbol, dst_name, kind, line)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;
                for edge in &extracted.edges {
                    edge_stmt.execute(params![
                        file_id,
                        &repo_id,
                        &edge.src_symbol,
                        &edge.dst_name,
                        &edge.kind,
                        edge.line as i64,
                    ])?;
                }
            }
            indexed_this_run += 1;
        }

        let now_str = Utc::now().to_rfc3339();
        let elapsed_ms = start.elapsed().as_millis() as u64;
        for (k, v) in [
            ("schema_version", SCHEMA_VERSION.to_string()),
            ("workspace_id", config.id.clone()),
            ("workspace_root", config.root_dir.display().to_string()),
            ("last_indexed_at", now_str),
            ("last_duration_ms", elapsed_ms.to_string()),
        ] {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )?;
        }
        tx.commit()?;

        let mut stats = self.stats(&config.id, Some(config));
        stats.indexed_files_this_run = indexed_this_run;
        stats.skipped_unchanged_files = skipped_unchanged;
        stats.removed_files = removed_files;
        stats.duration_ms = elapsed_ms;
        Ok(stats)
    }
}
