//! CodeGraph query engine: Project Overview, one-shot `explore` (verbatim source +
//! cross-repo call/API paths + blast radius), symbol search, and impact analysis.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use anyhow::Result;
use gitspace_workspace::WorkspaceConfig;
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::store::{CodeGraphStore, IndexStats};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolHit {
    pub repo_id: String,
    pub rel_path: String,
    pub abs_path: String,
    pub language: String,
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
    pub route_path: Option<String>,
    pub doc: Option<String>,
    pub score: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoOverviewSummary {
    pub repo_id: String,
    pub name: String,
    pub kind: String,
    pub path: String,
    pub default_branch: Option<String>,
    pub template_branches: Vec<String>,
    pub release_branches: Vec<String>,
    pub file_count: usize,
    pub symbol_count: usize,
    pub endpoint_count: usize,
    pub languages: BTreeMap<String, usize>,
    pub top_modules: Vec<(String, usize)>,
    pub key_entrypoints: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteBridge {
    pub route_path: String,
    pub backend_repo: String,
    pub backend_symbol: String,
    pub backend_file: String,
    pub frontend_repo: String,
    pub frontend_caller: String,
    pub frontend_file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectOverview {
    pub workspace_id: String,
    pub workspace_name: String,
    pub workspace_root: String,
    pub domains: Vec<String>,
    pub stats: IndexStats,
    pub repositories: Vec<RepoOverviewSummary>,
    pub cross_repo_api_bridges: Vec<RouteBridge>,
    pub top_sql_tables: Vec<String>,
    pub markdown_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExploredFileSlice {
    pub repo_id: String,
    pub rel_path: String,
    pub language: String,
    pub matched_symbols: Vec<String>,
    pub start_line: usize,
    pub end_line: usize,
    pub numbered_source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlastRadiusSummary {
    pub impacted_repos: Vec<String>,
    pub callers_count: usize,
    pub callees_count: usize,
    pub api_bridges_count: usize,
    pub sql_tables: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExploreResult {
    pub query: String,
    pub workspace_id: String,
    pub matched_symbols: Vec<SymbolHit>,
    pub files: Vec<ExploredFileSlice>,
    pub graph_paths: Vec<String>,
    pub blast_radius: BlastRadiusSummary,
    pub markdown_context: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImpactEdge {
    pub direction: String,
    pub repo_id: String,
    pub rel_path: String,
    pub symbol: String,
    pub edge_kind: String,
    pub target: String,
    pub line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolImpactReport {
    pub target: String,
    pub definitions: Vec<SymbolHit>,
    pub incoming_callers: Vec<ImpactEdge>,
    pub outgoing_callees: Vec<ImpactEdge>,
    pub api_bridges: Vec<RouteBridge>,
    pub sql_tables: Vec<String>,
}

/// Tokenize a query into meaningful identifiers, route paths, and Chinese/English terms.
pub fn tokenize_query(query: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut seen = HashSet::new();
    for raw in query.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | ':' | '"' | '\'')
    }) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_lowercase();
        if lower.len() >= 2 && seen.insert(lower.clone()) {
            tokens.push(lower.clone());
        }
        // Split camelCase / snake_case / path segments into sub-tokens
        for sub in split_identifier_parts(trimmed) {
            let sl = sub.to_lowercase();
            if sl.len() >= 2 && !is_stopword(&sl) && seen.insert(sl.clone()) {
                tokens.push(sl);
            }
        }
        // For multi-char Chinese/CJK phrases without spaces (e.g. "盘点审核"), emit 2-char CJK terms
        let cjk: Vec<char> = trimmed
            .chars()
            .filter(|c| ('\u{4E00}'..='\u{9FFF}').contains(c))
            .collect();
        if cjk.len() >= 3 {
            // Non-overlapping pairs first (e.g. "盘点", "审核"), then sliding bigrams ("点审")
            for pair in cjk.chunks(2) {
                if pair.len() == 2 {
                    let s: String = pair.iter().collect();
                    if seen.insert(s.clone()) {
                        tokens.push(s);
                    }
                }
            }
            for win in cjk.windows(2) {
                let s: String = win.iter().collect();
                if seen.insert(s.clone()) {
                    tokens.push(s);
                }
            }
        }
    }
    tokens
}

fn split_identifier_parts(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if c == '_' || c == '-' || c == '/' || c == '.' {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
        } else if c.is_uppercase() && prev_lower {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            cur.push(c);
            prev_lower = false;
        } else {
            cur.push(c);
            prev_lower = c.is_lowercase();
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn is_stopword(w: &str) -> bool {
    matches!(
        w,
        "how" | "does" | "what" | "where" | "when" | "the" | "and" | "for" | "with" | "from"
            | "into" | "that" | "this" | "work" | "works" | "code" | "file" | "src" | "main"
            | "java" | "com"
    )
}

pub fn build_project_overview(
    store: &mut CodeGraphStore,
    config: &WorkspaceConfig,
    auto_index_if_empty: bool,
) -> Result<ProjectOverview> {
    if auto_index_if_empty && store.is_empty() {
        let _ = store.index_workspace(config, None, false)?;
    }
    let stats = store.stats(&config.id, Some(config));
    let conn = store.conn();

    let mut repositories = Vec::new();
    for repo in &config.repositories {
        let file_count: usize = conn
            .query_row(
                "SELECT COUNT(*) FROM files WHERE repo_id = ?1",
                params![&repo.id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize;
        let symbol_count: usize = conn
            .query_row(
                "SELECT COUNT(*) FROM symbols WHERE repo_id = ?1",
                params![&repo.id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize;
        let endpoint_count: usize = conn
            .query_row(
                "SELECT COUNT(*) FROM symbols WHERE repo_id = ?1 AND route_path IS NOT NULL AND route_path != ''",
                params![&repo.id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0) as usize;

        let mut languages = BTreeMap::new();
        if let Ok(mut stmt) =
            conn.prepare("SELECT language, COUNT(*) FROM files WHERE repo_id = ?1 GROUP BY language")
        {
            if let Ok(rows) = stmt.query_map(params![&repo.id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
            }) {
                for (lang, cnt) in rows.flatten() {
                    languages.insert(lang, cnt);
                }
            }
        }

        let mut top_modules = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT module_hint, COUNT(*) as c FROM files WHERE repo_id = ?1 GROUP BY module_hint ORDER BY c DESC LIMIT 6",
        ) {
            if let Ok(rows) = stmt.query_map(params![&repo.id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
            }) {
                for row in rows.flatten() {
                    top_modules.push(row);
                }
            }
        }

        let mut key_entrypoints = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT s.name, s.kind, COALESCE(s.route_path, ''), f.rel_path
             FROM symbols s JOIN files f ON s.file_id = f.id
             WHERE s.repo_id = ?1 AND s.kind IN ('controller', 'service', 'component', 'store', 'table')
             ORDER BY CASE s.kind
               WHEN 'controller' THEN 0
               WHEN 'service' THEN 1
               WHEN 'store' THEN 2
               WHEN 'component' THEN 3
               ELSE 4 END, s.name ASC
             LIMIT 10",
        ) {
            if let Ok(rows) = stmt.query_map(params![&repo.id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            }) {
                for (name, kind, route, rel) in rows.flatten() {
                    if route.is_empty() {
                        key_entrypoints.push(format!("[{kind}] {name} ({rel})"));
                    } else {
                        key_entrypoints.push(format!("[{kind}] {name} {route} ({rel})"));
                    }
                }
            }
        }

        repositories.push(RepoOverviewSummary {
            repo_id: repo.id.clone(),
            name: repo.name.clone(),
            kind: repo.kind.clone(),
            path: repo.rel_path.clone(),
            default_branch: repo.default_branch.clone(),
            template_branches: repo.template_branches.clone(),
            release_branches: repo.release_branches.clone(),
            file_count,
            symbol_count,
            endpoint_count,
            languages,
            top_modules,
            key_entrypoints,
        });
    }

    let cross_repo_api_bridges = find_cross_repo_api_bridges(conn, 25);
    let mut top_sql_tables = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT name FROM symbols WHERE kind IN ('table', 'table_alter') ORDER BY name ASC LIMIT 30",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
            top_sql_tables.extend(rows.flatten());
        }
    }

    let mut md = String::new();
    md.push_str(&format!(
        "# 项目代码图谱概览 · {} ({})\n\n",
        config.name, config.id
    ));
    md.push_str(&format!(
        "- 索引规模：{} 文件 · {} 符号 · {} 关系边 · {} REST 端点 · {} SQL 表\n",
        stats.total_files,
        stats.total_symbols,
        stats.total_edges,
        stats.total_endpoints,
        stats.total_tables
    ));
    if !config.domains.is_empty() {
        md.push_str(&format!("- 业务领域：{}\n", config.domains.join("、")));
    }
    md.push_str("\n## 聚合子仓结构\n");
    for r in &repositories {
        let langs: Vec<String> = r
            .languages
            .iter()
            .map(|(k, v)| format!("{k}:{v}"))
            .collect();
        md.push_str(&format!(
            "- **{}** (`{}` / `{}`): {} 文件 · {} 符号 · {} 端点 · 语言 [{}]\n",
            r.name,
            r.repo_id,
            r.kind,
            r.file_count,
            r.symbol_count,
            r.endpoint_count,
            langs.join(", ")
        ));
    }
    if !cross_repo_api_bridges.is_empty() {
        md.push_str("\n## 前后端 API 跨仓契约桥接（采样）\n");
        for b in cross_repo_api_bridges.iter().take(12) {
            md.push_str(&format!(
                "- `{}` : `[{}] {}` → `[{}] {}`\n",
                b.route_path, b.frontend_repo, b.frontend_caller, b.backend_repo, b.backend_symbol
            ));
        }
    }

    Ok(ProjectOverview {
        workspace_id: config.id.clone(),
        workspace_name: config.name.clone(),
        workspace_root: config.root_dir.display().to_string(),
        domains: config.domains.clone(),
        stats,
        repositories,
        cross_repo_api_bridges,
        top_sql_tables,
        markdown_summary: md,
    })
}

fn find_cross_repo_api_bridges(conn: &rusqlite::Connection, limit: usize) -> Vec<RouteBridge> {
    let mut bridges = Vec::new();
    let sql = "SELECT e.dst_name, s.repo_id, s.qualified_name, bf.rel_path, e.src_repo_id, e.src_symbol, ff.rel_path
               FROM edges e
               JOIN files ff ON e.src_file_id = ff.id
               JOIN symbols s ON s.route_path = e.dst_name
               JOIN files bf ON s.file_id = bf.id
               WHERE e.kind = 'api_call' AND e.src_repo_id != s.repo_id
               LIMIT ?1";
    if let Ok(mut stmt) = conn.prepare(sql) {
        if let Ok(rows) = stmt.query_map(params![limit as i64], |r| {
            Ok(RouteBridge {
                route_path: r.get(0)?,
                backend_repo: r.get(1)?,
                backend_symbol: r.get(2)?,
                backend_file: r.get(3)?,
                frontend_repo: r.get(4)?,
                frontend_caller: r.get(5)?,
                frontend_file: r.get(6)?,
            })
        }) {
            bridges.extend(rows.flatten());
        }
    }
    bridges
}

pub fn search_symbols(
    store: &mut CodeGraphStore,
    config: &WorkspaceConfig,
    query: &str,
    repo_id: Option<&str>,
    kind: Option<&str>,
    limit: usize,
) -> Result<Vec<SymbolHit>> {
    if store.is_empty() {
        let _ = store.index_workspace(config, repo_id, false)?;
    }
    let tokens = tokenize_query(query);
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let conn = store.conn();
    let primary = &tokens[0];
    let like_pat = format!("%{primary}%");
    let mut hits = Vec::new();

    // Candidate fetch using broad LIKE across any token (up to 4 tokens)
    let mut sql = String::from(
        "SELECT s.repo_id, f.rel_path, f.abs_path, f.language, s.name, s.qualified_name, s.kind,
                s.start_line, s.end_line, s.signature, s.route_path, s.doc
         FROM symbols s
         JOIN files f ON s.file_id = f.id
         WHERE (LOWER(s.name) LIKE ?1 OR LOWER(s.qualified_name) LIKE ?1
                OR LOWER(COALESCE(s.route_path, '')) LIKE ?1
                OR LOWER(f.rel_path) LIKE ?1
                OR LOWER(COALESCE(s.doc, '')) LIKE ?1)",
    );
    if repo_id.is_some() {
        sql.push_str(" AND s.repo_id = ?2");
    }
    if kind.is_some() {
        sql.push_str(if repo_id.is_some() {
            " AND s.kind = ?3"
        } else {
            " AND s.kind = ?2"
        });
    }
    sql.push_str(" LIMIT 600");

    let mut seen_keys = HashSet::new();
    for tok in tokens.iter().take(6) {
        let pat = format!("%{tok}%");
        let mut stmt = conn.prepare(&sql)?;
        let rows_res = match (repo_id, kind) {
            (Some(r), Some(k)) => stmt.query_map(params![pat, r, k], map_symbol_row),
            (Some(r), None) => stmt.query_map(params![pat, r], map_symbol_row),
            (None, Some(k)) => stmt.query_map(params![pat, k], map_symbol_row),
            (None, None) => stmt.query_map(params![pat], map_symbol_row),
        };
        if let Ok(rows) = rows_res {
            for mut hit in rows.flatten() {
                let dedup = (hit.repo_id.clone(), hit.rel_path.clone(), hit.start_line, hit.name.clone());
                if seen_keys.insert(dedup) {
                    hit.score = score_symbol_hit(&hit, query, &tokens);
                    if hit.score > 0 {
                        hits.push(hit);
                    }
                }
            }
        }
    }
    let _ = like_pat;
    hits.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.repo_id.cmp(&b.repo_id))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    hits.truncate(limit.clamp(1, 100));
    Ok(hits)
}

fn map_symbol_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SymbolHit> {
    Ok(SymbolHit {
        repo_id: r.get(0)?,
        rel_path: r.get(1)?,
        abs_path: r.get(2)?,
        language: r.get(3)?,
        name: r.get(4)?,
        qualified_name: r.get(5)?,
        kind: r.get(6)?,
        start_line: r.get::<_, i64>(7)? as usize,
        end_line: r.get::<_, i64>(8)? as usize,
        signature: r.get(9)?,
        route_path: r.get(10)?,
        doc: r.get(11)?,
        score: 0,
    })
}

fn score_symbol_hit(hit: &SymbolHit, full_query: &str, tokens: &[String]) -> i32 {
    let q_lower = full_query.trim().to_lowercase();
    let name_l = hit.name.to_lowercase();
    let qname_l = hit.qualified_name.to_lowercase();
    let path_l = hit.rel_path.to_lowercase();
    let route_l = hit.route_path.as_deref().unwrap_or("").to_lowercase();
    let doc_l = hit.doc.as_deref().unwrap_or("").to_lowercase();

    let mut score = 0i32;
    if name_l == q_lower || qname_l == q_lower || (!route_l.is_empty() && route_l == q_lower) {
        score += 120;
    }
    for tok in tokens {
        if name_l == *tok {
            score += 65;
        } else if name_l.contains(tok.as_str()) {
            score += 32;
        }
        if !route_l.is_empty() && route_l.contains(tok.as_str()) {
            score += 45;
        }
        if qname_l.contains(tok.as_str()) {
            score += 18;
        }
        if path_l.contains(tok.as_str()) {
            score += 14;
        }
        if doc_l.contains(tok.as_str()) {
            score += 12;
        }
    }
    // Slight preference for architectural entrypoints
    match hit.kind.as_str() {
        "controller" | "endpoint" | "service" => score += 8,
        "component" | "store" | "table" => score += 5,
        _ => {}
    }
    score
}

/// Primary CodeGraph tool: returns verbatim line-numbered source slices grouped by file
/// + graph call/API paths + blast-radius summary in one capped round-trip.
pub fn explore_codebase(
    store: &mut CodeGraphStore,
    config: &WorkspaceConfig,
    query: &str,
    repo_filter: Option<&str>,
    max_files: usize,
) -> Result<ExploreResult> {
    if store.is_empty() {
        let _ = store.index_workspace(config, repo_filter, false)?;
    }
    let max_files = max_files.clamp(1, 16);
    let mut matched = search_symbols(store, config, query, repo_filter, None, 28)?;

    let conn = store.conn();
    // 1-hop & 2-hop graph neighbor expansion for top seeds
    let seed_names: Vec<String> = matched
        .iter()
        .take(8)
        .flat_map(|s| {
            let mut v = vec![s.name.clone(), s.qualified_name.clone()];
            if let Some(ref r) = s.route_path {
                v.push(r.clone());
            }
            v
        })
        .collect();

    let mut graph_paths: Vec<String> = Vec::new();
    let mut seen_paths = HashSet::new();
    let mut extra_targets: Vec<String> = Vec::new();
    let mut impacted_repos: BTreeSet<String> = matched.iter().map(|m| m.repo_id.clone()).collect();
    let mut sql_tables: BTreeSet<String> = BTreeSet::new();
    let mut callers_count = 0usize;
    let mut callees_count = 0usize;
    let mut api_bridges_count = 0usize;

    for seed in seed_names.iter().take(12) {
        // Outgoing edges from seed
        if let Ok(mut stmt) = conn.prepare(
            "SELECT src_repo_id, src_symbol, kind, dst_name, line FROM edges
             WHERE src_symbol = ?1 OR src_symbol LIKE ?2 LIMIT 20",
        ) {
            let like_seed = format!("%.{seed}");
            if let Ok(rows) = stmt.query_map(params![seed, like_seed], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)? as usize,
                ))
            }) {
                for (repo, src, kind, dst, line) in rows.flatten() {
                    impacted_repos.insert(repo.clone());
                    callees_count += 1;
                    if kind == "sql_table" {
                        sql_tables.insert(dst.clone());
                    }
                    if kind == "api_call" {
                        api_bridges_count += 1;
                    }
                    let edge_str = format!("[{repo}] {src}:{line} --({kind})--> {dst}");
                    if seen_paths.insert(edge_str.clone()) && graph_paths.len() < 32 {
                        graph_paths.push(edge_str);
                    }
                    extra_targets.push(dst);
                }
            }
        }
        // Incoming edges to seed
        if let Ok(mut stmt) = conn.prepare(
            "SELECT src_repo_id, src_symbol, kind, dst_name, line FROM edges
             WHERE dst_name = ?1 LIMIT 20",
        ) {
            if let Ok(rows) = stmt.query_map(params![seed], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)? as usize,
                ))
            }) {
                for (repo, src, kind, dst, line) in rows.flatten() {
                    impacted_repos.insert(repo.clone());
                    callers_count += 1;
                    if kind == "api_call" {
                        api_bridges_count += 1;
                    }
                    let edge_str = format!("[{repo}] {src}:{line} --({kind})--> {dst}");
                    if seen_paths.insert(edge_str.clone()) && graph_paths.len() < 32 {
                        graph_paths.push(edge_str);
                    }
                    extra_targets.push(src);
                }
            }
        }
    }

    // Pull in neighbor symbol definitions for cross-repo API endpoints / callees
    let mut existing_files: HashSet<(String, String)> = matched
        .iter()
        .map(|m| (m.repo_id.clone(), m.rel_path.clone()))
        .collect();
    for target in extra_targets.iter().take(12) {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT s.repo_id, f.rel_path, f.abs_path, f.language, s.name, s.qualified_name, s.kind,
                    s.start_line, s.end_line, s.signature, s.route_path, s.doc
             FROM symbols s JOIN files f ON s.file_id = f.id
             WHERE s.name = ?1 OR s.qualified_name = ?1 OR s.route_path = ?1
             LIMIT 3",
        ) {
            if let Ok(rows) = stmt.query_map(params![target], map_symbol_row) {
                for mut hit in rows.flatten() {
                    if repo_filter.is_some_and(|rf| hit.repo_id != rf) {
                        continue;
                    }
                    hit.score = 20;
                    if existing_files.insert((hit.repo_id.clone(), hit.rel_path.clone())) {
                        impacted_repos.insert(hit.repo_id.clone());
                        matched.push(hit);
                    }
                }
            }
        }
    }

    // Fallback: if symbol match was empty, match by file path directly
    if matched.is_empty() {
        let tokens = tokenize_query(query);
        if let Some(first) = tokens.first() {
            let pat = format!("%{first}%");
            let mut stmt = conn.prepare(
                "SELECT repo_id, rel_path, abs_path, language, line_count FROM files
                 WHERE LOWER(rel_path) LIKE ?1 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![pat, max_files as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)? as usize,
                ))
            })?;
            for (repo_id, rel_path, abs_path, language, line_count) in rows.flatten() {
                if repo_filter.is_some_and(|rf| repo_id != rf) {
                    continue;
                }
                let hit = SymbolHit {
                    repo_id: repo_id.clone(),
                    rel_path: rel_path.clone(),
                    abs_path,
                    language,
                    name: rel_path.clone(),
                    qualified_name: rel_path.clone(),
                    kind: "file".to_string(),
                    start_line: 1,
                    end_line: line_count.min(120).max(1),
                    signature: rel_path.clone(),
                    route_path: None,
                    doc: None,
                    score: 10,
                };
                matched.push(hit);
            }
        }
    }

    // Group matched symbols by (repo_id, rel_path) preserving rank
    let mut file_order: Vec<(String, String)> = Vec::new();
    let mut grouped: HashMap<(String, String), Vec<&SymbolHit>> = HashMap::new();
    for hit in &matched {
        let key = (hit.repo_id.clone(), hit.rel_path.clone());
        if !grouped.contains_key(&key) {
            if file_order.len() >= max_files {
                continue;
            }
            file_order.push(key.clone());
        }
        grouped.entry(key).or_default().push(hit);
    }

    // Read verbatim line-numbered source slices with a clean token/line budget (~90 lines per file)
    let mut files = Vec::new();
    for key in file_order {
        let Some(syms) = grouped.get(&key) else { continue };
        let Some(first) = syms.first() else { continue };
        let abs = PathBuf::from(&first.abs_path);
        let Ok(raw) = fs::read_to_string(&abs) else { continue };
        let all_lines: Vec<&str> = raw.lines().collect();
        if all_lines.is_empty() {
            continue;
        }
        let min_line = syms.iter().map(|s| s.start_line).min().unwrap_or(1).max(1);
        let max_line = syms
            .iter()
            .map(|s| s.end_line)
            .max()
            .unwrap_or(min_line + 40)
            .min(all_lines.len());
        let clamped_end = max_line.min(min_line + 95).min(all_lines.len());
        let mut numbered = String::new();
        for lno in min_line..=clamped_end {
            numbered.push_str(&format!("{lno:>5} | {}\n", all_lines[lno - 1]));
        }
        let sym_names: Vec<String> = syms
            .iter()
            .map(|s| format!("{} [L{}-L{}]", s.qualified_name, s.start_line, s.end_line))
            .collect();
        files.push(ExploredFileSlice {
            repo_id: first.repo_id.clone(),
            rel_path: first.rel_path.clone(),
            language: first.language.clone(),
            matched_symbols: sym_names,
            start_line: min_line,
            end_line: clamped_end,
            numbered_source: numbered,
        });
    }

    let blast_radius = BlastRadiusSummary {
        impacted_repos: impacted_repos.into_iter().collect(),
        callers_count,
        callees_count,
        api_bridges_count,
        sql_tables: sql_tables.into_iter().collect(),
    };

    let mut md = String::new();
    md.push_str(&format!("# CodeGraph 探索结果 · `{query}`\n\n"));
    md.push_str(&format!(
        "- 涉及仓库：{}\n- 影响半径：{} 调用方 · {} 被调方 · {} 跨仓 API 桥接 · SQL 表: {}\n\n",
        blast_radius.impacted_repos.join(", "),
        blast_radius.callers_count,
        blast_radius.callees_count,
        blast_radius.api_bridges_count,
        if blast_radius.sql_tables.is_empty() {
            "无".to_string()
        } else {
            blast_radius.sql_tables.join(", ")
        }
    ));
    if !graph_paths.is_empty() {
        md.push_str("## 调用与跨仓关系路径\n");
        for p in graph_paths.iter().take(20) {
            md.push_str(&format!("- {p}\n"));
        }
        md.push('\n');
    }
    md.push_str("## 源码片段（含精确行号）\n");
    for f in &files {
        md.push_str(&format!(
            "\n### [{}] {} (L{}-L{})\n命中符号：{}\n```{}\n{}```\n",
            f.repo_id,
            f.rel_path,
            f.start_line,
            f.end_line,
            f.matched_symbols.join(" · "),
            f.language,
            f.numbered_source
        ));
    }

    Ok(ExploreResult {
        query: query.to_string(),
        workspace_id: config.id.clone(),
        matched_symbols: matched.into_iter().take(20).collect(),
        files,
        graph_paths,
        blast_radius,
        markdown_context: md,
    })
}

