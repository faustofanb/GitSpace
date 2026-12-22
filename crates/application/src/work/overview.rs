//! 需求与交付统一只读视图模型（DTO），供桌面端与 MCP 共用同一套五层投影、漂移与 DoD 求值规则。
//! 纯逻辑聚合模块，不含任何文件系统、Git 子进程或 GPUI 依赖。

use crate::work::ProposalSource;
use gitspace_domain::{
    delivery::{DoDChecklist, DoDInput, Flow, ResultKind, evaluate_dod},
    documents::{
        DriftSeverity, DriftWarning, GovernanceMode, HumanAcceptanceState, LifecycleInput,
        MachineVerdict, RepoWorktreeFact, StageLedger, Workflow, detect_drift, project_lifecycle,
        requirement_state_label,
    },
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

/// 单个关联工作树的只读实况快照。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeLiveStatus {
    /// 所属仓库相对路径键。
    pub repo: String,
    /// 当前实际分支名。
    pub branch: String,
    /// 受管绑定的预期分支（未纳管时为空）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_branch: Option<String>,
    /// 工作树磁盘绝对路径。
    pub path: String,
    /// 是否已纳入本区受管 `Journal`。
    pub is_managed: bool,
    /// 若为受管绑定且带任务归属，记录所属需求编号。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_req_id: Option<String>,
    /// 是否为外部创建后由人工显式认领的受管绑定。
    pub is_claimed: bool,
    /// 领先基准/上游提交数。
    pub ahead: usize,
    /// 落后基准/上游提交数。
    pub behind: usize,
    /// 已修改或已暂存文件数（不含未跟踪）。
    pub dirty_count: usize,
    /// 未跟踪文件数。
    pub untracked_count: usize,
    /// 最新提交短 OID（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_commit_short: Option<String>,
    /// 最新提交标题（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_commit_subject: Option<String>,
    /// 是否满足零提交、零脏改动、零未跟踪文件且未收尾。
    pub is_idle_zero_diff: bool,
    /// 是否已记录清理或明确保留结果。
    pub has_finish: bool,
    /// 尚未归类的外部提交数。
    pub unreconciled_commits: usize,
    /// 采集该树实况时遇到的只读错误（单树容错，不拖垮整体）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 与需求分支或提交匹配的最近 CI/CD 运行摘要。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CicdLinkSummary {
    /// 运行记录 ID。
    pub run_id: String,
    /// 环境 ID。
    pub env_id: String,
    /// 环境展示名。
    pub env_name: String,
    /// 仓库相对路径。
    pub repo_rel: String,
    /// 参与构建的分支名。
    pub branch: String,
    /// 参与构建的提交 OID。
    pub commit_oid: String,
    /// 目标运行是否全部通过。
    pub passed: bool,
    /// 是否被取消。
    pub cancelled: bool,
    /// 若失败，触发失败的阶段名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_stage: Option<String>,
    /// 启动时间文本。
    pub started_at: String,
}

/// 需求目录三层产物轻摘要（不含大文件内容）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactsSummary {
    /// 是否存在 `原始需求.md`。
    pub has_original: bool,
    /// 是否存在 `handoff.md`。
    pub has_handoff: bool,
    /// `handoff.md` 当前行数。
    pub handoff_lines: usize,
    /// `assets/` 图片附件数量。
    pub asset_count: usize,
    /// 会话子文档与脚本数量。
    pub extra_doc_count: usize,
}

/// 待人工确认的立项/AI 计划草案摘要。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanDraftSummary {
    /// 草稿令牌。
    pub token: Uuid,
    /// 草案来源。
    pub source: ProposalSource,
    /// 目标工作流。
    pub workflow: Workflow,
    /// 提议的分工仓数量。
    pub repo_count: usize,
    /// 计划依据。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rationale: String,
    /// 待核实不确定项。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncertainties: Vec<String>,
}

