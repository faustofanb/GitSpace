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

    let queue_ok = match query.queue {
        WorkQueueFilter::All => true,
        WorkQueueFilter::Drafts => item.is_draft,
        WorkQueueFilter::Triage => {
            item.has_pending_draft
                || item.governance == Some(GovernanceMode::Triage)
                || (!item.is_draft && item.state == "new")
        }
        WorkQueueFilter::Active => {
            !item.is_draft
                && (matches!(item.state.as_str(), "active" | "in_progress")
                    || (item.state == "new" && item.worktree_count > 0))
        }
        WorkQueueFilter::Review => !item.is_draft && item.state == "review",
        WorkQueueFilter::Blocked => item.is_blocked,
        WorkQueueFilter::Done => !item.is_draft && item.state == "done",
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
