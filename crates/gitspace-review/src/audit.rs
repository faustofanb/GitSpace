//! Deterministic pre-review static risk audit, commit message drafting, pre-commit readiness
//! assessment, and structured AI Rework Brief builder.
//!
//! Tailored for multi-repo manufacturing (IFC MOM) stacks: Java/Spring/PostgreSQL Flyway,
//! Vue/TypeScript web apps, UniApp PDA/PAD terminals, and Praxis requirement workflows.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::store::{AnnotationSeverity, AnnotationStatus, ReviewAnnotation};
use crate::{ReviewFileItem, TaskReviewBundle};

/// Severity level of an automated static pre-review finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Critical,
    Warning,
    Info,
}

impl RiskLevel {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Critical => "CRITICAL",
            Self::Warning => "WARN",
            Self::Info => "INFO",
        }
    }

    pub fn badge_zh(self) -> &'static str {
        match self {
            Self::Critical => "严重",
            Self::Warning => "警告",
            Self::Info => "提示",
        }
    }
}

/// Single actionable finding produced by the static AI risk auditor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskFinding {
    pub level: RiskLevel,
    pub rule_id: String,
    pub repo_id: String,
    pub file_path: String,
    pub line: usize,
    pub title: String,
    pub detail: String,
}

/// Aggregated pre-review static risk audit report for a REQ.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskAuditReport {
    pub workspace_id: String,
    pub req_id: String,
    pub critical_count: usize,
    pub warning_count: usize,
    pub info_count: usize,
    pub findings: Vec<RiskFinding>,
}

/// Synthesized Conventional Commit draft grounded in Praxis metadata and diff files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitMessageDraft {
    pub commit_type: String,
    pub scope: String,
    pub subject: String,
    pub body: String,
    pub full_message: String,
}

/// Per-repository pre-commit readiness status.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoReadinessSummary {
    pub repo_id: String,
    pub repo_name: String,
    pub total_files: usize,
    pub staged_files: usize,
    pub unstaged_files: usize,
    pub unreviewed_files: usize,
    pub suggested_commit_message: String,
}

/// Comprehensive pre-commit sign-off readiness report across all repos of a requirement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitReadinessReport {
    pub workspace_id: String,
    pub req_id: String,
    pub ready_to_commit: bool,
    pub blockers: Vec<String>,
    pub warnings: Vec<String>,
    pub repos: Vec<RepoReadinessSummary>,
    pub suggested_commit_message: String,
}

/// Run deterministic static risk checks over every changed file in a `TaskReviewBundle`.
pub fn run_static_risk_audit(bundle: &TaskReviewBundle) -> RiskAuditReport {
    let mut findings = Vec::new();
    let mut backend_contract_files: Vec<String> = Vec::new();
    let mut frontend_touched = false;
    let mut touched_repos: HashSet<&str> = HashSet::new();

    // 0. Praxis forbidden_paths guardrails.
    for (repo_id, rel_path) in &bundle.forbidden_hits {
        findings.push(RiskFinding {
            level: RiskLevel::Critical,
            rule_id: "praxis_forbidden_path".to_string(),
            repo_id: repo_id.clone(),
            file_path: rel_path.clone(),
            line: 1,
            title: "触碰 Praxis 禁止修改路径".to_string(),
            detail: "该文件命中 Praxis 工作树绑定的 forbidden_paths 红线，提交前必须核实或还原。".to_string(),
        });
    }

    for group in &bundle.groups {
        for file in &group.files {
            touched_repos.insert(file.repo_id.as_str());
            let lower = file.rel_path.to_lowercase();
            if lower.ends_with(".vue")
                || lower.ends_with(".ts")
                || lower.ends_with(".tsx")
                || lower.ends_with(".nvue")
            {
                frontend_touched = true;
            }
            if lower.contains("controller.java")
                || lower.ends_with("vo.java")
                || lower.ends_with("dto.java")
                || lower.ends_with("param.java")
            {
                if let Some(name) = file.rel_path.rsplit('/').next() {
                    backend_contract_files.push(name.to_string());
                }
            }

            audit_single_file(file, &mut findings);
        }
    }

    // Cross-repo contract drift hint with concrete filenames.
    if !backend_contract_files.is_empty() && !frontend_touched && touched_repos.len() == 1 {
        let preview = backend_contract_files
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("、");
        findings.push(RiskFinding {
            level: RiskLevel::Info,
            rule_id: "cross_repo_contract_hint".to_string(),
            repo_id: "workspace".to_string(),
            file_path: String::new(),
            line: 0,
            title: "后端接口/DTO 变更但未见前端或终端仓改动".to_string(),
            detail: format!(
                "本需求修改了 {preview}，请核对管理端 Web / PDA / PAD 是否需要同步适配接口字段。"
            ),
        });
    }

    findings.sort_by(|a, b| {
        a.level
            .cmp(&b.level)
            .then_with(|| a.repo_id.cmp(&b.repo_id))
            .then_with(|| a.file_path.cmp(&b.file_path))
            .then_with(|| a.line.cmp(&b.line))
    });

    let critical_count = findings
        .iter()
        .filter(|f| f.level == RiskLevel::Critical)
        .count();
    let warning_count = findings
        .iter()
        .filter(|f| f.level == RiskLevel::Warning)
        .count();
    let info_count = findings
        .iter()
        .filter(|f| f.level == RiskLevel::Info)
        .count();

    RiskAuditReport {
        workspace_id: bundle.workspace_id.clone(),
        req_id: bundle.req_id.clone(),
        critical_count,
        warning_count,
        info_count,
        findings,
    }
}