pub fn analyze_symbol_impact(
    store: &mut CodeGraphStore,
    config: &WorkspaceConfig,
    target: &str,
    repo_id: Option<&str>,
) -> Result<SymbolImpactReport> {
    if store.is_empty() {
        let _ = store.index_workspace(config, repo_id, false)?;
    }
    let definitions = search_symbols(store, config, target, repo_id, None, 10)?;
    let conn = store.conn();

    let mut lookup_keys: BTreeSet<String> = BTreeSet::new();
    lookup_keys.insert(target.to_string());
    for d in &definitions {
        lookup_keys.insert(d.name.clone());
        lookup_keys.insert(d.qualified_name.clone());
        if let Some(ref r) = d.route_path {
            lookup_keys.insert(r.clone());
        }
    }

    let mut incoming_callers = Vec::new();
    let mut outgoing_callees = Vec::new();
    let mut sql_tables = BTreeSet::new();
    let mut seen = HashSet::new();

    for key in &lookup_keys {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT e.src_repo_id, f.rel_path, e.src_symbol, e.kind, e.dst_name, e.line
             FROM edges e JOIN files f ON e.src_file_id = f.id
             WHERE e.dst_name = ?1 LIMIT 40",
        ) {
            if let Ok(rows) = stmt.query_map(params![key], |r| {
                Ok(ImpactEdge {
                    direction: "incoming".to_string(),
                    repo_id: r.get(0)?,
                    rel_path: r.get(1)?,
                    symbol: r.get(2)?,
                    edge_kind: r.get(3)?,
                    target: r.get(4)?,
                    line: r.get::<_, i64>(5)? as usize,
                })
            }) {
                for e in rows.flatten() {
                    if seen.insert(("in", e.repo_id.clone(), e.rel_path.clone(), e.symbol.clone(), e.line)) {
                        incoming_callers.push(e);
                    }
                }
            }
        }
        if let Ok(mut stmt) = conn.prepare(
            "SELECT e.src_repo_id, f.rel_path, e.src_symbol, e.kind, e.dst_name, e.line
             FROM edges e JOIN files f ON e.src_file_id = f.id
             WHERE e.src_symbol = ?1 OR e.src_symbol LIKE ?2 LIMIT 40",
        ) {
            let like_key = format!("%.{key}");
            if let Ok(rows) = stmt.query_map(params![key, like_key], |r| {
                Ok(ImpactEdge {
                    direction: "outgoing".to_string(),
                    repo_id: r.get(0)?,
                    rel_path: r.get(1)?,
                    symbol: r.get(2)?,
                    edge_kind: r.get(3)?,
                    target: r.get(4)?,
                    line: r.get::<_, i64>(5)? as usize,
                })
            }) {
                for e in rows.flatten() {
                    if e.edge_kind == "sql_table" {
                        sql_tables.insert(e.target.clone());
                    }
                    if seen.insert(("out", e.repo_id.clone(), e.rel_path.clone(), e.target.clone(), e.line)) {
                        outgoing_callees.push(e);
                    }
                }
            }
        }
    }

    let api_bridges: Vec<RouteBridge> = find_cross_repo_api_bridges(conn, 100)
        .into_iter()
        .filter(|b| {
            lookup_keys.contains(&b.route_path)
                || lookup_keys.contains(&b.backend_symbol)
                || lookup_keys.contains(&b.frontend_caller)
                || b.backend_symbol.contains(target)
                || b.route_path.contains(target)
        })
        .collect();

    Ok(SymbolImpactReport {
        target: target.to_string(),
        definitions,
        incoming_callers,
        outgoing_callees,
        api_bridges,
        sql_tables: sql_tables.into_iter().collect(),
    })
}

