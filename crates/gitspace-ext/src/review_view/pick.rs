//! Per-repository cherry-pick preview. Only a human confirmation dispatches a write.
use super::*;
use gitspace_workspace::{
    ResolvedRepoConfig, TaskRepoWorktree,
    ops::review_pick::{self, ReviewPick},
};

/// Only selections in a currently visible preview may be confirmed.
#[derive(Default)]
pub(super) struct Panel {
    rows: Vec<(CommitTarget, Result<ReviewPick, String>)>,
    checked: BTreeSet<(String, String)>,
    loading: bool,
}

impl AiReviewView {
    /// Resolve the live task again so a stale host menu cannot cross a task switch.
    fn pick_pair(
        &self,
        target: &CommitTarget,
        cx: &App,
    ) -> Option<(TaskRepoWorktree, ResolvedRepoConfig)> {
        let state = self.state_entity.read(cx);
        let ws = state.workspace_for_path(self.context.repository.workdir())?;
        if ws.config.id != target.workspace_id
            || state.active_req_id(ws).as_ref() != Some(&target.req_id)
        {
            return None;
        }
        let task = ws
            .overview
            .active_tasks
            .iter()
            .find(|t| t.req_id == target.req_id)?;
        let source = task
            .repos
            .iter()
            .find(|r| r.repo_id == target.repo_id && r.worktree_path == target.worktree)?;
        Some((
            source.clone(),
            ws.config.find_repo(&target.repo_id)?.clone(),
        ))
    }

    /// Opening the panel reads Git metadata only. Closing invalidates pending results.
    pub(super) fn toggle_picks(&mut self, cx: &mut Context<Self>) {
        if self.pick_panel.take().is_some() {
            self.pick_generation += 1;
            cx.notify();
        } else {
            self.load_picks(cx);
        }
    }