/// 单条需求的统一投影摘要，供左侧队列、看板、头部进度条与 MCP 输出共用。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequirementSummary {
    /// 需求编号。
    pub id: String,
    /// 需求标题。
    pub title: String,
    /// 原始状态键（`new` / `active` / `review` / `done`）。
    pub state: String,
    /// 面向用户的中文状态标签。
    pub state_label: String,
    /// 当前轮次。
    pub round: u64,
    /// 目录年份（如 `2026`，可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    /// 业务标签列表。
    pub tags: Vec<String>,
    /// 治理模式。
    pub governance: GovernanceMode,
    /// 五层交付进度投影。
    pub ledger: StageLedger,
    /// DoD 门禁检查清单与推荐主动作。
    pub dod: DoDChecklist,
    /// 漂移与闲置预警列表（按严重度降序）。
    pub drift_warnings: Vec<DriftWarning>,
    /// 已立项分工仓列表。
    pub assigned_repos: Vec<String>,
    /// 关联的实况工作树列表。
    pub worktrees: Vec<WorktreeLiveStatus>,
    /// 匹配的最近 CI/CD 记录。
    pub latest_cicd: Vec<CicdLinkSummary>,
    /// 三层产物摘要。
    pub artifacts: ArtifactsSummary,
    /// 待人工确认的立项草案摘要。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_draft: Option<PlanDraftSummary>,
    /// 零改动闲置工作树数量。
    pub idle_worktree_count: usize,
    /// 阻断级漂移预警数量。
    pub block_drift_count: usize,
}

/// 构造 `RequirementSummary` 的不可变输入参数包。
pub struct SummaryInput<'a> {
    /// 需求编号。
    pub id: &'a str,
    /// 需求标题。
    pub title: &'a str,
    /// 是否存在正式 `需求.md`。
    pub has_doc: bool,
    /// 是否已立项。
    pub is_managed: bool,
    /// 是否为只读调查工作流。
    pub is_investigation: bool,
    /// 决策收据是否核验匹配。
    pub approved: bool,
    /// 是否已调查结案。
    pub has_closure: bool,
    /// 原始状态键。
    pub state: &'a str,
    /// 轮次号。
    pub round: u64,
    /// 所属年份。
    pub year: Option<String>,
    /// 业务标签。
    pub tags: &'a [String],
    /// 已立项分工仓相对路径列表。
    pub assigned_repos: &'a [String],
    /// 已受管就绪的分工仓数量（默认取 `worktrees` 内受管数与已完成数）。
    pub managed_ready_repos: usize,
    /// 关联工作树实况列表。
    pub worktrees: &'a [WorktreeLiveStatus],
    /// 匹配的 CI/CD 记录列表。
    pub latest_cicd: &'a [CicdLinkSummary],
    /// 三层产物轻摘要。
    pub artifacts: ArtifactsSummary,
    /// 待审立项草案摘要。
    pub plan_draft: Option<PlanDraftSummary>,
    /// 机器核验汇总结果。
    pub machine: Option<MachineVerdict>,
    /// 人工验收状态。
    pub human: Option<HumanAcceptanceState>,
    /// 生效验证策略（`both` / `tests` / `human`）。
    pub validation_policy: &'a str,
    /// 尚未满足的必选检查项键列表。
    pub missing_checks: &'a [String],
    /// 未核销审阅批注数。
    pub open_notes: usize,
    /// 是否证据已过期。
    pub evidence_stale: bool,
    /// 是否全部目标交付与清理均已完成。
    pub delivery_finished: bool,
}