/// Summary row for an indexed SQL table and its cross-repo usage count.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SqlTableSummary {
    pub table_name: String,
    pub repo_id: String,
    pub rel_path: String,
    pub ref_count: usize,
}

/// List indexed REST API endpoints matching optional substring `query` (ordered by route path).
pub fn list_rest_endpoints(
    store: &CodeGraphStore,
    query: Option<&str>,
    limit: usize,
) -> Vec<SymbolHit> {
    let conn = store.conn();
    let lim = if limit == 0 { 60 } else { limit.min(200) };
    let q_like = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{}%", s.to_lowercase()));

    let mut out = Vec::new();
    let sql = if q_like.is_some() {
        r#"
        SELECT s.repo_id, f.rel_path, f.abs_path, f.language, s.name, s.qualified_name,
               s.kind, s.start_line, s.end_line, s.signature, s.route_path, s.doc
        FROM symbols s
        JOIN files f ON f.id = s.file_id
        WHERE s.route_path IS NOT NULL AND s.route_path != ''
          AND (LOWER(s.route_path) LIKE ?1 OR LOWER(s.name) LIKE ?1 OR LOWER(f.rel_path) LIKE ?1)
        ORDER BY s.route_path ASC
        LIMIT ?2
        "#
    } else {
        r#"
        SELECT s.repo_id, f.rel_path, f.abs_path, f.language, s.name, s.qualified_name,
               s.kind, s.start_line, s.end_line, s.signature, s.route_path, s.doc
        FROM symbols s
        JOIN files f ON f.id = s.file_id
        WHERE s.route_path IS NOT NULL AND s.route_path != ''
        ORDER BY s.route_path ASC
        LIMIT ?1
        "#
    };

    if let Ok(mut stmt) = conn.prepare(sql) {
        let mapper = |r: &rusqlite::Row<'_>| -> rusqlite::Result<SymbolHit> {
            Ok(SymbolHit {
                repo_id: r.get(0)?,
                rel_path: r.get(1)?,
                abs_path: r.get(2)?,
                language: r.get(3)?,
                name: r.get(4)?,
                qualified_name: r.get(5)?,
                kind: r.get(6)?,
                start_line: r.get::<_, i64>(7)? as usize,
                end_line: r.get::<_, i64>(8)? as usize,
                signature: r.get(9)?,
                route_path: r.get(10)?,
                doc: r.get(11)?,
                score: 100,
            })
        };
        if let Some(like) = q_like {
            if let Ok(rows) = stmt.query_map(params![like, lim as i64], mapper) {
                out.extend(rows.flatten());
            }
        } else if let Ok(rows) = stmt.query_map(params![lim as i64], mapper) {
            out.extend(rows.flatten());
        }
    }
    out
}

