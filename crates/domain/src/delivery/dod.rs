//! 交付门禁（Definition of Done）统一求值器。
//! 严格分离自动核验（编译/测试/CI）与人工验收，并推导当前唯一主动作 CTA。

use crate::documents::{HumanAcceptanceState, MachineVerdict, StageKind};
use serde::{Deserialize, Serialize};

/// 门禁条目状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateStatus {
    /// 门禁已通过。
    Pass,
    /// 门禁阻断后续交付或结案。
    Block,
    /// 非硬阻断提醒（如零改动闲置树、未登记标签等）。
    Warn,
    /// 事实缺失或版本变化导致无法判定。
    Unknown,
    /// 按需求类型或策略不适用。
    NotApplicable,
}

impl GateStatus {
    /// 中文状态标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "已满足",
            Self::Block => "未通过",
            Self::Warn => "提示",
            Self::Unknown => "待核实",
            Self::NotApplicable => "不适用",
        }
    }
}

/// 由门禁清单推导的下一步推荐动作（GUI 唯一主动作 CTA 依据）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "target")]
pub enum SuggestedAction {
    /// 审核 AI/外部提交的立项计划草案。
    ReviewPlanDraft,
    /// 补充或正式立项。
    InitiateProject,
    /// 按需为指定仓库（或首个未建树仓）创建工作树。
    CreateWorktree(Option<String>),
    /// 显式预览并认领既有观测工作树。
    ClaimWorktree(String),
    /// 进入变更审阅。
    ReviewChanges(String),
    /// 各仓就绪后送验。
    SubmitForReview,
    /// 运行或查看指定仓库自动核验。
    RunVerification(String),
    /// 执行人工验收确认。
    RecordHumanAcceptance(String),
    /// 进入双轨提交与多目标交付。
    CommitAndDeliver(String),
    /// 安全清理指定仓库的闲置/残余工作树。
    CleanupWorktree(String),
    /// 只读调查填写结论并结案。
    ConcludeInvestigation,
    /// 对已完成研发需求发起重开预览。
    ReopenRound,
    /// 查看具体阻因列表。
    InspectBlocker,
}

impl SuggestedAction {
    /// 顶部主按钮中文文案。
    pub fn button_label(&self) -> &'static str {
        match self {
            Self::ReviewPlanDraft => "审核计划草案",
            Self::InitiateProject => "补充立项",
            Self::CreateWorktree(_) => "按需建树",
            Self::ClaimWorktree(_) => "认领观测树",
            Self::ReviewChanges(_) => "工作树与审阅",
            Self::SubmitForReview => "验收与交付",
            Self::RunVerification(_) => "运行自动核验",
            Self::RecordHumanAcceptance(_) => "前往人工验收",
            Self::CommitAndDeliver(_) => "交付与清理",
            Self::CleanupWorktree(_) => "清理闲置树",
            Self::ConcludeInvestigation => "填写结论",
            Self::ReopenRound => "预览重开",
            Self::InspectBlocker => "查看阻因",
        }
    }
}

/// 单项交付门禁检查结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoDItem {
    /// 稳定门禁标识。
    pub id: String,
    /// 所属五层语义阶段。
    pub layer: StageKind,
    /// 面向用户的门禁名称。
    pub label: String,
    /// 门禁结果。
    pub status: GateStatus,
    /// 事实依据说明。
    pub detail: String,
    /// 明确的未覆盖范围（若为空则已覆盖）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncovered: Option<String>,
    /// 建议修复或推进动作。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<SuggestedAction>,
}

/// 需求级交付门禁清单及唯一主动作推导结果。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoDChecklist {
    /// 逐项门禁明细。
    pub items: Vec<DoDItem>,
    /// 汇总的未覆盖范围提示（防止“编译通过误当验收通过”）。
    pub uncovered_summary: Vec<String>,
    /// 推荐的唯一主动作。
    pub primary_action: Option<SuggestedAction>,
}

impl DoDChecklist {
    /// 统计阻断项数量。
    pub fn blocker_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.status == GateStatus::Block)
            .count()
    }
}

