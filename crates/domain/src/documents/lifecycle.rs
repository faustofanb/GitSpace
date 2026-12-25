//! 需求五层交付语义投影（Spec → Plan → Execution → Verification → Acceptance）。
//! 所有计算为纯函数，仅基于已采集的不可变快照，不含任何 I/O 或界面依赖。

use serde::{Deserialize, Serialize};

/// 统一将原始状态字符串映射为面向用户的中文标签；未知自定义状态保留原值。
pub fn requirement_state_label(raw: &str) -> &str {
    match raw {
        "new" => "新建",
        "draft" => "草案",
        "triage" => "待分诊",
        "active" | "in_progress" => "进行中",
        "review" | "verifying" => "验收中",
        "done" => "已完成",
        "archived" => "已归档",
        other => other,
    }
}

/// 需求的治理模式（与底层 Markdown 文档格式正交）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceMode {
    /// 待分诊：尚未立项且存在待审 AI 草案、收据待核、或仅观测到未建档活跃工作树。
    Triage,
    /// 受管只读调查：显式无需创建工作树，经人工结论结案。
    Investigation,
    /// 受管研发交付：已立项且决策收据有效，执行完整五层交付门禁。
    ManagedDelivery,
    /// 轻量跟踪：兼容非立项 Markdown 需求，显式标注无受管收据。
    Lightweight,
}

impl GovernanceMode {
    /// 桌面端与 MCP 共用的中文标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Triage => "待分诊",
            Self::Investigation => "只读调查",
            Self::ManagedDelivery => "受管研发",
            Self::Lightweight => "轻量跟踪",
        }
    }

    /// 供 MCP 与序列化输出的稳定枚举键。
    pub fn key(self) -> &'static str {
        match self {
            Self::Triage => "triage",
            Self::Investigation => "investigation",
            Self::ManagedDelivery => "managed_delivery",
            Self::Lightweight => "lightweight",
        }
    }
}

/// Kiro / Traycer / Codex 风格的五层交付语义。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageKind {
    /// L1：需求规格（主档、原始需求、附件、标签与关系）。
    Spec,
    /// L2：实施计划（工作流、多仓分工、待审 AI 计划草案）。
    Plan,
    /// L3：隔离工作树执行与审阅（分支、差异、行级批注）。
    Execution,
    /// L4：自动核验（编译/检查/单测收据与 CI/CD 流水线）。
    Verification,
    /// L5：人工验收与多目标交付清理。
    Acceptance,
}

impl StageKind {
    /// 按交付顺序返回五层阶段数组。
    pub const ALL: [Self; 5] = [
        Self::Spec,
        Self::Plan,
        Self::Execution,
        Self::Verification,
        Self::Acceptance,
    ];

    /// 阶段简短中文标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Spec => "规格",
            Self::Plan => "计划",
            Self::Execution => "执行",
            Self::Verification => "自动核验",
            Self::Acceptance => "人工验收",
        }
    }

    /// 返回从 0 开始的阶段索引。
    pub const fn index(self) -> usize {
        match self {
            Self::Spec => 0,
            Self::Plan => 1,
            Self::Execution => 2,
            Self::Verification => 3,
            Self::Acceptance => 4,
        }
    }
}

/// 单个交付阶段的执行态势。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageStatus {
    /// 尚未进入（前置阶段仍在推进）。
    Pending,
    /// 该层条件已满足。
    Done,
    /// 当前正在推进。
    Active,
    /// 等待人工显式确认、审批或验收签认。
    WaitingHuman,
    /// 存在门禁阻因、收据不符或漂移冲突。
    Blocked,
    /// 按工作流或需求类型不适用（例如只读调查跳过执行/自动核验）。
    NotApplicable,
}

impl StageStatus {
    /// 状态简短中文说明。
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "待进入",
            Self::Done => "已完成",
            Self::Active => "进行中",
            Self::WaitingHuman => "待人工确认",
            Self::Blocked => "受阻",
            Self::NotApplicable => "不适用",
        }
    }
}

