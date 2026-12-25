//! 需求列表与状态看板的多维筛选、分组与排序纯查询模型。

use super::lifecycle::GovernanceMode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// 需求队列快捷筛选维度。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkQueueFilter {
    /// 全部需求（含草稿与未建档工作树）。
    #[default]
    All,
    /// 待分诊：待审 AI 草案、未立项新建、仅工作树未建档、收据待核。
    Triage,
    /// 已立项待实施：受管需求已确认立项、`state == "new"` 且尚未建树。
    Ready,
    /// 实施中（`active` 或存在活跃工作树）。
    Active,
    /// 验收中（`review`）。
    Review,
    /// 受阻：含阻断级漂移、收据异常或证据过期。
    Blocked,
    /// 已完成（`done`）。
    Done,
    /// 本地尚未发布的草稿。
    Drafts,
}

impl WorkQueueFilter {
    /// 队列筛选按钮的简短中文标题。
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Triage => "待分诊",
            Self::Ready => "已立项",
            Self::Active => "进行中",
            Self::Review => "验收中",
            Self::Blocked => "受阻",
            Self::Done => "完成",
            Self::Drafts => "草稿",
        }
    }
}

/// 工作树活跃度筛选条件。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeActivityFilter {
    /// 不限。
    #[default]
    Any,
    /// 至少存在一棵活跃工作树。
    HasActive,
    /// 至少存在一棵有未提交改动的工作树。
    DirtyOnly,
    /// 存在零改动闲置工作树（待清理候选）。
    IdleCleanup,
    /// 无任何关联工作树。
    NoWorktree,
}

impl WorktreeActivityFilter {
    /// 筛选下拉显示标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Any => "全部工作树",
            Self::HasActive => "有活跃树",
            Self::DirtyOnly => "有未提交改动",
            Self::IdleCleanup => "待清理闲置树",
            Self::NoWorktree => "无工作树",
        }
    }
}

/// 左侧需求队列分组模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkGroupBy {
    /// 沿用原生年份/目录层级树（默认）。
    #[default]
    DirectoryTree,
    /// Linear 风格按状态分组（待分诊 / 进行中 / 验收中 / 已完成）。
    Status,
    /// 按关联仓库分组。
    Repository,
    /// 平铺列表（按 ID 倒序）。
    Flat,
}

impl WorkGroupBy {
    /// 分组下拉显示标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::DirectoryTree => "目录树",
            Self::Status => "按状态",
            Self::Repository => "按仓库",
            Self::Flat => "平铺",
        }
    }
}

/// 需求主工作台视图形态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkViewMode {
    /// 默认三栏沉浸工作台（左队列 + 中五层工作面 + 右检视器）。
    #[default]
    Workbench,
    /// 精简 4 列状态看板（待分诊 / 实施中 / 验收中 / 已完成）。
    Board,
}

/// 多维需求查询条件。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkQuery {
    /// 关键词（匹配编号、标题、简称、标签与关联仓名）。
    pub search: String,
    /// 队列快捷筛选。
    pub queue: WorkQueueFilter,
    /// 归一化（小写）业务标签过滤集。
    pub tags: BTreeSet<String>,
    /// `true` 为 AND（须命中全部标签），`false` 为 OR。
    pub tag_match_all: bool,
    /// 限定关联仓库相对路径。
    pub repo: Option<String>,
    /// 限定年份（如 `"2026"`）。
    pub year: Option<String>,
    /// 工作树活跃度筛选。
    pub worktree_activity: WorktreeActivityFilter,
    /// 分组方式。
    pub group_by: WorkGroupBy,
}

impl WorkQuery {
    /// 是否存在除默认搜索框与分组外的任意激活筛选器。
    pub fn has_extra_filters(&self) -> bool {
        !self.tags.is_empty()
            || self.repo.is_some()
            || self.year.is_some()
            || self.worktree_activity != WorktreeActivityFilter::Any
    }