    /// Show all repositories, even when one is clean or has no remaining diff.
    pub(super) fn load_picks(&mut self, cx: &mut Context<Self>) {
        self.pick_generation += 1;
        let gen_id = self.pick_generation;
        let inputs = self
            .commit_repos
            .iter()
            .map(|t| (t.clone(), self.pick_pair(t, cx)))
            .collect::<Vec<_>>();
        self.pick_panel = Some(Panel {
            loading: true,
            ..Default::default()
        });
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let rows =
                cx.background_executor()
                    .spawn(async move {
                        inputs
                            .into_iter()
                            .map(|(target, pair)| {
                                let result = match pair {
                                    Some((source, repo)) => review_pick::preview(&source, &repo)
                                        .map_err(|e| e.to_string()),
                                    None => Err("任务工作树已变化，请刷新".to_owned()),
                                };
                                (target, result)
                            })
                            .collect()
                    })
                    .await;
            let _ = this.update(cx, |this, cx| {
                if this.pick_generation != gen_id {
                    return;
                }
                this.pick_panel = Some(Panel {
                    rows,
                    ..Default::default()
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Confirm only the checked OIDs for one target. Git handles conflicts in that checkout.
    fn confirm_pick(&mut self, index: usize, gen_id: u64, cx: &mut Context<Self>) {
        if self.is_busy_op || self.pick_generation != gen_id {
            return;
        }
        let Some(panel) = &self.pick_panel else {
            return;
        };
        let Some((target, Ok(plan))) = panel.rows.get(index) else {
            return;
        };
        let Some((source, repo)) = self.pick_pair(target, cx) else {
            self.load_picks(cx);
            return;
        };
        let selected = plan
            .pending
            .iter()
            .filter(|(oid, _)| {
                panel
                    .checked
                    .contains(&(target.repo_id.clone(), oid.clone()))
            })
            .map(|(oid, _)| oid.clone())
            .collect::<Vec<_>>();
        if selected.is_empty() || plan.blocked.is_some() {
            return;
        }
        let plan = plan.clone();
        self.is_busy_op = true;
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let label = format!("{} → {}", plan.repo_id, plan.target_branch);
            let result = cx
                .background_executor()
                .spawn(async move { review_pick::apply(&source, &repo, &plan, &selected) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.is_busy_op = false;
                let host = &this.context.window;
                match result {
                    Ok(out) if out.ok => {
                        let _ = host.notify(format!("{label} · {}，尚未推送", out.message), cx);
                    }
                    Ok(out) => {
                        let detail = out.conflicted_files.join("、");
                        let _ = host.report_error(
                            format!("{label} · {} {detail}", out.message),
                            vec![],
                            cx,
                        );
                    }
                    Err(e) => {
                        let _ = host.report_error(format!("{label} · {e}"), vec![], cx);
                    }
                }
                if this.pick_panel.is_some() {
                    this.load_picks(cx);
                }
                refresh_workspace_for(this.context.repository.workdir(), None, cx);
                this.reload_bundle(cx);
            });
        })
        .detach();
    }

    /// Preview source, checked-out destination, tracking ref and unapplied subjects side by side.
    pub(super) fn render_picks(&self, theme: AppTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = div()
            .id("review_pick_panel")
            .max_h(px(250.))
            .overflow_y_scroll()
            .px_3()
            .py_1()
            .bg(theme.colors.surface.panel)
            .border_b_1()
            .border_color(theme.colors.stroke.subtle)
            .text_size(theme.ui_text(12.));
        let Some(panel) = &self.pick_panel else {
            return body;
        };
        let gen_id = self.pick_generation;
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().child(
                    "仅优选已提交的改动到本地推送分支，按原提交顺序应用。不会切换分支或推送远端。",
                ))
                .child(design::compact_action(
                    "pick_refresh",
                    None,
                    "刷新",
                    false,
                    false,
                    false,
                    None,
                    theme,
                    cx,
                    |this, _, _, cx| this.load_picks(cx),
                ))
                .child(design::compact_action(
                    "pick_close",
                    None,
                    "关闭",
                    false,
                    false,
                    false,
                    None,
                    theme,
                    cx,
                    |this, _, _, cx| this.toggle_picks(cx),
                )),
        );
        if panel.loading {
            return body.child("正在检查各仓提交和目标分支…");
        }
        for (i, (target, plan)) in panel.rows.iter().enumerate() {
            let id = &target.repo_id;
            let plan = match plan {
                Ok(plan) => plan,
                Err(err) => {
                    body = body.child(
                        div()
                            .py_1()
                            .text_color(theme.colors.status.warning.foreground)
                            .child(format!("{id} · {err}")),
                    );
                    continue;
                }
            };
            let selected = plan
                .pending
                .iter()
                .filter(|(oid, _)| panel.checked.contains(&(id.clone(), oid.clone())))
                .count();
            let mut title = div()
                .flex()
                .items_center()
                .gap_2()
                .border_t_1()
                .border_color(theme.colors.stroke.subtle)
                .py_1()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(id.clone()))
                .child(div().flex_1().min_w_0().child(format!(
                    "{} → {} · 待优选 {} · 已包含 {}",
                    plan.source_branch,
                    plan.target_branch,
                    plan.pending.len(),
                    plan.applied
                )));
            if selected > 0 && plan.blocked.is_none() && !self.is_busy_op {
                title = title.child(design::compact_action(
                    format!("confirm_pick_{i}"),
                    None,
                    format!("确认优选 {selected} 条到 {}", plan.target_branch),
                    true,
                    false,
                    false,
                    None,
                    theme,
                    cx,
                    move |this, _, _, cx| this.confirm_pick(i, gen_id, cx),
                ));
            }
            body =
                body.child(title)
                    .child(
                        div()
                            .text_color(theme.colors.foreground.secondary)
                            .child(format!(
                                "{} · {}",
                                plan.target_path.display(),
                                plan.tracking.as_deref().unwrap_or("未设置远端跟踪")
                            )),
                    );
            if let Some(warning) = &plan.blocked {
                body = body.child(
                    div()
                        .text_color(theme.colors.status.warning.foreground)
                        .child(warning.clone()),
                );
            }
            if plan.pending.is_empty() {
                body = body.child(if plan.applied > 0 {
                    "目标分支已包含本需求提交"
                } else {
                    "暂无待优选提交，请先在工作树提交"
                });
            }
            for (j, (oid, subject)) in plan.pending.iter().enumerate() {
                let key = (id.clone(), oid.clone());
                let checked = panel.checked.contains(&key);
                let label = format!(
                    "{} {}  {subject}",
                    if checked { "☑" } else { "☐" },
                    &oid[..10.min(oid.len())]
                );
                body = body.child(
                    div()
                        .id(SharedString::from(format!("review_pick_{i}_{j}")))
                        .py_1()
                        .px_2()
                        .when(checked, |d| d.bg(theme.colors.accent.subtle_background))
                        .when(!self.is_busy_op && plan.blocked.is_none(), |d| {
                            d.cursor_pointer()
                                .hover_style(move |s| s.bg(theme.hover_overlay()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.pick_generation == gen_id
                                        && let Some(panel) = &mut this.pick_panel
                                    {
                                        if !panel.checked.remove(&key) {
                                            panel.checked.insert(key.clone());
                                        }
                                        cx.notify();
                                    }
                                }))
                        })
                        .child(label),
                );
            }
        }
        body
    }
}
