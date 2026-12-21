//! CI/CD 扩展交互弹窗：发布分支与挑提交（含线上版本对比）、外部独立 Bash 脚本解析与受控运行、服务器快捷运维与回滚确认。

use super::{
    cicd::{LogViewTab, split_argv_pub},
    *,
};
use gitspace_workspace::{
    BranchCompareReport, CdToolOverrides, CicdSource, CommitDeployStatus, DeployedVersionInfo,
    EnvServerCredentials, ParsedBashScript, ReleaseCheckoutStrategy, RemoteOpKind, SecretScrubber,
    compare_target_with_deployed, discover_bash_deploy_scripts, execute_external_bash_script,
    execute_remote_op, load_env_from_conf, normalize_conf_prefix, suggest_config_from_bash_script,
};
use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Input, InputState},
    switch::Switch,
};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    rc::Rc,
    sync::{Arc, atomic::AtomicBool},
    time::{SystemTime, UNIX_EPOCH},
};

/// 挑提交发布分支对话框的交互草稿状态。
#[derive(Clone, Debug)]
struct ReleasePickerDraft {
    /// `false` = 开发分支最新；`true` = 挑提交新建发布分支。
    selective_mode: bool,
    fetch_remote: bool,
    /// `0` = 复用独立部署目录，`1` = 按需隔离工作树，`2` = 原地检出。
    strategy_kind: u8,
    allow_clean_reset: bool,
    keep_worktree: bool,
    keep_branch: bool,
    /// 当前被剔除的提交 OID 集合。
    dropped_oids: BTreeSet<String>,
}

/// 构造默认新建发布分支名：`release/<env>/<unix_ts>`。
fn default_release_branch_name(env_id: &str) -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let safe_env: String = env_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!(
        "release/{}/{}",
        if safe_env.is_empty() {
            "env"
        } else {
            &safe_env
        },
        ts
    )
}

/// 简易切分外部脚本命令行参数（不经 shell）。
fn split_script_args(raw: &str) -> Vec<String> {
    split_argv_pub(raw)
}

