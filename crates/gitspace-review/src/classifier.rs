//! Architectural layer and risk classification plus changed-symbol outline extraction.

use serde::{Deserialize, Serialize};

/// Priority-ordered review bucket for grouping large AI-generated diffs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewBucket {
    /// Flyway migrations and database schema DDL changes.
    CriticalSchema,
    /// Transactions, locking, concurrency, and native SQL changes.
    HighConcurrency,
    /// HTTP controllers, DTOs, VOs, API definitions, and cross-client contracts.
    ApiContract,
    /// Core backend and frontend business implementation.
    BusinessLogic,
    /// Unit and integration tests (collapsed by default during initial pass).
    Tests,
    /// Lockfiles, generated files, and local config noise (collapsed by default).
    GeneratedOrNoise,
}

impl ReviewBucket {
    /// Human-readable Chinese label for GUI group headers.
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::CriticalSchema => "P0 数据库结构 / Flyway 迁移",
            Self::HighConcurrency => "P1 事务 / 锁 / 并发 / 原生 SQL",
            Self::ApiContract => "P2 接口契约 / DTO / API 定义",
            Self::BusinessLogic => "P3 业务实现（后端 / Web / 终端）",
            Self::Tests => "P4 测试代码（默认折叠）",
            Self::GeneratedOrNoise => "P5 锁文件 / 自动生成 / 配置噪声（默认折叠）",
        }
    }

    /// Whether this bucket should start collapsed to reduce cognitive overload.
    pub fn default_collapsed(self) -> bool {
        matches!(self, Self::Tests | Self::GeneratedOrNoise)
    }
}

/// Classify a file into its highest-priority review bucket using path and diff text.
pub fn classify_file_risk(rel_path: &str, diff_text: &str) -> (ReviewBucket, Vec<String>) {
    classify_file_risk_with_keywords(rel_path, diff_text, &[])
}

/// Classify a file with optional user-configured extra high-risk keywords from `GitSpaceSettings`.
pub fn classify_file_risk_with_keywords(
    rel_path: &str,
    diff_text: &str,
    extra_keywords: &[String],
) -> (ReviewBucket, Vec<String>) {
    let lower = rel_path.to_lowercase();
    let mut reasons = Vec::new();

    // Noise & lockfiles first.
    if lower.ends_with("pnpm-lock.yaml")
        || lower.ends_with("package-lock.json")
        || lower.ends_with("yarn.lock")
        || lower.ends_with("cargo.lock")
        || lower.ends_with(".snap")
        || lower.ends_with(".min.js")
        || lower.contains("/.env")
        || lower.starts_with(".env")
    {
        reasons.push("锁文件或环境配置".to_string());
        return (ReviewBucket::GeneratedOrNoise, reasons);
    }

    // Test files.
    if lower.contains("/src/test/")
        || lower.contains("/__tests__/")
        || lower.ends_with("test.java")
        || lower.ends_with("tests.java")
        || lower.ends_with(".spec.ts")
        || lower.ends_with(".test.ts")
        || lower.ends_with(".spec.js")
    {
        reasons.push("测试代码".to_string());
        return (ReviewBucket::Tests, reasons);
    }

    // Flyway / SQL DDL migrations.
    if lower.contains("db/migration") || lower.ends_with(".sql") {
        let upper = diff_text.to_uppercase();
        if upper.contains("ALTER TABLE") || upper.contains("DROP ") || upper.contains("CREATE TABLE") || lower.contains("migration") {
            reasons.push("数据库结构或 Flyway 迁移".to_string());
            return (ReviewBucket::CriticalSchema, reasons);
        }
    }

    // High-risk concurrency / transactions / locking / native SQL.
    let concurrency_markers = [
        ("@Transactional", "包含 @Transactional 事务边界"),
        ("REQUIRES_NEW", "包含嵌套事务 REQUIRES_NEW"),
        ("FOR UPDATE", "包含数据库行锁 FOR UPDATE"),
        ("synchronized", "包含 synchronized 锁"),
        ("ReentrantLock", "包含显式锁 ReentrantLock"),
        ("RLock", "包含分布式锁 RLock"),
        ("tryLock", "包含加锁逻辑 tryLock"),
        ("CompletableFuture", "包含异步并发 CompletableFuture"),
        ("ExecutorService", "包含线程池调度"),
    ];
    for (needle, desc) in concurrency_markers {
        if diff_text.contains(needle) {
            reasons.push(desc.to_string());
        }
    }
    for kw in extra_keywords {
        let trimmed = kw.trim();
        if !trimmed.is_empty() && diff_text.contains(trimmed) {
            let tag = format!("命中自定义高危词：{trimmed}");
            if !reasons.iter().any(|r| r.contains(trimmed)) {
                reasons.push(tag);
            }
        }
    }
    if !reasons.is_empty() {
        return (ReviewBucket::HighConcurrency, reasons);
    }

    // API contracts & cross-client interfaces.
    if lower.contains("controller")
        || lower.contains("facade")
        || lower.contains("/vo/")
        || lower.contains("/dto/")
        || lower.ends_with("vo.java")
        || lower.ends_with("dto.java")
        || lower.ends_with("globals.d.ts")
        || lower.contains("/api/")
        || lower.ends_with("mapper.xml")
    {
        reasons.push("接口契约 / 模型 / SQL 映射".to_string());
        return (ReviewBucket::ApiContract, reasons);
    }

    (ReviewBucket::BusinessLogic, reasons)
}

