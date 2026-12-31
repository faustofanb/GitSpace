//! Git 视图内的 AI 编码检查点抽屉与对比联动（直接复用 `diff_panel` 呈现文件与逐行差异）。

use super::*;
use gitspace_application::checkpoints::{
    CaptureCheckpointRequest, CheckpointDiffQuery, CheckpointDiffResult, RepoCheckpointStatus,
};
use gitspace_application::review::Uuid;
use gitspace_domain::checkpoints::{CheckpointDiffMode, CheckpointEntry, CheckpointSource};

/// 当前正在右栏展示的检查点差异上下文。
#[derive(Clone, Debug)]
pub(in crate::preview) struct ActiveCheckpointDiff {
    /// 关联需求编号。
    pub(super) req_id: String,
    /// 关联仓库相对路径键。
    pub(super) repo: String,
    /// 对比目标工作树绝对路径。
    pub(super) worktree_path: PathBuf,
    /// 左侧基准显示标签。
    pub(super) left_label: String,
    /// 右侧目标显示标签。
    pub(super) right_label: String,
}

/// 单仓 Git 页签下的编码检查点面板状态。
pub(in crate::preview) struct CheckpointDrawerState {
    /// 抽屉是否展开。
    pub(super) open: bool,
    /// 是否正在后台读取检查点历史。
    pub(super) loading: bool,
    /// 已加载的检查点条目（最新在前）。
    pub(super) entries: Vec<CheckpointEntry>,
    /// 右栏当前呈现的检查点差异上下文。
    pub(super) active_diff: Option<ActiveCheckpointDiff>,
    /// 跨轮对比时已锁定的起点检查点 ID。
    pub(super) compare_from: Option<Uuid>,
    /// 手动创建检查点弹窗开关。
    pub(super) save_modal_open: bool,
    /// 手动检查点说明输入框。
    pub(super) save_summary: Entity<InputState>,
    /// 是否将手动检查点标记为初始基线（CP #0）。
    pub(super) save_initial: bool,
}

impl CheckpointDrawerState {
    /// 创建默认折叠的检查点抽屉状态。
    pub(super) fn new(w: &mut Window, cx: &mut Context<WorkspacePreview>) -> Self {
        let save_summary = cx.new(|cx| InputState::new(w, cx).placeholder("本轮检查点说明"));
        Self {
            open: false,
            loading: false,
            entries: Vec::new(),
            active_diff: None,
            compare_from: None,
            save_modal_open: false,
            save_summary,
            save_initial: false,
        }
    }
}

impl WorkspacePreview {
    /// 解析当前 Git 检出关联的 `(req_id, repo_rel)`（链接工作树映射回已登记主仓相对路径键）。
    fn checkpoint_context(
        repositories: &[gitspace_domain::CheckoutIdentity],
        p: &GitPage,
    ) -> (Option<String>, String) {
        let repo_rel = repositories
            .iter()
            .find(|co| co.repo == p.query.checkout.repo)
            .map(|co| co.relative_path.display().to_string())
            .unwrap_or_else(|| p.query.checkout.relative_path.display().to_string());
        let req_id = p.selected_req_id.clone().or_else(|| {
            let branch = match &p.snapshot.head {
                gitspace_domain::Head::Branch(name) => name.as_str(),
                gitspace_domain::Head::Detached(_) => "",
            };
            super::super::work::extract_req_from_worktree(branch, &p.query.checkout.relative_path)
                .map(|(id, _)| id)
        });
        (req_id, repo_rel)
    }