/// 从交付台账（`Flow`）提取当前送验批次的机器核验结论、人工验收状态与证据过期标记。
/// 严格区分编译/零用例/测试通过/人工签认，且仅采纳当前 `(attempt, input)` 匹配项。
pub fn derive_delivery_signals(
    delivery: Option<&Flow>,
    assigned_repos: &[String],
    validation_policy: &str,
    is_managed: bool,
) -> (Option<MachineVerdict>, Option<HumanAcceptanceState>, bool) {
    let Some(flow) = delivery else {
        let human = (is_managed && validation_policy == "tests")
            .then_some(HumanAcceptanceState::NotRequired);
        return (None, human, false);
    };
    let target_repos: Vec<&str> = if assigned_repos.is_empty() {
        flow.repos.keys().map(String::as_str).collect()
    } else {
        assigned_repos.iter().map(String::as_str).collect()
    };
    if target_repos.is_empty() {
        let human = (is_managed && validation_policy == "tests")
            .then_some(HumanAcceptanceState::NotRequired);
        return (None, human, false);
    }

    let mut any_evidence = false;
    let mut any_stale = false;
    let mut any_failed = false;
    let mut any_zero_tests = false;
    let mut any_built = false;
    let mut passed_total = 0u32;
    let mut repos_with_tests = 0usize;
    let mut repos_with_human = 0usize;

    for repo in &target_repos {
        let Some(ledger) = flow.repos.get(*repo) else {
            continue;
        };
        let Some(attempt) = ledger.attempt else {
            continue;
        };
        let current_ev: Vec<_> = ledger
            .evidence
            .iter()
            .filter(|e| e.attempt == attempt && e.input == ledger.input)
            .collect();
        if current_ev.is_empty() {
            if !ledger.evidence.is_empty() {
                any_stale = true;
            }
            continue;
        }
        any_evidence = true;
        let mut repo_failed = false;
        let mut repo_passed = 0u32;
        let mut repo_zero = false;
        let mut repo_built = false;
        let mut repo_human = false;
        for ev in current_ev {
            match ev.kind {
                ResultKind::Failed => {
                    repo_failed = true;
                    repo_human = false;
                }
                ResultKind::Tests(0) => {
                    repo_passed = 0;
                    repo_zero = true;
                }
                ResultKind::Tests(n) => {
                    repo_passed = n;
                    repo_zero = false;
                }
                ResultKind::Built => {
                    repo_built = true;
                }
                ResultKind::Human => {
                    repo_human = true;
                }
                ResultKind::Skipped => {}
            }
        }
        if repo_failed {
            any_failed = true;
        } else {
            if repo_passed > 0 {
                repos_with_tests += 1;
                passed_total = passed_total.saturating_add(repo_passed);
            } else if repo_zero {
                any_zero_tests = true;
            } else if repo_built {
                any_built = true;
            }
            if repo_human {
                repos_with_human += 1;
            }
        }
    }

    let machine = if any_failed {
        Some(MachineVerdict::Failed)
    } else if any_stale && !any_evidence {
        Some(MachineVerdict::Stale)
    } else if repos_with_tests == target_repos.len() && passed_total > 0 && !any_stale {
        Some(MachineVerdict::Passed {
            passed: passed_total,
            skipped: 0,
        })
    } else if any_zero_tests {
        Some(MachineVerdict::ZeroTests)
    } else if any_built {
        Some(MachineVerdict::BuildOnly)
    } else if any_stale {
        Some(MachineVerdict::Stale)
    } else if any_evidence {
        Some(MachineVerdict::NotRun)
    } else {
        None
    };

    let human = if any_failed {
        Some(HumanAcceptanceState::Rejected)
    } else if repos_with_human == target_repos.len() && !any_stale {
        Some(HumanAcceptanceState::Approved)
    } else if is_managed && validation_policy == "tests" {
        Some(HumanAcceptanceState::NotRequired)
    } else if any_evidence || any_stale {
        Some(HumanAcceptanceState::Pending)
    } else {
        None
    };

    (machine, human, any_stale)
}