fn audit_single_file(file: &ReviewFileItem, out: &mut Vec<RiskFinding>) {
    let lower = file.rel_path.to_lowercase();
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    let is_test = lower.contains("/test/")
        || lower.ends_with("test.java")
        || lower.ends_with(".spec.ts")
        || lower.ends_with(".test.ts");
    let is_sql = lower.ends_with(".sql") || lower.contains("db/migration");
    let is_frontend = lower.ends_with(".vue")
        || lower.ends_with(".nvue")
        || lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".js");

    // Sensitive production config / env file leaked into diff.
    if file_name.starts_with(".env")
        || file_name.contains("application-prod")
        || file_name.ends_with(".pem")
        || file_name.ends_with(".key")
    {
        out.push(RiskFinding {
            level: RiskLevel::Critical,
            rule_id: "sensitive_env_or_prod_config".to_string(),
            repo_id: file.repo_id.clone(),
            file_path: file.rel_path.clone(),
            line: 1,
            title: "疑似环境/生产敏感配置进入改动集".to_string(),
            detail: "请核实该文件是否应加入 local_files 过滤或 .gitignore，避免误提交生产密钥或本机配置。".to_string(),
        });
    }

    // Large file churn alert.
    if !is_test && file.insertions + file.deletions >= 400 {
        out.push(RiskFinding {
            level: RiskLevel::Info,
            rule_id: "large_file_churn".to_string(),
            repo_id: file.repo_id.clone(),
            file_path: file.rel_path.clone(),
            line: 1,
            title: format!("大体积改动 (+{} / -{})", file.insertions, file.deletions),
            detail: "单文件变动超过 400 行，建议结合符号大纲与结构化对比重点分段审阅。".to_string(),
        });
    }

    let mut cur_line = 0usize;
    let mut seen_rules_in_file: HashSet<String> = HashSet::new();
    let mut sql_created_table_line: Option<usize> = None;
    let mut sql_mentions_tenant_id = false;
    let mut fe_interval_line: Option<usize> = None;
    let mut fe_clears_interval = false;

    for raw_line in file.unified_diff.lines() {
        if raw_line.starts_with("@@ ") {
            if let Some(plus) = raw_line.split('+').nth(1) {
                let digits: String = plus.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(n) = digits.parse::<usize>() {
                    cur_line = n;
                }
            }
            continue;
        }
        if raw_line.starts_with("+++")
            || raw_line.starts_with("---")
            || raw_line.starts_with("diff ")
        {
            continue;
        }
        if let Some(added) = raw_line.strip_prefix('+') {
            let trimmed = added.trim();
            let upper = trimmed.to_uppercase();

            // 1. Destructive / non-idempotent PostgreSQL Flyway SQL DDL / DML.
            if is_sql {
                if upper.contains("TENANT_ID") {
                    sql_mentions_tenant_id = true;
                }
                if (upper.contains("DROP TABLE")
                    || upper.contains("DROP COLUMN")
                    || upper.contains("TRUNCATE "))
                    && seen_rules_in_file.insert("destructive_sql".to_string())
                {
                    out.push(RiskFinding {
                        level: RiskLevel::Critical,
                        rule_id: "destructive_sql".to_string(),
                        repo_id: file.repo_id.clone(),
                        file_path: file.rel_path.clone(),
                        line: cur_line.max(1),
                        title: "破坏性 SQL（DROP / TRUNCATE）".to_string(),
                        detail: format!(
                            "新增行：`{}`，请核实生产数据备份与向下兼容性。",
                            truncate_line(trimmed, 90)
                        ),
                    });
                }
                if upper.contains("DELETE FROM")
                    && !upper.contains("WHERE")
                    && seen_rules_in_file.insert("unbounded_delete".to_string())
                {
                    out.push(RiskFinding {
                        level: RiskLevel::Critical,
                        rule_id: "unbounded_delete".to_string(),
                        repo_id: file.repo_id.clone(),
                        file_path: file.rel_path.clone(),
                        line: cur_line.max(1),
                        title: "疑似无 WHERE 条件 DELETE".to_string(),
                        detail: format!("新增行：`{}`", truncate_line(trimmed, 90)),
                    });
                }
                if upper.contains("CREATE TABLE") && !upper.contains("TEMP TABLE") {
                    if sql_created_table_line.is_none() {
                        sql_created_table_line = Some(cur_line.max(1));
                    }
                    if !upper.contains("IF NOT EXISTS")
                        && seen_rules_in_file.insert("sql_non_idempotent_table".to_string())
                    {
                        out.push(RiskFinding {
                            level: RiskLevel::Warning,
                            rule_id: "sql_non_idempotent_table".to_string(),
                            repo_id: file.repo_id.clone(),
                            file_path: file.rel_path.clone(),
                            line: cur_line.max(1),
                            title: "Flyway DDL 缺少 IF NOT EXISTS 幂等保护".to_string(),
                            detail: format!(
                                "建议改为 `CREATE TABLE IF NOT EXISTS`：`{}`",
                                truncate_line(trimmed, 90)
                            ),
                        });
                    }
                }
                if (upper.contains("CREATE INDEX") || upper.contains("CREATE UNIQUE INDEX"))
                    && !upper.contains("IF NOT EXISTS")
                    && seen_rules_in_file.insert("sql_non_idempotent_index".to_string())
                {
                    out.push(RiskFinding {
                        level: RiskLevel::Warning,
                        rule_id: "sql_non_idempotent_index".to_string(),
                        repo_id: file.repo_id.clone(),
                        file_path: file.rel_path.clone(),
                        line: cur_line.max(1),
                        title: "新建索引缺少 IF NOT EXISTS 幂等保护".to_string(),
                        detail: format!("新增行：`{}`", truncate_line(trimmed, 90)),
                    });
                }
                if upper.contains("ADD COLUMN")
                    && upper.contains("NOT NULL")
                    && !upper.contains("DEFAULT")
                    && seen_rules_in_file.insert("sql_not_null_no_default".to_string())
                {
                    out.push(RiskFinding {
                        level: RiskLevel::Warning,
                        rule_id: "sql_not_null_no_default".to_string(),
                        repo_id: file.repo_id.clone(),
                        file_path: file.rel_path.clone(),
                        line: cur_line.max(1),
                        title: "新增 NOT NULL 字段未设置 DEFAULT 默认值".to_string(),
                        detail: "对存量非空表执行会直接报错，请补齐 DEFAULT 或改为可空后回填。".to_string(),
                    });
                }
            }

            // 2. Java @Transactional missing rollbackFor.
            if lower.ends_with(".java")
                && !is_test
                && trimmed.contains("@Transactional")
                && !trimmed.contains("rollbackFor")
                && seen_rules_in_file.insert("tx_missing_rollback".to_string())
            {
                out.push(RiskFinding {
                    level: RiskLevel::Warning,
                    rule_id: "tx_missing_rollback".to_string(),
                    repo_id: file.repo_id.clone(),
                    file_path: file.rel_path.clone(),
                    line: cur_line.max(1),
                    title: "@Transactional 未显式指定 rollbackFor".to_string(),
                    detail: "Spring 默认仅对 RuntimeException 回滚，建议显式补齐 `rollbackFor = Exception.class`。".to_string(),
                });
            }

            // 3. Database / distributed lock / blocking sleep attention.
            if !is_test
                && (upper.contains("FOR UPDATE")
                    || upper.contains("FOR SHARE")
                    || upper.contains("LOCK TABLE")
                    || trimmed.contains("tryLock(")
                    || trimmed.contains("RLock")
                    || trimmed.contains("Thread.sleep("))
                && seen_rules_in_file.insert("lock_usage".to_string())
            {
                out.push(RiskFinding {
                    level: RiskLevel::Warning,
                    rule_id: "lock_usage".to_string(),
                    repo_id: file.repo_id.clone(),
                    file_path: file.rel_path.clone(),
                    line: cur_line.max(1),
                    title: "新增行锁 / 分布式锁 / 阻塞等待逻辑".to_string(),
                    detail: format!(
                        "命中：`{}`，请复核加锁顺序、超时控制与事务提交后的释放边界，防止级联锁超时。",
                        truncate_line(trimmed, 90)
                    ),
                });
            }

            // 4. Debug leftovers in non-test code.
            if !is_test
                && (trimmed.contains("System.out.println")
                    || trimmed.contains("console.log(")
                    || trimmed == "debugger;"
                    || trimmed.contains(".printStackTrace()"))
                && seen_rules_in_file.insert("debug_leftover".to_string())
            {
                out.push(RiskFinding {
                    level: RiskLevel::Warning,
                    rule_id: "debug_leftover".to_string(),
                    repo_id: file.repo_id.clone(),
                    file_path: file.rel_path.clone(),
                    line: cur_line.max(1),
                    title: "疑似调试打印残留".to_string(),
                    detail: format!(
                        "新增行：`{}`，提交前请清理或改用规范日志。",
                        truncate_line(trimmed, 90)
                    ),
                });
            }

            // 5. AI stub / placeholder / disabled test markers.
            if !is_test
                && (trimmed.contains("TODO")
                    || trimmed.contains("FIXME")
                    || trimmed.contains("假数据")
                    || trimmed.contains("占位实现")
                    || trimmed.contains("@Disabled")
                    || trimmed.contains("@Ignore"))
                && seen_rules_in_file.insert("ai_stub_leftover".to_string())
            {
                out.push(RiskFinding {
                    level: RiskLevel::Warning,
                    rule_id: "ai_stub_leftover".to_string(),
                    repo_id: file.repo_id.clone(),
                    file_path: file.rel_path.clone(),
                    line: cur_line.max(1),
                    title: "疑似 AI 占位符或未完成标记（TODO / FIXME / 假数据）".to_string(),
                    detail: format!("新增行：`{}`，请核实是否遗漏真实业务逻辑。", truncate_line(trimmed, 90)),
                });
            }

            // 6. Frontend / UniApp PAD & PDA long-running screen hazards.
            if is_frontend && !is_test {
                if trimmed.contains("v-html=")
                    && seen_rules_in_file.insert("frontend_v_html".to_string())
                {
                    out.push(RiskFinding {
                        level: RiskLevel::Warning,
                        rule_id: "frontend_v_html".to_string(),
                        repo_id: file.repo_id.clone(),
                        file_path: file.rel_path.clone(),
                        line: cur_line.max(1),
                        title: "前端使用 v-html 存在 XSS 风险".to_string(),
                        detail: format!("新增行：`{}`，请确认内容已清洗或改用纯文本插值。", truncate_line(trimmed, 90)),
                    });
                }
                if trimmed.contains("setInterval(") && fe_interval_line.is_none() {
                    fe_interval_line = Some(cur_line.max(1));
                }
                if trimmed.contains("clearInterval(") {
                    fe_clears_interval = true;
                }
            }

            // 7. Hardcoded localhost.
            if !is_test
                && (trimmed.contains("http://127.0.0.1:")
                    || trimmed.contains("http://localhost:"))
                && seen_rules_in_file.insert("hardcoded_localhost".to_string())
            {
                out.push(RiskFinding {
                    level: RiskLevel::Warning,
                    rule_id: "hardcoded_localhost".to_string(),
                    repo_id: file.repo_id.clone(),
                    file_path: file.rel_path.clone(),
                    line: cur_line.max(1),
                    title: "硬编码本机地址 localhost/127.0.0.1".to_string(),
                    detail: format!(
                        "新增行：`{}`，请确认是否应移入环境配置。",
                        truncate_line(trimmed, 90)
                    ),
                });
            }

            cur_line += 1;
        } else if !raw_line.starts_with('-') {
            cur_line += 1;
        }
    }

    if let Some(tbl_line) = sql_created_table_line {
        if !sql_mentions_tenant_id {
            out.push(RiskFinding {
                level: RiskLevel::Warning,
                rule_id: "sql_missing_tenant_id".to_string(),
                repo_id: file.repo_id.clone(),
                file_path: file.rel_path.clone(),
                line: tbl_line,
                title: "新建业务表未见 tenant_id 多租户隔离字段".to_string(),
                detail: "IFC MOM 业务表默认需遵循多租户隔离规范，如属全局基础表可忽略此提示。".to_string(),
            });
        }
    }

    if let Some(iv_line) = fe_interval_line {
        if !fe_clears_interval {
            out.push(RiskFinding {
                level: RiskLevel::Warning,
                rule_id: "frontend_uncleared_interval".to_string(),
                repo_id: file.repo_id.clone(),
                file_path: file.rel_path.clone(),
                line: iv_line,
                title: "新增 setInterval 未见配套 clearInterval".to_string(),
                detail: "工位平板 / PDA / 大屏页面长时间常驻，请在 onUnmounted / onUnload 释放定时器。".to_string(),
            });
        }
    }
}