/// 五层进度条上的单个节点。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageNode {
    /// 阶段类型。
    pub kind: StageKind,
    /// 当前状态。
    pub status: StageStatus,
    /// 单行可读摘要。
    pub summary: String,
}

/// 完整的五层交付投影。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageLedger {
    /// 治理模式。
    pub governance: GovernanceMode,
    /// 依次为 Spec / Plan / Execution / Verification / Acceptance。
    pub stages: [StageNode; 5],
    /// 当前推荐关注的主阶段。
    pub current: StageKind,
}

/// 单个关联仓库的工作树执行态势。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoExecutionState {
    /// 只读调查或无需修改代码，不建工作树。
    NotNeeded,
    /// 已立项研发但尚未按需创建工作树。
    PendingOnDemand,
    /// 受管任务树已就绪并核验绑定。
    ManagedReady,
    /// 外部或 MCP 创建的观测工作树，尚未纳入受管绑定。
    LinkedObserved,
    /// 零提交、零脏文件、零未跟踪文件的闲置工作树，建议安全清理。
    IdleZeroDiff,
    /// 已完成清理并保留本地分支与证据。
    CleanedRetained,
}

impl RepoExecutionState {
    /// 桌面端状态标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::NotNeeded => "无需建树",
            Self::PendingOnDemand => "按需待建",
            Self::ManagedReady => "受管就绪",
            Self::LinkedObserved => "观测树",
            Self::IdleZeroDiff => "零改动闲置",
            Self::CleanedRetained => "已清理保分支",
        }
    }
}

/// 机器自动核验结论（严格与人工验收隔离，编译通过或零用例绝不视为测试通过）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum MachineVerdict {
    /// 尚未执行任何自动核验任务。
    #[default]
    NotRun,
    /// 仅通过编译，未运行有效测试。
    BuildOnly,
    /// 执行了测试命令但用例数为零，不得放行。
    ZeroTests,
    /// 自动核验或关联流水线失败。
    Failed,
    /// 代码、索引或配置已变化，原核验结果已过期。
    Stale,
    /// 有效执行且通过数大于零、失败数为零。
    Passed {
        /// 实际通过的用例数。
        passed: u32,
        /// 跳过的用例数。
        skipped: u32,
    },
}

impl MachineVerdict {
    /// 仅当 `Passed { passed, .. }` 且 `passed > 0` 时返回 `true`。
    pub fn is_test_passed(self) -> bool {
        matches!(self, Self::Passed { passed, .. } if passed > 0)
    }

    /// 面向用户的中文结论标签。
    pub fn label(self) -> String {
        match self {
            Self::NotRun => "未运行".into(),
            Self::BuildOnly => "仅编译（非测试通过）".into(),
            Self::ZeroTests => "零用例（未通过）".into(),
            Self::Failed => "自动核验失败".into(),
            Self::Stale => "证据已过期".into(),
            Self::Passed { passed, skipped } if skipped > 0 => {
                format!("通过 {passed} · 跳过 {skipped}")
            }
            Self::Passed { passed, .. } => format!("通过 {passed}"),
        }
    }
}

/// 人工验收状态（独立于自动核验结果）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HumanAcceptanceState {
    /// 待人工显式核验与签认。
    #[default]
    Pending,
    /// 人工已确认通过。
    Approved,
    /// 人工打回待返工。
    Rejected,
    /// 生效策略明确无需人工签认。
    NotRequired,
}

impl HumanAcceptanceState {
    /// 面向用户的中文状态标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "待人工验收",
            Self::Approved => "人工已通过",
            Self::Rejected => "已打回返工",
            Self::NotRequired => "策略免人工",
        }
    }
}

