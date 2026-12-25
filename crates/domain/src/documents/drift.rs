//! 边界安全的工作树需求编号识别，以及范围/分支漂移与零改动闲置工作树检测。
//! 纯函数模块，零文件系统或 Git 子进程调用。

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

/// 常见任务分支前缀，仅在匹配需求编号时剥离。
const BRANCH_PREFIXES: &[&str] = &[
    "task/",
    "feature/",
    "feat/",
    "fix/",
    "hotfix/",
    "chore/",
    "bugfix/",
    "refactor/",
];

/// 剥离分支前缀，保留主体片段（支持多级前缀如 `task/api/REQ-100--1`）。
fn strip_branch_prefix(branch: &str) -> &str {
    let trimmed = branch.trim();
    for prefix in BRANCH_PREFIXES {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest;
        }
    }
    trimmed
}

/// 检查单个主体片段是否匹配指定 `id`（覆盖 `<id>`、`<id>__*`、`<id>--*`、`<id>/*` 及反向 `<slug>__<id>`）。
fn segment_matches_id(raw: &str, id: &str) -> bool {
    let stripped = strip_branch_prefix(raw);
    let check_token = |seg: &str| -> bool {
        if let Some(rest) = seg.strip_prefix(id)
            && (rest.is_empty()
                || rest.starts_with("__")
                || rest.starts_with("--")
                || rest.starts_with('/'))
        {
            return true;
        }
        for part in seg.split("__").filter(|p| !p.is_empty()) {
            if part == id {
                return true;
            }
            if let Some(rest) = part.strip_prefix(id)
                && rest.starts_with("--")
            {
                return true;
            }
        }
        false
    };
    if check_token(stripped) {
        return true;
    }
    if let Some((_, tail)) = stripped.rsplit_once('/') {
        return check_token(tail);
    }
    false
}

/// 判定单个标识是否符合通用需求编号格式（含字母数字、`-`/`_`，至少包含 `-` 与数字）。
fn looks_like_req_id(segment: &str) -> bool {
    segment.len() >= 5
        && segment.len() <= 64
        && segment.is_ascii()
        && segment.contains('-')
        && segment.bytes().any(|b| b.is_ascii_digit())
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// 边界安全地判断分支名或工作树路径是否严格属于指定 `req_id`。
/// 杜绝子串匹配导致的误伤（例如 `REQ-1` 不得命中 `REQ-10`），并兼容 `{id}__{slug}`、`{slug}__{id}` 与默认 `{id}--{round}`。
pub fn matches_requirement_id(req_id: &str, branch: &str, path: &Path) -> bool {
    let id = req_id.trim();
    if id.is_empty() {
        return false;
    }
    if segment_matches_id(branch, id) {
        return true;
    }
    for comp in path.components().rev().take(2) {
        if let Some(name) = comp.as_os_str().to_str()
            && segment_matches_id(name, id)
        {
            return true;
        }
    }
    false
}

/// 从工作树分支名或末两级目录名提取 `(需求编号, 可读简称)`；统一供桌面端与 MCP 复用。
/// 优先匹配 `__`（`{id}__{slug}` 或 `{slug}__{id}`），其次兼容默认受管模板 `--`（`{id}--{round}`）。
pub fn extract_requirement_from_worktree(branch: &str, path: &Path) -> Option<(String, String)> {
    let parse_token = |token: &str| -> Option<(String, String)> {
        if token.contains("__") {
            let mut parts = token.split("__").filter(|p| !p.is_empty());
            let first = parts.next()?;
            let second = parts.next()?;
            if looks_like_req_id(first) {
                return Some((first.to_owned(), second.to_owned()));
            }
            if looks_like_req_id(second) {
                return Some((second.to_owned(), first.to_owned()));
            }
        }
        if let Some((first, second)) = token.split_once("--")
            && looks_like_req_id(first)
            && !second.is_empty()
        {
            return Some((first.to_owned(), first.to_owned()));
        }
        None
    };

    let parse_segment = |raw: &str| -> Option<(String, String)> {
        let stripped = strip_branch_prefix(raw);
        if let Some(hit) = parse_token(stripped) {
            return Some(hit);
        }
        if let Some((_, tail)) = stripped.rsplit_once('/') {
            return parse_token(tail);
        }
        None
    };

    if !branch.trim().is_empty()
        && let Some(hit) = parse_segment(branch)
    {
        return Some(hit);
    }
    for comp in path.components().rev().take(2) {
        if let Some(name) = comp.as_os_str().to_str()
            && let Some(hit) = parse_segment(name)
        {
            return Some(hit);
        }
    }
    None
}

/// 漂移/闲置预警严重度。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftSeverity {
    /// 仅提示信息。
    Info,
    /// 需要关注与收尾确认。
    Warn,
    /// 阻断交付或受管流转。
    Block,
}

