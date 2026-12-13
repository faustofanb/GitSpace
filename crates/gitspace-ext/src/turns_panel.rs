//! Bottom panel displaying the per-turn AI modification timeline (`ai-turns`).
//!
//! All Git/SQLite operations run asynchronously off the UI thread. Uses calm flat rows,
//! primary click-to-diff ergonomics, overflow menus for cumulative diff / safe rollback,
//! and zero idle redraw animations.

use std::path::PathBuf;
use std::sync::Arc;

use gitcomet_extension_api::{
    DiffPaneOptions, DiffSnapshot, HostedAction, HostedMenuItem, PopOutWindow,
    RepositoryViewContext,
};
use gitcomet_ui_kit::gpui::prelude::*;
use gitcomet_ui_kit::gpui::{
    AsyncApp, Bounds, ColorExt, Context, Entity, FontWeight, Pixels, Subscription, WeakEntity,
    Window, div, px,
};
use gitspace_turns::{TurnRecord, TurnRepoInput, TurnSource, TurnStore};

use crate::design;
use crate::state::{GITSPACE_SIGNAL, GitSpaceState, gitspace_state};

/// Bottom panel showing Turn 1 -> Turn 2 -> ... -> Current AI edit history.
pub struct AiTurnsPanel {
    context: RepositoryViewContext,
    state_entity: Entity<GitSpaceState>,
    _observe: Subscription,
    turns: Vec<TurnRecord>,
    live_unsnapshotted_files: usize,
    active_workspace_id: Option<String>,
    active_req_id: Option<String>,
    is_busy: bool,
    armed_rollback_turn: Option<i64>,
    popout: Option<PopOutWindow>,
}

