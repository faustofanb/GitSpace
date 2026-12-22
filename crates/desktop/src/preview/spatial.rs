//! 空间工作台核心部件：顶部灵动状态胶囊、侧滑活动中心抽屉、Raycast 风格悬浮命令中心与多仓 Bento 总览卡片墙。
//! 所有展示数据均来自当前工作区会话与既有异步缓存，不在渲染路径发起任何同步 Git 子进程。

use super::*;
use gitspace_workspace::{TargetStage, format_bytes};
use gpui_kit::component::{
    animation::{EffectTransition, ease_out_cubic},
    clipboard::Clipboard,
    input::{Input, InputEvent, InputState},
    progress::ProgressCircle,
    shimmer::ShimmerText,
};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

mod capsule;
mod command_center;
mod overview;

pub(crate) use capsule::DrawerKind;
pub(super) use capsule::{
    IslandSnapshot, render_dynamic_island, render_notification_popover,
};
pub(super) use command_center::{
    CommandAction, CommandCenter, CommandEntry, render_command_center_overlay,
};

/// 应用级统一通知级别（用于右上角信息胶囊与通知中心）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotifyLevel {
    /// 普通提示。
    Info,
    /// 操作成功回执。
    Success,
    /// 风险警告或已中止提醒。
    Warning,
    /// 执行失败或异常阻断。
    Error,
}

/// 通知卡片附带的快捷动作。
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum NotifyAction {
    /// 无附加跳转动作。
    None,
    /// 跳转到当前工作区 CI/CD 流水线。
    OpenCicd,
    /// 跳转到当前工作区 MCP 审批。
    OpenMcp,
    /// 复制指定文本到剪贴板。
    CopyText(String),
}

/// 单条应用级通知记录（驻留于 `AppShell::notifications` 环形队列）。
#[derive(Clone, Debug)]
pub(crate) struct AppNotification {
    /// 递增唯一编号。
    pub(crate) id: u64,
    /// 通知严重级别。
    pub(crate) level: NotifyLevel,
    /// 简洁标题。
    pub(crate) title: String,
    /// 完整正文（胶囊内单行截断，下拉中心支持原地展开与复制）。
    pub(crate) message: String,
    /// 生成时刻（UTC `HH:MM:SS`）。
    pub(crate) timestamp: String,
    /// 可选跳转/复制动作。
    pub(crate) action: NotifyAction,
    /// 是否已读。
    pub(crate) read: bool,
    /// 本次播报在胶囊内自动收起秒数（`0` 表示常驻）。
    pub(crate) autohide_secs: u8,
    /// 来源工作区键（跨工作区页签点击跳转时先切换回原工作区）。
    pub(crate) workspace: Option<gitspace_domain::WorkspaceKey>,
}

/// 通知中心浮层当前激活的页签。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotificationTab {
    /// 消息通知历史。
    Messages,
    /// 实时活动（CI/CD、后台任务、MCP 审批）。
    Live,
}

/// 壳层统一维护的通知中心状态（环形缓冲上限 60 条，零弹窗）。
pub(crate) struct NotificationHub {
    /// 通知列表（新通知排在队首）。
    pub(crate) items: VecDeque<AppNotification>,
    /// 下一条通知编号。
    next_id: u64,
    /// 当前在顶部胶囊内高亮播报的通知 ID。
    pub(crate) active_banner_id: Option<u64>,
    /// 播报代际号，用于丢弃过期的自动收起定时器。
    pub(crate) banner_generation: u64,
    /// 浮层内当前展开全文的通知 ID。
    pub(crate) expanded_item_id: Option<u64>,
    /// 右上角下拉通知中心是否展开。
    pub(crate) popover_open: bool,
    /// 浮层当前页签。
    pub(crate) active_tab: NotificationTab,
}

impl Default for NotificationHub {
    fn default() -> Self {
        Self {
            items: VecDeque::new(),
            next_id: 1,
            active_banner_id: None,
            banner_generation: 0,
            expanded_item_id: None,
            popover_open: false,
            active_tab: NotificationTab::Messages,
        }
    }
}

impl NotificationHub {
    const MAX_ITEMS: usize = 60;

    /// 推入一条新通知并激活顶部胶囊高亮播报，返回 `(id, generation, autohide_secs)`。
    pub(crate) fn push(
        &mut self,
        level: NotifyLevel,
        title: String,
        message: String,
        action: NotifyAction,
        autohide_secs: u8,
        workspace: Option<gitspace_domain::WorkspaceKey>,
    ) -> (u64, u64, u8) {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.banner_generation = self.banner_generation.saturating_add(1);
        let generation = self.banner_generation;
        let secs = if autohide_secs == 0 {
            0
        } else {
            autohide_secs.clamp(3, 15)
        };
        let timestamp = format_utc_hms();
        self.items.push_front(AppNotification {
            id,
            level,
            title,
            message,
            timestamp,
            action,
            read: false,
            autohide_secs: secs,
            workspace,
        });
        while self.items.len() > Self::MAX_ITEMS {
            if let Some(removed) = self.items.pop_back()
                && self.expanded_item_id == Some(removed.id)
            {
                self.expanded_item_id = None;
            }
        }
        self.active_banner_id = Some(id);
        (id, generation, secs)
    }

    /// 返回当前未读通知数。
    pub(crate) fn unread_count(&self) -> usize {
        self.items.iter().filter(|n| !n.read).count()
    }