impl DriftSeverity {
    /// 面向用户的中文级别标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "提示",
            Self::Warn => "注意",
            Self::Block => "阻断",
        }
    }
}

/// 漂移/闲置异常分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftKind {
    /// 工作树无任何提交、无脏改动且无未跟踪文件，建议安全清理。
    IdleUnmodifiedWorktree,
    /// 需求已完成但仍挂载未确认保留的工作树。
    CompletedWithLingeringTree,
    /// 活跃工作树所在仓库不在已确认分工清单内。
    ScopeRepoDrift,
    /// 实际分支与受管绑定预期分支不一致或游离。
    BranchMismatch,
    /// 存在尚未归类分轨的外部提交。
    UnreconciledExternalCommits,
    /// 文档 Frontmatter 声明与独立决策收据不符。
    ReceiptMismatch,
    /// 代码、索引或配置变化导致已有验收证据过期。
    EvidenceStale,
    /// `原始需求.md` 在当前需求业务版本记录后有新增追加。
    OriginalAppendedAfterSpec,
    /// `handoff.md` 记录之后工作树、检查点或需求版本已发生变化。
    HandoffStale,
    /// 需求业务版本在最近一次编码检查点之后发生变更。
    SpecChangedAfterCheckpoint,
}

/// 单条可操作的漂移/闲置预警。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftWarning {
    /// 严重度。
    pub severity: DriftSeverity,
    /// 分类。
    pub kind: DriftKind,
    /// 涉及的仓库相对路径（全局或文档级为 `None`）。
    pub repo: Option<String>,
    /// 简洁问题描述。
    pub message: String,
    /// 建议的人工处理动作。
    pub hint: String,
}

/// 检测漂移所需的工作树只读实况事实。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoWorktreeFact {
    /// 仓库相对路径键。
    pub repo: String,
    /// 实际当前分支名（游离时可为空或标签）。
    pub branch: String,
    /// 受管绑定的预期分支（未受管时为 `None`）。
    pub expected_branch: Option<String>,
    /// 工作树磁盘路径显示串。
    pub path: String,
    /// 是否已纳入本区受管 `Journal`。
    pub is_managed: bool,
    /// 领先基准/上游提交数。
    pub ahead: usize,
    /// 落后基准/上游提交数。
    pub behind: usize,
    /// 已修改/已暂存文件数。
    pub dirty_count: usize,
    /// 未跟踪文件数。
    pub untracked_count: usize,
    /// 尚未归类对账的外部提交数。
    pub unreconciled_commits: usize,
    /// 是否已记录清理或明确保留结果。
    pub has_finish: bool,
}

impl RepoWorktreeFact {
    /// 是否满足「零提交 + 零改动 + 零未跟踪文件」的零改动闲置判定。
    pub fn is_zero_diff(&self) -> bool {
        self.ahead == 0 && self.dirty_count == 0 && self.untracked_count == 0 && !self.has_finish
    }
}