    /// 统计附加筛选维度数量，供「筛选 (N)」按钮展示。
    pub fn extra_filter_count(&self) -> usize {
        self.tags.len()
            + usize::from(self.repo.is_some())
            + usize::from(self.year.is_some())
            + usize::from(self.worktree_activity != WorktreeActivityFilter::Any)
    }

    /// 清空全部附加筛选条件（保留搜索词与分组模式）。
    pub fn clear_extra_filters(&mut self) {
        self.tags.clear();
        self.repo = None;
        self.year = None;
        self.worktree_activity = WorktreeActivityFilter::Any;
    }
}

/// 单条需求参与过滤求值的轻量元数据视图。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkItemMeta {
    /// 需求编号。
    pub id: String,
    /// 需求标题。
    pub title: String,
    /// 简称。
    pub slug: Option<String>,
    /// 原始状态（`draft` / `new` / `active` / `review` / `done`）。
    pub state: String,
    /// 治理模式。
    pub governance: Option<GovernanceMode>,
    /// 是否为未发布草稿。
    pub is_draft: bool,
    /// 是否有待审 AI/立项草案。
    pub has_pending_draft: bool,
    /// 是否存在阻断/异常/漂移。
    pub is_blocked: bool,
    /// 所属年份（例如从 `需求/2026/...` 提取）。
    pub year: Option<String>,
    /// 业务标签。
    pub tags: Vec<String>,
    /// 关联仓库集合（分工仓 + 活跃工作树仓）。
    pub repos: Vec<String>,
    /// 活跃工作树数量。
    pub worktree_count: usize,
    /// 有未提交改动的工作树数量。
    pub dirty_worktrees: usize,
    /// 零改动闲置工作树数量。
    pub idle_worktrees: usize,
}

/// 判断单条需求元数据是否满足给定查询条件。
pub fn matches_query(item: &WorkItemMeta, query: &WorkQuery) -> bool {
    let q = query.search.trim().to_lowercase();
    if !q.is_empty() {
        let hit_text = item.id.to_lowercase().contains(&q)
            || item.title.to_lowercase().contains(&q)
            || item
                .slug
                .as_deref()
                .is_some_and(|s| s.to_lowercase().contains(&q))
            || item.tags.iter().any(|t| t.to_lowercase().contains(&q))
            || item.repos.iter().any(|r| r.to_lowercase().contains(&q));
        if !hit_text {
            return false;
        }
    }

    let bucket = classify_work_item(item);
    let queue_ok = match query.queue {
        WorkQueueFilter::All => true,
        WorkQueueFilter::Drafts => item.is_draft,
        WorkQueueFilter::Triage => bucket == WorkBucket::Triage,
        WorkQueueFilter::Ready => bucket == WorkBucket::Ready,
        WorkQueueFilter::Active => bucket == WorkBucket::InProgress,
        WorkQueueFilter::Review => bucket == WorkBucket::Review,
        WorkQueueFilter::Blocked => item.is_blocked,
        WorkQueueFilter::Done => bucket == WorkBucket::Done,
    };
    if !queue_ok {
        return false;
    }

    if !query.tags.is_empty() {
        let tag_ok = if query.tag_match_all {
            query
                .tags
                .iter()
                .all(|want| item.tags.iter().any(|t| t.to_lowercase() == *want))
        } else {
            item.tags
                .iter()
                .any(|t| query.tags.contains(&t.to_lowercase()))
        };
        if !tag_ok {
            return false;
        }
    }

    if let Some(ref want_repo) = query.repo
        && !item.repos.iter().any(|r| r == want_repo)
    {
        return false;
    }

    if let Some(ref want_year) = query.year
        && item.year.as_deref() != Some(want_year.as_str())
    {
        return false;
    }

    match query.worktree_activity {
        WorktreeActivityFilter::Any => true,
        WorktreeActivityFilter::HasActive => item.worktree_count > 0,
        WorktreeActivityFilter::DirtyOnly => item.dirty_worktrees > 0,
        WorktreeActivityFilter::IdleCleanup => item.idle_worktrees > 0,
        WorktreeActivityFilter::NoWorktree => item.worktree_count == 0,
    }
}