/// 计算交付门禁清单的纯输入快照。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DoDInput {
    /// 是否存在需求主文档。
    pub has_doc: bool,
    /// 是否已立项。
    pub is_managed: bool,
    /// 是否为只读调查工作流。
    pub is_investigation: bool,
    /// 决策收据是否匹配。
    pub approved: bool,
    /// 是否存在待审立项草案。
    pub has_pending_draft: bool,
    /// 是否已填写调查结案结论。
    pub has_closure: bool,
    /// 当前状态（`new` / `active` / `review` / `done`）。
    pub state: String,
    /// 首个分工仓或关联仓名。
    pub primary_repo: Option<String>,
    /// 分工仓总数。
    pub assigned_repos: usize,
    /// 已受管就绪的仓数。
    pub managed_ready_repos: usize,
    /// 待认领的观测工作树所在仓。
    pub claimable_repo: Option<String>,
    /// 零改动闲置工作树所在仓。
    pub idle_repo: Option<String>,
    /// 未核销审阅批注数。
    pub open_notes: usize,
    /// 是否存在阻断级漂移。
    pub has_block_drift: bool,
    /// 机器核验汇总结果。
    pub machine: MachineVerdict,
    /// 人工验收状态。
    pub human: HumanAcceptanceState,
    /// 生效策略要求的验证方式（`both` / `tests` / `human`）。
    pub validation_policy: String,
    /// 尚未满足的本地/远端必选检查键。
    pub missing_checks: Vec<String>,
    /// 是否完成所有目标交付与清理确认。
    pub delivery_finished: bool,
}