/// 综合需求状态、分工仓库清单与实况工作树集合计算全部漂移预警。
pub fn detect_drift(
    state: &str,
    is_managed: bool,
    is_investigation: bool,
    receipt_approved: bool,
    evidence_stale: bool,
    assigned_repos: &BTreeSet<String>,
    worktrees: &[RepoWorktreeFact],
) -> Vec<DriftWarning> {
    let mut warnings = Vec::new();
    if is_managed && !receipt_approved {
        warnings.push(DriftWarning {
            severity: DriftSeverity::Block,
            kind: DriftKind::ReceiptMismatch,
            repo: None,
            message: "需求声明与独立决策收据不符，已暂停受管流转".into(),
            hint: "请核对 Frontmatter 是否被手工改写，或重新执行立项/交付核验".into(),
        });
    }
    if evidence_stale {
        warnings.push(DriftWarning {
            severity: DriftSeverity::Warn,
            kind: DriftKind::EvidenceStale,
            repo: None,
            message: "代码、索引或需求正文变化导致既有验收证据过期".into(),
            hint: "请在证据中心重新运行自动核验并再次人工确认".into(),
        });
    }
    for wt in worktrees {
        if wt.has_finish {
            continue;
        }
        if let Some(expected) = &wt.expected_branch
            && wt.is_managed
            && wt.branch != *expected
        {
            let actual_label = if wt.branch.trim().is_empty() {
                "游离 HEAD"
            } else {
                wt.branch.as_str()
            };
            warnings.push(DriftWarning {
                severity: DriftSeverity::Block,
                kind: DriftKind::BranchMismatch,
                repo: Some(wt.repo.clone()),
                message: format!(
                    "仓库 {} 工作树分支漂移：实际 {actual_label}，预期 {expected}",
                    wt.repo
                ),
                hint: "请核对工作树现场分支，禁止强行覆盖或自动切换".into(),
            });
        }
        if is_managed
            && (is_investigation || !assigned_repos.is_empty())
            && !assigned_repos.contains(&wt.repo)
        {
            warnings.push(DriftWarning {
                severity: DriftSeverity::Warn,
                kind: DriftKind::ScopeRepoDrift,
                repo: Some(wt.repo.clone()),
                message: format!("发现分工范围外的活跃工作树：{}", wt.repo),
                hint: "若确需改动该仓请补充立项分工；若误建且无改动请安全清理".into(),
            });
        }
        if wt.unreconciled_commits > 0 {
            warnings.push(DriftWarning {
                severity: DriftSeverity::Warn,
                kind: DriftKind::UnreconciledExternalCommits,
                repo: Some(wt.repo.clone()),
                message: format!(
                    "仓库 {} 存在 {} 笔尚未归类的外部提交",
                    wt.repo, wt.unreconciled_commits
                ),
                hint: "请前往「交付与清理」逐笔确认业务、测试或非本轮归属".into(),
            });
        }
        let idle_candidate =
            wt.is_zero_diff() && (is_investigation || state == "done" || !wt.is_managed);
        if idle_candidate {
            warnings.push(DriftWarning {
                severity: DriftSeverity::Warn,
                kind: DriftKind::IdleUnmodifiedWorktree,
                repo: Some(wt.repo.clone()),
                message: format!("仓库 {} 存在零改动闲置工作树（{}）", wt.repo, wt.branch),
                hint: "预览并安全移除该工作树（保留本地分支）以释放磁盘与消除噪音".into(),
            });
        } else if state == "done" {
            warnings.push(DriftWarning {
                severity: DriftSeverity::Info,
                kind: DriftKind::CompletedWithLingeringTree,
                repo: Some(wt.repo.clone()),
                message: format!("需求已完成，仓库 {} 仍保留未确认清理的工作树", wt.repo),
                hint: "确认无需继续联调后，可安全删树保分支或显式标记保留".into(),
            });
        }
    }
    warnings.sort_by_key(|a| std::cmp::Reverse(a.severity));
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundary_safe_match_prevents_prefix_false_positives() {
        let p10 = Path::new("/ws/.worktrees/REQ-20261222-10__foo");
        assert!(matches_requirement_id(
            "REQ-20261222-10",
            "task/REQ-20261222-10__foo",
            p10
        ));
        assert!(!matches_requirement_id(
            "REQ-20261222-1",
            "task/REQ-20261222-10__foo",
            p10
        ));
        assert!(matches_requirement_id(
            "REQ-100",
            "feat/REQ-100--2",
            Path::new("/ws/other")
        ));
        assert!(!matches_requirement_id(
            "REQ-10",
            "feat/REQ-100--2",
            Path::new("/ws/other")
        ));
        assert!(!matches_requirement_id(
            "REQ-10",
            "main",
            Path::new("/ws/REQ-101__bar")
        ));
    }

    #[test]
    fn extract_req_handles_both_orders_and_prefixes() {
        assert_eq!(
            extract_requirement_from_worktree("task/REQ-20261222-011__重构", Path::new("/ws/x")),
            Some(("REQ-20261222-011".into(), "重构".into()))
        );
        assert_eq!(
            extract_requirement_from_worktree("main", Path::new("/ws/标题__REQ-20261222-003")),
            Some(("REQ-20261222-003".into(), "标题".into()))
        );
        assert_eq!(
            extract_requirement_from_worktree("main", Path::new("/ws/normal")),
            None
        );
    }

    #[test]
    fn detect_drift_flags_idle_branch_scope_and_receipt() {
        let assigned = BTreeSet::from(["api".to_owned()]);
        let wts = vec![
            RepoWorktreeFact {
                repo: "api".into(),
                branch: "wrong".into(),
                expected_branch: Some("task/REQ-1--1".into()),
                path: "/ws/.worktree/api".into(),
                is_managed: true,
                ahead: 1,
                ..RepoWorktreeFact::default()
            },
            RepoWorktreeFact {
                repo: "web".into(),
                branch: "task/REQ-1__ui".into(),
                path: "/ws/.worktrees/web".into(),
                is_managed: false,
                ..RepoWorktreeFact::default()
            },
        ];
        let warnings = detect_drift("active", true, false, false, true, &assigned, &wts);
        let kinds: Vec<DriftKind> = warnings.iter().map(|w| w.kind).collect();
        assert!(kinds.contains(&DriftKind::ReceiptMismatch));
        assert!(kinds.contains(&DriftKind::BranchMismatch));
        assert!(kinds.contains(&DriftKind::ScopeRepoDrift));
        assert!(kinds.contains(&DriftKind::IdleUnmodifiedWorktree));
        assert!(kinds.contains(&DriftKind::EvidenceStale));
        assert_eq!(warnings[0].severity, DriftSeverity::Block);
    }

    #[test]
    fn default_double_dash_reversed_slug_and_detached_investigation_drift() {
        assert_eq!(
            extract_requirement_from_worktree(
                "task/REQ-20261222-011--1",
                Path::new("/ws/.worktree/REQ-20261222-011--1/api")
            ),
            Some(("REQ-20261222-011".into(), "REQ-20261222-011".into()))
        );
        assert_eq!(
            extract_requirement_from_worktree(
                "main",
                Path::new("/ws/.worktree/REQ-20261222-011--2/api")
            ),
            Some(("REQ-20261222-011".into(), "REQ-20261222-011".into()))
        );
        assert!(matches_requirement_id(
            "REQ-20261222-003",
            "main",
            Path::new("/ws/标题__REQ-20261222-003")
        ));
        assert!(matches_requirement_id(
            "REQ-100",
            "task/api/REQ-100--1",
            Path::new("/ws/other")
        ));
        assert!(matches_requirement_id(
            "REQ-100",
            "chore/REQ-100__cleanup",
            Path::new("/ws/other")
        ));
        assert!(!matches_requirement_id(
            "REQ-10",
            "main",
            Path::new("/ws/标题__REQ-100")
        ));

        let empty_assigned = BTreeSet::new();
        let wts = vec![RepoWorktreeFact {
            repo: "api".into(),
            branch: String::new(),
            expected_branch: Some("task/REQ-1--1".into()),
            path: "/ws/.worktree/api".into(),
            is_managed: true,
            ahead: 1,
            ..RepoWorktreeFact::default()
        }];
        let warnings = detect_drift("active", true, true, true, false, &empty_assigned, &wts);
        let kinds: Vec<DriftKind> = warnings.iter().map(|w| w.kind).collect();
        assert!(kinds.contains(&DriftKind::BranchMismatch));
        assert!(kinds.contains(&DriftKind::ScopeRepoDrift));
    }
}