/// List indexed SQL tables (from DDL & Mapper/SQL edges) with reference counts.
pub fn list_sql_tables(
    store: &CodeGraphStore,
    query: Option<&str>,
    limit: usize,
) -> Vec<SqlTableSummary> {
    let conn = store.conn();
    let lim = if limit == 0 { 80 } else { limit.min(200) };
    let q_lower = query.map(|s| s.trim().to_lowercase()).unwrap_or_default();

    let mut counts: BTreeMap<String, (String, String, usize)> = BTreeMap::new();
    if let Ok(mut stmt) = conn.prepare(
        r#"
        SELECT s.name, s.repo_id, f.rel_path
        FROM symbols s
        JOIN files f ON f.id = s.file_id
        WHERE s.kind IN ('table', 'table_alter', 'sql_table')
        "#,
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        }) {
            for (name, repo, path) in rows.flatten() {
                counts
                    .entry(name)
                    .and_modify(|e| e.2 += 1)
                    .or_insert((repo, path, 1));
            }
        }
    }
    if let Ok(mut stmt) = conn.prepare(
        r#"
        SELECT e.dst_name, f.repo_id, f.rel_path, COUNT(*)
        FROM edges e
        JOIN files f ON f.id = e.src_file_id
        WHERE e.kind = 'sql_table'
        GROUP BY e.dst_name, f.repo_id
        "#,
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)? as usize,
            ))
        }) {
            for (name, repo, path, cnt) in rows.flatten() {
                counts
                    .entry(name)
                    .and_modify(|e| e.2 += cnt)
                    .or_insert((repo, path, cnt));
            }
        }
    }

    let mut list: Vec<SqlTableSummary> = counts
        .into_iter()
        .filter(|(name, _)| q_lower.is_empty() || name.to_lowercase().contains(&q_lower))
        .map(|(table_name, (repo_id, rel_path, ref_count))| SqlTableSummary {
            table_name,
            repo_id,
            rel_path,
            ref_count,
        })
        .collect();
    list.sort_by(|a, b| {
        b.ref_count
            .cmp(&a.ref_count)
            .then_with(|| a.table_name.cmp(&b.table_name))
    });
    list.truncate(lim);
    list
}