fn truncate_line(s: &str, max_chars: usize) -> String {
    let taken: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        format!("{taken}…")
    } else {
        taken
    }
}

/// Synthesize a Conventional Commit message draft from Praxis context and changed files.
pub fn generate_commit_message_draft(
    bundle: &TaskReviewBundle,
    repo_id: Option<&str>,
) -> CommitMessageDraft {
    let files: Vec<&ReviewFileItem> = bundle
        .groups
        .iter()
        .flat_map(|g| g.files.iter())
        .filter(|f| repo_id.map(|r| f.repo_id == r).unwrap_or(true))
        .collect();

    let combined_text = format!(
        "{} {}",
        bundle.title,
        bundle
            .praxis
            .as_ref()
            .map(|p| p.original_request.as_str())
            .unwrap_or("")
    );
    let lower_combined = combined_text.to_lowercase();

    let all_docs = !files.is_empty()
        && files
            .iter()
            .all(|f| f.rel_path.ends_with(".md") || f.repo_id == "docs");
    let commit_type = if all_docs {
        "docs"
    } else if combined_text.contains("修复")
        || combined_text.contains("报错")
        || combined_text.contains("异常")
        || combined_text.contains("超时")
        || combined_text.contains("排查")
        || combined_text.contains("调查")
        || combined_text.contains("拦截")
        || lower_combined.contains("fix")
        || lower_combined.contains("bug")
    {
        "fix"
    } else if combined_text.contains("重构")
        || combined_text.contains("优化")
        || combined_text.contains("治理")
        || lower_combined.contains("refactor")
    {
        "refactor"
    } else {
        "feat"
    }
    .to_string();

    let scope = bundle
        .praxis
        .as_ref()
        .and_then(|p| p.domains.first().cloned())
        .or_else(|| repo_id.map(str::to_string))
        .or_else(|| files.first().map(|f| f.repo_id.clone()))
        .unwrap_or_else(|| "mom".to_string());

    let short_title = if bundle.title.trim().is_empty() {
        bundle.req_id.clone()
    } else {
        truncate_line(bundle.title.trim(), 48)
    };
    let subject = if !bundle.req_id.is_empty() && bundle.req_id != short_title {
        format!("{commit_type}({scope}): {short_title} [{}]", bundle.req_id)
    } else {
        format!("{commit_type}({scope}): {short_title}")
    };

    let mut body_lines: Vec<String> = Vec::new();
    let mut by_repo: BTreeMap<&str, Vec<&ReviewFileItem>> = BTreeMap::new();
    for f in &files {
        by_repo.entry(f.repo_id.as_str()).or_default().push(*f);
    }
    for (rid, list) in &by_repo {
        let ins: usize = list.iter().map(|f| f.insertions).sum();
        let del: usize = list.iter().map(|f| f.deletions).sum();
        let sample: Vec<&str> = list
            .iter()
            .take(3)
            .map(|f| f.rel_path.rsplit('/').next().unwrap_or(&f.rel_path))
            .collect();
        let suffix = if list.len() > 3 {
            format!(" 等 {} 个文件", list.len())
        } else {
            String::new()
        };
        body_lines.push(format!(
            "- [{rid}] 改动 {} 个文件 (+{ins}/-{del})：{sample}{suffix}",
            list.len(),
            sample = sample.join("、")
        ));
    }
    if let Some(ref praxis) = bundle.praxis {
        if let Some(step) = praxis.plan_steps.first() {
            body_lines.push(format!("- 需求计划：{}", truncate_line(step, 80)));
        }
    }

    let body = body_lines.join("\n");
    let full_message = if body.is_empty() {
        subject.clone()
    } else {
        format!("{subject}\n\n{body}")
    };

    CommitMessageDraft {
        commit_type,
        scope,
        subject,
        body,
        full_message,
    }
}