/// 统一列表筛选、状态分组、看板、概览与 MCP 的互斥主业务队列桶。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkBucket {
    /// 待分诊（未立项草案、待审核立项草案、无工作树新建轻量项、仅工作树未建档）。
    Triage,
    /// 已立项待实施（受管需求已确认立项、`state == "new"` 且尚未建树）。
    Ready,
    /// 进行中（`active`/`in_progress` 或已存在活跃工作树）。
    InProgress,
    /// 验收中（`review` 且无待审草案）。
    Review,
    /// 已完成（`done`）。
    Done,
}

impl WorkBucket {
    /// 供 MCP / API 使用的稳定英文键名。
    pub fn key(self) -> &'static str {
        match self {
            Self::Triage => "triage",
            Self::Ready => "ready",
            Self::InProgress => "in_progress",
            Self::Review => "review",
            Self::Done => "done",
        }
    }

    /// 面向用户的简短中文标题。
    pub fn label(self) -> &'static str {
        match self {
            Self::Triage => "待分诊",
            Self::Ready => "已立项",
            Self::InProgress => "进行中",
            Self::Review => "验收中",
            Self::Done => "已完成",
        }
    }
}

/// 将单条需求主记录归入唯一主队列桶（调用方须对已立项需求忽略陈旧的 `Action::Adopt` 草案）。
pub fn classify_requirement_bucket(
    is_managed: bool,
    state: &str,
    has_pending_draft: bool,
    wt_count: usize,
) -> WorkBucket {
    if state == "done" {
        WorkBucket::Done
    } else if has_pending_draft {
        WorkBucket::Triage
    } else if state == "review" {
        WorkBucket::Review
    } else if matches!(state, "active" | "in_progress") || wt_count > 0 {
        WorkBucket::InProgress
    } else if is_managed {
        WorkBucket::Ready
    } else {
        WorkBucket::Triage
    }
}

/// 基于 `WorkItemMeta` 计算唯一主队列桶，与 `classify_requirement_bucket` 保持严格一致优先级。
pub fn classify_work_item(item: &WorkItemMeta) -> WorkBucket {
    if item.is_draft {
        WorkBucket::Triage
    } else if item.state == "done" {
        WorkBucket::Done
    } else if item.has_pending_draft || item.governance == Some(GovernanceMode::Triage) {
        WorkBucket::Triage
    } else if item.state == "review" {
        WorkBucket::Review
    } else if matches!(item.state.as_str(), "active" | "in_progress") || item.worktree_count > 0 {
        WorkBucket::InProgress
    } else if matches!(
        item.governance,
        Some(GovernanceMode::ManagedDelivery | GovernanceMode::Investigation)
    ) {
        WorkBucket::Ready
    } else {
        WorkBucket::Triage
    }
}

/// 判断单条需求是否虽归入 `Ready` 桶但存在阻断或收据不一致，供界面叠加 `Blocked` 徽标。
pub fn is_ready_blocked(item: &WorkItemMeta) -> bool {
    classify_work_item(item) == WorkBucket::Ready && item.is_blocked
}

/// 统一的需求与草案统计口径（主记录与关联草案严格分离，避免重复累加）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequirementCounts {
    /// 需求主记录总数（严格等于 `triage + ready + in_progress + review + done`，不叠加关联草案）。
    pub total_requirements: usize,
    /// 待分诊数量。
    pub triage: usize,
    /// 已立项待实施数量（`new + managed + 0 wt`）。
    pub ready: usize,
    /// 进行中数量（`active`/`in_progress` 或已绑定/观测工作树）。
    pub in_progress: usize,
    /// 验收中数量。
    pub review: usize,
    /// 已完成数量。
    pub done: usize,
    /// 附着在已有需求主记录上的待审立项/结案草案数（不计入 `total_requirements`）。
    pub attached_plan_drafts: usize,
    /// 尚未生成需求主记录的独立本地草稿数（不计入 `total_requirements`）。
    pub standalone_drafts: usize,
    /// 仅存在工作树、尚未建档 `需求.md` 的编号数（不计入 `total_requirements`）。
    pub worktree_only: usize,
}

