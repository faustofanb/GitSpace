//! GitSpace v2 Workspace Knowledge Hub (`plugin-knowledge`).
//!
//! Incrementally indexes workspace `knowledge/` and `docs/` markdown, SQL, and config documents
//! into a lightweight SQLite FTS5 store (`~/.gitspace/knowledge/<ws-id>-<hash>.db`) with
//! CJK bigram tokenization, fast snippet search, structured line-range reading, preview
//! formatting for GPUI `MarkdownView` (including Mermaid diagrams & SQL syntax fences),
//! and safe document upserts for AI knowledge capture.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use chrono::Local;
use gitspace_workspace::WorkspaceConfig;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_DOC_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 6;
// Invalidate the old, potentially truncated directory inventory once per database.
const INVENTORY_VERSION: &str = "2";

/// Default knowledge index DB path: `~/.gitspace/knowledge/<ws-id>-<hash>.db`.
pub fn default_knowledge_db_path(workspace_id: &str, workspace_root: &Path) -> PathBuf {
    if let Ok(explicit) = std::env::var("GITSPACE_KNOWLEDGE_DB_DIR") {
        if !explicit.trim().is_empty() {
            return PathBuf::from(explicit).join(knowledge_db_filename(workspace_id, workspace_root));
        }
    }
    let base = std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".gitspace")
        .join("knowledge");
    base.join(knowledge_db_filename(workspace_id, workspace_root))
}

fn knowledge_db_filename(workspace_id: &str, workspace_root: &Path) -> String {
    let canon = fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canon.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let hash_hex = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    let safe_id: String = workspace_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    format!("{safe_id}-{hash_hex}.db")
}

/// Metadata for a single indexed knowledge document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeDocMeta {
    pub rel_path: String,
    pub title: String,
    pub category: String,
    pub kind: String,
    pub size_bytes: usize,
    pub line_count: usize,
    pub mtime_secs: i64,
    #[serde(default)]
    pub headings: Vec<String>,
}

/// Search hit with contextual snippet and line number.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeSearchHit {
    pub rel_path: String,
    pub title: String,
    pub category: String,
    pub kind: String,
    pub match_line: usize,
    pub snippet: String,
}

/// Read slice returned for a knowledge document (plus Markdown-view-ready text).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeDocContent {
    pub rel_path: String,
    pub title: String,
    pub kind: String,
    pub total_lines: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub content: String,
    pub preview_markdown: String,
    /// Digest of the whole file even when only a range was requested.
    #[serde(default)]
    pub sha256: String,
}

/// Summary statistics for a workspace's knowledge index.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KnowledgeStats {
    pub total_docs: usize,
    pub total_bytes: usize,
    pub indexed_docs: usize,
    pub skipped_unchanged: usize,
    pub removed_stale: usize,
    pub duration_ms: u64,
    pub categories: BTreeMap<String, usize>,
    pub last_indexed_at: Option<String>,
}

/// SQLite FTS5 + CJK bigram backed knowledge store.
pub struct KnowledgeStore {
    conn: Connection,
}

