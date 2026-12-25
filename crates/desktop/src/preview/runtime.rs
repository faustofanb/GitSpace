//! 工作区级轻量事件总线、代际防乱序守卫与读投影缓存。
//! 各视图在完成读取或状态变更后发布 `DomainEvent`，总览与灵动状态胶囊直接消费 `WorkspaceProjection`，
//! 无需重复触发跨模块全量扫描。

use std::collections::{BTreeMap, VecDeque};

/// 事件历史环形缓冲区上限。
const MAX_EVENT_HISTORY: usize = 128;

/// 工作区领域事件（保持精简、只含非敏感摘要信息）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DomainEvent {
    /// 仓库分支指针发生变化。
    GitHeadChanged { repo_rel: String },
    /// 仓库工作区变更计数更新。
    GitWorkingTreeChanged {
        repo_rel: String,
        dirty_count: usize,
    },
    /// 文档库快照刷新完成。
    DocVaultUpdated { doc_count: usize, req_count: usize },
    /// CI/CD 运行状态或结果变化。
    CicdStageUpdated {
        env_name: String,
        running: bool,
        passed: Option<bool>,
    },
    /// 后台命令或交互终端数量变化。
    BgJobChanged {
        running_count: usize,
        open_shells: usize,
    },
    /// 配置或策略已保存。
    ConfigUpdated,
    /// 外部工具（如 MCP）发出按范围刷新的信号。
    ExternalRefreshSignaled {
        seq: u64,
        scopes: Vec<String>,
        repo_hint: Option<String>,
    },
    /// 后台 AI 提交说明生成结束。
    AiCommitFinished { repo_rel: String, success: bool },
}

/// 由领域事件统一推导的跨视图协调动作（Mediator 反应计划）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EventReactions {
    /// 需要标记过期的非当前 Git 页签：`Some(None)` 为全部，`Some(Some(hint))` 为按仓库匹配。
    pub(super) invalidate_git_repo: Option<Option<String>>,
    /// 需要后台轻刷当前激活 Git 页签：`Some(None)` 为无条件，`Some(Some(hint))` 为匹配时触发。
    pub(super) refresh_active_git: Option<Option<String>>,
    /// 是否需要后台刷新需求看板。
    pub(super) refresh_work: bool,
    /// 是否需要后台刷新文档库。
    pub(super) refresh_documents: bool,
    /// 是否需要刷新当前打开的运维视图。
    pub(super) refresh_ops: bool,
    /// 是否需要通知工作区根视图重绘投影摘要。
    pub(super) notify_view: bool,
}

/// 异步请求代际守卫：防止旧请求晚返回覆盖最新视图状态。
#[derive(Clone, Debug, Default)]
pub(crate) struct GenerationGuard {
    counters: BTreeMap<&'static str, u64>,
}

impl GenerationGuard {
    /// 为指定通道分配递增代际号。
    pub(super) fn next(&mut self, channel: &'static str) -> u64 {
        let entry = self.counters.entry(channel).or_insert(0);
        *entry = entry.saturating_add(1);
        *entry
    }

    /// 核对返回的代际号是否仍为该通道最新值。
    pub(super) fn is_current(&self, channel: &'static str, generation: u64) -> bool {
        self.counters.get(channel).copied().unwrap_or(0) == generation
    }
}

/// 单仓库轻量只读投影（供总览卡片与灵动胶囊零开销读取）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RepoProjection {
    pub(super) repo_rel: String,
    pub(super) branch: String,
    pub(super) dirty_count: usize,
    pub(super) ahead: usize,
    pub(super) behind: usize,
    pub(super) last_commit_short: Option<String>,
    pub(super) last_commit_subject: Option<String>,
    pub(super) worktree_count: usize,
    pub(super) running_bg: bool,
}

/// 文档库轻量只读投影。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DocProjection {
    pub(super) req_count: usize,
    pub(super) doc_count: usize,
}