fn mermaid_safe_label(raw: &str) -> String {
    // Keep Mermaid SVG labels strictly ASCII-safe because resvg's bundled fallback font
    // does not include CJK glyphs (surrounding Markdown prose/tables remain full Chinese).
    let cleaned: String = raw
        .replace('"', "'")
        .replace('\n', " ")
        .replace('\r', " ")
        .chars()
        .filter(|c| c.is_ascii() && !c.is_control())
        .take(44)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "node".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Render a `SymbolImpactReport` into rich Markdown with an embedded Mermaid `flowchart LR`
/// suitable for direct rendering inside GPUI's native `MarkdownView`.
pub fn render_impact_mermaid_markdown(report: &SymbolImpactReport) -> String {
    let mut md = String::new();
    md.push_str(&format!("# 代码图谱影响链路 · `{}`\n\n", report.target));

    // 1. Visual Mermaid Flowchart
    md.push_str("```mermaid\nflowchart LR\n");
    let target_label = mermaid_safe_label(&report.target);
    md.push_str(&format!("  TARGET[\"{target_label}\"]\n"));

    let mut emitted_nodes = 0usize;
    for (idx, bridge) in report.api_bridges.iter().take(6).enumerate() {
        let fe_id = format!("FE{idx}");
        let fe_lbl = mermaid_safe_label(&format!("[{}] {}", bridge.frontend_repo, bridge.frontend_caller));
        let route_lbl = mermaid_safe_label(&bridge.route_path);
        md.push_str(&format!("  {fe_id}[\"{fe_lbl}\"] -->|\"{route_lbl}\"| TARGET\n"));
        emitted_nodes += 1;
    }

    let mut caller_seen = HashSet::new();
    for (idx, edge) in report.incoming_callers.iter().enumerate() {
        if caller_seen.len() >= 8 {
            break;
        }
        let key = format!("{}::{}", edge.repo_id, edge.symbol);
        if !caller_seen.insert(key) {
            continue;
        }
        let cid = format!("IN{idx}");
        let lbl = mermaid_safe_label(&format!("[{}] {}", edge.repo_id, edge.symbol));
        let kind = mermaid_safe_label(&edge.edge_kind);
        md.push_str(&format!("  {cid}[\"{lbl}\"] -->|\"{kind}\"| TARGET\n"));
        emitted_nodes += 1;
    }

    let mut callee_seen = HashSet::new();
    for (idx, edge) in report.outgoing_callees.iter().enumerate() {
        if callee_seen.len() >= 10 {
            break;
        }
        if !callee_seen.insert(edge.target.clone()) {
            continue;
        }
        let oid = format!("OUT{idx}");
        let lbl = mermaid_safe_label(&edge.target);
        let kind = mermaid_safe_label(&edge.edge_kind);
        if edge.edge_kind == "sql_table" {
            md.push_str(&format!("  TARGET -->|\"SQL\"| {oid}[(\"{lbl}\")]\n"));
        } else {
            md.push_str(&format!("  TARGET -->|\"{kind}\"| {oid}[\"{lbl}\"]\n"));
        }
        emitted_nodes += 1;
    }

    for (idx, tbl) in report.sql_tables.iter().take(8).enumerate() {
        if callee_seen.contains(tbl) {
            continue;
        }
        let tid = format!("TBL{idx}");
        let lbl = mermaid_safe_label(tbl);
        md.push_str(&format!("  TARGET -->|\"SQL\"| {tid}[(\"{lbl}\")]\n"));
        emitted_nodes += 1;
    }

    if emitted_nodes == 0 {
        md.push_str("  NOTE[\"No direct call edges indexed\"]\n  TARGET --- NOTE\n");
    }
    md.push_str("```\n\n");

    // 2. Definitions Table
    if !report.definitions.is_empty() {
        md.push_str(&format!("## 定义位置（{} 处）\n\n", report.definitions.len()));
        for def in report.definitions.iter().take(10) {
            let route = def
                .route_path
                .as_deref()
                .map(|r| format!(" · REST `{r}`"))
                .unwrap_or_default();
            md.push_str(&format!(
                "- **[{}]** `{}:{}` — `{}` ({}){route}\n",
                def.repo_id, def.rel_path, def.start_line, def.name, def.kind
            ));
        }
        md.push('\n');
    }

    if !report.api_bridges.is_empty() {
        md.push_str(&format!("## 跨仓前后端 REST 契约（{} 条）\n\n", report.api_bridges.len()));
        for b in report.api_bridges.iter().take(12) {
            md.push_str(&format!(
                "- `{}`: `[{}]` `{}` → `[{}]` `{}`\n",
                b.route_path, b.frontend_repo, b.frontend_file, b.backend_repo, b.backend_file
            ));
        }
        md.push('\n');
    }

    if !report.incoming_callers.is_empty() {
        md.push_str(&format!("## 上游调用方（{} 条）\n\n", report.incoming_callers.len()));
        for e in report.incoming_callers.iter().take(15) {
            md.push_str(&format!(
                "- `[{}]` `{}:{}` — `{}` (`{}`)\n",
                e.repo_id, e.rel_path, e.line, e.symbol, e.edge_kind
            ));
        }
        md.push('\n');
    }

    if !report.outgoing_callees.is_empty() {
        md.push_str(&format!("## 下游依赖与 SQL（{} 条）\n\n", report.outgoing_callees.len()));
        for e in report.outgoing_callees.iter().take(15) {
            md.push_str(&format!(
                "- `{}` → `{}` (`{}` · `{}:{}`)\n",
                e.symbol, e.target, e.edge_kind, e.rel_path, e.line
            ));
        }
        md.push('\n');
    }

    md
}

/// Render a `ProjectOverview` into visual Markdown with an embedded multi-repo Mermaid topology diagram.
pub fn render_overview_mermaid_markdown(overview: &ProjectOverview) -> String {
    let mut md = String::new();
    md.push_str(&format!(
        "# {} · 多仓代码图谱全景\n\n",
        overview.workspace_name
    ));
    md.push_str(&format!(
        "- **索引规模**：{} 文件 · {} 符号 · {} 引用边 · {} REST 端点 · {} SQL 表\n\n",
        overview.stats.total_files,
        overview.stats.total_symbols,
        overview.stats.total_edges,
        overview.stats.total_endpoints,
        overview.stats.total_tables,
    ));

    md.push_str("```mermaid\nflowchart LR\n");
    let ws_lbl = mermaid_safe_label(&format!("{} workspace", overview.workspace_id));
    md.push_str(&format!("  WS[\"{ws_lbl}\"]\n"));
    for (idx, repo) in overview.repositories.iter().enumerate() {
        let rid = format!("R{idx}");
        let lbl = mermaid_safe_label(&format!(
            "{} ({}f / {}s)",
            repo.repo_id, repo.file_count, repo.symbol_count
        ));
        md.push_str(&format!("  WS --> {rid}[\"{lbl}\"]\n"));
    }

    // Group cross-repo API bridges by (frontend_repo, backend_repo)
    let mut bridge_counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for b in &overview.cross_repo_api_bridges {
        *bridge_counts
            .entry((b.frontend_repo.as_str(), b.backend_repo.as_str()))
            .or_insert(0) += 1;
    }
    let repo_idx: HashMap<&str, usize> = overview
        .repositories
        .iter()
        .enumerate()
        .map(|(i, r)| (r.repo_id.as_str(), i))
        .collect();
    for ((fe, be), cnt) in bridge_counts {
        if let (Some(&fi), Some(&bi)) = (repo_idx.get(fe), repo_idx.get(be)) {
            md.push_str(&format!("  R{fi} -.->|\"{cnt} REST\"| R{bi}\n"));
        }
    }
    md.push_str("```\n\n");

    if !overview.cross_repo_api_bridges.is_empty() {
        md.push_str(&format!(
            "## 已识别前后端 REST 契约示例（共 {} 条）\n\n",
            overview.cross_repo_api_bridges.len()
        ));
        for b in overview.cross_repo_api_bridges.iter().take(12) {
            md.push_str(&format!(
                "- `{}`: `[{}]` `{}` → `[{}]` `{}`\n",
                b.route_path, b.frontend_repo, b.frontend_caller, b.backend_repo, b.backend_symbol
            ));
        }
        md.push('\n');
    }

    if !overview.top_sql_tables.is_empty() {
        md.push_str("## 核心数据表\n\n");
        md.push_str(&overview.top_sql_tables.iter().take(20).cloned().collect::<Vec<_>>().join(" · "));
        md.push('\n');
    }

    md
}