/// 五层投影函数的不可变输入事实。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LifecycleInput {
    /// 是否存在对应需求主文档（仅工作树聚合时为 `false`）。
    pub has_doc: bool,
    /// 是否已立项（含 `project` 字段）。
    pub is_managed: bool,
    /// 若已立项，是否为只读调查工作流。
    pub is_investigation: bool,
    /// 独立决策收据是否核验通过（受管需求若为 `false` 表示声明与证据不符）。
    pub approved: bool,
    /// 主记录原始状态字符串（`new` / `active` / `review` / `done`）。
    pub state: String,
    /// 是否存在待人工确认的立项/AI 计划草案。
    pub has_pending_draft: bool,
    /// 是否已完成调查结案。
    pub has_closure: bool,
    /// 受管分工仓总数。
    pub assigned_repos: usize,
    /// 已就绪或已清理的受管工作树数。
    pub managed_ready_repos: usize,
    /// 已观测到的未纳管工作树数（含 MCP 轻量树）。
    pub observed_worktrees: usize,
    /// 零改动闲置工作树数。
    pub idle_worktrees: usize,
    /// 是否存在阻断级漂移或收据异常。
    pub has_block_drift: bool,
    /// 机器自动核验汇总结论。
    pub machine: Option<MachineVerdict>,
    /// 人工验收汇总状态。
    pub human: Option<HumanAcceptanceState>,
}