    /// 开关检查点面板并按需异步拉取检查点历史。
    pub(super) fn toggle_git_checkpoints_drawer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let should_load = if let Some(p) = &mut self.git {
            p.checkpoints.open = !p.checkpoints.open;
            p.checkpoints.open
        } else {
            false
        };
        if should_load {
            self.load_git_checkpoints(w, cx);
        }
        cx.notify();
    }

    /// 在后台加载当前仓库与需求关联的检查点历史（零 UI 线程 I/O）。
    pub(super) fn load_git_checkpoints(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.session.profile.as_ref() else {
            return;
        };
        let entry = profile.workspace.clone();
        let repositories = profile.repositories.as_slice();
        let Some(p) = &mut self.git else { return };
        let checkout = p.query.checkout.clone();
        let (req_hint, repo_rel) = Self::checkpoint_context(repositories, p);
        p.checkpoints.loading = true;
        cx.notify();
        self.run_read(
            Lane::GitRepo,
            "读取编码检查点",
            Some(format!(
                "cp-list:{repo_rel}:{}",
                req_hint.as_deref().unwrap_or("*")
            )),
            w,
            cx,
            move |db, _| {
                let items =
                    db.list_checkpoints(entry.key, req_hint.as_deref(), Some(&repo_rel), 60)?;
                Ok(Response::CheckpointsLoaded { checkout, items }.outcome())
            },
        );
    }

    /// 在当前检出手动拍摄编码检查点（不改动 `HEAD`、分支历史与暂存区）。
    pub(super) fn save_manual_checkpoint(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.session.profile.as_ref() else {
            return;
        };
        let entry = profile.workspace.clone();
        let ws_root = profile.workspace.root.path.clone();
        let repositories = profile.repositories.as_slice();
        let Some(p) = &mut self.git else { return };
        let checkout = p.query.checkout.clone();
        let (req_hint, repo_rel) = Self::checkpoint_context(repositories, p);
        let Some(req_id) = req_hint else {
            self.error = Some("当前检出未关联需求编号，请在对应需求工作树内创建检查点".into());
            cx.notify();
            return;
        };
        let summary_raw = p
            .checkpoints
            .save_summary
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let is_initial = p.checkpoints.save_initial;
        let summary = if summary_raw.is_empty() {
            if is_initial {
                "手动初始基线".to_owned()
            } else {
                "手动编码检查点".to_owned()
            }
        } else {
            summary_raw
        };
        let wt_path = gitspace_workspace::resolve_checkout_dir(&ws_root, &checkout);
        let repo_sig = repo_rel.clone();
        let req = CaptureCheckpointRequest {
            req_id,
            repo: Some(repo_rel),
            worktree_path: Some(wt_path),
            is_initial,
            coding_round: None,
            source: CheckpointSource::Manual,
            summary,
            idempotency_key: None,
        };
        self.run("保存编码检查点", None, w, cx, move |db| {
            let outcome = db.capture_checkpoint(&entry, &req)?;
            let sig = if outcome
                .results
                .iter()
                .any(|r| matches!(r, RepoCheckpointStatus::Created { .. }))
            {
                Some(db.emit_refresh_signal_with_paths(
                    entry.key,
                    &["work", "git"],
                    Some(&repo_sig),
                    Some("desktop_checkpoint"),
                    &[],
                ))
            } else {
                None
            };
            let out = Response::CheckpointCreated { checkout, outcome }.outcome();
            Ok(match sig {
                Some(s) => out.with_signal(s, &["work", "git"]),
                None => out,
            })
        });
    }

    /// 发起检查点差异对比并直接投影到右栏现有 `diff_panel`。
    pub(super) fn open_checkpoint_diff(
        &mut self,
        req_id: String,
        repo: String,
        mode: CheckpointDiffMode,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.session.profile.as_ref().map(|p| p.workspace.clone()) else {
            return;
        };
        let Some(p) = &self.git else { return };
        let checkout = p.query.checkout.clone();
        let query = CheckpointDiffQuery {
            req_id,
            repo,
            mode,
            include_patch: false,
            file_path: None,
        };
        self.run_read(
            Lane::GitCommit,
            "比较检查点差异",
            None,
            w,
            cx,
            move |db, _| {
                let result = db.diff_checkpoints(&entry, &query)?;
                Ok(Response::CheckpointDiffLoaded { checkout, result }.outcome())
            },
        );
    }

    /// 响应检查点加载、创建与差异结果。
    pub(super) fn handle_checkpoint_response(
        &mut self,
        resp: Response,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match resp {
            Response::CheckpointsLoaded { checkout, items } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                {
                    p.checkpoints.loading = false;
                    p.checkpoints.entries = items;
                }
                cx.notify();
            }
            Response::CheckpointCreated { checkout, outcome } => {
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                {
                    p.checkpoints.save_modal_open = false;
                    p.checkpoints.save_initial = false;
                    p.checkpoints
                        .save_summary
                        .update(cx, |s, cx| s.set_value("", w, cx));
                }
                let msg = match outcome.results.first() {
                    Some(RepoCheckpointStatus::Created { entry }) => {
                        format!(
                            "已保存检查点 CP #{} · {}",
                            entry.coding_round, entry.summary
                        )
                    }
                    Some(RepoCheckpointStatus::Reused { entry, reason }) => {
                        format!("复用检查点 CP #{} · {reason}", entry.coding_round)
                    }
                    Some(RepoCheckpointStatus::Failed { error, .. }) => {
                        self.error = Some(format!("检查点保存失败 · {error}"));
                        cx.notify();
                        return;
                    }
                    None => "未找到可保存检查点的目标仓库".into(),
                };
                self.error = None;
                self.receipt = Some(msg);
                self.load_git_checkpoints(w, cx);
                if self.board.is_some()
                    && outcome
                        .results
                        .iter()
                        .any(|r| matches!(r, RepoCheckpointStatus::Created { .. }))
                {
                    self.read_work(false, w, cx);
                }
            }
            Response::CheckpointDiffLoaded { checkout, result } => {
                let CheckpointDiffResult {
                    req_id,
                    repo,
                    left_label,
                    right_label,
                    worktree_path,
                    changes,
                    ..
                } = result;
                let has_first = !changes.is_empty();
                if let Some(p) = &mut self.git
                    && p.query.checkout == checkout
                {
                    p.mode = GitMode::History;
                    p.detail.commit = None;
                    p.detail.compare = None;
                    p.detail.row = None;
                    p.detail.patch = Patch::default();
                    p.detail.files = changes;
                    p.checkpoints.active_diff = Some(ActiveCheckpointDiff {
                        req_id,
                        repo,
                        worktree_path,
                        left_label,
                        right_label,
                    });
                }
                if has_first {
                    self.load_patch(0, ConflictView::default(), w, cx);
                }
                cx.notify();
            }
            _ => {}
        }
    }

    /// 渲染嵌在 Git 中栏上部的「AI 编码检查点」紧凑面板（零新增一级菜单）。
    pub(super) fn render_checkpoints_panel(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        let busy = self.git_busy();
        let repositories = self
            .session
            .profile
            .as_ref()
            .map(|prof| prof.repositories.as_slice())
            .unwrap_or(&[]);
        let (req_hint, _) = Self::checkpoint_context(repositories, p);
        let mut panel = v_flex()
            .w_full()
            .max_h(px(230.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted.opacity(0.18));

        let mut bar = h_flex()
            .px_2()
            .py_1p5()
            .gap_1p5()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.55))
            .child(shell::icon("history").size(px(13.)))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("编码检查点"),
            )
            .when_some(req_hint.clone(), |el, rid| {
                el.child(shell::badge(rid, shell::Tone::Neutral, cx))
            })
            .child(div().flex_1())
            .child(
                Button::new("cp-refresh")
                    .xsmall()
                    .ghost()
                    .label("刷新")
                    .disabled(busy || p.checkpoints.loading)
                    .on_click(cx.listener(|v, _, w, cx| v.load_git_checkpoints(w, cx))),
            )
            .child(
                Button::new("cp-toggle-save")
                    .xsmall()
                    .primary()
                    .label("保存检查点")
                    .disabled(busy || req_hint.is_none())
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(p) = &mut v.git {
                            p.checkpoints.save_modal_open = !p.checkpoints.save_modal_open;
                            cx.notify();
                        }
                    })),
            )
            .child(
                shell::tool("cp-close", "x", "关闭检查点面板")
                    .xsmall()
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(p) = &mut v.git {
                            p.checkpoints.open = false;
                            cx.notify();
                        }
                    })),
            );
        if let Some(from_id) = p.checkpoints.compare_from {
            bar = bar.child(shell::badge(
                format!("起点 {}", &from_id.to_string()[..8]),
                shell::Tone::Primary,
                cx,
            ));
        }
        panel = panel.child(bar);

        if p.checkpoints.save_modal_open {
            let is_init = p.checkpoints.save_initial;
            panel = panel.child(
                h_flex()
                    .px_2()
                    .py_1p5()
                    .gap_1p5()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.55))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&p.checkpoints.save_summary).small()),
                    )
                    .child(
                        Button::new("cp-save-init-toggle")
                            .xsmall()
                            .when(is_init, |b| b.primary())
                            .when(!is_init, |b| b.outline())
                            .label("初始基线")
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.checkpoints.save_initial = !p.checkpoints.save_initial;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new("cp-save-confirm")
                            .xsmall()
                            .primary()
                            .disabled(busy)
                            .label("确认保存")
                            .on_click(cx.listener(|v, _, w, cx| v.save_manual_checkpoint(w, cx))),
                    ),
            );
        }

        let mut list = v_flex()
            .id("git-checkpoints-list")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .p_1p5()
            .gap_1();

        if p.checkpoints.loading {
            list = list.child(
                div()
                    .p_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("正在读取检查点…"),
            );
        } else if p.checkpoints.entries.is_empty() {
            list = list.child(
                div()
                    .p_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(if req_hint.is_some() {
                        "暂无检查点。可在首轮修改前点「保存检查点」留存基线，或由 AI 调用 checkpoint_create。"
                    } else {
                        "当前检出未关联需求编号，仅在需求工作树内启用检查点。"
                    }),
            );
        } else {
            let entries = &p.checkpoints.entries;
            for (idx, cp) in entries.iter().enumerate() {
                let cp_id = cp.id;
                let req_id = cp.req_id.clone();
                let repo = cp.repo.clone();
                let prev_id = entries[idx + 1..]
                    .iter()
                    .find(|e| e.req_id == cp.req_id && e.worktree_id == cp.worktree_id)
                    .map(|e| e.id);
                let is_anchor = p.checkpoints.compare_from == Some(cp_id);
                let round_label = if cp.is_initial || cp.coding_round == 0 {
                    format!("CP #{} 初始", cp.coding_round)
                } else {
                    format!("CP #{}", cp.coding_round)
                };
                let short_time = cp
                    .created_at
                    .chars()
                    .take(16)
                    .collect::<String>()
                    .replace('T', " ");
                let mut row = h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(if is_anchor {
                        cx.theme().primary.opacity(0.6)
                    } else {
                        cx.theme().border.opacity(0.45)
                    })
                    .bg(shell::elevated_bg(cx))
                    .child(shell::badge(
                        round_label,
                        if cp.is_initial {
                            shell::Tone::Primary
                        } else {
                            shell::Tone::Neutral
                        },
                        cx,
                    ))
                    .child(shell::badge(
                        cp.source.label(),
                        if cp.source == CheckpointSource::Ai {
                            shell::Tone::Primary
                        } else {
                            shell::Tone::Neutral
                        },
                        cx,
                    ))
                    .when_some(cp.spec_version, |r, v| {
                        r.child(shell::badge(format!("v{v}"), shell::Tone::Neutral, cx))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .child(format!("{} · {}", cp.summary, short_time)),
                    )
                    .child(shell::badge(
                        if cp.is_initial || cp.coding_round == 0 {
                            "基线".to_owned()
                        } else {
                            format!("{} 文件", cp.changed_files.len())
                        },
                        shell::Tone::Neutral,
                        cx,
                    ));

                if let Some(pid) = prev_id {
                    let (r1, rp1) = (req_id.clone(), repo.clone());
                    row = row.child(
                        Button::new(("cp-diff-prev", idx))
                            .xsmall()
                            .ghost()
                            .label("比上轮")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_checkpoint_diff(
                                    r1.clone(),
                                    rp1.clone(),
                                    CheckpointDiffMode::Between {
                                        from_id: pid,
                                        to_id: cp_id,
                                    },
                                    w,
                                    cx,
                                );
                            })),
                    );
                }
                if !cp.is_initial && cp.coding_round != 0 {
                    let (r2, rp2) = (req_id.clone(), repo.clone());
                    row = row.child(
                        Button::new(("cp-diff-init", idx))
                            .xsmall()
                            .ghost()
                            .label("比初始")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_checkpoint_diff(
                                    r2.clone(),
                                    rp2.clone(),
                                    CheckpointDiffMode::FromInitial { to_id: cp_id },
                                    w,
                                    cx,
                                );
                            })),
                    );
                }
                {
                    let (r3, rp3) = (req_id.clone(), repo.clone());
                    row = row.child(
                        Button::new(("cp-diff-wt", idx))
                            .xsmall()
                            .ghost()
                            .label("比工作树")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_checkpoint_diff(
                                    r3.clone(),
                                    rp3.clone(),
                                    CheckpointDiffMode::ToWorktree { from_id: cp_id },
                                    w,
                                    cx,
                                );
                            })),
                    );
                }
                if let Some(from_id) = p.checkpoints.compare_from
                    && from_id != cp_id
                {
                    let (r4, rp4) = (req_id.clone(), repo.clone());
                    row = row.child(
                        Button::new(("cp-diff-anchor", idx))
                            .xsmall()
                            .primary()
                            .label("与起点比")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_checkpoint_diff(
                                    r4.clone(),
                                    rp4.clone(),
                                    CheckpointDiffMode::Between {
                                        from_id,
                                        to_id: cp_id,
                                    },
                                    w,
                                    cx,
                                );
                            })),
                    );
                } else {
                    row = row.child(
                        Button::new(("cp-set-anchor", idx))
                            .xsmall()
                            .ghost()
                            .label(if is_anchor {
                                "取消起点"
                            } else {
                                "设起点"
                            })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.checkpoints.compare_from =
                                        if is_anchor { None } else { Some(cp_id) };
                                    cx.notify();
                                }
                            })),
                    );
                }
                list = list.child(row);
            }
        }
        panel.child(list)
    }
}