/// 统一聚合需求五层投影、漂移预警与 DoD 清单（零 I/O 纯函数）。
pub fn build_requirement_summary(input: &SummaryInput<'_>) -> RequirementSummary {
    let assigned_set: BTreeSet<String> = input.assigned_repos.iter().cloned().collect();
    let facts: Vec<RepoWorktreeFact> = input
        .worktrees
        .iter()
        .map(|wt| RepoWorktreeFact {
            repo: wt.repo.clone(),
            branch: wt.branch.clone(),
            expected_branch: wt.expected_branch.clone(),
            path: wt.path.clone(),
            is_managed: wt.is_managed,
            ahead: wt.ahead,
            behind: wt.behind,
            dirty_count: wt.dirty_count,
            untracked_count: wt.untracked_count,
            unreconciled_commits: wt.unreconciled_commits,
            has_finish: wt.has_finish,
        })
        .collect();

    let drift_warnings = detect_drift(
        input.state,
        input.is_managed,
        input.is_investigation,
        input.approved,
        input.evidence_stale,
        &assigned_set,
        &facts,
    );
    let block_drift_count = drift_warnings
        .iter()
        .filter(|w| w.severity == DriftSeverity::Block)
        .count();
    let idle_worktree_count = input
        .worktrees
        .iter()
        .filter(|wt| wt.is_idle_zero_diff && !wt.has_finish)
        .count();
    let observed_worktrees = input.worktrees.iter().filter(|wt| !wt.is_managed).count();
    let claimable_repo = if input.is_managed && !input.is_investigation {
        input
            .worktrees
            .iter()
            .find(|wt| !wt.is_managed && assigned_set.contains(&wt.repo))
            .map(|wt| wt.repo.clone())
    } else {
        None
    };
    let idle_repo = input
        .worktrees
        .iter()
        .find(|wt| wt.is_idle_zero_diff && !wt.has_finish)
        .map(|wt| wt.repo.clone());
    let primary_repo = input
        .assigned_repos
        .first()
        .cloned()
        .or_else(|| input.worktrees.first().map(|w| w.repo.clone()));
    let has_pending_draft = input.plan_draft.is_some();

    let ledger = project_lifecycle(&LifecycleInput {
        has_doc: input.has_doc,
        is_managed: input.is_managed,
        is_investigation: input.is_investigation,
        approved: input.approved,
        state: input.state.to_owned(),
        has_pending_draft,
        has_closure: input.has_closure,
        assigned_repos: input.assigned_repos.len(),
        managed_ready_repos: input.managed_ready_repos,
        observed_worktrees,
        idle_worktrees: idle_worktree_count,
        has_block_drift: block_drift_count > 0,
        machine: input.machine,
        human: input.human,
    });

    let dod = evaluate_dod(&DoDInput {
        has_doc: input.has_doc,
        is_managed: input.is_managed,
        is_investigation: input.is_investigation,
        approved: input.approved,
        has_pending_draft,
        has_closure: input.has_closure,
        state: input.state.to_owned(),
        primary_repo,
        assigned_repos: input.assigned_repos.len(),
        managed_ready_repos: input.managed_ready_repos,
        claimable_repo,
        idle_repo,
        open_notes: input.open_notes,
        has_block_drift: block_drift_count > 0,
        machine: input.machine.unwrap_or(MachineVerdict::NotRun),
        human: input.human.unwrap_or(HumanAcceptanceState::Pending),
        validation_policy: input.validation_policy.to_owned(),
        missing_checks: input.missing_checks.to_vec(),
        delivery_finished: input.delivery_finished,
    });

    RequirementSummary {
        id: input.id.to_owned(),
        title: input.title.to_owned(),
        state: input.state.to_owned(),
        state_label: requirement_state_label(input.state).to_owned(),
        round: input.round,
        year: input.year.clone(),
        tags: input.tags.to_vec(),
        governance: ledger.governance,
        ledger,
        dod,
        drift_warnings,
        assigned_repos: input.assigned_repos.to_vec(),
        worktrees: input.worktrees.to_vec(),
        latest_cicd: input.latest_cicd.to_vec(),
        artifacts: input.artifacts.clone(),
        plan_draft: input.plan_draft.clone(),
        idle_worktree_count,
        block_drift_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitspace_domain::delivery::SuggestedAction;

    #[test]
    fn summary_combines_draft_claim_and_idle_signals() {
        let assigned = vec!["api".to_owned()];
        let wts = vec![WorktreeLiveStatus {
            repo: "api".into(),
            branch: "task/REQ-20261222-099__demo".into(),
            path: "/ws/.worktrees/REQ-20261222-099__demo".into(),
            is_managed: false,
            is_idle_zero_diff: true,
            ..WorktreeLiveStatus::default()
        }];
        let summary = build_requirement_summary(&SummaryInput {
            id: "REQ-20261222-099",
            title: "示例",
            has_doc: true,
            is_managed: true,
            is_investigation: false,
            approved: true,
            has_closure: false,
            state: "active",
            round: 1,
            year: Some("2026".into()),
            tags: &[],
            assigned_repos: &assigned,
            managed_ready_repos: 0,
            worktrees: &wts,
            latest_cicd: &[],
            artifacts: ArtifactsSummary::default(),
            plan_draft: None,
            machine: Some(MachineVerdict::NotRun),
            human: Some(HumanAcceptanceState::Pending),
            validation_policy: "both",
            missing_checks: &[],
            open_notes: 0,
            evidence_stale: false,
            delivery_finished: false,
        });
        assert_eq!(summary.governance, GovernanceMode::ManagedDelivery);
        assert_eq!(summary.idle_worktree_count, 1);
        assert_eq!(summary.state_label, "进行中");
        assert_eq!(
            summary.dod.primary_action,
            Some(SuggestedAction::ClaimWorktree("api".into()))
        );
    }

    #[test]
    fn derive_delivery_signals_tracks_tests_zero_built_human_failed_and_stale() {
        use gitspace_domain::delivery::{Evidence, Ledger};
        use std::collections::BTreeMap;

        let assigned = vec!["api".to_owned()];
        let att = Uuid::new_v4();
        let make_flow = |input: &str, kinds: Vec<(&str, ResultKind)>| {
            let mut repos = BTreeMap::new();
            let evidence = kinds
                .into_iter()
                .map(|(ev_in, kind)| Evidence {
                    execution: None,
                    input: ev_in.into(),
                    attempt: att,
                    kind,
                    detail: "test".into(),
                })
                .collect();
            repos.insert(
                "api".to_owned(),
                Ledger {
                    input: input.into(),
                    attempt: Some(att),
                    evidence,
                    ..Ledger::default()
                },
            );
            Flow {
                operation: Uuid::new_v4(),
                repos,
                log: vec![],
            }
        };

        let f_pass = make_flow(
            "v1",
            vec![("v1", ResultKind::Tests(3)), ("v1", ResultKind::Human)],
        );
        assert_eq!(
            derive_delivery_signals(Some(&f_pass), &assigned, "both", true),
            (
                Some(MachineVerdict::Passed {
                    passed: 3,
                    skipped: 0
                }),
                Some(HumanAcceptanceState::Approved),
                false,
            )
        );

        let f_zero = make_flow("v1", vec![("v1", ResultKind::Tests(0))]);
        assert_eq!(
            derive_delivery_signals(Some(&f_zero), &assigned, "tests", true),
            (
                Some(MachineVerdict::ZeroTests),
                Some(HumanAcceptanceState::NotRequired),
                false,
            )
        );

        let f_built = make_flow("v1", vec![("v1", ResultKind::Built)]);
        assert_eq!(
            derive_delivery_signals(Some(&f_built), &assigned, "both", true),
            (
                Some(MachineVerdict::BuildOnly),
                Some(HumanAcceptanceState::Pending),
                false,
            )
        );

        let f_fail = make_flow("v1", vec![("v1", ResultKind::Failed)]);
        assert_eq!(
            derive_delivery_signals(Some(&f_fail), &assigned, "both", true),
            (
                Some(MachineVerdict::Failed),
                Some(HumanAcceptanceState::Rejected),
                false,
            )
        );

        let f_zero_reset = make_flow(
            "v1",
            vec![("v1", ResultKind::Tests(3)), ("v1", ResultKind::Tests(0))],
        );
        assert_eq!(
            derive_delivery_signals(Some(&f_zero_reset), &assigned, "both", true),
            (
                Some(MachineVerdict::ZeroTests),
                Some(HumanAcceptanceState::Pending),
                false,
            )
        );

        let f_stale = make_flow("v2", vec![("v1", ResultKind::Tests(4))]);
        assert_eq!(
            derive_delivery_signals(Some(&f_stale), &assigned, "both", true),
            (
                Some(MachineVerdict::Stale),
                Some(HumanAcceptanceState::Pending),
                true,
            )
        );
    }
}