/// 需求工作台轻量只读投影（供总览与状态胶囊零开销读取）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WorkProjection {
    pub(super) triage_count: usize,
    pub(super) pending_drafts: usize,
    pub(super) idle_worktrees: usize,
    pub(super) active_count: usize,
}

/// 工作区实时读投影快照。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WorkspaceProjection {
    pub(super) repos: BTreeMap<String, RepoProjection>,
    pub(super) docs: DocProjection,
    pub(super) work: WorkProjection,
    pub(super) cicd_running: bool,
    pub(super) cicd_last_passed: Option<bool>,
    pub(super) active_bg_commands: usize,
    pub(super) open_shells: usize,
    pub(super) revision: u64,
}

/// 单工作区独占事件总线与投影容器。
#[derive(Clone, Debug, Default)]
pub(crate) struct WorkspaceEventBus {
    history: VecDeque<DomainEvent>,
    projection: WorkspaceProjection,
}

impl WorkspaceEventBus {
    /// 读取当前不可变投影引用。
    pub(super) fn projection(&self) -> &WorkspaceProjection {
        &self.projection
    }

    /// 发布领域事件，同步更新读投影并维护有界历史记录。
    pub(super) fn publish(&mut self, event: DomainEvent) {
        match &event {
            DomainEvent::GitHeadChanged { repo_rel } => {
                self.projection
                    .repos
                    .entry(repo_rel.clone())
                    .or_insert_with(|| RepoProjection {
                        repo_rel: repo_rel.clone(),
                        ..RepoProjection::default()
                    });
            }
            DomainEvent::GitWorkingTreeChanged {
                repo_rel,
                dirty_count,
            } => {
                let entry = self
                    .projection
                    .repos
                    .entry(repo_rel.clone())
                    .or_insert_with(|| RepoProjection {
                        repo_rel: repo_rel.clone(),
                        ..RepoProjection::default()
                    });
                entry.dirty_count = *dirty_count;
            }
            DomainEvent::DocVaultUpdated {
                doc_count,
                req_count,
            } => {
                self.projection.docs.doc_count = *doc_count;
                self.projection.docs.req_count = *req_count;
            }
            DomainEvent::ConfigUpdated
            | DomainEvent::ExternalRefreshSignaled { .. }
            | DomainEvent::AiCommitFinished { .. } => {}
            DomainEvent::CicdStageUpdated {
                running, passed, ..
            } => {
                self.projection.cicd_running = *running;
                if passed.is_some() {
                    self.projection.cicd_last_passed = *passed;
                }
            }
            DomainEvent::BgJobChanged {
                running_count,
                open_shells,
            } => {
                self.projection.active_bg_commands = *running_count;
                self.projection.open_shells = *open_shells;
            }
        }
        self.projection.revision = self.projection.revision.saturating_add(1);
        if self.history.len() >= MAX_EVENT_HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(event);
    }

    /// 发布领域事件，同步更新读投影并返回跨视图反应计划。
    pub(super) fn publish_and_plan(&mut self, event: DomainEvent) -> EventReactions {
        let reactions = match &event {
            DomainEvent::GitHeadChanged { repo_rel } => EventReactions {
                invalidate_git_repo: Some(Some(repo_rel.clone())),
                refresh_active_git: Some(Some(repo_rel.clone())),
                refresh_work: true,
                notify_view: true,
                ..EventReactions::default()
            },
            DomainEvent::GitWorkingTreeChanged { .. } => EventReactions {
                notify_view: true,
                ..EventReactions::default()
            },
            DomainEvent::CicdStageUpdated { .. } => EventReactions {
                refresh_work: true,
                notify_view: true,
                ..EventReactions::default()
            },
            DomainEvent::ExternalRefreshSignaled {
                scopes, repo_hint, ..
            } => {
                let wants = |scope: &str| scopes.iter().any(|s| s == "all" || s == scope);
                let git = wants("git");
                EventReactions {
                    invalidate_git_repo: git.then(|| repo_hint.clone()),
                    refresh_active_git: git.then(|| repo_hint.clone()),
                    refresh_work: wants("work"),
                    refresh_documents: wants("documents"),
                    refresh_ops: wants("ops"),
                    notify_view: true,
                }
            }
            DomainEvent::DocVaultUpdated { .. }
            | DomainEvent::BgJobChanged { .. }
            | DomainEvent::ConfigUpdated
            | DomainEvent::AiCommitFinished { .. } => EventReactions {
                notify_view: true,
                ..EventReactions::default()
            },
        };
        self.publish(event);
        reactions
    }