impl KnowledgeStore {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create knowledge db dir {}", parent.display()))?;
        }
        let conn = Connection::open(db_path)
            .with_context(|| format!("open knowledge db {}", db_path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS docs (
                rel_path TEXT PRIMARY KEY,
                workspace_id TEXT NOT NULL,
                title TEXT NOT NULL,
                category TEXT NOT NULL,
                kind TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                line_count INTEGER NOT NULL,
                mtime_secs INTEGER NOT NULL,
                headings_json TEXT NOT NULL,
                body TEXT NOT NULL
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS docs_fts USING fts5(
                rel_path UNINDEXED,
                title_tok,
                path_tok,
                body_tok
            );

            CREATE INDEX IF NOT EXISTS idx_kdocs_ws_cat ON docs(workspace_id, category, rel_path);
            "#,
        )?;
        Ok(Self { conn })
    }

    /// Legacy inventories may have stopped at 2,500 candidates even with a nonzero count.
    pub fn needs_inventory(&self) -> Result<bool> {
        let version: Option<String> = self.conn.query_row(
            "SELECT value FROM meta WHERE key = 'inventory_version'", [], |row| row.get(0),
        ).optional()?;
        Ok(version.as_deref() != Some(INVENTORY_VERSION))
    }

    /// Incrementally index `knowledge/` (from `ws.knowledge_root`) and optional `docs/` directory.
    pub fn index_workspace(&mut self, ws: &WorkspaceConfig, full_rebuild: bool) -> Result<KnowledgeStats> {
        let started = Instant::now();
        let mut existing: BTreeMap<String, (i64, usize)> = BTreeMap::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT rel_path, mtime_secs, size_bytes FROM docs WHERE workspace_id = ?1")?;
            let rows = stmt.query_map(params![ws.id], |r| {
                Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)?, r.get::<_, usize>(2)?)))
            })?;
            for row in rows {
                let (p, sig) = row?;
                existing.insert(p, sig);
            }
        }

        let roots = knowledge_scan_roots(ws);
        let mut discovered: Vec<(String, PathBuf, String)> = Vec::new();
        for (prefix, dir) in roots {
            // An incomplete scan must never cause unvisited notes to be evicted.
            collect_docs_recursive(&dir, &dir, &prefix, 0, &mut discovered)?;
        }
        discovered.sort_by(|a, b| a.0.cmp(&b.0));

        let mut seen_paths: HashSet<String> = HashSet::with_capacity(discovered.len());
        let mut indexed_docs = 0usize;
        let mut skipped_unchanged = 0usize;

        let tx = self.conn.transaction()?;
        if full_rebuild {
            tx.execute("DELETE FROM docs WHERE workspace_id = ?1", params![ws.id])?;
            tx.execute("DELETE FROM docs_fts", [])?;
        }
        for (rel_path, abs_path, category) in &discovered {
            let meta = fs::metadata(abs_path)?;
            if !meta.is_file() || meta.len() > MAX_DOC_BYTES {
                continue;
            }
            seen_paths.insert(rel_path.clone());
            let size_bytes = meta.len() as usize;
            let mtime_secs = meta
                .modified()
                .ok()
                .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);

            if !full_rebuild {
                if let Some(&(prev_mtime, prev_size)) = existing.get(rel_path) {
                    if prev_mtime == mtime_secs && prev_size == size_bytes {
                        skipped_unchanged += 1;
                        continue;
                    }
                }
            }

            let bytes = fs::read(abs_path)?;
            let body = String::from_utf8_lossy(&bytes);
            index_note(&tx, ws, rel_path, category, &body, size_bytes, mtime_secs,
                !full_rebuild && existing.contains_key(rel_path))?;
            indexed_docs += 1;
        }

        let mut removed_stale = 0usize;
        for old_path in existing.keys() {
            if !seen_paths.contains(old_path) {
                tx.execute("DELETE FROM docs WHERE rel_path = ?1", params![old_path])?;
                tx.execute("DELETE FROM docs_fts WHERE rel_path = ?1", params![old_path])?;
                removed_stale += 1;
            }
        }

        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('inventory_version', ?1)",
            params![INVENTORY_VERSION],
        )?;
        let now = Local::now().to_rfc3339();
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('last_indexed_at', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![now],
        )?;
        tx.commit()?;

        let mut st = self.stats(&ws.id)?;
        st.indexed_docs = indexed_docs;
        st.skipped_unchanged = skipped_unchanged;
        st.removed_stale = removed_stale;
        st.duration_ms = started.elapsed().as_millis() as u64;
        Ok(st)
    }

    /// Return current knowledge index statistics for `workspace_id`.
    pub fn stats(&self, workspace_id: &str) -> Result<KnowledgeStats> {
        let mut categories: BTreeMap<String, usize> = BTreeMap::new();
        let mut total_docs = 0usize;
        let mut total_bytes = 0usize;

        let mut stmt = self
            .conn
            .prepare("SELECT category, COUNT(*), COALESCE(SUM(size_bytes), 0) FROM docs WHERE workspace_id = ?1 GROUP BY category")?;
        let rows = stmt.query_map(params![workspace_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?, r.get::<_, usize>(2)?))
        })?;
        for (cat, cnt, bytes) in rows.flatten() {
            total_docs += cnt;
            total_bytes += bytes;
            categories.insert(cat, cnt);
        }
        let last_indexed_at = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'last_indexed_at'", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()?;

        Ok(KnowledgeStats {
            total_docs,
            total_bytes,
            indexed_docs: 0,
            skipped_unchanged: 0,
            removed_stale: 0,
            duration_ms: 0,
            categories,
            last_indexed_at,
        })
    }

    /// List indexed documents filtered by optional category and substring query.
    pub fn list_docs(
        &self,
        workspace_id: &str,
        category_filter: Option<&str>,
        query: Option<&str>,
        limit: usize,
    ) -> Result<Vec<KnowledgeDocMeta>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT rel_path, title, category, kind, size_bytes, line_count, mtime_secs, headings_json
            FROM docs
            WHERE workspace_id = ?1
            ORDER BY category ASC, rel_path ASC
            "#,
        )?;
        let q_lower = query.map(|q| q.trim().to_lowercase()).unwrap_or_default();
        let cat_filter = category_filter
            .map(str::trim)
            .filter(|c| !c.is_empty() && *c != "all" && *c != "全部");

        let rows = stmt.query_map(params![workspace_id], |r| {
            Ok(KnowledgeDocMeta {
                rel_path: r.get(0)?,
                title: r.get(1)?,
                category: r.get(2)?,
                kind: r.get(3)?,
                size_bytes: r.get::<_, i64>(4)? as usize,
                line_count: r.get::<_, i64>(5)? as usize,
                mtime_secs: r.get(6)?,
                headings: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
            })
        })?;

        let mut out = Vec::new();
        for doc in rows.flatten() {
            if let Some(cf) = cat_filter {
                if doc.category != cf {
                    continue;
                }
            }
            if !q_lower.is_empty() {
                let hay = format!("{} {} {} {}", doc.rel_path, doc.title, doc.category, doc.headings.join(" "))
                    .to_lowercase();
                if !hay.contains(&q_lower) {
                    continue;
                }
            }
            out.push(doc);
            if limit > 0 && out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    /// Full-text search (FTS5 + CJK bigrams) returning ranked hits with matching line snippets.
    pub fn search(
        &self,
        workspace_id: &str,
        query: &str,
        category_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<KnowledgeSearchHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let max_hits = if limit == 0 { 20 } else { limit.min(100) };
        let fts_expr = build_fts_query(trimmed);
        let cat_filter = category_filter
            .map(str::trim)
            .filter(|c| !c.is_empty() && *c != "all" && *c != "全部");

        let mut hits = Vec::new();
        if !fts_expr.is_empty() {
            let mut stmt = self.conn.prepare(
                r#"
                SELECT d.rel_path, d.title, d.category, d.kind, d.body
                FROM docs_fts f
                JOIN docs d ON d.rel_path = f.rel_path
                WHERE d.workspace_id = ?1 AND docs_fts MATCH ?2
                ORDER BY bm25(docs_fts)
                LIMIT ?3
                "#,
            )?;
            let rows = stmt.query_map(params![workspace_id, fts_expr, (max_hits * 2) as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?;
            for (rel_path, title, category, kind, body) in rows.flatten() {
                if let Some(cf) = cat_filter {
                    if category != cf {
                        continue;
                    }
                }
                let (match_line, snippet) = extract_best_snippet(&body, trimmed);
                hits.push(KnowledgeSearchHit {
                    rel_path,
                    title,
                    category,
                    kind,
                    match_line,
                    snippet,
                });
                if hits.len() >= max_hits {
                    break;
                }
            }
        }

        // Fallback LIKE search if FTS query returned nothing (e.g., punctuation/code identifiers).
        if hits.is_empty() {
            let like = format!("%{trimmed}%");
            let mut stmt = self.conn.prepare(
                r#"
                SELECT rel_path, title, category, kind, body
                FROM docs
                WHERE workspace_id = ?1 AND (title LIKE ?2 OR rel_path LIKE ?2 OR body LIKE ?2)
                LIMIT ?3
                "#,
            )?;
            let rows = stmt.query_map(params![workspace_id, like, max_hits as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?;
            for (rel_path, title, category, kind, body) in rows.flatten() {
                if let Some(cf) = cat_filter {
                    if category != cf {
                        continue;
                    }
                }
                let (match_line, snippet) = extract_best_snippet(&body, trimmed);
                hits.push(KnowledgeSearchHit {
                    rel_path,
                    title,
                    category,
                    kind,
                    match_line,
                    snippet,
                });
            }
        }

        Ok(hits)
    }

    /// Read a document verbatim (with optional line-range slicing) and produce Markdown-preview text.
    pub fn read_doc(
        &self,
        ws: &WorkspaceConfig,
        rel_path: &str,
        start_line: Option<usize>,
        max_lines: Option<usize>,
    ) -> Result<KnowledgeDocContent> {
        let abs = resolve_safe_knowledge_path(ws, rel_path)?;
        let raw = fs::read_to_string(&abs)
            .with_context(|| format!("read knowledge doc {}", abs.display()))?;
        let kind = doc_kind_for_path(&abs).to_string();
        let (title, _) = extract_title_and_headings(&raw, &abs);

        let all_lines: Vec<&str> = raw.lines().collect();
        let total_lines = all_lines.len().max(1);
        let start = start_line.unwrap_or(1).max(1).min(total_lines);
        let count = max_lines.unwrap_or(total_lines).max(1);
        let end = (start + count - 1).min(total_lines);

        let sliced = if all_lines.is_empty() {
            String::new()
        } else {
            all_lines[start - 1..end].join("\n")
        };
        let preview_markdown = format_for_markdown_preview(&sliced, &kind, &title);

        Ok(KnowledgeDocContent {
            rel_path: rel_path.to_string(),
            title,
            kind,
            total_lines,
            start_line: start,
            end_line: end,
            content: sliced,
            preview_markdown,
            sha256: format!("{:x}", Sha256::digest(raw.as_bytes())),
        })
    }

    /// Safely create or overwrite a knowledge document under `knowledge/` or `docs/` and refresh its index row.
    pub fn upsert_doc(
        &mut self,
        ws: &WorkspaceConfig,
        rel_path: &str,
        content: &str,
    ) -> Result<KnowledgeDocMeta> {
        self.save_doc(ws, rel_path, content, None)
    }

    /// Save a note, optionally checking the previous full-file SHA-256 (empty means new).
    pub fn save_doc(
        &mut self,
        ws: &WorkspaceConfig,
        rel_path: &str,
        content: &str,
        expected_sha256: Option<&str>,
    ) -> Result<KnowledgeDocMeta> {
        let abs = resolve_safe_knowledge_path(ws, rel_path)?;
        let relative = abs.strip_prefix(&ws.root_dir)?;
        let normalized = relative.to_string_lossy().replace('\\', "/");
        if !is_supported_knowledge_file(&abs) || content.len() as u64 > MAX_DOC_BYTES {
            return Err(anyhow!("文档需为可索引的文本类型且不超过 2 MiB"));
        }
        let (root, path) = normalized.split_once('/').context("缺少文档路径")?;
        let category = path.split_once('/').map_or(root, |(category, _)| category);
        // Serialize writers using the same workspace index. Accept a retry after a registration failure.
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current = match fs::read(&abs) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if current.as_deref() != Some(content.as_bytes()) {
            if let Some(expected) = expected_sha256 {
                let actual = current.as_ref().map(|b| format!("{:x}", Sha256::digest(b))).unwrap_or_default();
                if actual != expected {
                    return Err(anyhow!("文档已存在或内容已变化，请读取最新全文后合并并提供 expected_sha256"));
                }
            }
            if let Some(parent) = abs.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&abs, content).with_context(|| format!("write knowledge doc {}", abs.display()))?;
        }
        let mtime = fs::metadata(&abs)?.modified()?.duration_since(UNIX_EPOCH)?.as_secs() as i64;
        // Always replace this FTS row, including same-length edits within a single second.
        let meta = index_note(&tx, ws, &normalized, category, content, content.len(), mtime, true)?;
        tx.commit()?;
        Ok(meta)
    }
}

/// Keep filesystem scans and individual saves consistent without rescanning an entire vault per save.
fn index_note(
    tx: &rusqlite::Transaction<'_>,
    ws: &WorkspaceConfig,
    rel_path: &str,
    category: &str,
    body: &str,
    size_bytes: usize,
    mtime_secs: i64,
    replace: bool,
) -> Result<KnowledgeDocMeta> {
    let abs_path = Path::new(rel_path);
    let kind = doc_kind_for_path(abs_path).to_string();
    let (title, headings) = extract_title_and_headings(body, abs_path);
    let line_count = body.lines().count().max(1);

    let fts_body_slice = truncate_utf8_prefix(body, 32 * 1024);
    let stored_body = truncate_utf8_prefix(body, 128 * 1024);

    tx.execute(
        r#"
        INSERT INTO docs (
            rel_path, workspace_id, title, category, kind,
            size_bytes, line_count, mtime_secs, headings_json, body
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
        ON CONFLICT(rel_path) DO UPDATE SET
            title = excluded.title,
            category = excluded.category,
            kind = excluded.kind,
            size_bytes = excluded.size_bytes,
            line_count = excluded.line_count,
            mtime_secs = excluded.mtime_secs,
            headings_json = excluded.headings_json,
            body = excluded.body
        "#,
        params![
            rel_path,
            ws.id,
            title,
            category,
            kind,
            size_bytes as i64,
            line_count as i64,
            mtime_secs,
            serde_json::to_string(&headings)?,
            stored_body
        ],
    )?;
    if replace {
        tx.execute("DELETE FROM docs_fts WHERE rel_path = ?1", params![rel_path])?;
    }
    tx.execute(
        "INSERT INTO docs_fts (rel_path, title_tok, path_tok, body_tok) VALUES (?1, ?2, ?3, ?4)",
        params![
            rel_path,
            tokenize_cjk_text(&title),
            tokenize_cjk_text(rel_path),
            tokenize_cjk_text(fts_body_slice)
        ],
    )?;
    Ok(KnowledgeDocMeta {
        rel_path: rel_path.to_string(), title, category: category.to_string(),
        kind, size_bytes, line_count, mtime_secs, headings,
    })
}

fn knowledge_scan_roots(ws: &WorkspaceConfig) -> Vec<(String, PathBuf)> {
    let mut roots = Vec::new();
    let k_dir = ws.root_dir.join("knowledge");
    if !k_dir.is_symlink() && k_dir.is_dir() {
        roots.push(("knowledge".to_string(), k_dir));
    }
    let docs_dir = ws.root_dir.join("docs");
    if !docs_dir.is_symlink() && docs_dir.is_dir() {
        roots.push(("docs".to_string(), docs_dir));
    }
    roots
}

fn collect_docs_recursive(
    root: &Path,
    dir: &Path,
    root_prefix: &str,
    depth: usize,
    out: &mut Vec<(String, PathBuf, String)>,
) -> Result<()> {
    if depth > MAX_SCAN_DEPTH {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if fname.starts_with('.') {
            continue;
        }
        if ft.is_dir() {
            let lower = fname.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "node_modules"
                    | "target"
                    | "dist"
                    | "build"
                    | "out"
                    | "releases"
                    | "release"
                    | "source"
                    | "sources"
                    | "vendor"
                    | "third_party"
                    | "packages"
                    | "venv"
                    | "__pycache__"
                    | "coverage"
                    | "logs"
                    | "static"
                    | "assets"
                    | "images"
                    | "img"
                    | "fonts"
                    | "libs"
                    | "lib"
                    | "bin"
                    | "obj"
                    | "backup"
                    | "backups"
            ) {
                continue;
            }
            collect_docs_recursive(root, &path, root_prefix, depth + 1, out)?;
        } else if ft.is_file() && is_supported_knowledge_file(&path) {
            let Ok(rel_under_root) = path.strip_prefix(root) else {
                continue;
            };
            let rel_under_str = rel_under_root.to_string_lossy().replace('\\', "/");
            let category = rel_under_str
                .split('/')
                .next()
                .filter(|s| !s.is_empty() && rel_under_str.contains('/'))
                .unwrap_or(root_prefix)
                .to_string();
            let full_rel = format!("{root_prefix}/{rel_under_str}");
            out.push((full_rel, path, category));
        }
    }
    Ok(())
}

fn is_supported_knowledge_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_lowercase().as_str(),
        "md" | "markdown" | "sql" | "txt" | "json" | "toml" | "yaml" | "yml" | "sh"
    )
}

fn doc_kind_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "md" | "markdown" => "markdown",
        "sql" => "sql",
        "json" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "sh" => "bash",
        _ => "text",
    }
}

