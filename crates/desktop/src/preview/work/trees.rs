//! 需求页内按分工仓预览下一步。只有再点明确动作才提交当前操作号。

use super::*;
use gitspace_application::trees::{
    ClaimPlan, ObservedCleanupPlan, ResultState, Step, TreePlan, confirm_claim_worktree,
    confirm_observed_cleanup, confirm_tree, preview_claim_worktree, preview_observed_cleanup,
    preview_tree,
};

/// 当前仓的预览或局部阻因。另一仓仍可独立打开。
pub(in crate::preview) struct Panel {
    repo: String,
    sync: bool,
    plan: Result<TreePlan, String>,
    notice: Option<Result<String, String>>,
}

impl Panel {
    /// 上一步工作树操作是否已成功应用。
    pub(super) fn applied_ok(&self) -> bool {
        self.notice.as_ref().is_some_and(Result::is_ok)
    }

    /// 状态文字区分上一步已执行和下一步待批准。
    pub(super) fn status(&self) -> String {
        match &self.plan {
            Ok(p) if p.data().step == Step::Ready => {
                format!("{} · 已核对工作树和初始化记录", self.repo)
            }
            Ok(p) => format!(
                "{} · 待确认「{}」 · 仅当前仓当前步骤",
                self.repo,
                p.data().step.label()
            ),
            Err(_) => format!("{} · 请核对本仓阻因，其他仓可独立续作", self.repo),
        }
    }
}

/// 说明命令的结构化参数和风险，审批不包含白名单原文、地址或环境值。
fn effect(plan: &TreePlan) -> String {
    let data = plan.data();
    match &data.step {
        Step::Fixed(path) => format!(
            "将在 {} 检出现有模板，保留原分支和主目录。",
            data.root.join(path).display()
        ),
        Step::Fetch(track) => format!(
            "将访问 {} 的 {}，更新本地跟踪引用。下一步重新核对基线。",
            track.remote, track.branch
        ),
        Step::Advance => "将按原引用值核对后快进本地模板，保留全部历史。".into(),
        Step::Synchronize(checkout, method) => format!(
            "将在 {} 按 {method:?} 合流。可能生成合并提交或保留冲突。",
            data.root.join(&checkout.relative_path).display()
        ),
        Step::Create => format!(
            "将建立本地分支 {} 并检出。不会自动复制文件、安装或删除其他树。",
            data.layout.branch
        ),
        Step::Seed(path, false, _) => format!(
            "从主仓复制 {} 至任务树同路径，不覆盖已有文件。",
            path.display()
        ),
        Step::Seed(path, true, _) => format!(
            "将 {} 链接到主仓同路径。通过软链写入也会影响主仓。",
            path.display()
        ),
        Step::Initialize(args) | Step::Install(args) => {
            format!("将在任务树运行 {args:?}，可能执行仓内脚本、联网及改写文件，失败保留现场。")
        }
        Step::Ready => "原绑定、分支和初始化记录已核对。重新预览不会重复执行。".into(),
    }
}

impl WorkspacePreview {
    /// 完成一步后在同仓重新生成计划。刷新失败与已验证的副作用分别反馈。
    pub(super) fn plan_tree(
        &mut self,
        repo: String,
        sync: bool,
        approved: Option<TreePlan>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = self.board.as_ref().and_then(Board::page).cloned() else {
            return;
        };
        let entry = self.session.profile.as_ref().map(|p| p.workspace.clone());
        let expected_catalog = self.session.catalog.clone();
        let ws_key = page.document.key.workspace;
        let message = if approved.is_some() {
            "复核并执行本仓一步"
        } else {
            "核对任务树"
        };
        self.run(message, None, w, cx, move |db| {
            let live_catalog = db.load()?;
            if !live_catalog.same_workspace_entry(&expected_catalog, ws_key) {
                return Err(io::Error::other("工作区登记或仓库列表已变化，请刷新后重试"));
            }
            let reader = LocalWorkspace::new(db.clone(), live_catalog);
            let applied_ok = approved.is_some();
            let notice = approved.map(|p| {
                confirm_tree(&reader, &p)
                    .map(|r| format!("{} 已核实 · {}", p.data().step.label(), r.operation))
                    .map_err(|e| e.to_string())
            });
            // `confirm_tree` 若已推进需求至 `active`，须回读最新 `Page` 供后续 `preview_tree` 校验。
            let fresh_page = if notice.as_ref().is_some_and(Result::is_ok)
                && let Some(entry_ref) = entry.as_ref()
                && let Ok(VaultStatus::Ready(vault)) = db.inspect_vault(entry_ref)
                && let Ok(shelf) = vault.refresh(None, false)
            {
                shelf
                    .library
                    .find(&page.document.key)
                    .cloned()
                    .unwrap_or(page)
            } else {
                page
            };
            let sig = if applied_ok && notice.as_ref().is_some_and(Result::is_ok) {
                Some(db.emit_refresh_signal_with_paths(
                    ws_key,
                    &["work", "documents", "git"],
                    Some(&repo),
                    Some("confirm_tree"),
                    &[],
                ))
            } else {
                None
            };
            let plan = if fresh_page.document.state.as_deref() == Some("done") {
                gitspace_application::trees::preview_reopen(&reader, fresh_page, &repo, sync)
            } else {
                preview_tree(&reader, fresh_page, &repo, sync)
            }
            .map_err(|e| e.to_string());
            let out = Response::Review(Review::Trees(Box::new(Panel {
                repo,
                sync,
                plan,
                notice,
            })))
            .outcome();
            Ok(match sig {
                Some(s) => out.with_signal(s, &["work", "documents", "git"]),
                None => out,
            })
        });
    }