/// Format a commit message according to a user-configured template supporting
/// `{type}`, `{scope}`, `{title}`, `{req_id}`, `{repo}`, and `{files_summary}` placeholders.
pub fn format_commit_message_with_template(
    template: &str,
    commit_type: &str,
    scope: &str,
    title: &str,
    req_id: &str,
    repo_id: &str,
    files_summary: &str,
) -> String {
    let tpl = if template.trim().is_empty() {
        "{type}({scope}): {title} [{req_id}]"
    } else {
        template
    };
    let mut rendered = tpl
        .replace("\\n", "\n")
        .replace("{type}", commit_type.trim())
        .replace("{scope}", scope.trim())
        .replace("{title}", title.trim())
        .replace("{req_id}", req_id.trim())
        .replace("{repo}", repo_id.trim())
        .replace("{files_summary}", files_summary.trim());

    // Clean empty brackets/parens when req_id or scope is omitted.
    rendered = rendered
        .replace(" ()", "")
        .replace("()", "")
        .replace(" []", "")
        .replace("[] ", "")
        .replace("[]", "");

    // Collapse trailing whitespace per line and excessive trailing blank lines.
    rendered
        .lines()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// Synthesize a commit message draft honoring the user's configured format template & optional type override.
pub fn generate_commit_message_with_template(
    bundle: &TaskReviewBundle,
    repo_id: Option<&str>,
    template: &str,
    type_override: Option<&str>,
) -> CommitMessageDraft {
    let base = generate_commit_message_draft(bundle, repo_id);
    let commit_type = type_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(base.commit_type);
    let title = if bundle.title.trim().is_empty() {
        bundle.req_id.as_str()
    } else {
        bundle.title.trim()
    };
    let repo_label = repo_id.unwrap_or("workspace");
    let full_message = format_commit_message_with_template(
        template,
        &commit_type,
        &base.scope,
        title,
        &bundle.req_id,
        repo_label,
        &base.body,
    );
    let subject = full_message
        .lines()
        .next()
        .unwrap_or(&base.subject)
        .to_string();
    let body = full_message
        .lines()
        .skip(1)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    CommitMessageDraft {
        commit_type,
        scope: base.scope,
        subject,
        body,
        full_message,
    }
}

/// Evaluate whether a cross-repo requirement bundle is ready for manual human commit.
pub fn evaluate_commit_readiness(
    bundle: &TaskReviewBundle,
    annotations: &[ReviewAnnotation],
    audit: &RiskAuditReport,
) -> CommitReadinessReport {
    let mut blockers: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    if bundle.total_files == 0 {
        blockers.push("当前审阅范围内没有检测到任何文件改动。".to_string());
    }

    if audit.critical_count > 0 {
        for f in audit
            .findings
            .iter()
            .filter(|f| f.level == RiskLevel::Critical)
            .take(5)
        {
            blockers.push(format!(
                "[严重风险] {} {}:L{} — {}",
                f.repo_id, f.file_path, f.line, f.title
            ));
        }
    }

    let open_blockers: Vec<&ReviewAnnotation> = annotations
        .iter()
        .filter(|a| a.status == AnnotationStatus::Open && a.severity == AnnotationSeverity::Blocker)
        .collect();
    if !open_blockers.is_empty() {
        blockers.push(format!(
            "仍有 {} 条阻塞级（Blocker）人工批注尚未处理。",
            open_blockers.len()
        ));
    }

    let open_other = annotations
        .iter()
        .filter(|a| a.status == AnnotationStatus::Open && a.severity != AnnotationSeverity::Blocker)
        .count();
    if open_other > 0 {
        warnings.push(format!("仍有 {open_other} 条待处理批注。"));
    }

    let addressed_pending = annotations
        .iter()
        .filter(|a| a.status == AnnotationStatus::Addressed)
        .count();
    if addressed_pending > 0 {
        warnings.push(format!(
            "有 {addressed_pending} 条 AI 已修复批注等待人工复核确认。"
        ));
    }

    if audit.warning_count > 0 {
        warnings.push(format!(
            "静态体检命中 {} 条警告级风险，建议提交前快速确认。",
            audit.warning_count
        ));
    }

    let unreviewed_total = bundle.total_files.saturating_sub(bundle.reviewed_files);
    if unreviewed_total > 0 {
        warnings.push(format!(
            "尚有 {unreviewed_total} / {} 个文件未勾选「已审阅」。",
            bundle.total_files
        ));
    }

    if let Some(ref praxis) = bundle.praxis {
        if praxis.manual_acceptance_status.as_deref() == Some("awaiting_manual_acceptance") {
            warnings.push("Praxis 需求当前处于「待人工验收」状态，提交前请核对验收项。".to_string());
        }
    }

    // Per-repo summary + commit drafts.
    let mut repo_map: BTreeMap<String, (String, usize, usize, usize, usize)> = BTreeMap::new();
    for g in &bundle.groups {
        for f in &g.files {
            let entry = repo_map
                .entry(f.repo_id.clone())
                .or_insert_with(|| (f.repo_name.clone(), 0, 0, 0, 0));
            entry.1 += 1;
            if f.staged {
                entry.2 += 1;
            }
            if f.unstaged {
                entry.3 += 1;
            }
            if !f.reviewed {
                entry.4 += 1;
            }
        }
    }

    let mut repos = Vec::with_capacity(repo_map.len());
    let mut total_unstaged = 0usize;
    for (repo_id, (repo_name, total_files, staged_files, unstaged_files, unreviewed_files)) in
        repo_map
    {
        total_unstaged += unstaged_files;
        let draft = generate_commit_message_draft(bundle, Some(&repo_id));
        repos.push(RepoReadinessSummary {
            repo_id,
            repo_name,
            total_files,
            staged_files,
            unstaged_files,
            unreviewed_files,
            suggested_commit_message: draft.full_message,
        });
    }
    if total_unstaged > 0 {
        warnings.push(format!(
            "共有 {total_unstaged} 个文件处于未暂存状态，人工提交前请先暂存所需改动。"
        ));
    }

    let overall_draft = generate_commit_message_draft(bundle, None);
    CommitReadinessReport {
        workspace_id: bundle.workspace_id.clone(),
        req_id: bundle.req_id.clone(),
        ready_to_commit: blockers.is_empty(),
        blockers,
        warnings,
        repos,
        suggested_commit_message: overall_draft.full_message,
    }
}

/// Read surrounding lines (`line_start - 3 ..= line_end + 3`, 1-based) from disk for an annotation.
pub fn read_annotation_context(
    worktree_path: &Path,
    file_path: &str,
    line_start: usize,
    line_end: usize,
) -> String {
    let Ok(text) = std::fs::read_to_string(worktree_path.join(file_path)) else {
        return String::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return String::new();
    }
    let start = line_start
        .saturating_sub(4)
        .min(lines.len().saturating_sub(1));
    let end = (line_end + 3).min(lines.len());
    let mut out = String::new();
    for (idx, line) in lines[start..end].iter().enumerate() {
        let ln = start + idx + 1;
        let marker = if ln >= line_start && ln <= line_end {
            ">"
        } else {
            " "
        };
        out.push_str(&format!("{marker}{ln:4} | {line}\n"));
    }
    out
}

/// Build a complete, token-efficient Markdown AI Rework & Review Brief combining:
/// - Praxis requirement spec, active constraints, and plan steps (when available),
/// - Open & Addressed inline annotations with live surrounding source lines,
/// - Static pre-review risk findings,
/// - Strict MCP / human-only commit guardrails.
pub fn build_ai_review_brief(
    bundle: &TaskReviewBundle,
    annotations: &[ReviewAnnotation],
    audit: &RiskAuditReport,
    latest_turn_summary: Option<&str>,
) -> String {
    let open: Vec<&ReviewAnnotation> = annotations
        .iter()
        .filter(|a| a.status == AnnotationStatus::Open)
        .collect();
    let addressed: Vec<&ReviewAnnotation> = annotations
        .iter()
        .filter(|a| a.status == AnnotationStatus::Addressed)
        .collect();

    let mut out = format!(
        "# GitSpace AI 审阅交接包（{} / {}）\n\n",
        bundle.workspace_id, bundle.req_id
    );
    out.push_str(&format!(
        "- 变更规模：{} 文件（已审 {}），+{} / -{} 行\n",
        bundle.total_files, bundle.reviewed_files, bundle.total_insertions, bundle.total_deletions
    ));
    if let Some(turn_info) = latest_turn_summary {
        out.push_str(&format!("- 最近轮次：{turn_info}\n"));
    }
    out.push_str(&format!(
        "- 静态风险扫描：{} 严重 / {} 警告 / {} 提示\n",
        audit.critical_count, audit.warning_count, audit.info_count
    ));
    out.push_str(&format!(
        "- 行间批注：{} 待改 / {} 待人工复核\n\n",
        open.len(),
        addressed.len()
    ));

    if let Some(ref praxis) = bundle.praxis {
        out.push_str("## 一、Praxis 需求上下文与约束\n\n");
        out.push_str(&format!(
            "- 需求状态：{}（`{}`）",
            praxis.status_label_zh, praxis.status
        ));
        if let Some(ref acc) = praxis.acceptance_label_zh {
            out.push_str(&format!(" · {acc}"));
        }
        out.push('\n');
        if !praxis.domains.is_empty() {
            out.push_str(&format!("- 涉及域：{}\n", praxis.domains.join("、")));
        }
        if !praxis.original_request.trim().is_empty() {
            out.push_str(&format!(
                "- 原始需求：{}\n",
                truncate_line(praxis.original_request.trim(), 500)
            ));
        }
        if !praxis.active_constraints.is_empty() {
            out.push_str("- 强约束条件：\n");
            for c in &praxis.active_constraints {
                out.push_str(&format!("  - {c}\n"));
            }
        }
        if !praxis.plan_steps.is_empty() {
            out.push_str("- 实施计划：\n");
            for (i, step) in praxis.plan_steps.iter().take(10).enumerate() {
                out.push_str(&format!("  {}. {}\n", i + 1, truncate_line(step, 140)));
            }
        }
        out.push('\n');
    }

    if !open.is_empty() {
        out.push_str("## 二、待处理人工行间批注（请逐条修复）\n\n");
        for (idx, ann) in open.iter().enumerate() {
            out.push_str(&format!(
                "### {}. [{}] `{}` `{}`:L{}-L{} (ID: `{}`)\n**意见**：{}\n\n",
                idx + 1,
                ann.severity.as_str().to_uppercase(),
                ann.repo_id,
                ann.file_path,
                ann.line_start,
                ann.line_end,
                ann.id,
                ann.body
            ));
            let live_ctx = bundle
                .groups
                .iter()
                .flat_map(|g| g.files.iter())
                .find(|f| f.repo_id == ann.repo_id && f.rel_path == ann.file_path)
                .map(|f| {
                    read_annotation_context(
                        Path::new(&f.worktree_path),
                        &f.rel_path,
                        ann.line_start,
                        ann.line_end,
                    )
                })
                .unwrap_or_default();
            let snippet = if !live_ctx.is_empty() {
                live_ctx
            } else {
                ann.code_snippet.clone()
            };
            if !snippet.trim().is_empty() {
                out.push_str("```text\n");
                out.push_str(snippet.trim_end());
                out.push_str("\n```\n\n");
            }
        }
    }

    if !audit.findings.is_empty() {
        out.push_str("## 三、静态风险体检命中项\n\n");
        for f in audit.findings.iter().take(15) {
            out.push_str(&format!(
                "- **[{}]** `{}` `{}`:L{} — {}（{}）\n",
                f.level.badge_zh(),
                f.repo_id,
                f.file_path,
                f.line,
                f.title,
                f.detail
            ));
        }
        out.push('\n');
    }

    out.push_str("## 四、执行协议（务必遵守）\n\n");
    out.push_str("1. **严禁执行 `git commit`、`git push` 或丢弃未暂存改动**（任务提交仅由人工完成）。\n");
    out.push_str("2. 完成本轮修复后，请调用 GitSpace MCP 工具 `turn_complete_rework`，一次完成影子树快照归档并将已修批注标记为 `addressed`。\n");
    out
}