fn format_for_markdown_preview(content: &str, kind: &str, title: &str) -> String {
    if kind == "markdown" {
        return content.to_string();
    }
    let lang = match kind {
        "sql" | "json" | "toml" | "yaml" | "bash" => kind,
        _ => "text",
    };
    format!("# {title}\n\n```{lang}\n{content}\n```\n")
}

/// Track Markdown fences consistently while validating notes and building their outlines.
#[derive(Default)]
pub struct MarkdownFence(Option<(char, usize)>);

impl MarkdownFence {
    /// Consume a fence or a line inside it. A shorter nested example cannot close the block.
    pub fn consume(&mut self, line: &str) -> bool {
        let line = line.trim();
        if let Some((marker, width)) = self.0 {
            if line.len() >= width && line.chars().all(|c| c == marker) {
                self.0 = None;
            }
            return true;
        }
        if let Some(marker @ ('~' | '`')) = line.chars().next() {
            let width = line.chars().take_while(|&c| c == marker).count();
            if width >= 3 {
                self.0 = Some((marker, width));
            }
        }
        self.is_open()
    }

    /// An open fence at the end of a managed note likely indicates truncated content.
    pub fn is_open(&self) -> bool {
        self.0.is_some()
    }
}

/// Extract the outline from Markdown prose, excluding properties and source examples.
fn extract_title_and_headings(body: &str, path: &Path) -> (String, Vec<String>) {
    let mut title = None;
    let mut headings = Vec::new();
    let markdown = doc_kind_for_path(path) == "markdown";
    let mut lines = body.trim_start_matches('\u{feff}').lines().take(250);
    if markdown && lines.clone().next() == Some("---") {
        let mut probe = lines.clone();
        probe.next();
        if probe.any(|line| line == "---") {
            lines = probe;
        }
    }
    let mut fence = MarkdownFence::default();
    for line in lines {
        let trimmed = line.trim();
        if markdown && fence.consume(trimmed) {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let h = rest.trim().to_string();
            if !h.is_empty() {
                if title.is_none() {
                    title = Some(h.clone());
                }
                if headings.len() < 16 {
                    headings.push(h);
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix("## ").or_else(|| trimmed.strip_prefix("### ")) {
            let h = rest.trim().to_string();
            if !h.is_empty() && headings.len() < 16 {
                headings.push(h);
            }
        }
    }
    let fallback = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("未命名文档")
        .to_string();
    (title.unwrap_or(fallback), headings)
}

fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn normalize_rel_path(rel_path: &str) -> String {
    rel_path.trim().trim_start_matches('/').replace('\\', "/")
}

/// Strictly confine knowledge reads/writes under `<ws>/<knowledge_root>` or `<ws>/docs`.
fn resolve_safe_knowledge_path(ws: &WorkspaceConfig, rel_path: &str) -> Result<PathBuf> {
    let normalized = normalize_rel_path(rel_path);
    if normalized.is_empty() {
        return Err(anyhow!("文档路径不能为空"));
    }
    let rel = Path::new(&normalized);
    for comp in rel.components() {
        if matches!(comp, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
            return Err(anyhow!("非法路径（禁止越界访问）：{rel_path}"));
        }
    }
    let allowed = normalized.starts_with("knowledge/") || normalized.starts_with("docs/");
    let final_rel = if allowed {
        PathBuf::from(&normalized)
    } else {
        PathBuf::from("knowledge").join(&normalized)
    };
    let mut path = ws.root_dir.clone();
    for component in final_rel.components() {
        path.push(component);
        if path.is_symlink() {
            return Err(anyhow!("文档路径不能穿过符号链接 {rel_path}"));
        }
    }
    Ok(path)
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF)
}

/// Tokenize mixed Latin/identifier text + CJK character bigrams for FTS5 indexing.
pub fn tokenize_cjk_text(input: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut ascii_buf = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>| {
        if !buf.is_empty() {
            out.push(buf.to_lowercase());
            buf.clear();
        }
    };
    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>| {
        if run.len() == 1 {
            out.push(run[0].to_string());
        } else if run.len() >= 2 {
            for w in run.windows(2) {
                let mut s = String::with_capacity(8);
                s.push(w[0]);
                s.push(w[1]);
                out.push(s);
            }
        }
        run.clear();
    };

    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            flush_cjk(&mut cjk_run, &mut tokens);
            ascii_buf.push(ch);
        } else if is_cjk(ch) {
            flush_ascii(&mut ascii_buf, &mut tokens);
            cjk_run.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut tokens);
            flush_cjk(&mut cjk_run, &mut tokens);
        }
    }
    flush_ascii(&mut ascii_buf, &mut tokens);
    flush_cjk(&mut cjk_run, &mut tokens);
    tokens.join(" ")
}