/// Changed symbol entry extracted from unified diff hunks for fast jump navigation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangedSymbol {
    pub name: String,
    pub line: usize,
}

/// Extract approximate changed symbols (classes, methods, functions) from a unified diff.
pub fn extract_changed_symbols(diff_text: &str) -> Vec<ChangedSymbol> {
    let mut symbols = Vec::new();
    let mut cur_new_line = 0usize;

    for line in diff_text.lines() {
        if line.starts_with("@@ ") {
            // Parse `@@ -old,len +new,len @@ optional header`.
            if let Some(plus_part) = line.split('+').nth(1) {
                let num_str: String = plus_part.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(n) = num_str.parse::<usize>() {
                    cur_new_line = n;
                }
            }
            if let Some(header) = line.split("@@").nth(2) {
                let trimmed = header.trim();
                if !trimmed.is_empty()
                    && !is_noisy_hunk_header(trimmed)
                    && !symbols.iter().any(|s: &ChangedSymbol| s.name == trimmed)
                {
                    symbols.push(ChangedSymbol {
                        name: trimmed.to_string(),
                        line: cur_new_line,
                    });
                }
            }
            continue;
        }
        if line.starts_with('+') && !line.starts_with("+++") {
            let code = line[1..].trim();
            if looks_like_symbol_decl(code) {
                let compact: String = code.chars().take(96).collect();
                if !symbols.iter().any(|s| s.name == compact) {
                    symbols.push(ChangedSymbol {
                        name: compact,
                        line: cur_new_line,
                    });
                }
            }
            cur_new_line += 1;
        } else if !line.starts_with('-') && !line.starts_with("---") && !line.starts_with("diff ") {
            cur_new_line += 1;
        }
    }

    symbols
}

fn is_noisy_hunk_header(trimmed: &str) -> bool {
    let lower = trimmed.to_lowercase();
    lower.starts_with("import ")
        || lower.starts_with("package ")
        || lower.starts_with("use ")
        || lower.starts_with("#include")
        || lower.starts_with("from ")
        || lower.starts_with("export * from")
        || lower.starts_with("//")
        || lower.starts_with("/*")
        || lower.starts_with('*')
        || trimmed.len() <= 2
}

fn looks_like_symbol_decl(trimmed: &str) -> bool {
    if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('*') {
        return false;
    }
    let prefixes = [
        "public ", "private ", "protected ", "export function ", "export async function ",
        "export const ", "export interface ", "export type ", "function ", "async function ",
        "pub fn ", "pub async fn ", "fn ", "pub struct ", "pub enum ", "CREATE TABLE ",
        "ALTER TABLE ",
    ];
    prefixes.iter().any(|p| trimmed.starts_with(p)) && (trimmed.contains('(') || trimmed.contains("class ") || trimmed.contains("interface ") || trimmed.contains("struct ") || trimmed.contains("TABLE "))
}