/// 根据事实快照计算需求的治理模式与五层阶段进度。
pub fn project_lifecycle(input: &LifecycleInput) -> StageLedger {
    let governance = if !input.has_doc || (input.has_pending_draft && input.state != "done") {
        GovernanceMode::Triage
    } else if input.is_managed {
        if input.is_investigation {
            GovernanceMode::Investigation
        } else {
            GovernanceMode::ManagedDelivery
        }
    } else if input.state == "new" && !input.has_pending_draft && input.observed_worktrees == 0 {
        GovernanceMode::Triage
    } else {
        GovernanceMode::Lightweight
    };

    let spec = if !input.has_doc {
        StageNode {
            kind: StageKind::Spec,
            status: StageStatus::WaitingHuman,
            summary: "仅观测到活跃工作树，待补建需求.md".into(),
        }
    } else {
        StageNode {
            kind: StageKind::Spec,
            status: StageStatus::Done,
            summary: "需求规格已建档".into(),
        }
    };

    let plan = if input.has_pending_draft {
        StageNode {
            kind: StageKind::Plan,
            status: StageStatus::WaitingHuman,
            summary: "存在待人工确认的立项/AI 计划草案".into(),
        }
    } else if input.is_managed && !input.approved {
        StageNode {
            kind: StageKind::Plan,
            status: StageStatus::Blocked,
            summary: "声明与独立立项收据不符".into(),
        }
    } else if input.is_managed {
        StageNode {
            kind: StageKind::Plan,
            status: StageStatus::Done,
            summary: if input.is_investigation {
                "已立项（只读调查 · 无需建树）".into()
            } else {
                format!("已立项 · {} 个分工仓", input.assigned_repos)
            },
        }
    } else if input.state == "done" {
        StageNode {
            kind: StageKind::Plan,
            status: StageStatus::NotApplicable,
            summary: "轻量需求已完结".into(),
        }
    } else {
        StageNode {
            kind: StageKind::Plan,
            status: StageStatus::WaitingHuman,
            summary: "轻量跟踪中 · 可按需补充立项".into(),
        }
    };

    let execution = if input.is_managed && input.is_investigation {
        StageNode {
            kind: StageKind::Execution,
            status: StageStatus::NotApplicable,
            summary: "只读调查无需建树".into(),
        }
    } else if input.state == "done" {
        if input.idle_worktrees > 0 {
            StageNode {
                kind: StageKind::Execution,
                status: StageStatus::WaitingHuman,
                summary: format!("已结案但仍有 {} 棵闲置树待确认清理", input.idle_worktrees),
            }
        } else {
            StageNode {
                kind: StageKind::Execution,
                status: StageStatus::Done,
                summary: "执行阶段已收尾".into(),
            }
        }
    } else if input.has_block_drift {
        StageNode {
            kind: StageKind::Execution,
            status: StageStatus::Blocked,
            summary: "检测到受阻漂移或收据异常".into(),
        }
    } else if input.is_managed {
        if input.assigned_repos > 0 && input.managed_ready_repos >= input.assigned_repos {
            StageNode {
                kind: StageKind::Execution,
                status: StageStatus::Done,
                summary: format!(
                    "受管工作树就绪 {}/{}",
                    input.managed_ready_repos, input.assigned_repos
                ),
            }
        } else if input.managed_ready_repos > 0 || input.observed_worktrees > 0 {
            StageNode {
                kind: StageKind::Execution,
                status: StageStatus::Active,
                summary: format!(
                    "就绪 {}/{} · 观测树 {}",
                    input.managed_ready_repos, input.assigned_repos, input.observed_worktrees
                ),
            }
        } else {
            StageNode {
                kind: StageKind::Execution,
                status: StageStatus::WaitingHuman,
                summary: "按需创建工作树（先只读调查）".into(),
            }
        }
    } else if input.observed_worktrees > 0 {
        StageNode {
            kind: StageKind::Execution,
            status: StageStatus::Active,
            summary: format!(
                "活跃观测树 {}（闲置 {}）",
                input.observed_worktrees, input.idle_worktrees
            ),
        }
    } else if matches!(input.state.as_str(), "active" | "in_progress" | "review") {
        StageNode {
            kind: StageKind::Execution,
            status: StageStatus::Active,
            summary: "无隔离工作树（轻量推进中）".into(),
        }
    } else {
        StageNode {
            kind: StageKind::Execution,
            status: StageStatus::WaitingHuman,
            summary: "尚未建树".into(),
        }
    };

    let verification = if input.is_managed && input.is_investigation {
        StageNode {
            kind: StageKind::Verification,
            status: StageStatus::NotApplicable,
            summary: "只读调查不运行研发测试门禁".into(),
        }
    } else if let Some(verdict) = input.machine {
        let (status, summary) = match verdict {
            MachineVerdict::Passed { passed, .. } if passed > 0 => {
                (StageStatus::Done, verdict.label())
            }
            MachineVerdict::Passed { .. } => {
                (StageStatus::WaitingHuman, "零用例，未通过验收".into())
            }
            MachineVerdict::Failed => (StageStatus::Blocked, verdict.label()),
            MachineVerdict::Stale => (StageStatus::Blocked, verdict.label()),
            MachineVerdict::BuildOnly | MachineVerdict::ZeroTests => {
                (StageStatus::WaitingHuman, verdict.label())
            }
            MachineVerdict::NotRun if input.state == "review" => {
                (StageStatus::WaitingHuman, "待运行自动核验".into())
            }
            MachineVerdict::NotRun if input.state == "done" => {
                (StageStatus::NotApplicable, "未记录自动核验".into())
            }
            MachineVerdict::NotRun => (StageStatus::Pending, "待进入".into()),
        };
        StageNode {
            kind: StageKind::Verification,
            status,
            summary,
        }
    } else if input.state == "done" {
        StageNode {
            kind: StageKind::Verification,
            status: if input.is_managed {
                StageStatus::Done
            } else {
                StageStatus::NotApplicable
            },
            summary: if input.is_managed {
                "历史轮次已核验".into()
            } else {
                "轻量需求未绑定自动收据".into()
            },
        }
    } else if input.state == "review" {
        StageNode {
            kind: StageKind::Verification,
            status: StageStatus::WaitingHuman,
            summary: "验收中 · 待核对自动核验证据".into(),
        }
    } else {
        StageNode {
            kind: StageKind::Verification,
            status: StageStatus::Pending,
            summary: "待进入".into(),
        }
    };

    let acceptance = if input.is_managed && input.is_investigation {
        if input.has_closure || input.state == "done" {
            StageNode {
                kind: StageKind::Acceptance,
                status: StageStatus::Done,
                summary: "已人工确认调查结案".into(),
            }
        } else {
            StageNode {
                kind: StageKind::Acceptance,
                status: StageStatus::WaitingHuman,
                summary: "待填写结论并人工结案".into(),
            }
        }
    } else if input.state == "done" && (!input.is_managed || input.approved) {
        StageNode {
            kind: StageKind::Acceptance,
            status: StageStatus::Done,
            summary: "已完成".into(),
        }
    } else if input.is_managed && !input.approved {
        StageNode {
            kind: StageKind::Acceptance,
            status: StageStatus::Blocked,
            summary: "收据异常，禁止放行".into(),
        }
    } else if let Some(human) = input.human {
        let status = match human {
            HumanAcceptanceState::Approved | HumanAcceptanceState::NotRequired => StageStatus::Done,
            HumanAcceptanceState::Rejected => StageStatus::Blocked,
            HumanAcceptanceState::Pending if input.state == "review" => StageStatus::WaitingHuman,
            HumanAcceptanceState::Pending => StageStatus::Pending,
        };
        StageNode {
            kind: StageKind::Acceptance,
            status,
            summary: human.label().into(),
        }
    } else if input.state == "review" {
        StageNode {
            kind: StageKind::Acceptance,
            status: StageStatus::WaitingHuman,
            summary: "待人工验收签认".into(),
        }
    } else {
        StageNode {
            kind: StageKind::Acceptance,
            status: StageStatus::Pending,
            summary: "待进入".into(),
        }
    };

    let stages = [spec, plan, execution, verification, acceptance];
    let exec_status = stages[StageKind::Execution.index()].status;
    let verify_status = stages[StageKind::Verification.index()].status;
    let current = if !input.has_doc {
        StageKind::Spec
    } else if input.has_pending_draft || (input.is_managed && !input.approved) {
        StageKind::Plan
    } else if input.state == "review" {
        // 明确修正旧 UI 误判 "verifying" 的缺陷："review" 直接定位到自动核验/人工验收。
        if verify_status == StageStatus::Done {
            StageKind::Acceptance
        } else {
            StageKind::Verification
        }
    } else if input.state == "done" {
        if exec_status == StageStatus::WaitingHuman {
            StageKind::Execution
        } else {
            StageKind::Acceptance
        }
    } else if input.is_managed && input.is_investigation {
        StageKind::Acceptance
    } else if matches!(exec_status, StageStatus::Blocked)
        || matches!(input.state.as_str(), "active" | "in_progress")
    {
        StageKind::Execution
    } else {
        StageKind::Plan
    };

    StageLedger {
        governance,
        stages,
        current,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_labels_translate_known_values_without_english_leak() {
        assert_eq!(requirement_state_label("new"), "新建");
        assert_eq!(requirement_state_label("active"), "进行中");
        assert_eq!(requirement_state_label("in_progress"), "进行中");
        assert_eq!(requirement_state_label("review"), "验收中");
        assert_eq!(requirement_state_label("done"), "已完成");
        assert_eq!(requirement_state_label("custom"), "custom");
    }

    #[test]
    fn review_state_projects_to_verification_or_acceptance() {
        let mut input = LifecycleInput {
            has_doc: true,
            is_managed: true,
            approved: true,
            state: "review".into(),
            assigned_repos: 1,
            managed_ready_repos: 1,
            machine: Some(MachineVerdict::BuildOnly),
            human: Some(HumanAcceptanceState::Pending),
            ..LifecycleInput::default()
        };
        let ledger = project_lifecycle(&input);
        assert_eq!(ledger.governance, GovernanceMode::ManagedDelivery);
        assert_eq!(ledger.current, StageKind::Verification);
        assert_eq!(
            ledger.stages[StageKind::Verification.index()].status,
            StageStatus::WaitingHuman
        );
        assert_eq!(
            ledger.stages[StageKind::Acceptance.index()].status,
            StageStatus::WaitingHuman
        );

        input.machine = Some(MachineVerdict::Passed {
            passed: 12,
            skipped: 0,
        });
        let ledger2 = project_lifecycle(&input);
        assert_eq!(ledger2.current, StageKind::Acceptance);
        assert_eq!(
            ledger2.stages[StageKind::Verification.index()].status,
            StageStatus::Done
        );
    }

    #[test]
    fn machine_verdict_distinguishes_build_only_and_zero_tests() {
        assert!(!MachineVerdict::NotRun.is_test_passed());
        assert!(!MachineVerdict::BuildOnly.is_test_passed());
        assert!(!MachineVerdict::ZeroTests.is_test_passed());
        assert!(!MachineVerdict::Failed.is_test_passed());
        assert!(!MachineVerdict::Stale.is_test_passed());
        assert!(
            !MachineVerdict::Passed {
                passed: 0,
                skipped: 2
            }
            .is_test_passed()
        );
        assert!(
            MachineVerdict::Passed {
                passed: 3,
                skipped: 1
            }
            .is_test_passed()
        );
    }

    #[test]
    fn draft_and_receipt_mismatch_stay_explicitly_gated() {
        let draft = project_lifecycle(&LifecycleInput {
            has_doc: true,
            has_pending_draft: true,
            state: "new".into(),
            ..LifecycleInput::default()
        });
        assert_eq!(draft.governance, GovernanceMode::Triage);
        assert_eq!(draft.current, StageKind::Plan);
        assert_eq!(
            draft.stages[StageKind::Plan.index()].status,
            StageStatus::WaitingHuman
        );

        let mismatch = project_lifecycle(&LifecycleInput {
            has_doc: true,
            is_managed: true,
            approved: false,
            state: "active".into(),
            ..LifecycleInput::default()
        });
        assert_eq!(
            mismatch.stages[StageKind::Plan.index()].status,
            StageStatus::Blocked
        );
        assert_eq!(mismatch.current, StageKind::Plan);
    }

    #[test]
    fn zero_passed_tampered_receipt_and_in_progress_are_handled_strictly() {
        assert_eq!(requirement_state_label("draft"), "草案");
        assert_eq!(requirement_state_label("triage"), "待分诊");
        assert_eq!(requirement_state_label("verifying"), "验收中");
        assert_eq!(requirement_state_label("archived"), "已归档");

        let zero_pass = project_lifecycle(&LifecycleInput {
            has_doc: true,
            is_managed: true,
            approved: true,
            state: "review".into(),
            assigned_repos: 1,
            managed_ready_repos: 1,
            machine: Some(MachineVerdict::Passed {
                passed: 0,
                skipped: 3,
            }),
            ..LifecycleInput::default()
        });
        assert_eq!(
            zero_pass.stages[StageKind::Verification.index()].status,
            StageStatus::WaitingHuman
        );
        assert_eq!(zero_pass.current, StageKind::Verification);

        let tampered = project_lifecycle(&LifecycleInput {
            has_doc: true,
            is_managed: true,
            approved: false,
            state: "review".into(),
            human: Some(HumanAcceptanceState::Approved),
            ..LifecycleInput::default()
        });
        assert_eq!(
            tampered.stages[StageKind::Acceptance.index()].status,
            StageStatus::Blocked
        );

        let in_prog = project_lifecycle(&LifecycleInput {
            has_doc: true,
            is_managed: false,
            state: "in_progress".into(),
            ..LifecycleInput::default()
        });
        assert_eq!(in_prog.current, StageKind::Execution);
        assert_eq!(
            in_prog.stages[StageKind::Execution.index()].status,
            StageStatus::Active
        );
    }

    #[test]
    fn unstarted_verification_and_acceptance_use_pending_status() {
        let fresh = project_lifecycle(&LifecycleInput {
            has_doc: true,
            is_managed: true,
            approved: true,
            state: "active".into(),
            assigned_repos: 1,
            managed_ready_repos: 1,
            machine: Some(MachineVerdict::NotRun),
            human: Some(HumanAcceptanceState::Pending),
            ..LifecycleInput::default()
        });
        assert_eq!(
            fresh.stages[StageKind::Verification.index()].status,
            StageStatus::Pending
        );
        assert_eq!(
            fresh.stages[StageKind::Verification.index()].summary,
            "待进入"
        );
        assert_eq!(
            fresh.stages[StageKind::Acceptance.index()].status,
            StageStatus::Pending
        );
    }
}