    /// 具体确认按钮不绑定回车。弹窗保存旧计划的副本，不能从页面拼装任意执行参数。
    fn ask_tree(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Review::Trees(panel)) = self.board.as_ref().and_then(|b| b.review.as_ref()) else {
            return;
        };
        let Ok(plan) = panel.plan.clone() else { return };
        let repo = panel.repo.clone();
        let sync = panel.sync;
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let title = format!("确认{}", plan.data().step.label());
        let scope = format!(
            "{} · 第 {} 轮 · {}",
            plan.data().task.key.id,
            plan.data().task.round,
            repo
        );
        let path = plan
            .data()
            .root
            .join(
                plan.data()
                    .tree
                    .as_ref()
                    .map_or(plan.data().layout.path.as_path(), |b| {
                        b.checkout.relative_path.as_path()
                    }),
            )
            .display()
            .to_string();
        let show_tech = cx.new(|_| false);
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let view = owner.clone();
            let approved = plan.clone();
            let repo = repo.clone();
            let cancel = Button::new("tree-check")
                .small()
                .label("返回核对")
                .on_click(|_, w, cx| w.close_dialog(cx));
            let run = Button::new("tree-accept")
                .primary()
                .small()
                .label(title.clone())
                .on_click(move |_, w, cx| {
                    w.close_dialog(cx);
                    let _ = view.update(cx, |v, cx| {
                        if !v.busy() && v.ticket == ticket {
                            v.plan_tree(repo.clone(), sync, Some(approved.clone()), w, cx)
                        }
                    });
                });
            dialog
                .width(px(620.))
                .title(title.clone())
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_kv_card(
                            &[("所属任务", scope.clone()), ("目标任务树", path.clone())],
                            true,
                            cx,
                        ))
                        .child(shell::dialog_notice(
                            "info",
                            effect(&plan),
                            shell::Tone::Neutral,
                            cx,
                        ))
                        .child(shell::dialog_fingerprint_toggle(
                            "tree-tech-toggle",
                            "技术核对与审计指纹",
                            show_tech.clone(),
                            vec![(1, "计划摘要", plan.digest().0.clone())],
                            vec![],
                            cx,
                        )),
                )
                .footer(DialogFooter::new().child(cancel).child(run))
        });
    }

    /// 分工表与单仓详情联动。更换同步选项总会撤销旧预览。
    pub(super) fn trees_body(&self, b: &Board, p: &Panel, w: &Window, cx: &Context<Self>) -> Div {
        let busy = self.busy();
        let mut list = v_flex()
            .id("tree-choices")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_1();
        if let Some(page) = b.page()
            && let Some(work) = &page.document.project
        {
            for (i, r) in work.repositories.iter().enumerate() {
                let name = r.repo.clone();
                let selected = p.repo == name;
                list = list.child(
                    shell::row(("tree-repo", i), selected, false, cx)
                        .flex_shrink_0()
                        .child(shell::text(
                            ("scope", i),
                            format!("{}   ·   {}", name, r.item),
                        ))
                        .when(!busy && !selected, |r| {
                            r.on_click(cx.listener(move |v, _, w, cx| {
                                v.plan_tree(name.clone(), false, None, w, cx)
                            }))
                        }),
                );
            }
        }
        let repo = p.repo.clone();
        let sync = p.sync;
        let mut top =
            shell::toolbar(cx)
                .child(shell::title(format!("工作树   /   {}", p.repo)))
                .child(
                    shell::tool("refresh-tree", "refresh-cw", "重新核对当前仓")
                        .disabled(busy)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.plan_tree(repo.clone(), sync, None, w, cx)
                        })),
                )
                .child(
                    Button::new("close-trees")
                        .small()
                        .ghost()
                        .label("返回")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, w, cx| v.cancel(w, cx))),
                );
        let mut body = v_flex()
            .id("tree-data")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1()
            .p_2();
        if let Some(result) = &p.notice {
            let (label, value) = match result {
                Ok(s) => ("上次执行", s),
                Err(s) => ("上次执行未通过", s),
            };
            body = body.child(shell::field(0, label, value.clone(), cx))
        }
        match &p.plan {
            Err(e) => {
                body = body.child(shell::field(1, "本仓暂停", e.clone(), cx));
                let rec_opt = b.page().and_then(|pg| {
                    b.recovery_for(&pg.document.key.id)
                        .iter()
                        .find(|r| r.repo == p.repo)
                });
                if let Some(info) = rec_opt {
                    let mut rec_actions = h_flex().w_full().flex_wrap().gap_2().px_3().py_1();
                    match &info.health {
                        RepoTreeHealth::StaleBinding { branch_exists, .. } => {
                            if *branch_exists {
                                let r_re = p.repo.clone();
                                rec_actions = rec_actions.child(
                                    Button::new("tree-err-reattach")
                                        .small()
                                        .primary()
                                        .disabled(busy)
                                        .label("重新挂载分支")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.preview_reattach_branch_ui(r_re.clone(), w, cx);
                                        })),
                                );
                            }
                            let r_rel = p.repo.clone();
                            rec_actions = rec_actions.child(
                                Button::new("tree-err-release")
                                    .small()
                                    .outline()
                                    .disabled(busy)
                                    .label("解除失效绑定")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.preview_release_stale_binding_ui(r_rel.clone(), w, cx);
                                    })),
                            );
                        }
                        RepoTreeHealth::ExistingBranchNoBinding { .. } => {
                            let r_re = p.repo.clone();
                            rec_actions = rec_actions.child(
                                Button::new("tree-err-mount")
                                    .small()
                                    .primary()
                                    .disabled(busy)
                                    .label("挂载已有分支")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.preview_reattach_branch_ui(r_re.clone(), w, cx);
                                    })),
                            );
                        }
                        _ => {}
                    }
                    rec_actions = rec_actions.child(
                        Button::new("tree-err-settle")
                            .small()
                            .outline()
                            .disabled(busy)
                            .label("外部交付结案")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.preview_external_settle_ui(w, cx);
                            })),
                    );
                    body = body.child(rec_actions);
                }
                if sync {
                    let name = p.repo.clone();
                    body = body.child(
                        Button::new("reset-option")
                            .small()
                            .outline()
                            .label("重新核对默认同步选项")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.plan_tree(name.clone(), false, None, w, cx)
                            })),
                    )
                }
            }
            Ok(plan) => {
                let data = plan.data();
                if let Some(origin) = &data.origin {
                    body = body
                        .child(shell::field(31, "原基线", origin.base.as_str().into(), cx))
                        .child(shell::field(
                            32,
                            "原保留分支",
                            format!("{} · {}", origin.branch, origin.tip.as_str()),
                            cx,
                        ))
                        .child(shell::field(
                            33,
                            "当前配置候选",
                            data.alternative.as_ref().map_or_else(
                                || "无可用候选".into(),
                                |v| format!("{} · {}", v.name, v.oid.as_str()),
                            ),
                            cx,
                        ))
                        .child(shell::field(
                            34,
                            "新轮测试来源",
                            format!(
                                "新起点可追溯 {} / {} 笔，仅说明历史可达，仍需重新验证。",
                                origin.carried.len(),
                                origin.tests.len()
                            ),
                            cx,
                        ));
                    if data.tree.is_none() {
                        let mut choices = h_flex().gap_2().px_3();
                        for (id, label, configured) in [
                            ("reuse-tip", "沿用保留点", false),
                            ("use-config", "改用当前配置", true),
                        ] {
                            let name = p.repo.clone();
                            choices = choices.child(
                                shell::pill(id, label.into(), configured == sync)
                                    .disabled(
                                        busy || configured == sync
                                            || configured && data.alternative.is_none(),
                                    )
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.plan_tree(name.clone(), configured, None, w, cx)
                                    })),
                            );
                        }
                        body = body.child(choices);
                    }
                }
                if data.step == Step::Ready && data.origin.is_some() {
                    top = top.child(
                        Button::new("round-check")
                            .small()
                            .primary()
                            .disabled(busy)
                            .label("核对各仓并重开")
                            .on_click(cx.listener(|v, _, w, cx| v.plan_round(w, cx))),
                    );
                } else if data.step == Step::Ready {
                    let repo = p.repo.clone();
                    top = top.child(
                        Button::new("review-tree")
                            .small()
                            .primary()
                            .disabled(busy)
                            .label("审阅")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_changes(repo.clone(), None, None, w, cx)
                            })),
                    );
                } else {
                    top = top.child(
                        Button::new("ask-tree")
                            .small()
                            .primary()
                            .disabled(busy)
                            .label(data.step.label())
                            .on_click(cx.listener(|v, _, w, cx| v.ask_tree(w, cx))),
                    );
                }
                let tree_rel = data.tree.as_ref().map_or(data.layout.path.as_path(), |b| {
                    b.checkout.relative_path.as_path()
                });
                let tree_dir = data.root.join(tree_rel);
                let tree_repo = p.repo.clone();
                let tree_branch = data
                    .tree
                    .as_ref()
                    .map_or_else(|| data.layout.branch.clone(), |b| b.branch.clone());
                let tree_exists = data.tree.is_some();
                if tree_exists {
                    let (ed_dir, ed_repo, ed_br) =
                        (tree_dir.clone(), tree_repo.clone(), tree_branch.clone());
                    let (tm_dir, tm_repo, tm_br) =
                        (tree_dir.clone(), tree_repo.clone(), tree_branch.clone());
                    top = top
                        .child(
                            Button::new("wt-open-editor")
                                .xsmall()
                                .outline()
                                .icon(shell::icon("code").size(px(12.)))
                                .tooltip("用默认编辑器打开此工作树")
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.open_path_in_external(
                                        ed_dir.clone(),
                                        &ed_repo,
                                        Some(&ed_br),
                                        None,
                                        false,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("wt-open-term")
                                .xsmall()
                                .outline()
                                .icon(shell::icon("square-terminal").size(px(12.)))
                                .tooltip("在默认终端打开此工作树")
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.open_path_in_external(
                                        tm_dir.clone(),
                                        &tm_repo,
                                        Some(&tm_br),
                                        None,
                                        true,
                                        cx,
                                    );
                                })),
                        );
                }
                body = body
                    .child(div().px_3().py_1().child(effect(plan)))
                    .child(shell::field(
                        1,
                        if data.tree.as_ref().is_some_and(|b| b.claimed) {
                            "任务树（已认领外部工作树）"
                        } else {
                            "任务树"
                        },
                        tree_dir.display().to_string(),
                        cx,
                    ))
                    .child(shell::field(2, "任务分支", tree_branch.clone(), cx));
                if let Some(base) = &data.base {
                    if base.optional && data.origin.is_none() {
                        let mut opts = h_flex().px_3().gap_2();
                        for (id, label, choice) in [
                            ("reuse-base", "沿用原基线", false),
                            ("update-base", "本次同步", true),
                        ] {
                            let name = p.repo.clone();
                            opts = opts.child(
                                shell::pill(id, label.into(), choice == sync)
                                    .disabled(busy || choice == sync)
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.plan_tree(name.clone(), choice, None, w, cx)
                                    })),
                            );
                        }
                        body = body.child(opts)
                    }
                    body = body
                        .child(shell::field(
                            3,
                            if base.suggested {
                                "建议基线 · 当前已提交的本地分支"
                            } else {
                                "已核实基线"
                            },
                            format!("{}   {}", base.name, base.oid.as_str()),
                            cx,
                        ))
                        .child(shell::field(
                            4,
                            "上游来源",
                            format!("{}   {}", base.upstream, base.source.as_str()),
                            cx,
                        ))
                        .child(shell::field(
                            5,
                            "位置与本次同步",
                            format!(
                                "{:?}   ·   {}",
                                base.placement,
                                base.method
                                    .map_or_else(|| "不执行合流".into(), |m| format!("{m:?}"))
                            ),
                            cx,
                        ));
                } else if let Some(tree) = &data.tree {
                    body = body.child(shell::field(3, "初始基线", tree.base.as_str().into(), cx));
                }
                body = body.child(shell::field(
                    6,
                    if data.tree.is_some() {
                        "任务树变更"
                    } else {
                        "主目录变更"
                    },
                    format!("{} 条", data.changes),
                    cx,
                ));
                for (i, (path, link)) in data.layout.files.iter().enumerate() {
                    body = body.child(shell::field(
                        100 + i,
                        if *link {
                            "软链 · 写入影响主仓"
                        } else {
                            "仅复制"
                        },
                        path.display().to_string(),
                        cx,
                    ))
                }
                for (i, (label, args)) in [
                    ("初始化", &data.layout.initialize),
                    ("安装", &data.layout.installer),
                ]
                .iter()
                .enumerate()
                {
                    if let Some(args) = args {
                        body = body.child(shell::field(7 + i, label, format!("{args:?}"), cx))
                    }
                }
                body = body.child(shell::field(9, "本仓配置摘要", data.config.0.clone(), cx));
                for r in &data.previous {
                    let state = match r.state {
                        ResultState::Started => "待核实",
                        ResultState::Failed => "失败",
                        ResultState::Verified => "已核实",
                    };
                    body = body.child(
                        div()
                            .px_3()
                            .text_xs()
                            .child(format!("{}   ·   {state}   ·   {}", r.step, r.operation)),
                    )
                }
            }
        }
        let wide = self.docked(w) && w.viewport_size().width >= px(1140.);
        let repos = shell::panel(cx)
            .child(shell::toolbar(cx).child(shell::title("分工仓")))
            .child(list);
        let info = shell::panel(cx).flex_1().child(top).child(body);
        if wide {
            h_flex()
                .h_full()
                .min_w_0()
                .flex_1()
                .gap_2()
                .child(repos.w(px(200.)))
                .child(info)
        } else {
            v_flex()
                .h_full()
                .min_w_0()
                .flex_1()
                .gap_2()
                .child(repos.h(px(118.)))
                .child(info)
        }
    }

    /// 预览将既有观测工作树显式认领入当前受管研发需求（两阶段确认，不自动认领）。
    pub(super) fn preview_claim_observed_tree(
        &mut self,
        repo: String,
        abs_path: PathBuf,
        branch: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(page), Ok(db), Some(prof)) = (
            self.board.as_ref().and_then(Board::page).cloned(),
            self.workspace_db(),
            self.session.profile.clone(),
        ) else {
            return;
        };
        let ws_root = prof.workspace.root.path.clone();
        let catalog = self.session.catalog.clone();
        let ticket = self.ticket;
        let task = cx.background_spawn(async move {
            let rel = abs_path
                .strip_prefix(&ws_root)
                .map(Path::to_path_buf)
                .or_else(|_| {
                    ws_root.canonicalize().and_then(|c| {
                        abs_path.canonicalize().and_then(|a| {
                            a.strip_prefix(&c)
                                .map(Path::to_path_buf)
                                .map_err(io::Error::other)
                        })
                    })
                })
                .map_err(|_| io::Error::other("待认领工作树不在当前工作区内"))?;
            let port = LocalWorkspace::new(db, catalog);
            preview_claim_worktree(&port, page, &repo, &rel, &branch)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.ticket != ticket {
                        return;
                    }
                    match res {
                        Ok(plan) => v.confirm_claim_observed_dialog(plan, w, cx),
                        Err(e) => {
                            v.error = Some(format!("认领预检未通过 · {e}"));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    /// 显式弹出「认领观测工作树」确认框，用户点击后才写入受管 `Journal`。
    fn confirm_claim_observed_dialog(
        &self,
        plan: ClaimPlan,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let rel = plan.relative_path().display().to_string();
        let branch = plan.branch().to_owned();
        let base = plan.base().short().to_owned();
        let req_id = plan.task().key.id.clone();
        let show_tech = cx.new(|_| false);
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o = owner.clone();
            let p = plan.clone();
            let req_id_ok = req_id.clone();
            dialog
                .width(px(600.))
                .title(format!("认领观测工作树 · {req_id}"))
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_kv_card(
                            &[
                                ("工作树路径", rel.clone()),
                                ("实际分支", branch.clone()),
                                ("当前提交", base.clone()),
                            ],
                            true,
                            cx,
                        ))
                        .child(shell::dialog_notice(
                            "info",
                            "确认后将写入 verified 的 create 收据及 claimed: true 受管绑定，后续受管审阅/交付将沿用该路径与分支，不移动文件或切换分支。",
                            shell::Tone::Neutral,
                            cx,
                        ))
                        .child(shell::dialog_fingerprint_toggle(
                            "claim-tech-toggle",
                            "技术核对指纹",
                            show_tech.clone(),
                            vec![(1, "认领摘要", plan.digest().0.clone())],
                            vec![],
                            cx,
                        )),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("claim-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("claim-confirm")
                                .small()
                                .primary()
                                .label("确认认领纳入受管")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        let Ok(db) = v.workspace_db() else { return };
                                        let expected_catalog = v.session.catalog.clone();
                                        let ws_key = p.task().key.workspace;
                                        let plan_run = p.clone();
                                        let rid = req_id_ok.clone();
                                        let bg = cx.background_spawn(async move {
                                            let live_catalog = db.load()?;
                                            if !live_catalog
                                                .same_workspace_entry(&expected_catalog, ws_key)
                                            {
                                                return Err(io::Error::other(
                                                    "工作区登记或仓库列表已变化，请刷新后重试",
                                                ));
                                            }
                                            let port = LocalWorkspace::new(db, live_catalog);
                                            confirm_claim_worktree(&port, &plan_run)
                                        });
                                        cx.spawn_in(w, async move |owner2, cx| {
                                            let res = bg.await;
                                            let _ = cx.update(|w, cx| {
                                                let _ = owner2.update(cx, |v, cx| {
                                                    if v.ticket != ticket {
                                                        return;
                                                    }
                                                    match res {
                                                        Ok(_) => {
                                                            v.error = None;
                                                            v.receipt = Some(format!(
                                                                "已将观测工作树认领纳入需求 {rid}"
                                                            ));
                                                            v.read_work(false, w, cx);
                                                        }
                                                        Err(e) => {
                                                            v.error =
                                                                Some(format!("认领失败 · {e}"));
                                                        }
                                                    }
                                                    cx.notify();
                                                });
                                            });
                                        })
                                        .detach();
                                    });
                                }),
                        ),
                )
        });
    }

    /// 预览安全清理未纳管的观测/闲置工作树（仅删目录并保留分支，绝不 `--force`）。
    pub(super) fn preview_cleanup_observed_tree(
        &mut self,
        repo: String,
        abs_path: PathBuf,
        branch: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Ok(db), Some(prof)) = (self.workspace_db(), self.session.profile.clone()) else {
            return;
        };
        let Some(primary) = prof
            .repositories
            .iter()
            .find(|r| r.relative_path.display().to_string() == repo)
            .cloned()
        else {
            self.error = Some(format!("未找到已登记仓库：{repo}"));
            cx.notify();
            return;
        };
        let ws_root = prof.workspace.root.path.clone();
        let catalog = self.session.catalog.clone();
        let ticket = self.ticket;
        let task = cx.background_spawn(async move {
            let rel = abs_path
                .strip_prefix(&ws_root)
                .map(Path::to_path_buf)
                .or_else(|_| {
                    ws_root.canonicalize().and_then(|c| {
                        abs_path.canonicalize().and_then(|a| {
                            a.strip_prefix(&c)
                                .map(Path::to_path_buf)
                                .map_err(io::Error::other)
                        })
                    })
                })
                .map_err(|_| io::Error::other("目标工作树不在当前工作区内"))?;
            let port = LocalWorkspace::new(db, catalog);
            preview_observed_cleanup(&port, primary, &rel, &branch)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.ticket != ticket {
                        return;
                    }
                    match res {
                        Ok(plan) => v.confirm_cleanup_observed_dialog(plan, w, cx),
                        Err(e) => {
                            v.error = Some(format!("清理预检失败 · {e}"));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    /// 弹出安全清理确认框：若存在脏改动/未跟踪/忽略材料/受管绑定，则明确展示阻因并禁用确认按钮。
    fn confirm_cleanup_observed_dialog(
        &self,
        plan: ObservedCleanupPlan,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let st = plan.state().clone();
        let allowed = plan.allowed();
        let blocked = plan.blocked_reason().map(str::to_owned);
        let rel = st.relative_path.display().to_string();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o = owner.clone();
            let p = plan.clone();
            let mut body = v_flex().w_full().gap_2p5().child(shell::dialog_kv_card(
                &[
                    ("工作树路径", rel.clone()),
                    ("保留分支", st.branch.clone()),
                    ("当前提交", st.head.short().to_owned()),
                    (
                        "工作区状态",
                        format!(
                            "脏改动 {} · 未跟踪 {} · 忽略材料 {}",
                            st.dirty_count,
                            st.untracked_count,
                            if st.has_ignored { "有" } else { "无" }
                        ),
                    ),
                ],
                true,
                cx,
            ));
            if let Some(reason) = &blocked {
                body = body.child(shell::dialog_notice(
                    "shield-alert",
                    format!("已阻止移除：{reason}。"),
                    shell::Tone::Danger,
                    cx,
                ));
            } else {
                body = body.child(shell::dialog_notice(
                    "info",
                    "将执行安全 git worktree remove（绝不 --force），仅移除目录并完整保留本地分支与提交历史。",
                    shell::Tone::Warning,
                    cx,
                ));
            }
            dialog
                .width(px(580.))
                .title(if allowed {
                    "确认安全清理工作树（保留分支）"
                } else {
                    "工作树暂不可安全清理"
                })
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("obs-clean-cancel")
                                .small()
                                .label("关闭")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .when(allowed, |f| {
                            f.child(
                                Button::new("obs-clean-confirm")
                                    .small()
                                    .danger()
                                    .label("移除目录并保留分支")
                                    .on_click(move |_, w, cx| {
                                        w.close_dialog(cx);
                                        let _ = o.update(cx, |v, cx| {
                                            if v.ticket != ticket {
                                                return;
                                            }
                                            let Ok(db) = v.workspace_db() else { return };
                                            let catalog = v.session.catalog.clone();
                                            let plan_run = p.clone();
                                            let repo_rel = plan_run
                                                .primary()
                                                .relative_path
                                                .display()
                                                .to_string();
                                            let bg = cx.background_spawn(async move {
                                                let port = LocalWorkspace::new(db, catalog);
                                                confirm_observed_cleanup(&port, &plan_run)
                                            });
                                            cx.spawn_in(w, async move |owner2, cx| {
                                                let res = bg.await;
                                                let _ = cx.update(|w, cx| {
                                                    let _ = owner2.update(cx, |v, cx| {
                                                        if v.ticket != ticket {
                                                            return;
                                                        }
                                                        match res {
                                                            Ok(()) => {
                                                                v.error = None;
                                                                v.receipt = Some(
                                                                    "已安全移除工作树目录并保留本地分支".into(),
                                                                );
                                                                v.dispatch_domain_event(
                                                                    crate::preview::runtime::DomainEvent::GitHeadChanged {
                                                                        repo_rel,
                                                                    },
                                                                    w,
                                                                    cx,
                                                                );
                                                                v.read_work(false, w, cx);
                                                            }
                                                            Err(e) => {
                                                                v.error = Some(format!(
                                                                    "安全清理失败 · {e}"
                                                                ));
                                                            }
                                                        }
                                                        cx.notify();
                                                    });
                                                });
                                            })
                                            .detach();
                                        });
                                    }),
                            )
                        }),
                )
        });
    }

    /// 预检并弹出「解除失效受管绑定」两阶段确认对话框（仅清理僵尸绑定，绝不删分支）。
    pub(super) fn preview_release_stale_binding_ui(
        &mut self,
        repo: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(page), Ok(db)) = (
            self.board.as_ref().and_then(Board::page).cloned(),
            self.workspace_db(),
        ) else {
            return;
        };
        let catalog = self.session.catalog.clone();
        let ticket = self.ticket;
        let bg = cx.background_spawn(async move {
            let port = LocalWorkspace::new(db, catalog);
            preview_release_stale_binding(&port, page, &repo)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = bg.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.ticket != ticket {
                        return;
                    }
                    match res {
                        Ok(plan) => v.confirm_release_stale_dialog(plan, w, cx),
                        Err(e) => {
                            v.error = Some(format!("解除失效绑定预检未通过 · {e}"));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    fn confirm_release_stale_dialog(
        &self,
        plan: gitspace_application::trees::StaleBindingReleasePlan,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let req_id = plan.task().key.id.clone();
        let rel_path = plan.binding().checkout.relative_path.display().to_string();
        let branch = plan.binding().branch.clone();
        let branch_state = match (plan.branch_exists(), plan.branch_head()) {
            (true, Some(h)) => format!("仍保留（{}）", h.short()),
            _ => "本地分支已不存在".into(),
        };
        let show_tech = cx.new(|_| false);
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o = owner.clone();
            let p = plan.clone();
            let rid = req_id.clone();
            dialog
                .width(px(600.))
                .title(format!("解除失效受管绑定 · {req_id}"))
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_kv_card(
                            &[
                                ("失效路径", rel_path.clone()),
                                ("原受管分支", branch.clone()),
                                ("本地分支状态", branch_state.clone()),
                            ],
                            true,
                            cx,
                        ))
                        .child(shell::dialog_notice(
                            "info",
                            "仅移除台账中指向已删除目录的失效绑定并写入收据，不删除任何本地分支或提交；解除后可重新挂载分支或执行外部交付结案。",
                            shell::Tone::Neutral,
                            cx,
                        ))
                        .child(shell::dialog_fingerprint_toggle(
                            "release-stale-tech",
                            "技术核对指纹",
                            show_tech.clone(),
                            vec![(1, "解绑摘要", plan.digest().0.clone())],
                            vec![],
                            cx,
                        )),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("release-stale-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("release-stale-confirm")
                                .small()
                                .danger()
                                .label("确认解除失效绑定")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        let Ok(db) = v.workspace_db() else { return };
                                        let expected_catalog = v.session.catalog.clone();
                                        let ws_key = p.task().key.workspace;
                                        let plan_run = p.clone();
                                        let rid_ok = rid.clone();
                                        let bg = cx.background_spawn(async move {
                                            let live_catalog = db.load()?;
                                            if !live_catalog
                                                .same_workspace_entry(&expected_catalog, ws_key)
                                            {
                                                return Err(io::Error::other(
                                                    "工作区登记或仓库列表已变化，请刷新后重试",
                                                ));
                                            }
                                            let port = LocalWorkspace::new(db, live_catalog);
                                            confirm_release_stale_binding(&port, &plan_run)
                                        });
                                        cx.spawn_in(w, async move |owner2, cx| {
                                            let res = bg.await;
                                            let _ = cx.update(|w, cx| {
                                                let _ = owner2.update(cx, |v, cx| {
                                                    if v.ticket != ticket {
                                                        return;
                                                    }
                                                    match res {
                                                        Ok(_) => {
                                                            v.error = None;
                                                            v.receipt = Some(format!(
                                                                "已解除需求 {rid_ok} 的失效受管绑定（已保留本地分支）"
                                                            ));
                                                            if let Some(b) = &mut v.board {
                                                                b.delivery_error = None;
                                                                b.review = None;
                                                            }
                                                            v.read_work(false, w, cx);
                                                        }
                                                        Err(e) => {
                                                            v.error = Some(format!(
                                                                "解除失效绑定失败 · {e}"
                                                            ));
                                                        }
                                                    }
                                                    cx.notify();
                                                });
                                            });
                                        })
                                        .detach();
                                    });
                                }),
                        ),
                )
        });
    }

    /// 预检并弹出「重新挂载既有本地分支」两阶段确认对话框（`git worktree add` 检出已有分支）。
    pub(super) fn preview_reattach_branch_ui(
        &mut self,
        repo: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(page), Ok(db)) = (
            self.board.as_ref().and_then(Board::page).cloned(),
            self.workspace_db(),
        ) else {
            return;
        };
        let catalog = self.session.catalog.clone();
        let ticket = self.ticket;
        let bg = cx.background_spawn(async move {
            let port = LocalWorkspace::new(db, catalog);
            preview_reattach_existing_branch(&port, page, &repo)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = bg.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.ticket != ticket {
                        return;
                    }
                    match res {
                        Ok(plan) => v.confirm_reattach_branch_dialog(plan, w, cx),
                        Err(e) => {
                            v.error = Some(format!("挂载已有分支预检未通过 · {e}"));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    fn confirm_reattach_branch_dialog(
        &self,
        plan: gitspace_application::trees::ReattachBranchPlan,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let req_id = plan.task().key.id.clone();
        let branch = plan.branch().to_owned();
        let head = plan.head().short().to_owned();
        let base = plan.base().short().to_owned();
        let rel = plan.relative_path().display().to_string();
        let replaces = plan.replaces_stale();
        let show_tech = cx.new(|_| false);
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o = owner.clone();
            let p = plan.clone();
            let rid = req_id.clone();
            dialog
                .width(px(620.))
                .title(format!("挂载已有本地分支 · {req_id}"))
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(shell::dialog_kv_card(
                            &[
                                ("本地分支", branch.clone()),
                                ("分支尖端", head.clone()),
                                ("记录基线", base.clone()),
                                ("挂载相对路径", rel.clone()),
                                (
                                    "替换失效绑定",
                                    if replaces { "是" } else { "否（新增绑定）" }.into(),
                                ),
                            ],
                            true,
                            cx,
                        ))
                        .child(shell::dialog_notice(
                            "info",
                            "将使用现有本地分支直接检出工作树（不会重置分支提交），核验双向指针后写入受管绑定并自动进入进行中。",
                            shell::Tone::Neutral,
                            cx,
                        ))
                        .child(shell::dialog_fingerprint_toggle(
                            "reattach-tech",
                            "技术核对指纹",
                            show_tech.clone(),
                            vec![(1, "重挂摘要", plan.digest().0.clone())],
                            vec![],
                            cx,
                        )),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("reattach-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("reattach-confirm")
                                .small()
                                .primary()
                                .label("确认挂载并纳入受管")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        let Ok(db) = v.workspace_db() else { return };
                                        let expected_catalog = v.session.catalog.clone();
                                        let ws_key = p.task().key.workspace;
                                        let plan_run = p.clone();
                                        let rid_ok = rid.clone();
                                        let bg = cx.background_spawn(async move {
                                            let live_catalog = db.load()?;
                                            if !live_catalog
                                                .same_workspace_entry(&expected_catalog, ws_key)
                                            {
                                                return Err(io::Error::other(
                                                    "工作区登记或仓库列表已变化，请刷新后重试",
                                                ));
                                            }
                                            let port = LocalWorkspace::new(db, live_catalog);
                                            confirm_reattach_existing_branch(&port, &plan_run)
                                        });
                                        cx.spawn_in(w, async move |owner2, cx| {
                                            let res = bg.await;
                                            let _ = cx.update(|w, cx| {
                                                let _ = owner2.update(cx, |v, cx| {
                                                    if v.ticket != ticket {
                                                        return;
                                                    }
                                                    match res {
                                                        Ok(_) => {
                                                            v.error = None;
                                                            v.receipt = Some(format!(
                                                                "已挂载需求 {rid_ok} 的本地分支并纳入受管"
                                                            ));
                                                            if let Some(b) = &mut v.board {
                                                                b.delivery_error = None;
                                                                b.review = None;
                                                            }
                                                            v.read_work(false, w, cx);
                                                        }
                                                        Err(e) => {
                                                            v.error = Some(format!(
                                                                "挂载已有分支失败 · {e}"
                                                            ));
                                                        }
                                                    }
                                                    cx.notify();
                                                });
                                            });
                                        })
                                        .detach();
                                    });
                                }),
                        ),
                )
        });
    }

    /// 预检并弹出「人工核对外部交付并结案 / 终止关闭」两阶段确认对话框。
    pub(super) fn preview_external_settle_ui(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let (Some(page), Ok(db)) = (
            self.board.as_ref().and_then(Board::page).cloned(),
            self.workspace_db(),
        ) else {
            return;
        };
        let catalog = self.session.catalog.clone();
        let ticket = self.ticket;
        let bg = cx.background_spawn(async move {
            let port = LocalWorkspace::new(db, catalog);
            port.preview_external_settle(&page).map(|p| (page, p))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = bg.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.ticket != ticket {
                        return;
                    }
                    match res {
                        Ok((page, preview)) => {
                            v.confirm_external_settle_dialog(page, preview, w, cx)
                        }
                        Err(e) => {
                            v.error = Some(format!("外部交付结案预检未通过 · {e}"));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    fn confirm_external_settle_dialog(
        &self,
        page: Arc<Page>,
        preview: ExternalSettlePreview,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui_kit::component::input::{Input, Textarea};
        let owner = cx.weak_entity();
        let ticket = self.ticket;
        let mode_state = cx.new(|_| ExternalSettleMode::ExternalDelivered);
        let evidence_state = cx.new(|cx| {
            TextareaState::new(w, cx)
                .rows(3)
                .placeholder("填写已核对的提交号/分支/验证范围，或取消/作废原因")
        });
        let remaining_state = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("未覆盖项（无请填写「无」）")
                .default_value("无".to_owned())
        });
        let err_state: Entity<Option<String>> = cx.new(|_| None);
        let show_tech = cx.new(|_| false);
        let blocked = !preview.blocked_reasons.is_empty();
        let req_id = preview.req_id.clone();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o = owner.clone();
            let p_page = page.clone();
            let prev = preview.clone();
            let mode = *mode_state.read(cx);
            let mode_set_ok = mode_state.clone();
            let mode_set_cancel = mode_state.clone();
            let ev_inp = evidence_state.clone();
            let rem_inp = remaining_state.clone();
            let err_read = err_state.read(cx).clone();
            let err_write = err_state.clone();
            let rid = req_id.clone();

            let mut facts_card = v_flex()
                .w_full()
                .rounded(px(6.))
                .border_1()
                .border_color(cx.theme().border.opacity(0.65))
                .p_2()
                .gap_1();
            for r in &preview.repos {
                let state_tag = if r.live_blocked_reason.is_some() {
                    ("有阻因", shell::Tone::Danger)
                } else if r.has_stale_binding {
                    ("失效绑定待清", shell::Tone::Warning)
                } else if r.has_live_worktree {
                    ("活跃干净树", shell::Tone::Neutral)
                } else {
                    ("无活跃工作树", shell::Tone::Success)
                };
                facts_card = facts_card.child(
                    v_flex()
                        .w_full()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(shell::badge(r.repo.clone(), shell::Tone::Primary, cx))
                                .child(shell::badge(state_tag.0, state_tag.1, cx))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(format!("{} · {}", r.branch, r.head.short())),
                                ),
                        )
                        .when_some(r.live_blocked_reason.clone(), |c, reason| {
                            c.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .whitespace_normal()
                                    .child(reason),
                            )
                        }),
                );
            }

            let mut body = v_flex().w_full().gap_3().child(facts_card);
            if blocked {
                body = body.child(shell::dialog_notice(
                    "shield-alert",
                    format!(
                        "存在未收尾阻因，请先清理或提交后再结案：{}",
                        preview.blocked_reasons.join("；")
                    ),
                    shell::Tone::Danger,
                    cx,
                ));
            }
            body = body
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            shell::pill(
                                "settle-mode-delivered",
                                "已外部交付并人工验收结案".into(),
                                mode == ExternalSettleMode::ExternalDelivered,
                            )
                            .on_click(move |_, w, cx| {
                                mode_set_ok.update(cx, |m, cx| {
                                    *m = ExternalSettleMode::ExternalDelivered;
                                    cx.notify();
                                });
                                w.refresh();
                            }),
                        )
                        .child(
                            shell::pill(
                                "settle-mode-cancelled",
                                "终止 / 作废关闭（不标记验收通过）".into(),
                                mode == ExternalSettleMode::CancelledOrAbandoned,
                            )
                            .on_click(move |_, w, cx| {
                                mode_set_cancel.update(cx, |m, cx| {
                                    *m = ExternalSettleMode::CancelledOrAbandoned;
                                    cx.notify();
                                });
                                w.refresh();
                            }),
                        ),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(match mode {
                                    ExternalSettleMode::ExternalDelivered => {
                                        "交付与人工验收依据（必填，将写入证据与收据）"
                                    }
                                    ExternalSettleMode::CancelledOrAbandoned => {
                                        "终止 / 作废原因（必填，保持 acceptance: pending）"
                                    }
                                }),
                        )
                        .child(Textarea::new(&evidence_state).h(px(92.))),
                )
                .when(mode == ExternalSettleMode::ExternalDelivered, |b| {
                    b.child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("未覆盖项（必填，无则填「无」）"),
                            )
                            .child(Input::new(&remaining_state).small()),
                    )
                })
                .when_some(err_read, |b, msg| {
                    b.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .whitespace_normal()
                            .child(msg),
                    )
                })
                .child(shell::dialog_fingerprint_toggle(
                    "external-settle-tech",
                    "技术核对指纹",
                    show_tech.clone(),
                    vec![(1, "预检摘要", preview.digest.0.clone())],
                    vec![],
                    cx,
                ));

            dialog
                .width(px(640.))
                .title(format!("人工核对结案 · {req_id}"))
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("settle-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("settle-confirm")
                                .small()
                                .when(mode == ExternalSettleMode::ExternalDelivered, |btn| {
                                    btn.primary()
                                })
                                .when(mode == ExternalSettleMode::CancelledOrAbandoned, |btn| {
                                    btn.danger()
                                })
                                .disabled(blocked)
                                .label(match mode {
                                    ExternalSettleMode::ExternalDelivered => {
                                        "确认外部交付结案"
                                    }
                                    ExternalSettleMode::CancelledOrAbandoned => "确认终止关闭",
                                })
                                .on_click(move |_, w, cx| {
                                    let ev_text = ev_inp.read(cx).value().to_string();
                                    let rem_text = rem_inp.read(cx).value().to_string();
                                    if ev_text.trim().is_empty() {
                                        err_write.update(cx, |e, cx| {
                                            *e = Some("请填写依据或原因".into());
                                            cx.notify();
                                        });
                                        return;
                                    }
                                    if mode == ExternalSettleMode::ExternalDelivered
                                        && rem_text.trim().is_empty()
                                    {
                                        err_write.update(cx, |e, cx| {
                                            *e = Some("请填写未覆盖项（无则填「无」）".into());
                                            cx.notify();
                                        });
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if v.ticket != ticket {
                                            return;
                                        }
                                        let Ok(db) = v.workspace_db() else { return };
                                        let expected_catalog = v.session.catalog.clone();
                                        let ws_key = p_page.document.key.workspace;
                                        let page_run = p_page.clone();
                                        let digest = prev.digest.clone();
                                        let rid_ok = rid.clone();
                                        let bg = cx.background_spawn(async move {
                                            let live_catalog = db.load()?;
                                            if !live_catalog
                                                .same_workspace_entry(&expected_catalog, ws_key)
                                            {
                                                return Err(io::Error::other(
                                                    "工作区登记或仓库列表已变化，请刷新后重试",
                                                ));
                                            }
                                            let port = LocalWorkspace::new(db, live_catalog);
                                            port.confirm_external_settle(
                                                page_run, &digest, mode, &ev_text, &rem_text,
                                            )
                                        });
                                        cx.spawn_in(w, async move |owner2, cx| {
                                            let res = bg.await;
                                            let _ = cx.update(|w, cx| {
                                                let _ = owner2.update(cx, |v, cx| {
                                                    if v.ticket != ticket {
                                                        return;
                                                    }
                                                    match res {
                                                        Ok((_, released)) => {
                                                            v.error = None;
                                                            v.receipt = Some(if released > 0 {
                                                                format!(
                                                                    "需求 {rid_ok} 已{}（同步清理 {released} 个失效绑定）",
                                                                    mode.label()
                                                                )
                                                            } else {
                                                                format!(
                                                                    "需求 {rid_ok} 已{}",
                                                                    mode.label()
                                                                )
                                                            });
                                                            if let Some(b) = &mut v.board {
                                                                b.delivery_error = None;
                                                                b.review = None;
                                                            }
                                                            v.read_work(false, w, cx);
                                                        }
                                                        Err(e) => {
                                                            v.error = Some(format!(
                                                                "结案失败 · {e}"
                                                            ));
                                                        }
                                                    }
                                                    cx.notify();
                                                });
                                            });
                                        })
                                        .detach();
                                    });
                                }),
                        ),
                )
        });
    }
}