fn build_fts_query(raw: &str) -> String {
    let tok = tokenize_cjk_text(raw);
    let terms: Vec<String> = tok
        .split_whitespace()
        .take(10)
        .map(|t| format!("\"{}\"", t.replace('"', "")))
        .collect();
    terms.join(" AND ")
}

fn extract_best_snippet(body: &str, query: &str) -> (usize, String) {
    let q_lower = query.to_lowercase();
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|s| s.to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    for (idx, line) in body.lines().enumerate() {
        let low = line.to_lowercase();
        if low.contains(&q_lower) || (!terms.is_empty() && terms.iter().all(|t| low.contains(t))) {
            let trimmed: String = line.trim().chars().take(180).collect();
            return (idx + 1, trimmed);
        }
    }
    for (idx, line) in body.lines().enumerate() {
        let low = line.to_lowercase();
        if terms.iter().any(|t| low.contains(t)) {
            let trimmed: String = line.trim().chars().take(180).collect();
            return (idx + 1, trimmed);
        }
    }
    let first: String = body
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .chars()
        .take(180)
        .collect();
    (1, first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Obsidian properties and fenced samples should not pollute the navigation outline.
    #[test]
    fn markdown_outline_shows_only_body_headings() {
        let body = "---\n# 属性注释\ntags: [MES]\n---\n# 叫模规则\n\n~~~~md\n~~~\n## 示例\n~~~~\n## 例外\n";
        let (title, headings) = extract_title_and_headings(body, Path::new("req.md"));
        assert_eq!(title, "叫模规则");
        assert_eq!(headings, ["叫模规则", "例外"]);
    }

    /// A large legacy vault must not hide newer notes or leave same-size edits stale.
    #[test]
    fn indexes_beyond_legacy_limit_and_refreshes_exact_note() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::write(root.join("praxis.toml"), "schema_version = 3\n[workspace]\nid = 'ws'\nname = 'WS'\n").unwrap();
        let ws = WorkspaceConfig::load_from_dir(root).unwrap();
        let dir = root.join("knowledge/需求");
        fs::create_dir_all(&dir).unwrap();
        for i in 0..2501 {
            fs::write(dir.join(format!("{i}.md")), "# 历史记录").unwrap();
        }
        let mut store = KnowledgeStore::open(&root.join("knowledge.db")).unwrap();
        assert_eq!(store.index_workspace(&ws, false).unwrap().total_docs, 2501);
        let path = "knowledge/业务域/MES/叫模.md";
        store.upsert_doc(&ws, path, "# 取消预约").unwrap();
        let meta = store.upsert_doc(&ws, path, "# 释放预占").unwrap();
        assert_eq!(meta.title, "释放预占");
        assert_eq!(store.search("ws", "释放预占", None, 2).unwrap().len(), 1);
        assert!(store.search("ws", "取消预约", None, 2).unwrap().is_empty());
        assert_eq!(store.index_workspace(&ws, false).unwrap().total_docs, 2502);
    }

    #[test]
    fn indexes_searches_cjk_reads_and_upserts_knowledge_docs() {
        let tmp = TempDir::new().unwrap();
        let ws_root = tmp.path().join("ws");
        fs::create_dir_all(ws_root.join("knowledge/业务域")).unwrap();
        fs::create_dir_all(ws_root.join("knowledge/测试/盘点")).unwrap();
        fs::write(
            ws_root.join("praxis.toml"),
            r#"
schema_version = 3
[workspace]
id = "ws"
name = "Test WS"
knowledge_root = "knowledge"
"#,
        )
        .unwrap();
        fs::write(
            ws_root.join("knowledge/业务域/wms-stocktaking.md"),
            "# 工序在制盘点规则\n\n## 锁竞争治理\n\n审核阶段需避免长事务持有行锁。\n\n```mermaid\nflowchart LR\n  A[快照读] --> B[异步审核]\n```\n",
        )
        .unwrap();
        fs::write(
            ws_root.join("knowledge/测试/盘点/seed.sql"),
            "SELECT * FROM wms_stocktaking_schemes WHERE is_deleted = 0;\n",
        )
        .unwrap();

        let ws = WorkspaceConfig::load_from_dir(&ws_root).unwrap();
        let mut store = KnowledgeStore::open(&tmp.path().join("knowledge.db")).unwrap();

        let stats = store.index_workspace(&ws, false).unwrap();
        assert_eq!(stats.total_docs, 2);
        assert_eq!(stats.indexed_docs, 2);

        // Second incremental run skips unchanged files.
        let stats2 = store.index_workspace(&ws, false).unwrap();
        assert_eq!(stats2.skipped_unchanged, 2);
        assert_eq!(stats2.indexed_docs, 0);

        // CJK search hits Chinese heading & body cleanly.
        let hits = store.search(&ws.id, "工序在制盘点 锁竞争", None, 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rel_path, "knowledge/业务域/wms-stocktaking.md");

        // SQL document preview wraps cleanly into ```sql fenced markdown.
        let sql_doc = store
            .read_doc(&ws, "knowledge/测试/盘点/seed.sql", None, None)
            .unwrap();
        assert!(sql_doc.preview_markdown.contains("```sql"));

        // Safe upsert creates and immediately indexes a new doc.
        let up = store
            .upsert_doc(
                &ws,
                "knowledge/业务域/erp-writeback.md",
                "# ERP 回写规范\n\n支持幂等重放与异常补偿。\n",
            )
            .unwrap();
        assert_eq!(up.title, "ERP 回写规范");
        assert!(store.search(&ws.id, "幂等重放", None, 5).unwrap().len() == 1);

        // Path traversal is rejected.
        assert!(store.upsert_doc(&ws, "../escape.md", "bad").is_err());
    }
}