    /// 返回当前正在顶部胶囊内播报的通知（若有）。
    pub(crate) fn active_banner(&self) -> Option<&AppNotification> {
        let id = self.active_banner_id?;
        self.items.iter().find(|n| n.id == id)
    }

    /// 若代际号仍匹配则收起当前胶囊高亮播报。
    pub(crate) fn clear_banner_if_gen(&mut self, generation: u64) -> bool {
        if self.banner_generation == generation && self.active_banner_id.is_some() {
            self.active_banner_id = None;
            true
        } else {
            false
        }
    }

    /// 将全部通知标记为已读。
    pub(crate) fn mark_all_read(&mut self) {
        for item in &mut self.items {
            item.read = true;
        }
    }

    /// 切换单条通知全文展开状态并自动标记为已读。
    pub(crate) fn toggle_expand(&mut self, id: u64) {
        if let Some(item) = self.items.iter_mut().find(|n| n.id == id) {
            item.read = true;
        }
        if self.expanded_item_id == Some(id) {
            self.expanded_item_id = None;
        } else {
            self.expanded_item_id = Some(id);
        }
    }

    /// 移除指定通知记录。
    pub(crate) fn dismiss(&mut self, id: u64) {
        self.items.retain(|n| n.id != id);
        if self.active_banner_id == Some(id) {
            self.active_banner_id = None;
        }
        if self.expanded_item_id == Some(id) {
            self.expanded_item_id = None;
        }
    }

    /// 清空全部通知记录并收起高亮播报。
    pub(crate) fn clear_all(&mut self) {
        self.items.clear();
        self.active_banner_id = None;
        self.expanded_item_id = None;
    }
}

fn format_utc_hms() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let day = secs % 86_400;
    format!("{:02}:{:02}:{:02}", day / 3600, (day % 3600) / 60, day % 60)
}


#[cfg(test)]
mod tests {
    use super::capsule::{capsule_idle_width, capsule_workspace_max_width};
    use super::overview::{bento_row_counts, doc_state_meta, resolve_overview_branch_label};
    use super::shell;

    #[test]
    fn bento_row_counts_balances_rows_without_orphan_card() {
        assert_eq!(bento_row_counts(0, 4), Vec::<usize>::new());
        assert_eq!(bento_row_counts(1, 4), vec![1]);
        assert_eq!(bento_row_counts(4, 4), vec![4]);
        assert_eq!(bento_row_counts(5, 4), vec![3, 2]);
        assert_eq!(bento_row_counts(5, 3), vec![3, 2]);
        assert_eq!(bento_row_counts(6, 4), vec![3, 3]);
        assert_eq!(bento_row_counts(7, 4), vec![4, 3]);
        assert_eq!(bento_row_counts(8, 4), vec![4, 4]);
        assert_eq!(bento_row_counts(9, 4), vec![3, 3, 3]);
        assert_eq!(bento_row_counts(5, 1), vec![5]);
        for n in 1..=12 {
            for max_c in 1..=5 {
                let rows = bento_row_counts(n, max_c);
                assert_eq!(rows.iter().sum::<usize>(), n);
                assert!(rows.iter().all(|&c| c > 0));
            }
        }
    }

    #[test]
    fn capsule_idle_width_stays_compact_and_respects_bounds() {
        let base = 212.0;
        let short_no_unread = capsule_idle_width(base, "haomei", "5 仓", 0);
        let short_unread = capsule_idle_width(base, "haomei", "5 仓", 4);
        assert!((166.0..=222.0).contains(&short_no_unread));
        assert!((166.0..=222.0).contains(&short_unread));
        assert!(short_unread > short_no_unread);
        let long_label = capsule_idle_width(
            base,
            "very-long-workspace-name-example",
            "feature/very-long-branch",
            12,
        );
        assert_eq!(long_label, base + 10.0);
    }

    #[test]
    fn doc_state_meta_maps_known_and_preserves_unknown() {
        assert_eq!(doc_state_meta("done"), ("已完成", shell::Tone::Success));
        assert_eq!(doc_state_meta("review"), ("验收中", shell::Tone::Warning));
        assert_eq!(doc_state_meta("active"), ("进行中", shell::Tone::Primary));
        assert_eq!(doc_state_meta("custom"), ("custom", shell::Tone::Neutral));
    }

    #[test]
    fn resolve_overview_branch_label_skips_blank_values() {
        assert_eq!(
            resolve_overview_branch_label(Some(""), Some("  "), Some("develop")),
            "develop"
        );
        assert_eq!(
            resolve_overview_branch_label(Some("   "), Some("main"), Some("develop")),
            "main"
        );
        assert_eq!(
            resolve_overview_branch_label(Some("feat/demo"), Some("main"), Some("develop")),
            "feat/demo"
        );
        assert_eq!(
            resolve_overview_branch_label(Some(""), None, Some("  ")),
            "点击进入 Git"
        );
    }

    #[test]
    fn capsule_width_helpers_keep_bounded_layout() {
        let idle = capsule_idle_width(220.0, "workspace", "feature/REQ-20261222-006", 8);
        assert!((174.0..=230.0).contains(&idle));
        let ws_w = capsule_workspace_max_width(idle, true);
        assert!((44.0..=96.0).contains(&ws_w));
        assert_eq!(capsule_workspace_max_width(120.0, true), 44.0);
        assert_eq!(capsule_workspace_max_width(420.0, false), 96.0);
    }
}