    /// 将最新 Git 快照写入仓库投影并推进修订号。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sync_repo_snapshot(
        &mut self,
        repo_rel: String,
        branch: String,
        dirty_count: usize,
        ahead: usize,
        behind: usize,
        last_commit_short: Option<String>,
        last_commit_subject: Option<String>,
        worktree_count: usize,
    ) {
        let running_bg = self
            .projection
            .repos
            .get(&repo_rel)
            .is_some_and(|r| r.running_bg);
        self.projection.repos.insert(
            repo_rel.clone(),
            RepoProjection {
                repo_rel,
                branch,
                dirty_count,
                ahead,
                behind,
                last_commit_short,
                last_commit_subject,
                worktree_count,
                running_bg,
            },
        );
        self.projection.revision = self.projection.revision.saturating_add(1);
    }

    /// 将最新需求工作台计数同步到投影缓存并推进修订号。
    pub(super) fn sync_work_projection(
        &mut self,
        triage_count: usize,
        pending_drafts: usize,
        idle_worktrees: usize,
        active_count: usize,
    ) {
        self.projection.work = WorkProjection {
            triage_count,
            pending_drafts,
            idle_worktrees,
            active_count,
        };
        self.projection.revision = self.projection.revision.saturating_add(1);
    }

    /// 清除投影中保留的上次 CI/CD 结果态（不影响运行历史文件）。
    pub(super) fn clear_cicd_status(&mut self) {
        self.projection.cicd_running = false;
        self.projection.cicd_last_passed = None;
        self.projection.revision = self.projection.revision.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_guard_drops_stale_responses() {
        let mut guard = GenerationGuard::default();
        let g1 = guard.next("git");
        let g2 = guard.next("git");
        let d1 = guard.next("docs");
        assert!(!guard.is_current("git", g1));
        assert!(guard.is_current("git", g2));
        assert!(guard.is_current("docs", d1));
        assert!(!guard.is_current("ops", 1));
    }

    #[test]
    fn event_bus_updates_projection_and_bounds_history() {
        let mut bus = WorkspaceEventBus::default();
        bus.sync_repo_snapshot(
            "api".into(),
            "main".into(),
            3,
            1,
            0,
            Some("abc1234".into()),
            Some("feat: init".into()),
            2,
        );
        bus.publish(DomainEvent::GitWorkingTreeChanged {
            repo_rel: "api".into(),
            dirty_count: 1,
        });
        bus.publish(DomainEvent::DocVaultUpdated {
            doc_count: 12,
            req_count: 4,
        });
        bus.publish(DomainEvent::CicdStageUpdated {
            env_name: "test".into(),
            running: true,
            passed: None,
        });
        bus.publish(DomainEvent::BgJobChanged {
            running_count: 2,
            open_shells: 1,
        });

        let proj = bus.projection();
        let repo = proj.repos.get("api");
        assert_eq!(repo.map(|r| r.branch.as_str()), Some("main"));
        assert_eq!(repo.map(|r| r.dirty_count), Some(1));
        assert_eq!(proj.docs.doc_count, 12);
        assert_eq!(proj.docs.req_count, 4);
        assert!(proj.cicd_running);
        assert_eq!(proj.active_bg_commands, 2);
        assert_eq!(proj.open_shells, 1);

        for i in 0..200 {
            bus.publish(DomainEvent::DocVaultUpdated {
                doc_count: i,
                req_count: i / 2,
            });
        }
        assert_eq!(bus.history.len(), MAX_EVENT_HISTORY);
    }

    #[test]
    fn publish_and_plan_routes_cross_view_reactions() {
        let mut bus = WorkspaceEventBus::default();

        let head_rx = bus.publish_and_plan(DomainEvent::GitHeadChanged {
            repo_rel: "backend".into(),
        });
        assert_eq!(head_rx.invalidate_git_repo, Some(Some("backend".into())));
        assert_eq!(head_rx.refresh_active_git, Some(Some("backend".into())));
        assert!(head_rx.refresh_work);
        assert!(!head_rx.refresh_documents);
        assert!(head_rx.notify_view);

        let wt_rx = bus.publish_and_plan(DomainEvent::GitWorkingTreeChanged {
            repo_rel: "backend".into(),
            dirty_count: 2,
        });
        assert!(!wt_rx.refresh_work);
        assert!(wt_rx.notify_view);

        let cicd_rx = bus.publish_and_plan(DomainEvent::CicdStageUpdated {
            env_name: "test".into(),
            running: false,
            passed: Some(true),
        });
        assert!(cicd_rx.refresh_work);

        let doc_rx = bus.publish_and_plan(DomainEvent::DocVaultUpdated {
            doc_count: 10,
            req_count: 3,
        });
        assert!(doc_rx.notify_view);
        assert!(!doc_rx.refresh_documents);

        let all_rx = bus.publish_and_plan(DomainEvent::ExternalRefreshSignaled {
            seq: 5,
            scopes: vec!["all".into()],
            repo_hint: None,
        });
        assert_eq!(all_rx.invalidate_git_repo, Some(None));
        assert_eq!(all_rx.refresh_active_git, Some(None));
        assert!(all_rx.refresh_work);
        assert!(all_rx.refresh_documents);
        assert!(all_rx.refresh_ops);
        assert!(all_rx.notify_view);

        let scoped_rx = bus.publish_and_plan(DomainEvent::ExternalRefreshSignaled {
            seq: 6,
            scopes: vec!["documents".into()],
            repo_hint: Some("web".into()),
        });
        assert_eq!(scoped_rx.invalidate_git_repo, None);
        assert_eq!(scoped_rx.refresh_active_git, None);
        assert!(!scoped_rx.refresh_work);
        assert!(scoped_rx.refresh_documents);
        assert!(!scoped_rx.refresh_ops);

        let ai_rx = bus.publish_and_plan(DomainEvent::AiCommitFinished {
            repo_rel: "backend".into(),
            success: true,
        });
        assert!(ai_rx.notify_view);
        assert_eq!(ai_rx.refresh_active_git, None);
    }

    /// 压力测试：发布 5,000 条混合事件验证有界历史、无 `refresh_work` 误触发及代数守卫过期拦截。
    #[test]
    fn event_bus_5000_events_and_git_working_tree_no_work_storm_stress() {
        let mut bus = WorkspaceEventBus::default();
        let t0 = std::time::Instant::now();
        for i in 0..5_000usize {
            if i % 2 == 0 {
                let rx = bus.publish_and_plan(DomainEvent::GitWorkingTreeChanged {
                    repo_rel: format!("svc-{}", i % 6),
                    dirty_count: i % 15,
                });
                assert!(!rx.refresh_work, "工作区变动不应触发全量 refresh_work");
            } else {
                let rx = bus.publish_and_plan(DomainEvent::DocVaultUpdated {
                    doc_count: 600,
                    req_count: 200,
                });
                assert!(rx.notify_view);
            }
        }
        assert!(bus.history.len() <= MAX_EVENT_HISTORY);

        let mut guard = GenerationGuard::default();
        let stale = guard.next("git");
        let current = guard.next("git");
        assert!(!guard.is_current("git", stale));
        assert!(guard.is_current("git", current));
        eprintln!(
            "[STRESS][desktop::runtime] 5000 mixed events elapsed={:?} retained_history={}",
            t0.elapsed(),
            bus.history.len()
        );
    }
}