impl AiTurnsPanel {
    pub fn new(context: RepositoryViewContext, cx: &mut Context<Self>) -> Self {
        let state_entity = gitspace_state(cx);
        let observe = cx.observe(&state_entity, |this, _, cx| {
            this.reload(cx);
        });
        let mut panel = Self {
            context,
            state_entity,
            _observe: observe,
            turns: Vec::new(),
            live_unsnapshotted_files: 0,
            active_workspace_id: None,
            active_req_id: None,
            is_busy: false,
            armed_rollback_turn: None,
            popout: None,
        };
        panel.reload(cx);
        panel
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let workdir = self.context.repository.workdir().to_path_buf();
        let (db_path, ws_opt, req_opt) = {
            let s = self.state_entity.read(cx);
            let ws = s.workspace_for_path(&workdir).cloned();
            let req = ws.as_ref().and_then(|w| s.active_req_id(w));
            (s.db_path.clone(), ws, req)
        };
        self.active_workspace_id = ws_opt.as_ref().map(|w| w.config.id.clone());
        self.active_req_id = req_opt.clone();

        let Some((ws, req_id)) = ws_opt.zip(req_opt) else {
            self.turns.clear();
            self.live_unsnapshotted_files = 0;
            cx.notify();
            return;
        };
        let ws_id = ws.config.id.clone();
        let inputs: Vec<TurnRepoInput> = ws
            .overview
            .active_tasks
            .iter()
            .find(|t| t.req_id == req_id)
            .map(|task| {
                task.repos
                    .iter()
                    .map(|r| TurnRepoInput {
                        repo_id: r.repo_id.clone(),
                        worktree_path: r.worktree_path.clone(),
                        branch: r.branch.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (turns, live_cnt) = cx
                .background_executor()
                .spawn(async move {
                    if let Ok(store) = TurnStore::open(&db_path) {
                        let t = store.list_turns(&ws_id, &req_id).unwrap_or_default();
                        let live = store
                            .diff_turn_to_working_tree(&ws_id, &req_id, None, &inputs)
                            .map(|list| list.iter().map(|d| d.files_changed).sum())
                            .unwrap_or(0);
                        (t, live)
                    } else {
                        (Vec::new(), 0)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.turns = turns;
                this.live_unsnapshotted_files = live_cnt;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn open_live_unsnapshotted_diff(&mut self, cx: &mut Context<Self>) {
        let workdir = self.context.repository.workdir().to_path_buf();
        let (db_path, ws_opt, req_opt) = {
            let s = self.state_entity.read(cx);
            let ws = s.workspace_for_path(&workdir).cloned();
            let req = ws.as_ref().and_then(|w| s.active_req_id(w));
            (s.db_path.clone(), ws, req)
        };
        let (Some(ws), Some(req_id)) = (ws_opt, req_opt) else { return };
        let Some(task) = ws.overview.active_tasks.iter().find(|t| t.req_id == req_id).cloned() else { return };
        let inputs: Vec<TurnRepoInput> = task
            .repos
            .iter()
            .map(|r| TurnRepoInput {
                repo_id: r.repo_id.clone(),
                worktree_path: r.worktree_path.clone(),
                branch: r.branch.clone(),
            })
            .collect();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let combined_opt = cx
                .background_executor()
                .spawn(async move {
                    let store = TurnStore::open(&db_path).ok()?;
                    let diffs = store
                        .diff_turn_to_working_tree(&ws.config.id, &req_id, None, &inputs)
                        .ok()?;
                    let mut combined = String::new();
                    for d in &diffs {
                        if d.files_changed == 0 {
                            continue;
                        }
                        combined.push_str(&format!(
                            "=== [{}] {} -> {} ({} files, +{} -{}) ===\n{}\n",
                            d.repo_id,
                            d.from_label,
                            d.to_label,
                            d.files_changed,
                            d.insertions,
                            d.deletions,
                            d.unified_diff
                        ));
                    }
                    Some((req_id, combined))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                if let Some((req_id, combined)) = combined_opt {
                    this.open_diff_popout(
                        format!("未归档实时增量 · {req_id}"),
                        format!("{req_id}_live.diff"),
                        combined,
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_turn_diff(&mut self, turn_number: i64, cumulative: bool, cx: &mut Context<Self>) {
        let (Some(ws_id), Some(req_id)) = (self.active_workspace_id.clone(), self.active_req_id.clone()) else {
            return;
        };
        let db_path = self.state_entity.read(cx).db_path.clone();
        let from_turn = if cumulative { 0 } else { (turn_number - 1).max(0) };
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let combined_opt = cx
                .background_executor()
                .spawn(async move {
                    let store = TurnStore::open(&db_path).ok()?;
                    let diffs = store
                        .diff_between_turns(&ws_id, &req_id, from_turn, Some(turn_number), None)
                        .ok()?;
                    let mut combined = String::new();
                    for d in &diffs {
                        combined.push_str(&format!(
                            "=== [{}] {} -> {} ({} files, +{} -{}) ===\n{}\n",
                            d.repo_id,
                            d.from_label,
                            d.to_label,
                            d.files_changed,
                            d.insertions,
                            d.deletions,
                            d.unified_diff
                        ));
                    }
                    Some((req_id, combined))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                if let Some((req_id, combined)) = combined_opt {
                    this.open_diff_popout(
                        format!("AI 增量 Diff · {req_id} Turn {from_turn} → Turn {turn_number}"),
                        format!("{req_id}_turn_{turn_number}.diff"),
                        combined,
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_diff_popout(&mut self, title: String, file_name: String, diff_text: String, cx: &mut Context<Self>) {
        let snapshot = DiffSnapshot::new(PathBuf::from(file_name), Arc::from(""), Arc::from(diff_text));
        if let Ok(pane) = self.context.window.create_snapshot_pane(snapshot, DiffPaneOptions::default(), cx) {
            let pane_view = pane.view();
            let owner = cx.weak_entity();
            self.popout = self
                .context
                .window
                .open_window(
                    title,
                    move |_, _| pane_view,
                    move |cx| {
                        let _ = owner.update(cx, |this, cx| {
                            this.popout = None;
                            cx.notify();
                        });
                    },
                    cx,
                )
                .ok();
        }
    }

    fn request_or_execute_rollback(&mut self, turn_number: i64, cx: &mut Context<Self>) {
        if self.armed_rollback_turn != Some(turn_number) {
            self.armed_rollback_turn = Some(turn_number);
            let _ = self.context.window.notify(
                format!("点击红色「确认回滚 Turn #{turn_number}」将恢复工作树（原状态自动备份为新轮次）"),
                cx,
            );
            cx.notify();
            return;
        }
        self.armed_rollback_turn = None;
        let (Some(ws_id), Some(req_id)) = (self.active_workspace_id.clone(), self.active_req_id.clone()) else {
            return;
        };
        let db_path = self.state_entity.read(cx).db_path.clone();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let store = TurnStore::open(&db_path).map_err(|e| e.to_string())?;
                    store
                        .rollback_to_turn(&ws_id, &req_id, turn_number, None)
                        .map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                match res {
                    Ok(safety) => {
                        GITSPACE_SIGNAL.bump();
                        this.reload(cx);
                        let _ = this.context.window.notify(
                            format!(
                                "已回滚至 Turn #{turn_number}（原工作区已自动备份为 Turn #{}）",
                                safety.turn_number
                            ),
                            cx,
                        );
                    }
                    Err(e) => {
                        let _ = this.context.window.notify(format!("回滚失败：{e}"), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn manual_checkpoint(&mut self, cx: &mut Context<Self>) {
        let workdir = self.context.repository.workdir().to_path_buf();
        let (db_path, ws_opt, req_opt) = {
            let s = self.state_entity.read(cx);
            let ws = s.workspace_for_path(&workdir).cloned();
            let req = ws.as_ref().and_then(|w| s.active_req_id(w));
            (s.db_path.clone(), ws, req)
        };
        let (Some(ws), Some(req_id)) = (ws_opt, req_opt) else { return };
        let Some(task) = ws.overview.active_tasks.iter().find(|t| t.req_id == req_id).cloned() else { return };
        let inputs: Vec<TurnRepoInput> = task
            .repos
            .iter()
            .map(|r| TurnRepoInput {
                repo_id: r.repo_id.clone(),
                worktree_path: r.worktree_path.clone(),
                branch: r.branch.clone(),
            })
            .collect();
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let store = TurnStore::open(&db_path).map_err(|e| e.to_string())?;
                    store
                        .checkpoint_turn(
                            &ws.config.id,
                            &task.req_id,
                            TurnSource::Manual,
                            Some("human"),
                            "审阅基线快照",
                            &[],
                            &inputs,
                            false,
                        )
                        .map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                if let Ok(rec) = res {
                    GITSPACE_SIGNAL.bump();
                    let _ = this
                        .context
                        .window
                        .notify(format!("已记录 Turn #{}", rec.turn_number), cx);
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn open_turn_menu(&mut self, turn_number: i64, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let o1 = owner.clone();
        let o2 = owner.clone();
        let o3 = owner.clone();
        let items = vec![
            HostedMenuItem::action(HostedAction::new("查看本轮增量 Diff", move |cx| {
                let _ = o1.update(cx, |this, cx| this.open_turn_diff(turn_number, false, cx));
            }))
            .with_icon("icons/diff_split.svg"),
            HostedMenuItem::action(HostedAction::new("查看从头累计改动", move |cx| {
                let _ = o2.update(cx, |this, cx| this.open_turn_diff(turn_number, true, cx));
            }))
            .with_icon("icons/history.svg"),
            HostedMenuItem::Separator,
            HostedMenuItem::action(HostedAction::new(
                format!("安全回滚至 Turn #{turn_number}（先自动备份）"),
                move |cx| {
                    let _ = o3.update(cx, |this, cx| this.request_or_execute_rollback(turn_number, cx));
                },
            ))
            .with_icon("icons/undo.svg"),
        ];
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }
}

impl Render for AiTurnsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.context.window.theme(cx);
        let mut hdr_left = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(design::status_dot(
                if self.live_unsnapshotted_files > 0 {
                    theme.colors.status.warning.foreground
                } else {
                    theme.colors.status.success.foreground
                },
                6.5,
            ))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.colors.foreground.emphasis)
                    .child(format!(
                        "AI 轮次时间线 · {}",
                        self.active_req_id.as_deref().unwrap_or("-")
                    )),
            )
            .child(design::semantic_pill(
                format!("{} 轮", self.turns.len()),
                theme.colors.status.info,
                theme,
            ))
            .child(design::semantic_pill(
                if self.live_unsnapshotted_files > 0 {
                    format!("{} 文件未归档", self.live_unsnapshotted_files)
                } else {
                    "已同步".to_string()
                },
                if self.live_unsnapshotted_files > 0 {
                    theme.colors.status.warning
                } else {
                    theme.colors.status.success
                },
                theme,
            ));

        if self.is_busy {
            hdr_left = hdr_left.child(design::busy_spinner(
                "turns_busy_spin",
                theme.colors.accent.foreground,
                13.0,
            ));
        }

        let mut hdr_right = div().flex().items_center().gap(px(4.0));
        if self.live_unsnapshotted_files > 0 {
            hdr_right = hdr_right.child(design::compact_action(
                "turns_live_diff",
                Some("icons/diff_split.svg"),
                format!("未归档增量 ({})", self.live_unsnapshotted_files),
                false,
                false,
                false,
                None,
                theme,
                cx,
                |this, _, _, cx| this.open_live_unsnapshotted_diff(cx),
            ));
        }
        hdr_right = hdr_right
            .child(design::icon_toolbar_btn(
                "turns_refresh",
                "icons/refresh.svg",
                "刷新轮次列表",
                false,
                theme,
                cx,
                |this, _, _, cx| this.reload(cx),
            ))
            .child(design::compact_action(
                "turns_checkpoint",
                Some("icons/clock.svg"),
                "拍快照",
                true,
                false,
                false,
                Some("记录当前工作树为新一轮影子树快照".into()),
                theme,
                cx,
                |this, _, _, cx| this.manual_checkpoint(cx),
            ));

        let header = div()
            .h(px(34.0))
            .flex_shrink_0()
            .px_3()
            .border_b_1()
            .border_color(theme.colors.stroke.subtle)
            .bg(theme.colors.surface.chrome)
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(hdr_left)
            .child(hdr_right);

        let mut list = div()
            .id("gitspace_turns_list")
            .flex_1()
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap(px(4.0));

        if self.turns.is_empty() {
            list = list.child(
                div()
                    .p_3()
                    .text_color(theme.colors.foreground.secondary)
                    .child("暂无轮次快照。AI 调用 MCP `turn_checkpoint` 或点击右上角「拍快照」后，将在此按轮记录增量修改。"),
            );
        } else {
            let total = self.turns.len();
            for (idx, turn) in self.turns.iter().rev().enumerate() {
                let t_num = turn.turn_number;
                let is_latest = idx == 0;
                let is_armed = self.armed_rollback_turn == Some(t_num);
                let files: usize = turn.repos.iter().map(|r| r.files_changed).sum();
                let ins: usize = turn.repos.iter().map(|r| r.insertions).sum();
                let del: usize = turn.repos.iter().map(|r| r.deletions).sum();
                let agent = turn.agent_name.as_deref().unwrap_or("local");
                let src_colors = match turn.source {
                    TurnSource::Mcp => theme.colors.status.info,
                    TurnSource::PreRollback => theme.colors.status.warning,
                    _ => theme.colors.status.success,
                };
                let node_color = if is_latest {
                    theme.colors.accent.solid
                } else {
                    src_colors.foreground
                };

                let mut rail_col = div()
                    .w(px(16.0))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(div().mt(px(10.0)).child(design::status_dot(node_color, if is_latest { 8.0 } else { 6.5 })));
                if idx + 1 < total {
                    rail_col = rail_col.child(
                        div()
                            .flex_1()
                            .w(px(1.5))
                            .min_h(px(14.0))
                            .bg(theme.colors.stroke.subtle),
                    );
                }

                let mut meta_row = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.colors.foreground.emphasis)
                            .child(format!("#{t_num}")),
                    )
                    .child(design::semantic_pill(
                        format!("{} · {agent}", turn.source.as_str().to_uppercase()),
                        src_colors,
                        theme,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(theme.colors.foreground.primary)
                            .child(turn.summary.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(theme.ui_text(11.0))
                            .text_color(theme.colors.foreground.secondary)
                            .child(format!("{files} 文件")),
                    )
                    .child(design::diff_delta_text(ins, del, theme));

                if !turn.resolved_annotation_ids.is_empty() {
                    meta_row = meta_row.child(design::semantic_pill(
                        format!("回应 {} 批注", turn.resolved_annotation_ids.len()),
                        theme.colors.status.success,
                        theme,
                    ));
                }

                let mut actions = div().flex_shrink_0().flex().items_center().gap(px(4.0));
                if is_armed {
                    actions = actions
                        .child(design::compact_action(
                            format!("turn_rb_confirm_{t_num}"),
                            Some("icons/undo.svg"),
                            format!("确认回滚 #{t_num}"),
                            false,
                            false,
                            true,
                            None,
                            theme,
                            cx,
                            move |this, _, _, cx| this.request_or_execute_rollback(t_num, cx),
                        ))
                        .child(design::icon_toolbar_btn(
                            format!("turn_rb_cancel_{t_num}"),
                            "icons/generic_close.svg",
                            "取消回滚",
                            false,
                            theme,
                            cx,
                            |this, _, _, cx| {
                                this.armed_rollback_turn = None;
                                cx.notify();
                            },
                        ));
                } else {
                    actions = actions
                        .child(design::compact_action(
                            format!("turn_diff_{t_num}"),
                            None,
                            "看增量",
                            false,
                            false,
                            false,
                            Some("打开本轮增量 Diff".into()),
                            theme,
                            cx,
                            move |this, _, _, cx| this.open_turn_diff(t_num, false, cx),
                        ))
                        .child(design::icon_menu_btn(
                            format!("turn_more_{t_num}"),
                            "icons/more_vertical.svg",
                            "累计改动 / 安全回滚至此轮",
                            theme,
                            cx,
                            move |this, _, bounds, _, cx| this.open_turn_menu(t_num, bounds, cx),
                        ));
                }

                let row_card = div()
                    .flex_1()
                    .px_3()
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(if is_latest {
                        theme.colors.accent.solid.opacity(0.38)
                    } else {
                        theme.colors.stroke.subtle
                    })
                    .bg(theme.colors.surface.raised)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(meta_row)
                    .child(actions);

                list = list.child(div().flex().items_stretch().gap(px(6.0)).child(rail_col).child(row_card));
            }
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.surface.canvas)
            .text_size(theme.ui_text(12.0))
            .text_color(theme.colors.foreground.primary)
            .child(header)
            .child(list)
    }
}