impl WorkspacePreview {
    /// 在后台执行线上版本识别与开发分支对比，完成后打开「发布分支 / 挑提交」交互弹窗。
    pub(super) fn open_release_branch_dialog(
        &mut self,
        idx: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Ok(db), Some(ops)) = (self.workspace_db(), &self.ops) else {
            return;
        };
        let Some(target) = ops.cicd.config.targets.get(idx).cloned() else {
            return;
        };
        let Some(choice) = ops.cicd.choices.get(&target.repo_rel).cloned() else {
            return;
        };
        let env_id = ops
            .cicd
            .current_env()
            .map(|e| e.id.clone())
            .unwrap_or_else(|| "test".into());
        let dev_branch = target
            .dev_branch
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                choice
                    .checkouts
                    .iter()
                    .find(|c| c.is_primary)
                    .map(|c| c.branch.clone())
                    .filter(|b| !b.is_empty() && b != "当前" && b != "游离")
            })
            .unwrap_or_else(|| "main".into());
        let (log_root, _, _) = db.resolve_cicd_dirs(ops.key, &ops.cicd.config);
        let mut log_roots = vec![log_root];
        for sc in &ops.cicd.bash_scripts {
            for ld in &sc.log_dirs {
                let p = PathBuf::from(ld);
                if !log_roots.contains(&p) {
                    log_roots.push(p);
                }
            }
        }
        let runs = ops.cicd.runs.clone();
        let repo_root = choice.repo_root.clone();
        let repo_rel = target.repo_rel.clone();
        let target_id = target.id.clone();

        self.receipt = Some(format!("正在对比 {} 的线上部署版本…", target.label));
        cx.notify();

        let dev_ref_query = dev_branch.clone();
        let env_query = env_id.clone();
        let task = cx.background_executor().spawn(async move {
            compare_target_with_deployed(
                &repo_root,
                &dev_ref_query,
                &runs,
                &log_roots,
                &env_query,
                &repo_rel,
                &target_id,
                40,
            )
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| match res {
                    Ok((deployed, report)) => {
                        v.receipt = None;
                        v.open_release_branch_dialog_loaded(
                            idx, env_id, dev_branch, deployed, report, w, cx,
                        );
                    }
                    Err(e) => {
                        v.error = Some(format!("对比开发分支与线上版本失败 · {e}"));
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 展示已加载线上对比结果的「发布分支 / 挑提交」交互弹窗。
    #[allow(clippy::too_many_arguments)]
    fn open_release_branch_dialog_loaded(
        &mut self,
        idx: usize,
        env_id: String,
        dev_branch: String,
        deployed: Option<DeployedVersionInfo>,
        report: BranchCompareReport,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.config.targets.get(idx))
            .cloned()
        else {
            return;
        };
        let initial_dropped: BTreeSet<String> = report
            .commits
            .iter()
            .filter(|c| c.previously_dropped)
            .map(|c| c.commit.oid.clone())
            .collect();
        let prev_dropped_snapshot = initial_dropped.clone();
        let default_reusable = target.reusable_deploy_dir.clone().unwrap_or_default();
        let initial_strategy = if !default_reusable.is_empty() { 0 } else { 1 };

        let draft = Rc::new(RefCell::new(ReleasePickerDraft {
            selective_mode: false,
            fetch_remote: true,
            strategy_kind: initial_strategy,
            allow_clean_reset: true,
            keep_worktree: false,
            keep_branch: true,
            dropped_oids: initial_dropped,
        }));

        let remote_in =
            cx.new(|cx| InputState::new(w, cx).default_value(target.remote_name.clone()));
        let dev_in = cx.new(|cx| InputState::new(w, cx).default_value(dev_branch));
        let new_br_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(default_release_branch_name(&env_id))
                .placeholder("release/<env>/<ts>")
        });
        let reusable_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(default_reusable)
                .placeholder("未纳管独立部署克隆目录绝对路径（保留 .gitignore 缓存）")
        });

        let repo_rel = target.repo_rel.clone();
        let target_label = target.label.clone();
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let state_snap = draft.borrow().clone();
            let o_apply = owner.clone();
            let d_apply = draft.clone();
            let (ri_a, di_a, ni_a, rdi_a) = (
                remote_in.clone(),
                dev_in.clone(),
                new_br_in.clone(),
                reusable_in.clone(),
            );
            let rel_apply = repo_rel.clone();

            let d_m0 = draft.clone();
            let o_m0 = owner.clone();
            let d_m1 = draft.clone();
            let o_m1 = owner.clone();

            let d_fetch = draft.clone();
            let o_fetch = owner.clone();

            let d_s0 = draft.clone();
            let o_s0 = owner.clone();
            let d_s1 = draft.clone();
            let o_s1 = owner.clone();
            let d_s2 = draft.clone();
            let o_s2 = owner.clone();

            let d_rst = draft.clone();
            let o_rst = owner.clone();
            let d_kwt = draft.clone();
            let o_kwt = owner.clone();
            let d_kbr = draft.clone();
            let o_kbr = owner.clone();

            let field = |label: &'static str, input: &Entity<InputState>| {
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(label),
                    )
                    .child(Input::new(input).small())
            };

            let deployed_banner = if let Some(ref info) = deployed {
                let short = &info.commit_oid[..info.commit_oid.len().min(8)];
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .rounded(px(6.))
                    .bg(cx.theme().muted.opacity(0.45))
                    .child(shell::badge("线上当前", shell::Tone::Success, cx))
                    .child(
                        div()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(format!(
                                "{short} · {} · {} ({})",
                                if info.branch.is_empty() {
                                    "未知分支"
                                } else {
                                    &info.branch
                                },
                                info.run_id,
                                info.source
                            )),
                    )
            } else {
                h_flex()
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .rounded(px(6.))
                    .bg(cx.theme().muted.opacity(0.35))
                    .child(shell::badge("尚无部署记录", shell::Tone::Neutral, cx))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("环境「{env_id}」暂未识别出历史成功部署提交")),
                    )
            };

            let mut body = v_flex()
                .id("cicd-rel-picker-body")
                .w_full()
                .max_h(px(480.))
                .overflow_y_scroll()
                .pr_2()
                .gap_2p5()
                .child(deployed_banner)
                .when(!report.server_only.is_empty(), |v| {
                    v.child(shell::badge(
                        format!(
                            "提醒：服务器存在 {} 笔未在当前开发分支中的提交",
                            report.server_only.len()
                        ),
                        shell::Tone::Warning,
                        cx,
                    ))
                })
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new("rel-mode-latest")
                                .xsmall()
                                .when(!state_snap.selective_mode, |b| b.primary())
                                .when(state_snap.selective_mode, |b| b.outline())
                                .label("模式 1：开发分支最新提交")
                                .on_click(move |_, _, cx| {
                                    d_m0.borrow_mut().selective_mode = false;
                                    let _ = o_m0.update(cx, |_, cx| cx.notify());
                                }),
                        )
                        .child(
                            Button::new("rel-mode-select")
                                .xsmall()
                                .when(state_snap.selective_mode, |b| b.primary())
                                .when(!state_snap.selective_mode, |b| b.outline())
                                .label("模式 2：挑提交新建发布分支")
                                .on_click(move |_, _, cx| {
                                    d_m1.borrow_mut().selective_mode = true;
                                    let _ = o_m1.update(cx, |_, cx| cx.notify());
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_end()
                        .child(div().w(px(110.)).child(field("远端名", &remote_in)))
                        .child(div().flex_1().child(field("基准开发分支", &dev_in)))
                        .child(
                            h_flex()
                                .gap_1p5()
                                .pb_1()
                                .items_center()
                                .child(
                                    Switch::new("rel-fetch")
                                        .checked(state_snap.fetch_remote)
                                        .on_click(move |on, _, cx| {
                                            d_fetch.borrow_mut().fetch_remote = *on;
                                            let _ = o_fetch.update(cx, |_, cx| cx.notify());
                                        }),
                                )
                                .child(div().text_xs().child("构建前 fetch")),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("检出策略："),
                        )
                        .child(
                            Button::new("rel-strat-reusable")
                                .xsmall()
                                .when(state_snap.strategy_kind == 0, |b| b.primary())
                                .when(state_snap.strategy_kind != 0, |b| b.outline())
                                .label("复用独立部署目录（省空间）")
                                .on_click(move |_, _, cx| {
                                    d_s0.borrow_mut().strategy_kind = 0;
                                    let _ = o_s0.update(cx, |_, cx| cx.notify());
                                }),
                        )
                        .child(
                            Button::new("rel-strat-wt")
                                .xsmall()
                                .when(state_snap.strategy_kind == 1, |b| b.primary())
                                .when(state_snap.strategy_kind != 1, |b| b.outline())
                                .label("按需隔离工作树")
                                .on_click(move |_, _, cx| {
                                    d_s1.borrow_mut().strategy_kind = 1;
                                    let _ = o_s1.update(cx, |_, cx| cx.notify());
                                }),
                        )
                        .child(
                            Button::new("rel-strat-inplace")
                                .xsmall()
                                .when(state_snap.strategy_kind == 2, |b| b.primary())
                                .when(state_snap.strategy_kind != 2, |b| b.outline())
                                .label("原地检出")
                                .on_click(move |_, _, cx| {
                                    d_s2.borrow_mut().strategy_kind = 2;
                                    let _ = o_s2.update(cx, |_, cx| cx.notify());
                                }),
                        ),
                )
                .when(state_snap.strategy_kind == 0, |v| {
                    v.child(field("独立部署克隆目录绝对路径", &reusable_in))
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Switch::new("rel-allow-reset")
                                        .checked(state_snap.allow_clean_reset)
                                        .on_click(move |on, _, cx| {
                                            d_rst.borrow_mut().allow_clean_reset = *on;
                                            let _ = o_rst.update(cx, |_, cx| cx.notify());
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .child("允许同步前清理重置（保留 .gitignore 依赖与缓存）"),
                                ),
                        )
                })
                .when(state_snap.strategy_kind == 1, |v| {
                    v.child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Switch::new("rel-keep-wt")
                                    .checked(state_snap.keep_worktree)
                                    .on_click(move |on, _, cx| {
                                        d_kwt.borrow_mut().keep_worktree = *on;
                                        let _ = o_kwt.update(cx, |_, cx| cx.notify());
                                    }),
                            )
                            .child(div().text_xs().child("完成后保留隔离工作树")),
                    )
                });

            if state_snap.selective_mode {
                let d_all = draft.clone();
                let o_all = owner.clone();
                let d_pending = draft.clone();
                let o_pending = owner.clone();
                let rep_for_pending = report.commits.clone();
                let d_prev = draft.clone();
                let o_prev = owner.clone();
                let prev_drop_copy = prev_dropped_snapshot.clone();

                let mut commit_list = v_flex()
                    .id("rel-commit-list")
                    .w_full()
                    .max_h(px(230.))
                    .overflow_y_scroll()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(cx.theme().border);

                for (cidx, item) in report.commits.iter().enumerate() {
                    let oid = item.commit.oid.clone();
                    let short = if oid.len() >= 8 { &oid[..8] } else { &oid };
                    let included = !state_snap.dropped_oids.contains(&oid);
                    let d_chk = draft.clone();
                    let o_chk = owner.clone();
                    let oid_chk = oid.clone();
                    let (status_text, status_tone) = if item.previously_dropped {
                        ("上次已剔除", shell::Tone::Warning)
                    } else {
                        match item.status {
                            CommitDeployStatus::DeployedExact => {
                                ("精确已部署", shell::Tone::Success)
                            }
                            CommitDeployStatus::DeployedPatchMatch => {
                                ("补丁已部署", shell::Tone::Success)
                            }
                            CommitDeployStatus::PendingNew => ("待部署", shell::Tone::Primary),
                            CommitDeployStatus::ServerOnly => ("仅线上", shell::Tone::Warning),
                        }
                    };
                    commit_list = commit_list.child(
                        h_flex()
                            .w_full()
                            .px_2p5()
                            .py_1p5()
                            .gap_2()
                            .items_center()
                            .when(cidx > 0, |r| {
                                r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                            })
                            .child(Checkbox::new(("rel-c", cidx)).checked(included).on_click(
                                move |checked, _, cx| {
                                    let mut dr = d_chk.borrow_mut();
                                    if *checked {
                                        dr.dropped_oids.remove(&oid_chk);
                                    } else {
                                        dr.dropped_oids.insert(oid_chk.clone());
                                    }
                                    drop(dr);
                                    let _ = o_chk.update(cx, |_, cx| cx.notify());
                                },
                            ))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(short.to_owned()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .child(item.commit.subject.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(item.commit.author.clone()),
                            )
                            .child(shell::badge(status_text, status_tone, cx)),
                    );
                }

                body = body
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_end()
                            .child(div().flex_1().child(field("新建发布分支名", &new_br_in)))
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .pb_1()
                                    .items_center()
                                    .child(
                                        Switch::new("rel-keep-br")
                                            .checked(state_snap.keep_branch)
                                            .on_click(move |on, _, cx| {
                                                d_kbr.borrow_mut().keep_branch = *on;
                                                let _ = o_kbr.update(cx, |_, cx| cx.notify());
                                            }),
                                    )
                                    .child(div().text_xs().child("保留新建分支")),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!(
                                        "勾选参与部署（已剔除 {} 笔）",
                                        state_snap.dropped_oids.len()
                                    )),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new("rel-pick-all")
                                    .xsmall()
                                    .ghost()
                                    .label("全选")
                                    .on_click(move |_, _, cx| {
                                        d_all.borrow_mut().dropped_oids.clear();
                                        let _ = o_all.update(cx, |_, cx| cx.notify());
                                    }),
                            )
                            .child(
                                Button::new("rel-pick-pending")
                                    .xsmall()
                                    .ghost()
                                    .label("仅保留已部署")
                                    .on_click(move |_, _, cx| {
                                        let mut dr = d_pending.borrow_mut();
                                        dr.dropped_oids.clear();
                                        for c in &rep_for_pending {
                                            if c.status == CommitDeployStatus::PendingNew {
                                                dr.dropped_oids.insert(c.commit.oid.clone());
                                            }
                                        }
                                        drop(dr);
                                        let _ = o_pending.update(cx, |_, cx| cx.notify());
                                    }),
                            )
                            .child(
                                Button::new("rel-pick-restore")
                                    .xsmall()
                                    .ghost()
                                    .label("恢复上次剔除")
                                    .on_click(move |_, _, cx| {
                                        d_prev.borrow_mut().dropped_oids = prev_drop_copy.clone();
                                        let _ = o_prev.update(cx, |_, cx| cx.notify());
                                    }),
                            ),
                    )
                    .child(commit_list);
            }

            dialog
                .title(format!("发布分支与线上版本对比 · {target_label}"))
                .description(
                    "支持拉取开发分支最新提交，或基于开发分支剔除不部署的提交后新建命名发布分支。",
                )
                .width(px(740.))
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("rel-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("rel-apply")
                                .small()
                                .primary()
                                .label("应用发布源")
                                .on_click(move |_, w, cx| {
                                    let dr = d_apply.borrow().clone();
                                    let remote = ri_a.read(cx).value().trim().to_owned();
                                    let remote = if remote.is_empty() {
                                        "origin".into()
                                    } else {
                                        remote
                                    };
                                    let dev_br = di_a.read(cx).value().trim().to_owned();
                                    let new_br = ni_a.read(cx).value().trim().to_owned();
                                    let rdir = rdi_a.read(cx).value().trim().to_owned();
                                    if dev_br.is_empty() {
                                        let _ = o_apply.update(cx, |v, cx| {
                                            v.error = Some("基准开发分支不能为空".into());
                                            cx.notify();
                                        });
                                        return;
                                    }
                                    if dr.strategy_kind == 0 && rdir.is_empty() {
                                        let _ = o_apply.update(cx, |v, cx| {
                                            v.error =
                                                Some("复用独立部署目录模式下请填写目录路径".into());
                                            cx.notify();
                                        });
                                        return;
                                    }
                                    if dr.selective_mode && new_br.is_empty() {
                                        let _ = o_apply.update(cx, |v, cx| {
                                            v.error = Some("新建发布分支名不能为空".into());
                                            cx.notify();
                                        });
                                        return;
                                    }
                                    let strategy = match dr.strategy_kind {
                                        0 => ReleaseCheckoutStrategy::ReusableDeployDir {
                                            path: PathBuf::from(&rdir),
                                            allow_clean_reset: dr.allow_clean_reset,
                                        },
                                        1 => ReleaseCheckoutStrategy::IsolatedWorktree {
                                            keep_worktree: dr.keep_worktree,
                                        },
                                        _ => ReleaseCheckoutStrategy::InPlaceCheckout,
                                    };
                                    let src = if dr.selective_mode {
                                        CicdSource::SelectiveReleaseBranch {
                                            remote: remote.clone(),
                                            dev_branch: dev_br.clone(),
                                            fetch_remote: dr.fetch_remote,
                                            new_branch: new_br,
                                            dropped_oids: dr.dropped_oids.into_iter().collect(),
                                            keep_branch: dr.keep_branch,
                                            checkout_strategy: strategy,
                                        }
                                    } else {
                                        CicdSource::DevBranchLatest {
                                            remote: remote.clone(),
                                            branch: dev_br.clone(),
                                            fetch_remote: dr.fetch_remote,
                                            checkout_strategy: strategy,
                                        }
                                    };
                                    w.close_dialog(cx);
                                    let _ = o_apply.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.sources.insert(rel_apply.clone(), src);
                                            if let Some(t) = ops.cicd.config.targets.get_mut(idx) {
                                                t.dev_branch = Some(dev_br);
                                                t.remote_name = remote;
                                                if !rdir.is_empty() {
                                                    t.reusable_deploy_dir = Some(rdir);
                                                }
                                            }
                                        }
                                        v.persist_cicd_config("已应用发布分支来源配置", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 打开外部独立 Bash CI/CD 脚本发现、解析、套用建议与受控运行弹窗。
    pub(super) fn open_bash_scripts_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(ops) = &self.ops else { return };
        let scripts: Vec<ParsedBashScript> = ops.cicd.bash_scripts.clone();
        let manual_locked = ops.manual;
        let extra_in = cx.new(|cx| {
            InputState::new(w, cx).placeholder("额外外部 Bash 脚本或目录路径（回车前点添加并扫描）")
        });
        let arg_inputs: Vec<Entity<InputState>> = scripts
            .iter()
            .map(|_| {
                cx.new(|cx| InputState::new(w, cx).placeholder("传入参数，如 --env test --dry-run"))
            })
            .collect();
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o_add = owner.clone();
            let ei_add = extra_in.clone();
            let mut list = v_flex()
                .id("cicd-bash-list")
                .w_full()
                .max_h(px(440.))
                .overflow_y_scroll()
                .pr_2()
                .gap_2p5();

            if scripts.is_empty() {
                list = list.child(shell::empty(
                    "square-terminal",
                    "未发现外部 Bash 部署脚本",
                    "默认扫描 deploy/、deploy/shell/、scripts/deploy/、scripts/；也可在上方手动添加路径。",
                    cx,
                ));
            }
            for (sidx, sc) in scripts.iter().enumerate() {
                let sc_apply = sc.clone();
                let o_apply = owner.clone();
                let sc_dry = sc.clone();
                let o_dry = owner.clone();
                let sc_run = sc.clone();
                let o_run = owner.clone();
                let arg_in = arg_inputs[sidx].clone();
                let arg_dry = arg_in.clone();
                let arg_run = arg_in.clone();
                let has_dry_flag = sc.flags.iter().any(|f| f.flag == "--dry-run");
                let flag_preview: String = sc
                    .flags
                    .iter()
                    .take(8)
                    .map(|f| f.flag.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");

                list = list.child(
                    v_flex()
                        .w_full()
                        .p_3()
                        .gap_1p5()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(shell::badge(sc.role.label(), shell::Tone::Primary, cx))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .child(sc.rel_path.clone()),
                                )
                                .child(div().flex_1())
                                .child(
                                    Button::new(("bash-apply", sidx))
                                        .xsmall()
                                        .outline()
                                        .label("套用路径建议")
                                        .on_click(move |_, _, cx| {
                                            let sug = suggest_config_from_bash_script(&sc_apply);
                                            let _ = o_apply.update(cx, |v, cx| {
                                                if let Some(ops) = &mut v.ops {
                                                    if let Some(ld) = sug.log_dir {
                                                        ops.cicd.config.log_dir = Some(ld);
                                                    }
                                                    if let Some(ad) = sug.artifact_dir {
                                                        ops.cicd.config.artifact_dir = Some(ad);
                                                    }
                                                    if let Some(dr) = sug.deploy_repos_root {
                                                        ops.cicd.config.deploy_repos_root =
                                                            Some(dr);
                                                    }
                                                    if let Some(cp) = sug.conf_path
                                                        && let Some(env) =
                                                            ops.cicd.config.environments.get_mut(
                                                                ops.cicd.active_env,
                                                            )
                                                    {
                                                        env.config_path = Some(cp);
                                                    }
                                                }
                                                v.persist_cicd_config(
                                                    "已套用 Bash 脚本解析出的目录与配置路径建议",
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        )
                        .when_some(sc.description.as_ref(), |v, desc| {
                            v.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(desc.clone()),
                            )
                        })
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(
                                    "环境: {} · 目标: {} · 关联 conf: {} · lock 条目: {}",
                                    if sc.environments.is_empty() {
                                        "-".into()
                                    } else {
                                        sc.environments.join(", ")
                                    },
                                    if sc.targets.is_empty() {
                                        "-".into()
                                    } else {
                                        sc.targets.join(", ")
                                    },
                                    sc.referenced_conf_files.len(),
                                    sc.lock_entries.len(),
                                )),
                        )
                        .when(!flag_preview.is_empty(), |v| {
                            v.child(
                                div()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("参数: {flag_preview}")),
                            )
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .pt_1()
                                .child(div().flex_1().child(Input::new(&arg_in).small()))
                                .when(has_dry_flag, |h| {
                                    h.child(
                                        Button::new(("bash-dry", sidx))
                                            .xsmall()
                                            .outline()
                                            .label("预演运行")
                                            .on_click(move |_, w, cx| {
                                                let mut argv =
                                                    split_script_args(&arg_dry.read(cx).value());
                                                if !argv.iter().any(|a| a == "--dry-run") {
                                                    argv.push("--dry-run".into());
                                                }
                                                let p = sc_dry.path.clone();
                                                w.close_dialog(cx);
                                                let _ = o_dry.update(cx, |v, cx| {
                                                    v.start_external_bash_script(p, argv, cx);
                                                });
                                            }),
                                    )
                                })
                                .child(
                                    Button::new(("bash-run", sidx))
                                        .xsmall()
                                        .primary()
                                        .label("运行脚本")
                                        .disabled(manual_locked)
                                        .on_click(move |_, w, cx| {
                                            let argv =
                                                split_script_args(&arg_run.read(cx).value());
                                            let p = sc_run.path.clone();
                                            w.close_dialog(cx);
                                            let _ = o_run.update(cx, |v, cx| {
                                                v.start_external_bash_script(p, argv, cx);
                                            });
                                        }),
                                ),
                        ),
                );
            }

            dialog
                .title("外部独立 Bash CI/CD 脚本（静态只读解析）")
                .description("不 source、不读取 .conf 密码；运行时所有输出均经过敏感词脱敏并支持中止。")
                .width(px(740.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .child(div().flex_1().child(Input::new(&extra_in).small()))
                                .child(
                                    Button::new("bash-add-scan")
                                        .small()
                                        .outline()
                                        .label("添加并扫描")
                                        .on_click(move |_, w, cx| {
                                            let raw = ei_add.read(cx).value().trim().to_owned();
                                            if raw.is_empty() {
                                                return;
                                            }
                                            w.close_dialog(cx);
                                            let _ = o_add.update(cx, |v, cx| {
                                                if let Some(ops) = &mut v.ops {
                                                    if !ops
                                                        .cicd
                                                        .config
                                                        .external_bash_scripts
                                                        .contains(&raw)
                                                    {
                                                        ops.cicd
                                                            .config
                                                            .external_bash_scripts
                                                            .push(raw);
                                                    }
                                                    if let Ok(entry) =
                                                        v.session.catalog.find(ops.key)
                                                    {
                                                        ops.cicd.bash_scripts =
                                                            discover_bash_deploy_scripts(
                                                                &entry.root.path,
                                                                &ops.cicd
                                                                    .config
                                                                    .external_bash_scripts,
                                                            );
                                                    }
                                                }
                                                v.persist_cicd_config(
                                                    "已添加外部 Bash 脚本路径并完成重扫",
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        )
                        .child(list),
                )
                .footer(
                    DialogFooter::new().child(
                        Button::new("bash-close")
                            .small()
                            .label("关闭")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    ),
                )
        });
    }

    /// 在后台线程受控流式运行外部独立 Bash 脚本，实时输出脱敏日志。
    pub(super) fn start_external_bash_script(
        &mut self,
        script_path: PathBuf,
        args: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let cwd = self
            .workspace_root_path()
            .map(Path::to_path_buf)
            .or_else(|| script_path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        let (Ok(db), Some(ops)) = (self.workspace_db(), &mut self.ops) else {
            return;
        };
        if ops.cicd.running {
            return;
        }
        let (log_root, _, _) = db.resolve_cicd_dirs(ops.key, &ops.cicd.config);
        let keep_logs = ops.cicd.config.keep_logs;
        let manual_protected = ops.manual;

        let mut creds = EnvServerCredentials::default();
        if let Some(env) = ops.cicd.current_env()
            && let Some(cfg_path) = env.config_path.as_deref().filter(|s| !s.trim().is_empty())
        {
            let prefix = env
                .server
                .as_ref()
                .map(|s| normalize_conf_prefix(&s.conf_prefix, &env.id))
                .unwrap_or_else(|| normalize_conf_prefix("", &env.id));
            if let Ok((_, loaded)) = load_env_from_conf(Path::new(cfg_path), &prefix, false) {
                creds = loaded;
            }
        }
        let scrubber = SecretScrubber::from_credentials(&creds);

        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let (done_tx, done_rx) =
            std::sync::mpsc::channel::<io::Result<gitspace_workspace::BashScriptRunResult>>();

        ops.cicd.running = true;
        ops.cicd.cancel = Some(Arc::clone(&cancel));
        ops.cicd.log_tab = LogViewTab::Summary;
        ops.cicd.tab_log_lines.clear();
        ops.cicd.live_logs.clear();
        ops.cicd.live_logs.push(format!(
            "=== 启动外部 Bash 脚本 · {} {} ===",
            script_path.display(),
            args.join(" ")
        ));
        cx.notify();

        std::thread::spawn(move || {
            let res = execute_external_bash_script(
                &script_path,
                &args,
                &cwd,
                &log_root,
                keep_logs,
                manual_protected,
                &scrubber,
                &cancel,
                &move |line| {
                    let _ = tx.send(line);
                },
            );
            let _ = done_tx.send(res);
        });

        let owner = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                let mut batch = Vec::new();
                while let Ok(line) = rx.try_recv() {
                    batch.push(line);
                }
                let finished = done_rx.try_recv().ok();
                if !batch.is_empty() || finished.is_some() {
                    let done_now = finished.is_some();
                    cx.update(|cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if let Some(ops) = &mut v.ops {
                                for line in batch {
                                    if ops.cicd.live_logs.len() >= 1000 {
                                        let drop_n = ops.cicd.live_logs.len() - 999;
                                        ops.cicd.live_logs.drain(..drop_n);
                                    }
                                    ops.cicd.live_logs.push(line);
                                }
                                if let Some(res) = finished {
                                    ops.cicd.running = false;
                                    ops.cicd.cancel = None;
                                    match res {
                                        Ok(r) => {
                                            ops.cicd.live_logs.push(format!(
                                                "=== 外部脚本结束 · 退出码 {} ({}ms) ===",
                                                r.exit_code, r.elapsed_ms
                                            ));
                                            v.receipt = Some(if r.passed {
                                                "外部 Bash 脚本执行通过".into()
                                            } else if r.cancelled {
                                                "外部 Bash 脚本已中止".into()
                                            } else {
                                                format!("外部 Bash 脚本退出码 {}", r.exit_code)
                                            });
                                        }
                                        Err(e) => {
                                            ops.cicd.live_logs.push(format!("[错误] {e}"));
                                            v.error = Some(format!("执行外部脚本失败 · {e}"));
                                        }
                                    }
                                }
                            }
                            cx.notify();
                        });
                    });
                    if done_now {
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// 弹出服务器版本回滚二次确认框（支持可选指定版本号）。
    pub(super) fn open_rollback_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(ops) = &self.ops else { return };
        if ops.manual {
            self.error = Some("当前处于人工验收保护期，已拦截服务器回滚".into());
            cx.notify();
            return;
        }
        let Some(env) = ops.cicd.current_env().cloned() else {
            return;
        };
        let ver_in =
            cx.new(|cx| InputState::new(w, cx).placeholder("留空回滚上一备份版本，如 v2026.12.20"));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let o_go = owner.clone();
            let vi = ver_in.clone();
            let is_prod = env.production;
            dialog
                .title(format!("确认远端版本回滚 · {}", env.name))
                .description("将通过 SSH 在目标服务器执行回滚操作，请核对环境与目标版本号。")
                .width(px(500.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(div().text_xs().child("指定备份版本号（可选）"))
                        .child(Input::new(&ver_in).small()),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("rb-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("rb-confirm")
                                .small()
                                .when(is_prod, |b| b.danger())
                                .when(!is_prod, |b| b.primary())
                                .label("执行回滚")
                                .on_click(move |_, w, cx| {
                                    let raw = vi.read(cx).value().trim().to_owned();
                                    let ver = (!raw.is_empty()).then_some(raw);
                                    w.close_dialog(cx);
                                    let _ = o_go.update(cx, |v, cx| {
                                        v.run_remote_quick_op(
                                            RemoteOpKind::Rollback { version: ver },
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
    }

    /// 在后台执行远端服务器快捷运维操作并将脱敏结果输出至日志面板。
    pub(super) fn run_remote_quick_op(
        &mut self,
        op: RemoteOpKind,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ops) = &mut self.ops else { return };
        if ops.cicd.running {
            return;
        }
        let Some(env) = ops.cicd.current_env().cloned() else {
            return;
        };
        let Some(server) = env.server.clone() else {
            self.error = Some("当前环境尚未配置服务器 SSH".into());
            cx.notify();
            return;
        };
        if matches!(op, RemoteOpKind::Rollback { .. }) && ops.manual {
            self.error = Some("当前处于人工验收保护期，已拦截服务器回滚".into());
            cx.notify();
            return;
        }
        let mut creds = EnvServerCredentials::default();
        if let Some(cfg_path) = env.config_path.as_deref().filter(|s| !s.trim().is_empty()) {
            let prefix = normalize_conf_prefix(&server.conf_prefix, &env.id);
            match load_env_from_conf(Path::new(cfg_path), &prefix, env.require_0600) {
                Ok((_, loaded)) => creds = loaded,
                Err(e) => {
                    self.error = Some(format!("读取外部凭据配置失败 · {e}"));
                    cx.notify();
                    return;
                }
            }
        }
        let op_label = match &op {
            RemoteOpKind::Status => "查看服务状态",
            RemoteOpKind::ListBackups => "列出可回滚备份",
            RemoteOpKind::Rollback { .. } => "执行版本回滚",
            RemoteOpKind::ServiceLogs => "查看近期服务日志",
        };
        let scrubber = SecretScrubber::from_credentials(&creds);
        let cancel = Arc::new(AtomicBool::new(false));
        ops.cicd.running = true;
        ops.cicd.cancel = Some(Arc::clone(&cancel));
        ops.cicd.log_tab = LogViewTab::Summary;
        ops.cicd.tab_log_lines.clear();
        ops.cicd.live_logs.clear();
        ops.cicd
            .live_logs
            .push(format!("=== 远端运维：{op_label} · {} ===", env.name));
        cx.notify();

        let (done_tx, done_rx) = std::sync::mpsc::channel::<io::Result<(i32, Vec<String>)>>();
        std::thread::spawn(move || {
            let res = execute_remote_op(
                &server,
                &creds,
                &CdToolOverrides::default(),
                &scrubber,
                op,
                &cancel,
            );
            let _ = done_tx.send(res);
        });

        let owner = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                if let Ok(res) = done_rx.try_recv() {
                    cx.update(|cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.cicd.running = false;
                                ops.cicd.cancel = None;
                                match res {
                                    Ok((code, lines)) => {
                                        ops.cicd.live_logs.extend(lines);
                                        ops.cicd
                                            .live_logs
                                            .push(format!("=== 远端运维结束 · 退出码 {code} ==="));
                                        v.receipt =
                                            Some(format!("{op_label} 完成（退出码 {code}）"));
                                    }
                                    Err(e) => {
                                        ops.cicd.live_logs.push(format!("[错误] {e}"));
                                        v.error = Some(format!("{op_label} 失败 · {e}"));
                                    }
                                }
                            }
                            cx.notify();
                        });
                    });
                    break;
                }
            }
        })
        .detach();
    }
}