impl RequirementCounts {
    /// 当前推进中的需求数（进行中 + 验收中）。
    pub fn active(&self) -> usize {
        self.in_progress + self.review
    }

    /// 登记在草稿本中的草案总数。
    pub fn total_drafts(&self) -> usize {
        self.attached_plan_drafts + self.standalone_drafts
    }

    /// 累加一条需求主记录到唯一统计桶。
    pub fn record_requirement(
        &mut self,
        is_managed: bool,
        state: &str,
        has_pending_draft: bool,
        wt_count: usize,
    ) {
        self.total_requirements += 1;
        match classify_requirement_bucket(is_managed, state, has_pending_draft, wt_count) {
            WorkBucket::Triage => self.triage += 1,
            WorkBucket::Ready => self.ready += 1,
            WorkBucket::InProgress => self.in_progress += 1,
            WorkBucket::Review => self.review += 1,
            WorkBucket::Done => self.done += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requirement_counts_never_double_count_attached_drafts() {
        let mut before = RequirementCounts::default();
        for _ in 0..54 {
            before.record_requirement(false, "done", false, 0);
        }
        before.record_requirement(false, "new", true, 0);
        before.attached_plan_drafts = 1;
        assert_eq!(before.total_requirements, 55);
        assert_eq!(before.triage, 1);
        assert_eq!(before.ready, 0);
        assert_eq!(before.done, 54);
        assert_eq!(before.attached_plan_drafts, 1);
        assert_eq!(
            before.triage + before.ready + before.in_progress + before.review + before.done,
            before.total_requirements
        );

        let mut after = RequirementCounts::default();
        for _ in 0..54 {
            after.record_requirement(false, "done", false, 0);
        }
        after.record_requirement(true, "active", false, 1);
        assert_eq!(after.total_requirements, 55);
        assert_eq!(after.in_progress, 1);
        assert_eq!(after.attached_plan_drafts, 0);

        after.standalone_drafts = 2;
        assert_eq!(after.total_requirements, 55);
        assert_eq!(after.total_drafts(), 2);
    }

    #[test]
    fn triage_and_active_filters_are_mutually_exclusive() {
        let managed_with_wt = WorkItemMeta {
            id: "REQ-1".into(),
            state: "new".into(),
            governance: Some(GovernanceMode::ManagedDelivery),
            worktree_count: 2,
            ..WorkItemMeta::default()
        };
        assert_eq!(classify_work_item(&managed_with_wt), WorkBucket::InProgress);
        assert!(!matches_query(
            &managed_with_wt,
            &WorkQuery {
                queue: WorkQueueFilter::Triage,
                ..WorkQuery::default()
            }
        ));
        assert!(matches_query(
            &managed_with_wt,
            &WorkQuery {
                queue: WorkQueueFilter::Active,
                ..WorkQuery::default()
            }
        ));

        let managed_ready = WorkItemMeta {
            id: "REQ-2".into(),
            state: "new".into(),
            governance: Some(GovernanceMode::ManagedDelivery),
            worktree_count: 0,
            ..WorkItemMeta::default()
        };
        assert_eq!(classify_work_item(&managed_ready), WorkBucket::Ready);
        assert!(!matches_query(
            &managed_ready,
            &WorkQuery {
                queue: WorkQueueFilter::Triage,
                ..WorkQuery::default()
            }
        ));
        assert!(!matches_query(
            &managed_ready,
            &WorkQuery {
                queue: WorkQueueFilter::Active,
                ..WorkQuery::default()
            }
        ));

        let pending_draft = WorkItemMeta {
            id: "REQ-3".into(),
            state: "new".into(),
            governance: Some(GovernanceMode::Triage),
            has_pending_draft: true,
            ..WorkItemMeta::default()
        };
        assert_eq!(classify_work_item(&pending_draft), WorkBucket::Triage);
        assert!(!matches_query(
            &pending_draft,
            &WorkQuery {
                queue: WorkQueueFilter::Active,
                ..WorkQuery::default()
            }
        ));

        // 已立项待建树命中 Ready，不命中 Triage 或 Active。
        let ready = WorkItemMeta {
            id: "REQ-4".into(),
            state: "new".into(),
            governance: Some(GovernanceMode::ManagedDelivery),
            worktree_count: 0,
            ..WorkItemMeta::default()
        };
        assert_eq!(classify_work_item(&ready), WorkBucket::Ready);
        assert!(matches_query(
            &ready,
            &WorkQuery {
                queue: WorkQueueFilter::Ready,
                ..WorkQuery::default()
            }
        ));
        assert!(!matches_query(
            &ready,
            &WorkQuery {
                queue: WorkQueueFilter::Triage,
                ..WorkQuery::default()
            }
        ));

        // done 优先级高于陈旧待审草案；缺少 governance 兜底为 Triage（与 classify_requirement_bucket 一致）。
        let done_stale = WorkItemMeta {
            id: "REQ-5".into(),
            state: "done".into(),
            governance: Some(GovernanceMode::ManagedDelivery),
            has_pending_draft: true,
            ..WorkItemMeta::default()
        };
        assert_eq!(classify_work_item(&done_stale), WorkBucket::Done);
        assert_eq!(
            classify_requirement_bucket(true, "done", true, 0),
            WorkBucket::Done
        );

        let unknown_gov = WorkItemMeta {
            id: "REQ-6".into(),
            state: "new".into(),
            governance: None,
            worktree_count: 0,
            ..WorkItemMeta::default()
        };
        assert_eq!(classify_work_item(&unknown_gov), WorkBucket::Triage);
        assert_eq!(
            classify_requirement_bucket(false, "new", false, 0),
            WorkBucket::Triage
        );
    }

    fn sample() -> WorkItemMeta {
        WorkItemMeta {
            id: "REQ-20261222-010".into(),
            title: "重构需求模块".into(),
            slug: Some("需求重构".into()),
            state: "active".into(),
            governance: Some(GovernanceMode::ManagedDelivery),
            year: Some("2026".into()),
            tags: vec!["架构".into(), "桌面端".into()],
            repos: vec![".".into(), "api".into()],
            worktree_count: 1,
            dirty_worktrees: 0,
            idle_worktrees: 1,
            ..WorkItemMeta::default()
        }
    }

    #[test]
    fn matches_query_filters_by_queue_repo_year_tags_and_worktree_activity() {
        let item = sample();
        let mut q = WorkQuery {
            queue: WorkQueueFilter::Active,
            repo: Some("api".into()),
            year: Some("2026".into()),
            worktree_activity: WorktreeActivityFilter::IdleCleanup,
            ..WorkQuery::default()
        };
        q.tags.insert("架构".into());
        assert!(matches_query(&item, &q));

        q.worktree_activity = WorktreeActivityFilter::DirtyOnly;
        assert!(!matches_query(&item, &q));

        q.worktree_activity = WorktreeActivityFilter::Any;
        q.year = Some("2025".into());
        assert!(!matches_query(&item, &q));

        q.year = Some("2026".into());
        q.tags.insert("不存在".into());
        q.tag_match_all = true;
        assert!(!matches_query(&item, &q));
        q.tag_match_all = false;
        assert!(matches_query(&item, &q));
    }

    #[test]
    fn is_ready_blocked_flags_inconsistent_ready_items_only() {
        let mut ready = WorkItemMeta {
            state: "new".into(),
            governance: Some(GovernanceMode::ManagedDelivery),
            is_blocked: true,
            ..WorkItemMeta::default()
        };
        assert_eq!(classify_work_item(&ready), WorkBucket::Ready);
        assert!(is_ready_blocked(&ready));
        ready.is_blocked = false;
        assert!(!is_ready_blocked(&ready));
        let mut active = ready;
        active.state = "active".into();
        active.is_blocked = true;
        assert!(!is_ready_blocked(&active));
    }
}