/// 统一求值五层交付门禁（DoD），严格区分自动核验与人工验收。
pub fn evaluate_dod(input: &DoDInput) -> DoDChecklist {
    let mut items = Vec::with_capacity(6);
    let mut uncovered_summary = Vec::new();
    let repo_fallback = input.primary_repo.clone().unwrap_or_else(|| ".".into());

    // L1: Spec
    items.push(if input.has_doc {
        DoDItem {
            id: "spec.documented".into(),
            layer: StageKind::Spec,
            label: "需求规格已建档".into(),
            status: GateStatus::Pass,
            detail: "已绑定唯一需求 ID 与主记录 Markdown".into(),
            uncovered: None,
            action: None,
        }
    } else {
        DoDItem {
            id: "spec.documented".into(),
            layer: StageKind::Spec,
            label: "需求规格已建档".into(),
            status: GateStatus::Block,
            detail: "当前仅从活跃工作树识别到该需求，尚未创建 需求.md".into(),
            uncovered: Some("缺少正式需求文档与分工范围".into()),
            action: Some(SuggestedAction::InitiateProject),
        }
    });

    // L2: Plan
    if input.has_pending_draft {
        items.push(DoDItem {
            id: "plan.confirmed".into(),
            layer: StageKind::Plan,
            label: "立项与计划草案确认".into(),
            status: GateStatus::Block,
            detail: "存在外部 AI/本地立项草案等待人工显式确认（绝不自批）".into(),
            uncovered: Some("未确认的分工与工作流不可自动创建受管任务".into()),
            action: Some(SuggestedAction::ReviewPlanDraft),
        });
    } else if input.is_managed && !input.approved {
        items.push(DoDItem {
            id: "plan.confirmed".into(),
            layer: StageKind::Plan,
            label: "立项与决策收据一致".into(),
            status: GateStatus::Block,
            detail: "主记录声明与独立决策收据不符，请复核原文".into(),
            uncovered: Some("声明与证据不符".into()),
            action: Some(SuggestedAction::InspectBlocker),
        });
    } else if input.is_managed {
        items.push(DoDItem {
            id: "plan.confirmed".into(),
            layer: StageKind::Plan,
            label: "立项与决策收据一致".into(),
            status: GateStatus::Pass,
            detail: if input.is_investigation {
                "已确认只读调查工作流（无需建树）".into()
            } else {
                format!("已确认研发分工（{} 个仓库）", input.assigned_repos)
            },
            uncovered: None,
            action: None,
        });
    } else {
        items.push(DoDItem {
            id: "plan.confirmed".into(),
            layer: StageKind::Plan,
            label: "立项计划（可选）".into(),
            status: GateStatus::Warn,
            detail: "当前为轻量需求模式，未绑定受管收据与多仓门禁".into(),
            uncovered: Some("轻量模式不强制执行受管验证与目标矩阵".into()),
            action: (input.state != "done").then_some(SuggestedAction::InitiateProject),
        });
    }

    // L3: Execution
    if input.is_managed && input.is_investigation {
        items.push(DoDItem {
            id: "execution.worktrees".into(),
            layer: StageKind::Execution,
            label: "工作树准备与审阅".into(),
            status: GateStatus::NotApplicable,
            detail: "只读调查不创建工作树".into(),
            uncovered: None,
            action: None,
        });
        items.push(DoDItem {
            id: "verification.machine".into(),
            layer: StageKind::Verification,
            label: "自动化核验".into(),
            status: GateStatus::NotApplicable,
            detail: "只读调查无需运行测试门禁".into(),
            uncovered: None,
            action: None,
        });
        items.push(if input.has_closure || input.state == "done" {
            DoDItem {
                id: "acceptance.human".into(),
                layer: StageKind::Acceptance,
                label: "调查结论与人工结案".into(),
                status: GateStatus::Pass,
                detail: "已人工确认调查结论、证据与未验证项".into(),
                uncovered: None,
                action: None,
            }
        } else {
            DoDItem {
                id: "acceptance.human".into(),
                layer: StageKind::Acceptance,
                label: "调查结论与人工结案".into(),
                status: GateStatus::Block,
                detail: "需人工填写结论、证据与未验证项后结案".into(),
                uncovered: Some("尚未确认调查结论".into()),
                action: Some(SuggestedAction::ConcludeInvestigation),
            }
        });
    } else {
        if input.has_block_drift {
            items.push(DoDItem {
                id: "execution.worktrees".into(),
                layer: StageKind::Execution,
                label: "工作树绑定与范围一致".into(),
                status: GateStatus::Block,
                detail: "检测到分支/范围漂移或未核销异常".into(),
                uncovered: Some("工作树现场存在阻断漂移".into()),
                action: Some(SuggestedAction::InspectBlocker),
            });
        } else if input.is_managed && input.managed_ready_repos < input.assigned_repos {
            let action = if let Some(ref claim_repo) = input.claimable_repo {
                SuggestedAction::ClaimWorktree(claim_repo.clone())
            } else {
                SuggestedAction::CreateWorktree(input.primary_repo.clone())
            };
            items.push(DoDItem {
                id: "execution.worktrees".into(),
                layer: StageKind::Execution,
                label: "工作树按需就绪".into(),
                status: if input.state == "done" {
                    GateStatus::Pass
                } else {
                    GateStatus::Unknown
                },
                detail: format!(
                    "受管工作树已就绪 {}/{} 仓{}",
                    input.managed_ready_repos,
                    input.assigned_repos,
                    if input.claimable_repo.is_some() {
                        "（检测到待认领观测树）"
                    } else {
                        "（临近落笔再按需建树）"
                    }
                ),
                uncovered: None,
                action: (input.state != "done").then_some(action),
            });
        } else if input.open_notes > 0 {
            items.push(DoDItem {
                id: "execution.worktrees".into(),
                layer: StageKind::Execution,
                label: "审阅批注归零".into(),
                status: GateStatus::Block,
                detail: format!("仍有 {} 条审阅批注待人工复查核销", input.open_notes),
                uncovered: Some(format!("{} 条未核销批注", input.open_notes)),
                action: Some(SuggestedAction::ReviewChanges(repo_fallback.clone())),
            });
        } else {
            items.push(DoDItem {
                id: "execution.worktrees".into(),
                layer: StageKind::Execution,
                label: "工作树与审阅状态".into(),
                status: GateStatus::Pass,
                detail: if input.is_managed {
                    "受管工作树就绪且无未核销批注".into()
                } else {
                    "无阻断漂移（轻量模式）".into()
                },
                uncovered: None,
                action: None,
            });
        }

        // L4: Machine Verification（编译通过/零用例绝不视为 Pass）
        let require_tests = matches!(input.validation_policy.as_str(), "both" | "tests" | "");
        let (mut m_status, m_uncovered): (GateStatus, Option<String>) = match input.machine {
            MachineVerdict::Passed { passed, .. } if passed > 0 => (GateStatus::Pass, None),
            MachineVerdict::Passed { .. } | MachineVerdict::ZeroTests => (
                if require_tests && input.is_managed {
                    GateStatus::Block
                } else {
                    GateStatus::Warn
                },
                Some("测试执行数为零（0 用例），不得作为验收通过依据".into()),
            ),
            MachineVerdict::Failed => (
                GateStatus::Block,
                Some("自动核验失败，需修复并重新运行".into()),
            ),
            MachineVerdict::Stale => (
                GateStatus::Block,
                Some("原自动核验收据已因代码/配置变化而过期".into()),
            ),
            MachineVerdict::BuildOnly => (
                if require_tests && input.is_managed {
                    GateStatus::Block
                } else {
                    GateStatus::Warn
                },
                Some("仅编译通过，未执行有效测试，不可等同验收通过".into()),
            ),
            MachineVerdict::NotRun => {
                if !input.is_managed && input.state == "done" {
                    (GateStatus::NotApplicable, None)
                } else if require_tests && input.is_managed && input.state == "review" {
                    (
                        GateStatus::Block,
                        Some("尚未运行自动核验任务或采用有效收据".into()),
                    )
                } else {
                    (GateStatus::Unknown, Some("未记录本轮自动化测试结果".into()))
                }
            }
        };
        if !input.missing_checks.is_empty() && m_status == GateStatus::Pass {
            m_status = if require_tests && input.is_managed && input.state == "review" {
                GateStatus::Block
            } else {
                GateStatus::Warn
            };
        }
        if let Some(ref u) = m_uncovered {
            uncovered_summary.push(u.clone());
        }
        if !input.missing_checks.is_empty() {
            uncovered_summary.push(format!("待核实必选项：{}", input.missing_checks.join("、")));
        }
        items.push(DoDItem {
            id: "verification.machine".into(),
            layer: StageKind::Verification,
            label: "自动化核验（编译/测试/CI）".into(),
            status: m_status,
            detail: input.machine.label(),
            uncovered: m_uncovered,
            action: (m_status != GateStatus::Pass && input.state != "done")
                .then(|| SuggestedAction::RunVerification(repo_fallback.clone())),
        });

        // L5: Human Acceptance（严禁被机器核验替代）
        let require_human = matches!(input.validation_policy.as_str(), "both" | "human" | "");
        let (h_status, h_detail, h_uncovered): (GateStatus, String, Option<String>) =
            match input.human {
                HumanAcceptanceState::Approved => (
                    GateStatus::Pass,
                    "人工已明确验收通过（独立于自动核验）".into(),
                    None,
                ),
                HumanAcceptanceState::NotRequired => (
                    GateStatus::NotApplicable,
                    "生效策略已显式配置免人工验收".into(),
                    None,
                ),
                HumanAcceptanceState::Rejected => (
                    GateStatus::Block,
                    "人工验收已打回，待返工后重新送验".into(),
                    Some("存在未解决的人工打回意见".into()),
                ),
                HumanAcceptanceState::Pending => {
                    if !input.is_managed && input.state == "done" {
                        (GateStatus::Pass, "轻量需求已手动标为完成".into(), None)
                    } else if require_human && input.is_managed {
                        let msg = "机器核验绿灯不能代替人工验收，请人工核实后签认".to_owned();
                        (
                            if input.state == "review" {
                                GateStatus::Block
                            } else {
                                GateStatus::Unknown
                            },
                            msg,
                            Some("待人工验收签认".into()),
                        )
                    } else {
                        (GateStatus::Unknown, "待确认验收结果".into(), None)
                    }
                }
            };
        if let Some(ref u) = h_uncovered {
            uncovered_summary.push(u.clone());
        }
        items.push(DoDItem {
            id: "acceptance.human".into(),
            layer: StageKind::Acceptance,
            label: "人工验收签认（独立于机器核验）".into(),
            status: h_status,
            detail: h_detail,
            uncovered: h_uncovered,
            action: (!matches!(h_status, GateStatus::Pass | GateStatus::NotApplicable)
                && input.state != "done")
                .then(|| SuggestedAction::RecordHumanAcceptance(repo_fallback.clone())),
        });

        // 零改动闲置树收尾提醒
        if let Some(ref idle_repo) = input.idle_repo {
            items.push(DoDItem {
                id: "delivery.cleanup_idle".into(),
                layer: StageKind::Acceptance,
                label: "无改动闲置工作树收尾".into(),
                status: GateStatus::Warn,
                detail: format!("仓库 {idle_repo} 存在零改动闲置工作树，建议安全清理"),
                uncovered: Some(format!("闲置工作树待确认清理：{idle_repo}")),
                action: Some(SuggestedAction::CleanupWorktree(idle_repo.clone())),
            });
        }
    }

    // 推导唯一推荐主动作
    let primary_action = if !input.has_doc {
        Some(SuggestedAction::InitiateProject)
    } else if input.has_pending_draft {
        Some(SuggestedAction::ReviewPlanDraft)
    } else if input.is_managed && !input.approved {
        Some(SuggestedAction::InspectBlocker)
    } else if input.state == "done" {
        if let Some(ref idle_repo) = input.idle_repo {
            Some(SuggestedAction::CleanupWorktree(idle_repo.clone()))
        } else if input.is_managed && !input.is_investigation {
            Some(SuggestedAction::ReopenRound)
        } else {
            None
        }
    } else if input.is_managed && input.is_investigation {
        Some(SuggestedAction::ConcludeInvestigation)
    } else if input.is_managed {
        let require_tests = matches!(input.validation_policy.as_str(), "both" | "tests" | "");
        let require_human = matches!(input.validation_policy.as_str(), "both" | "human" | "");
        if input.has_block_drift {
            Some(SuggestedAction::InspectBlocker)
        } else if input.open_notes > 0 {
            Some(SuggestedAction::ReviewChanges(repo_fallback))
        } else if input.state == "new" {
            if let Some(ref claim_repo) = input.claimable_repo {
                Some(SuggestedAction::ClaimWorktree(claim_repo.clone()))
            } else {
                Some(SuggestedAction::CreateWorktree(input.primary_repo.clone()))
            }
        } else if input.state == "review" {
            let machine_ok = !require_tests
                || (input.machine.is_test_passed() && input.missing_checks.is_empty());
            let human_ok = !require_human
                || matches!(
                    input.human,
                    HumanAcceptanceState::Approved | HumanAcceptanceState::NotRequired
                );
            if machine_ok && human_ok && !input.delivery_finished {
                Some(SuggestedAction::CommitAndDeliver(repo_fallback))
            } else if !machine_ok {
                Some(SuggestedAction::RunVerification(repo_fallback))
            } else if !human_ok {
                Some(SuggestedAction::RecordHumanAcceptance(repo_fallback))
            } else {
                None
            }
        } else if input.managed_ready_repos < input.assigned_repos {
            if let Some(ref claim_repo) = input.claimable_repo {
                Some(SuggestedAction::ClaimWorktree(claim_repo.clone()))
            } else {
                Some(SuggestedAction::CreateWorktree(input.primary_repo.clone()))
            }
        } else {
            Some(SuggestedAction::SubmitForReview)
        }
    } else {
        Some(SuggestedAction::InitiateProject)
    };

    DoDChecklist {
        items,
        uncovered_summary,
        primary_action,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_only_and_zero_tests_never_pass_dod_or_replace_human_acceptance() {
        for verdict in [MachineVerdict::BuildOnly, MachineVerdict::ZeroTests] {
            let checklist = evaluate_dod(&DoDInput {
                has_doc: true,
                is_managed: true,
                approved: true,
                state: "review".into(),
                primary_repo: Some("api".into()),
                assigned_repos: 1,
                managed_ready_repos: 1,
                machine: verdict,
                human: HumanAcceptanceState::Pending,
                validation_policy: "both".into(),
                ..DoDInput::default()
            });
            let m = checklist
                .items
                .iter()
                .find(|i| i.id == "verification.machine");
            let h = checklist.items.iter().find(|i| i.id == "acceptance.human");
            assert_eq!(m.map(|i| i.status), Some(GateStatus::Block));
            assert_eq!(h.map(|i| i.status), Some(GateStatus::Block));
            assert!(!checklist.uncovered_summary.is_empty());
        }
    }

    #[test]
    fn machine_passed_still_blocks_when_human_acceptance_pending() {
        let checklist = evaluate_dod(&DoDInput {
            has_doc: true,
            is_managed: true,
            approved: true,
            state: "review".into(),
            primary_repo: Some("api".into()),
            assigned_repos: 1,
            managed_ready_repos: 1,
            machine: MachineVerdict::Passed {
                passed: 10,
                skipped: 0,
            },
            human: HumanAcceptanceState::Pending,
            validation_policy: "both".into(),
            ..DoDInput::default()
        });
        let m = checklist
            .items
            .iter()
            .find(|i| i.id == "verification.machine");
        let h = checklist.items.iter().find(|i| i.id == "acceptance.human");
        assert_eq!(m.map(|i| i.status), Some(GateStatus::Pass));
        assert_eq!(h.map(|i| i.status), Some(GateStatus::Block));
        assert_eq!(
            checklist.primary_action,
            Some(SuggestedAction::RecordHumanAcceptance("api".into()))
        );
    }

    #[test]
    fn draft_always_wins_primary_action() {
        let checklist = evaluate_dod(&DoDInput {
            has_doc: true,
            has_pending_draft: true,
            state: "new".into(),
            ..DoDInput::default()
        });
        assert_eq!(
            checklist.primary_action,
            Some(SuggestedAction::ReviewPlanDraft)
        );
    }

    #[test]
    fn dod_enforces_zero_pass_block_drift_open_notes_and_policy() {
        let zero = evaluate_dod(&DoDInput {
            has_doc: true,
            is_managed: true,
            approved: true,
            state: "review".into(),
            primary_repo: Some("api".into()),
            assigned_repos: 1,
            managed_ready_repos: 1,
            machine: MachineVerdict::Passed {
                passed: 0,
                skipped: 2,
            },
            validation_policy: "both".into(),
            ..DoDInput::default()
        });
        let m = zero.items.iter().find(|i| i.id == "verification.machine");
        assert_eq!(m.map(|i| i.status), Some(GateStatus::Block));
        assert_eq!(
            zero.primary_action,
            Some(SuggestedAction::RunVerification("api".into()))
        );

        let human_only = evaluate_dod(&DoDInput {
            has_doc: true,
            is_managed: true,
            approved: true,
            state: "review".into(),
            primary_repo: Some("api".into()),
            assigned_repos: 1,
            managed_ready_repos: 1,
            machine: MachineVerdict::NotRun,
            human: HumanAcceptanceState::Approved,
            validation_policy: "human".into(),
            ..DoDInput::default()
        });
        assert_eq!(
            human_only.primary_action,
            Some(SuggestedAction::CommitAndDeliver("api".into()))
        );

        let not_required = evaluate_dod(&DoDInput {
            has_doc: true,
            is_managed: true,
            approved: true,
            state: "review".into(),
            primary_repo: Some("api".into()),
            assigned_repos: 1,
            managed_ready_repos: 1,
            machine: MachineVerdict::Passed {
                passed: 5,
                skipped: 0,
            },
            human: HumanAcceptanceState::NotRequired,
            validation_policy: "tests".into(),
            ..DoDInput::default()
        });
        let h = not_required
            .items
            .iter()
            .find(|i| i.id == "acceptance.human");
        assert_eq!(h.and_then(|i| i.action.as_ref()), None);
        assert_eq!(
            not_required.primary_action,
            Some(SuggestedAction::CommitAndDeliver("api".into()))
        );

        let drifted = evaluate_dod(&DoDInput {
            has_doc: true,
            is_managed: true,
            approved: true,
            state: "review".into(),
            primary_repo: Some("api".into()),
            assigned_repos: 1,
            managed_ready_repos: 1,
            has_block_drift: true,
            machine: MachineVerdict::Passed {
                passed: 5,
                skipped: 0,
            },
            human: HumanAcceptanceState::Approved,
            ..DoDInput::default()
        });
        assert_eq!(
            drifted.primary_action,
            Some(SuggestedAction::InspectBlocker)
        );

        let with_notes = evaluate_dod(&DoDInput {
            has_doc: true,
            is_managed: true,
            approved: true,
            state: "review".into(),
            primary_repo: Some("api".into()),
            assigned_repos: 1,
            managed_ready_repos: 1,
            open_notes: 2,
            ..DoDInput::default()
        });
        assert_eq!(
            with_notes.primary_action,
            Some(SuggestedAction::ReviewChanges("api".into()))
        );
    }
}
