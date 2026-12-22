//! CI/CD 扩展交互弹窗：发布分支与挑提交（含线上版本对比）、外部独立 Bash 脚本解析与受控运行、服务器快捷运维与回滚确认。

use super::cicd::split_argv_pub;
use super::*;
use gitspace_workspace::{
    BashScriptTemplate, BranchCompareReport, CdToolOverrides, CicdSource, CommitDeployStatus,
    DeployStage, DeployedVersionInfo, EnvServerCredentials, ParsedBashScript,
    ReleaseCheckoutStrategy, RemoteOpKind, SecretScrubber, compare_target_with_deployed,
    create_bash_script_from_template, describe_remote_failure, detect_toolchains,
    discover_bash_deploy_scripts, discover_mise_tasks, effective_deploy_stage,
    execute_external_bash_script_with_toolchain, execute_mise_task, execute_remote_op,
    format_plan_waves_summary, generate_mise_pipeline_toml, install_tool_with_mise,
    load_env_from_conf, normalize_conf_prefix, read_bash_script_content, resolve_deploy_plan,
    resolve_env_server_preview, save_bash_script_content, suggest_config_from_bash_script,
};
use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Editor, EditorState, Input, InputState},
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
                    let o_pick_rel = owner.clone();
                    let ri_pick = reusable_in.clone();
                    v.child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_end()
                            .child(
                                div()
                                    .flex_1()
                                    .child(field("独立部署克隆目录绝对路径", &reusable_in)),
                            )
                            .child(
                                Button::new("rel-pick-rdir")
                                    .small()
                                    .outline()
                                    .label("选取…")
                                    .on_click(move |_, w, cx| {
                                        let inp = ri_pick.clone();
                                        let _ = o_pick_rel.update(cx, |v, cx| {
                                            v.pick_path_into_input(
                                                inp,
                                                false,
                                                true,
                                                "选择独立部署克隆目录",
                                                None,
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            ),
                    )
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

    /// 使用已配置默认编辑器或系统默认文本编辑器打开脚本文件，或在 Finder 中定位（绝不执行 `.sh`）。
    pub(super) fn open_file_in_external_app(
        &mut self,
        path: &Path,
        reveal_in_finder: bool,
        cx: &mut Context<Self>,
    ) {
        if reveal_in_finder {
            self.reveal_path_in_finder(path.to_path_buf(), cx);
        } else {
            self.open_file_in_text_editor_or_default(path.to_path_buf(), ".", cx);
        }
    }

    /// 打开内置 Bash 脚本查看/编辑弹窗（带行号、搜索、原子保存、外部软件打开与 Finder 定位）。
    pub(super) fn open_bash_script_editor(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = match read_bash_script_content(&path) {
            Ok(t) => t,
            Err(e) => {
                self.error = Some(format!("读取脚本失败 · {e}"));
                cx.notify();
                return;
            }
        };
        let title = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("script.sh")
            .to_owned();
        let path_desc = path.display().to_string();
        let ed = cx.new(|cx| {
            EditorState::new(w, cx)
                .line_number(true)
                .searchable(true)
                .soft_wrap(false)
                .default_value(text)
        });
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (o_save, o_ext, o_fin) = (owner.clone(), owner.clone(), owner.clone());
            let (p_save, p_ext, p_fin) = (path.clone(), path.clone(), path.clone());
            let ed_save = ed.clone();
            dialog
                .title(format!("查看 / 编辑脚本 · {title}"))
                .description(path_desc.clone())
                .width(px(800.))
                .child(Editor::new(&ed).h(px(460.)))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("bse-ext")
                                .small()
                                .outline()
                                .label("外部软件打开")
                                .on_click(move |_, _, cx| {
                                    let p = p_ext.clone();
                                    let _ = o_ext.update(cx, |v, cx| {
                                        v.open_file_in_external_app(&p, false, cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new("bse-finder")
                                .small()
                                .ghost()
                                .label("在 Finder 显示")
                                .on_click(move |_, _, cx| {
                                    let p = p_fin.clone();
                                    let _ = o_fin.update(cx, |v, cx| {
                                        v.open_file_in_external_app(&p, true, cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new("bse-cancel")
                                .small()
                                .label("关闭")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("bse-save")
                                .small()
                                .primary()
                                .label("保存脚本")
                                .on_click(move |_, w, cx| {
                                    let content = ed_save.read(cx).value().to_string();
                                    let p = p_save.clone();
                                    match save_bash_script_content(&p, &content, false) {
                                        Ok(()) => {
                                            w.close_dialog(cx);
                                            let _ = o_save.update(cx, |v, cx| {
                                                if let Some(ops) = &mut v.ops
                                                    && let Ok(entry) =
                                                        v.session.catalog.find(ops.key)
                                                {
                                                    ops.cicd.bash_scripts =
                                                        discover_bash_deploy_scripts(
                                                            &entry.root.path,
                                                            &ops.cicd.config.external_bash_scripts,
                                                        );
                                                }
                                                v.error = None;
                                                v.receipt = Some(format!(
                                                    "已保存脚本并刷新解析 · {}",
                                                    p.display()
                                                ));
                                                cx.notify();
                                            });
                                        }
                                        Err(e) => {
                                            let _ = o_save.update(cx, |v, cx| {
                                                v.error = Some(format!("保存脚本失败 · {e}"));
                                                cx.notify();
                                            });
                                        }
                                    }
                                }),
                        ),
                )
        });
    }

    /// 打开新建外部 Bash 脚本弹窗（支持原生选取保存目录与选择模板）。
    pub(super) fn open_create_bash_script_dialog(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let default_dir = self
            .workspace_root_path()
            .map(|r| r.join("deploy").display().to_string())
            .unwrap_or_default();
        let dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(default_dir)
                .placeholder("选择保存目录")
        });
        let name_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value("custom-deploy.sh")
                .placeholder("脚本文件名，如 custom-deploy.sh")
        });
        let tpl_cell = Rc::new(std::cell::Cell::new(BashScriptTemplate::LocalDeploy));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let cur_tpl = tpl_cell.get();
            let (o_pk, o_go, o_t1, o_t2, o_t3) = (
                owner.clone(),
                owner.clone(),
                owner.clone(),
                owner.clone(),
                owner.clone(),
            );
            let (tc1, tc2, tc3) = (tpl_cell.clone(), tpl_cell.clone(), tpl_cell.clone());
            let (di_pk, di_go, ni_go) = (dir_in.clone(), dir_in.clone(), name_in.clone());
            let tc_go = tpl_cell.clone();
            dialog
                .title("新建外部 Bash 部署脚本")
                .description("创建后自动赋予 0755 可执行权限并打开内置编辑器。")
                .width(px(580.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_end()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("保存目录"),
                                        )
                                        .child(Input::new(&dir_in).small()),
                                )
                                .child(
                                    Button::new("cb-pick-dir")
                                        .small()
                                        .outline()
                                        .label("选取…")
                                        .on_click(move |_, w, cx| {
                                            let inp = di_pk.clone();
                                            let _ = o_pk.update(cx, |v, cx| {
                                                v.pick_path_into_input(
                                                    inp,
                                                    false,
                                                    true,
                                                    "选择脚本保存目录",
                                                    None,
                                                    w,
                                                    cx,
                                                );
                                            });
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
                                        .child("脚本文件名"),
                                )
                                .child(Input::new(&name_in).small()),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("模板："),
                                )
                                .child(
                                    Button::new("cb-tpl-local")
                                        .xsmall()
                                        .when(cur_tpl == BashScriptTemplate::LocalDeploy, |b| {
                                            b.primary()
                                        })
                                        .when(cur_tpl != BashScriptTemplate::LocalDeploy, |b| {
                                            b.outline()
                                        })
                                        .label(BashScriptTemplate::LocalDeploy.label())
                                        .on_click(move |_, _, cx| {
                                            tc1.set(BashScriptTemplate::LocalDeploy);
                                            let _ = o_t1.update(cx, |_, cx| cx.notify());
                                        }),
                                )
                                .child(
                                    Button::new("cb-tpl-srv")
                                        .xsmall()
                                        .when(cur_tpl == BashScriptTemplate::ServerDeploy, |b| {
                                            b.primary()
                                        })
                                        .when(cur_tpl != BashScriptTemplate::ServerDeploy, |b| {
                                            b.outline()
                                        })
                                        .label(BashScriptTemplate::ServerDeploy.label())
                                        .on_click(move |_, _, cx| {
                                            tc2.set(BashScriptTemplate::ServerDeploy);
                                            let _ = o_t2.update(cx, |_, cx| cx.notify());
                                        }),
                                )
                                .child(
                                    Button::new("cb-tpl-blank")
                                        .xsmall()
                                        .when(cur_tpl == BashScriptTemplate::Blank, |b| b.primary())
                                        .when(cur_tpl != BashScriptTemplate::Blank, |b| b.outline())
                                        .label(BashScriptTemplate::Blank.label())
                                        .on_click(move |_, _, cx| {
                                            tc3.set(BashScriptTemplate::Blank);
                                            let _ = o_t3.update(cx, |_, cx| cx.notify());
                                        }),
                                ),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cb-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cb-create")
                                .small()
                                .primary()
                                .label("创建并编辑")
                                .on_click(move |_, w, cx| {
                                    let dir_s = di_go.read(cx).value().trim().to_owned();
                                    let name_s = ni_go.read(cx).value().trim().to_owned();
                                    let tpl = tc_go.get();
                                    let raw = if dir_s.is_empty() {
                                        name_s
                                    } else {
                                        PathBuf::from(dir_s).join(name_s).display().to_string()
                                    };
                                    let _ = o_go.update(cx, |v, cx| {
                                        let ws_root = v
                                            .workspace_root_path()
                                            .map(Path::to_path_buf)
                                            .unwrap_or_else(|| PathBuf::from("."));
                                        match create_bash_script_from_template(&ws_root, &raw, tpl)
                                        {
                                            Ok(created) => {
                                                let created_s = created.display().to_string();
                                                if let Some(ops) = &mut v.ops {
                                                    if !ops
                                                        .cicd
                                                        .config
                                                        .external_bash_scripts
                                                        .contains(&created_s)
                                                        && !created
                                                            .starts_with(ws_root.join("deploy"))
                                                    {
                                                        ops.cicd
                                                            .config
                                                            .external_bash_scripts
                                                            .push(created_s);
                                                    }
                                                    ops.cicd.bash_scripts =
                                                        discover_bash_deploy_scripts(
                                                            &ws_root,
                                                            &ops.cicd.config.external_bash_scripts,
                                                        );
                                                }
                                                v.persist_cicd_config("已创建外部 Bash 脚本", cx);
                                                w.close_dialog(cx);
                                                v.open_bash_script_editor(created, w, cx);
                                            }
                                            Err(e) => {
                                                v.error = Some(format!("创建脚本失败 · {e}"));
                                                cx.notify();
                                            }
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 打开外部独立 Bash CI/CD 脚本发现、解析、查看/编辑、新建、重扫与受控运行弹窗。
    pub(in crate::preview) fn open_bash_scripts_dialog(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ops) = &self.ops else { return };
        let scripts: Vec<ParsedBashScript> = ops.cicd.bash_scripts.clone();
        let registered: Vec<String> = ops.cicd.config.external_bash_scripts.clone();
        let manual_locked = ops.manual;
        let extra_in = cx.new(|cx| {
            InputState::new(w, cx).placeholder("额外外部 Bash 脚本或目录路径（可点右侧选取…）")
        });
        let arg_inputs: Vec<Entity<InputState>> = scripts
            .iter()
            .map(|_| {
                cx.new(|cx| InputState::new(w, cx).placeholder("传入参数，如 --env test --dry-run"))
            })
            .collect();
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (o_add, o_pick, o_rescan, o_new) = (
                owner.clone(),
                owner.clone(),
                owner.clone(),
                owner.clone(),
            );
            let ei_add = extra_in.clone();
            let ei_pick = extra_in.clone();
            let mut reg_bar = h_flex().w_full().gap_1p5().flex_wrap().items_center();
            for (ridx, reg_path) in registered.iter().enumerate() {
                let o_rm = owner.clone();
                let target_rm = reg_path.clone();
                reg_bar = reg_bar.child(
                    Button::new(("bash-rm-reg", ridx))
                        .xsmall()
                        .outline()
                        .label(format!("× {reg_path}"))
                        .tooltip("移除此自定义扫描路径")
                        .on_click(move |_, w, cx| {
                            let rm = target_rm.clone();
                            w.close_dialog(cx);
                            let _ = o_rm.update(cx, |v, cx| {
                                if let Some(ops) = &mut v.ops {
                                    ops.cicd
                                        .config
                                        .external_bash_scripts
                                        .retain(|x| x != &rm);
                                    if let Ok(entry) = v.session.catalog.find(ops.key) {
                                        ops.cicd.bash_scripts = discover_bash_deploy_scripts(
                                            &entry.root.path,
                                            &ops.cicd.config.external_bash_scripts,
                                        );
                                    }
                                }
                                v.persist_cicd_config("已移除自定义扫描路径并重扫", cx);
                                v.open_bash_scripts_dialog(w, cx);
                            });
                        }),
                );
            }

            let mut list = v_flex()
                .id("cicd-bash-list")
                .w_full()
                .max_h(px(420.))
                .overflow_y_scroll()
                .pr_2()
                .gap_2p5();

            if scripts.is_empty() {
                list = list.child(shell::empty(
                    "square-terminal",
                    "未发现外部 Bash 部署脚本",
                    "默认扫描 deploy/、deploy/shell/、scripts/deploy/、scripts/（已自动忽略隐藏文件）；可点「选取…」添加或「新建脚本…」。",
                    cx,
                ));
            }
            for (sidx, sc) in scripts.iter().enumerate() {
                let sc_apply = sc.clone();
                let o_apply = owner.clone();
                let sc_edit = sc.path.clone();
                let o_edit = owner.clone();
                let sc_ext = sc.path.clone();
                let o_ext = owner.clone();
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
                                .gap_1p5()
                                .items_center()
                                .child(shell::badge(sc.role.label(), shell::Tone::Primary, cx))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .child(sc.rel_path.clone()),
                                )
                                .child(
                                    Button::new(("bash-edit", sidx))
                                        .xsmall()
                                        .outline()
                                        .label("查看 / 编辑")
                                        .on_click(move |_, w, cx| {
                                            let p = sc_edit.clone();
                                            let _ = o_edit.update(cx, |v, cx| {
                                                v.open_bash_script_editor(p, w, cx);
                                            });
                                        }),
                                )
                                .child(
                                    Button::new(("bash-ext", sidx))
                                        .xsmall()
                                        .ghost()
                                        .label("外部打开")
                                        .on_click(move |_, _, cx| {
                                            let p = sc_ext.clone();
                                            let _ = o_ext.update(cx, |v, cx| {
                                                v.open_file_in_external_app(&p, false, cx);
                                            });
                                        }),
                                )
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
                .title("外部独立 Bash CI/CD 脚本（静态解析 / 编辑 / 新建 / 扫描）")
                .description("已自动忽略隐藏文件；支持内置查看编辑、外部软件打开与受控脱敏运行。")
                .width(px(800.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .child(div().flex_1().child(Input::new(&extra_in).small()))
                                .child(
                                    Button::new("bash-pick-path")
                                        .small()
                                        .outline()
                                        .label("选取…")
                                        .on_click(move |_, w, cx| {
                                            let inp = ei_pick.clone();
                                            let _ = o_pick.update(cx, |v, cx| {
                                                v.pick_path_into_input(
                                                    inp,
                                                    true,
                                                    true,
                                                    "选择 Bash 脚本文件或扫描目录",
                                                    None,
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                )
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
                                                v.open_bash_scripts_dialog(w, cx);
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("bash-rescan")
                                        .small()
                                        .outline()
                                        .label("重新扫描")
                                        .on_click(move |_, w, cx| {
                                            w.close_dialog(cx);
                                            let _ = o_rescan.update(cx, |v, cx| {
                                                if let Some(ops) = &mut v.ops
                                                    && let Ok(entry) =
                                                        v.session.catalog.find(ops.key)
                                                {
                                                    ops.cicd.bash_scripts =
                                                        discover_bash_deploy_scripts(
                                                            &entry.root.path,
                                                            &ops.cicd.config.external_bash_scripts,
                                                        );
                                                }
                                                v.receipt = Some("已重新扫描外部 Bash 脚本".into());
                                                cx.notify();
                                                v.open_bash_scripts_dialog(w, cx);
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("bash-new")
                                        .small()
                                        .primary()
                                        .label("新建脚本…")
                                        .on_click(move |_, w, cx| {
                                            let _ = o_new.update(cx, |v, cx| {
                                                v.open_create_bash_script_dialog(w, cx);
                                            });
                                        }),
                                ),
                        )
                        .when(!registered.is_empty(), |v| v.child(reg_bar))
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

    /// 打开构建工具链状态与 `mise` 安装管理弹窗。
    pub(in crate::preview) fn open_toolchain_dialog(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_root) = self.workspace_root_path().map(Path::to_path_buf) else {
            return;
        };
        let Some(ops) = &self.ops else { return };
        let tc_cfg = ops.cicd.config.toolchain.clone();
        let status = detect_toolchains(&tc_cfg, &ws_root);
        let inherit_cell = Rc::new(std::cell::Cell::new(tc_cfg.inherit_login_shell_env));
        let mise_cell = Rc::new(std::cell::Cell::new(tc_cfg.use_mise));
        let extra_dirs: Vec<String> = tc_cfg.extra_path_dirs.clone();
        let extra_in =
            cx.new(|cx| InputState::new(w, cx).placeholder("额外工具目录绝对路径（点选取…）"));
        let mise_spec_in = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("如 java@21、maven@3.9、node@20、pnpm@latest（留空执行 mise install）")
        });
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (o_sw1, o_sw2, o_pk, o_add, o_save, o_mise) = (
                owner.clone(),
                owner.clone(),
                owner.clone(),
                owner.clone(),
                owner.clone(),
                owner.clone(),
            );
            let (ic, mc) = (inherit_cell.clone(), mise_cell.clone());
            let (ic_s, mc_s) = (inherit_cell.clone(), mise_cell.clone());
            let (ei_pk, ei_add, ms_in) = (
                extra_in.clone(),
                extra_in.clone(),
                mise_spec_in.clone(),
            );
            let mut tool_rows = v_flex()
                .id("tc-tool-list")
                .w_full()
                .max_h(px(230.))
                .overflow_y_scroll()
                .rounded(px(6.))
                .border_1()
                .border_color(cx.theme().border);
            for (i, t) in status.tools.iter().enumerate() {
                let ok = t.path.is_some();
                tool_rows = tool_rows.child(
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .when(i > 0, |r| {
                            r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                        })
                        .child(
                            div()
                                .w(px(68.))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(t.name.clone()),
                        )
                        .child(shell::badge(
                            t.source.clone(),
                            if ok {
                                shell::Tone::Success
                            } else {
                                shell::Tone::Warning
                            },
                            cx,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(cx.theme().muted_foreground)
                                .child(t.path.clone().unwrap_or_else(|| "未在生效 PATH 中找到".into())),
                        ),
                );
            }
            let mut dir_bar = h_flex().w_full().gap_1p5().flex_wrap().items_center();
            for (didx, dir_s) in extra_dirs.iter().enumerate() {
                let o_rm = owner.clone();
                let rm_val = dir_s.clone();
                dir_bar = dir_bar.child(
                    Button::new(("tc-rm-dir", didx))
                        .xsmall()
                        .outline()
                        .label(format!("× {dir_s}"))
                        .on_click(move |_, w, cx| {
                            let val = rm_val.clone();
                            w.close_dialog(cx);
                            let _ = o_rm.update(cx, |v, cx| {
                                if let Some(ops) = &mut v.ops {
                                    ops.cicd
                                        .config
                                        .toolchain
                                        .extra_path_dirs
                                        .retain(|x| x != &val);
                                }
                                v.persist_cicd_config("已移除额外工具目录", cx);
                                v.open_toolchain_dialog(w, cx);
                            });
                        }),
                );
            }
            dialog
                .title("构建工具链与 mise 环境管理")
                .description("桌面端构建自动继承登录 Shell 的 PATH / JAVA_HOME 并优先接入 mise shims，也支持通过 mise 一键安装工具。")
                .width(px(720.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .child(
                            h_flex()
                                .gap_5()
                                .items_center()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            Switch::new("tc-inherit")
                                                .checked(inherit_cell.get())
                                                .on_click(move |on, _, cx| {
                                                    ic.set(*on);
                                                    let _ = o_sw1.update(cx, |_, cx| cx.notify());
                                                }),
                                        )
                                        .child(div().text_xs().child("继承登录 Shell 环境")),
                                )
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            Switch::new("tc-mise")
                                                .checked(mise_cell.get())
                                                .on_click(move |on, _, cx| {
                                                    mc.set(*on);
                                                    let _ = o_sw2.update(cx, |_, cx| cx.notify());
                                                }),
                                        )
                                        .child(div().text_xs().child("优先使用 mise shims")),
                                )
                                .child(shell::badge(
                                    if status.mise_path.is_some() {
                                        "mise 已就绪"
                                    } else {
                                        "未检测到 mise"
                                    },
                                    if status.mise_path.is_some() {
                                        shell::Tone::Success
                                    } else {
                                        shell::Tone::Warning
                                    },
                                    cx,
                                )),
                        )
                        .child(tool_rows)
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .child(div().flex_1().child(Input::new(&extra_in).small()))
                                .child(
                                    Button::new("tc-pick-dir")
                                        .small()
                                        .outline()
                                        .label("选取目录…")
                                        .on_click(move |_, w, cx| {
                                            let inp = ei_pk.clone();
                                            let _ = o_pk.update(cx, |v, cx| {
                                                v.pick_path_into_input(
                                                    inp,
                                                    false,
                                                    true,
                                                    "选择工具 bin 目录",
                                                    None,
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("tc-add-dir")
                                        .small()
                                        .outline()
                                        .label("添加目录")
                                        .on_click(move |_, w, cx| {
                                            let raw = ei_add.read(cx).value().trim().to_owned();
                                            if raw.is_empty() {
                                                return;
                                            }
                                            w.close_dialog(cx);
                                            let _ = o_add.update(cx, |v, cx| {
                                                if let Some(ops) = &mut v.ops
                                                    && !ops
                                                        .cicd
                                                        .config
                                                        .toolchain
                                                        .extra_path_dirs
                                                        .contains(&raw)
                                                {
                                                    ops.cicd
                                                        .config
                                                        .toolchain
                                                        .extra_path_dirs
                                                        .push(raw);
                                                }
                                                v.persist_cicd_config("已添加额外工具目录", cx);
                                                v.open_toolchain_dialog(w, cx);
                                            });
                                        }),
                                ),
                        )
                        .when(!extra_dirs.is_empty(), |v| v.child(dir_bar))
                        .child(
                            div()
                                .pt_1()
                                .border_t_1()
                                .border_color(cx.theme().border.opacity(0.6))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(if status.has_mise_config {
                                    "使用 mise 安装工具（已检测到工作区 mise 配置文件）"
                                } else {
                                    "使用 mise 全局安装开发工具（mise use -g <工具>@<版本>）"
                                }),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .child(div().flex_1().child(Input::new(&mise_spec_in).small()))
                                .child(
                                    Button::new("tc-mise-install")
                                        .small()
                                        .primary()
                                        .disabled(status.mise_path.is_none())
                                        .label("用 mise 安装")
                                        .on_click(move |_, w, cx| {
                                            let spec = ms_in.read(cx).value().trim().to_owned();
                                            w.close_dialog(cx);
                                            let _ = o_mise.update(cx, |v, cx| {
                                                v.start_mise_install(spec, cx);
                                            });
                                        }),
                                ),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("tc-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("tc-save")
                                .small()
                                .primary()
                                .label("保存工具链设置")
                                .on_click(move |_, w, cx| {
                                    let inh = ic_s.get();
                                    let um = mc_s.get();
                                    w.close_dialog(cx);
                                    let _ = o_save.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.config.toolchain.inherit_login_shell_env = inh;
                                            ops.cicd.config.toolchain.use_mise = um;
                                        }
                                        v.persist_cicd_config("已保存工具链与 mise 设置", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 在后台线程执行 `mise` 安装命令并将实时输出流式写入右侧日志面板。
    fn start_mise_install(&mut self, tool_spec: String, cx: &mut Context<Self>) {
        let cwd = self
            .workspace_root_path()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let Some(ops) = &mut self.ops else { return };
        if ops.cicd.running {
            return;
        }
        let tc = ops.cicd.config.toolchain.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<io::Result<i32>>();
        ops.cicd.running = true;
        ops.cicd.cancel = Some(Arc::clone(&cancel));
        let log_view = ops.cicd.log_view.clone();
        let header = format!(
            "=== 开始 mise 安装 · {} ===",
            if tool_spec.is_empty() {
                "mise install".into()
            } else {
                format!("mise use -g {tool_spec}")
            }
        );
        log_view.update(cx, |lv, cx| {
            lv.reset_for_new_run(Vec::new(), Some(header), true, cx);
        });
        cx.notify();

        std::thread::spawn(move || {
            let res = install_tool_with_mise(&tool_spec, &cwd, &tc, &cancel, &move |l| {
                let _ = tx.send(l);
            });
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
                if finished.is_none() && !batch.is_empty() {
                    cx.update(|cx| {
                        log_view.update(cx, |lv, cx| lv.append_summary_logs(batch, cx));
                    });
                    continue;
                }
                if let Some(res) = finished {
                    cx.update(|cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.cicd.running = false;
                                ops.cicd.cancel = None;
                                log_view.update(cx, |lv, cx| {
                                    lv.append_summary_logs(batch, cx);
                                    match &res {
                                        Ok(code) => {
                                            let last_err = lv
                                                .live_logs()
                                                .iter()
                                                .rev()
                                                .map(|s| s.trim())
                                                .find(|s| !s.is_empty() && !s.starts_with("==="))
                                                .map(str::to_owned);
                                            lv.append_summary_logs(
                                                vec![format!("=== mise 结束 · 退出码 {code} ===")],
                                                cx,
                                            );
                                            if *code == 0 {
                                                v.error = None;
                                                v.receipt = Some("mise 安装完成".into());
                                            } else {
                                                v.receipt = None;
                                                v.error = Some(match last_err {
                                                    Some(line) => {
                                                        format!(
                                                            "mise 安装失败（退出码 {code}）：{line}"
                                                        )
                                                    }
                                                    None => format!(
                                                        "mise 安装失败（退出码 {code}），请查看右侧执行日志"
                                                    ),
                                                });
                                            }
                                        }
                                        Err(e) => {
                                            lv.append_summary_logs(
                                                vec![format!("[错误] {e}")],
                                                cx,
                                            );
                                            v.error = Some(format!("mise 安装失败 · {e}"));
                                        }
                                    }
                                    lv.set_running(false, cx);
                                });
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
        let toolchain = ops.cicd.config.toolchain.clone();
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
        let log_view = ops.cicd.log_view.clone();
        let header = format!(
            "=== 启动外部 Bash 脚本 · {} {} ===",
            script_path.display(),
            args.join(" ")
        );
        log_view.update(cx, |lv, cx| {
            lv.reset_for_new_run(Vec::new(), Some(header), true, cx);
        });
        cx.notify();

        std::thread::spawn(move || {
            let res = execute_external_bash_script_with_toolchain(
                &script_path,
                &args,
                &cwd,
                &log_root,
                keep_logs,
                manual_protected,
                &scrubber,
                &toolchain,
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
                if finished.is_none() && !batch.is_empty() {
                    cx.update(|cx| {
                        log_view.update(cx, |lv, cx| lv.append_summary_logs(batch, cx));
                    });
                    continue;
                }
                if let Some(res) = finished {
                    cx.update(|cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.cicd.running = false;
                                ops.cicd.cancel = None;
                                log_view.update(cx, |lv, cx| {
                                    lv.append_summary_logs(batch, cx);
                                    match res {
                                        Ok(r) => {
                                            let last_err = r
                                                .log_tail
                                                .iter()
                                                .rev()
                                                .map(|s| s.trim())
                                                .find(|s| !s.is_empty() && !s.starts_with("==="))
                                                .map(str::to_owned);
                                            lv.append_summary_logs(
                                                vec![format!(
                                                    "=== 外部脚本结束 · 退出码 {} ({}ms) ===",
                                                    r.exit_code, r.elapsed_ms
                                                )],
                                                cx,
                                            );
                                            if r.passed {
                                                v.error = None;
                                                v.receipt =
                                                    Some("外部 Bash 脚本执行通过".into());
                                            } else if r.cancelled {
                                                v.error = None;
                                                v.receipt =
                                                    Some("外部 Bash 脚本已中止".into());
                                            } else {
                                                v.receipt = None;
                                                v.error = Some(match last_err {
                                                    Some(line) => format!(
                                                        "外部 Bash 脚本失败（退出码 {}）：{line}",
                                                        r.exit_code
                                                    ),
                                                    None => format!(
                                                        "外部 Bash 脚本失败（退出码 {}），请查看右侧执行日志",
                                                        r.exit_code
                                                    ),
                                                });
                                            }
                                        }
                                        Err(e) => {
                                            lv.append_summary_logs(
                                                vec![format!("[错误] {e}")],
                                                cx,
                                            );
                                            v.error = Some(format!("执行外部脚本失败 · {e}"));
                                        }
                                    }
                                    lv.set_running(false, cx);
                                });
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

    /// 弹出按模块回滚确认框（调用 `<script> <module> rollback [target] [version]`）。
    pub(super) fn open_module_rollback_dialog(
        &mut self,
        module: String,
        target: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ops) = &self.ops else { return };
        if ops.manual {
            self.error = Some("当前处于人工验收保护期，已拦截服务器模块回滚".into());
            cx.notify();
            return;
        }
        let Some(env) = ops.cicd.current_env().cloned() else {
            return;
        };
        let ver_in =
            cx.new(|cx| InputState::new(w, cx).placeholder("留空回滚上一备份版本，如 v2026.12.20"));
        let target_label = target.as_deref().unwrap_or("默认");
        let owner = cx.weak_entity();
        let mod_title = module.clone();
        let tgt_desc = target_label.to_owned();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let o_go = owner.clone();
            let vi = ver_in.clone();
            let m_go = module.clone();
            let t_go = target.clone();
            let is_prod = env.production;
            dialog
                .title(format!(
                    "模块回滚 · {} ({mod_title} / {tgt_desc})",
                    env.name
                ))
                .description(
                    "将通过 SSH 调用远端部署脚本的模块化 rollback 子命令，请核对目标与版本。",
                )
                .width(px(520.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(div().text_xs().child("指定备份版本号（可选）"))
                        .child(Input::new(&ver_in).small()),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("mrb-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("mrb-confirm")
                                .small()
                                .when(is_prod, |b| b.danger())
                                .when(!is_prod, |b| b.primary())
                                .label("执行模块回滚")
                                .on_click(move |_, w, cx| {
                                    let raw = vi.read(cx).value().trim().to_owned();
                                    let ver = (!raw.is_empty()).then_some(raw);
                                    let (op_target, op_extra) = if t_go.is_some() {
                                        (t_go.clone(), ver)
                                    } else {
                                        (ver, None)
                                    };
                                    w.close_dialog(cx);
                                    let _ = o_go.update(cx, |v, cx| {
                                        v.run_remote_quick_op(
                                            RemoteOpKind::ModuleCommand {
                                                module: m_go.clone(),
                                                action: "rollback".into(),
                                                target: op_target,
                                                extra: op_extra,
                                            },
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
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
        let Some(server) = env
            .server
            .clone()
            .filter(|s| !s.host.trim().is_empty())
            .or_else(|| resolve_env_server_preview(&env).map(|pv| pv.server))
        else {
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
            RemoteOpKind::Status => "查看服务状态".to_owned(),
            RemoteOpKind::ListBackups => "列出可回滚备份".to_owned(),
            RemoteOpKind::Rollback { .. } => "执行版本回滚".to_owned(),
            RemoteOpKind::ServiceLogs => "查看近期服务日志".to_owned(),
            RemoteOpKind::ModuleCommand { module, action, .. } => {
                format!("远端运维 {module} {action}")
            }
        };
        let header_line = format!("=== 远端运维：{op_label} · {} ===", env.name);
        let scrubber = SecretScrubber::from_credentials(&creds);
        let cancel = Arc::new(AtomicBool::new(false));
        ops.cicd.running = true;
        ops.cicd.cancel = Some(Arc::clone(&cancel));
        let remote_console = ops.cicd.remote_console.clone();
        remote_console.update(cx, |rc, cx| rc.start(Some(header_line.clone()), cx));
        let log_view = ops.cicd.log_view.clone();
        log_view.update(cx, |lv, cx| {
            lv.reset_for_new_run(Vec::new(), Some(header_line), true, cx);
        });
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
                                        let cleaned: Vec<String> = lines
                                            .into_iter()
                                            .map(|l| gitspace_domain::strip_ansi_and_control(&l))
                                            .collect();
                                        let err_msg = (code != 0).then(|| {
                                            describe_remote_failure(&op_label, code, &cleaned)
                                        });
                                        let end_line =
                                            format!("=== 远端运维结束 · 退出码 {code} ===");
                                        let mut out_lines = cleaned.clone();
                                        out_lines.push(end_line.clone());
                                        remote_console.update(cx, |rc, cx| {
                                            rc.finish(Some(code), out_lines, cx);
                                        });
                                        let mut log_lines = cleaned;
                                        log_lines.push(end_line);
                                        log_view.update(cx, |lv, cx| {
                                            lv.append_summary_logs(log_lines, cx);
                                            lv.set_running(false, cx);
                                        });
                                        if let Some(msg) = err_msg {
                                            v.receipt = None;
                                            v.error = Some(msg);
                                        } else {
                                            v.error = None;
                                            v.receipt = Some(format!("{op_label} 执行完成"));
                                        }
                                    }
                                    Err(e) => {
                                        let err_line = format!("[错误] {e}");
                                        remote_console.update(cx, |rc, cx| {
                                            rc.finish(Some(-1), vec![err_line.clone()], cx);
                                        });
                                        log_view.update(cx, |lv, cx| {
                                            lv.append_summary_logs(vec![err_line], cx);
                                            lv.set_running(false, cx);
                                        });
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

    /// 打开「流水线编排与 mise 任务」配置弹窗（支持发布阶段/顺序/依赖 DAG 编辑与本地 mise 任务协同）。
    pub(super) fn open_pipeline_orchestration_dialog(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_root) = self.workspace_root_path().map(Path::to_path_buf) else {
            return;
        };
        let (cfg_snapshot, active_env_idx) = {
            let Some(ops) = &mut self.ops else { return };
            ops.cicd.mise_tasks = discover_mise_tasks(&ws_root, &ops.cicd.config.toolchain);
            (ops.cicd.config.clone(), ops.cicd.active_env)
        };
        let active_tab = Rc::new(std::cell::Cell::new(0u8));
        let enforce_be_first = Rc::new(std::cell::Cell::new(
            cfg_snapshot.enforce_backend_before_frontend,
        ));
        let targets_draft = Rc::new(RefCell::new(cfg_snapshot.targets.clone()));
        let mise_snap = Rc::new(RefCell::new({
            self.ops
                .as_ref()
                .map(|o| o.cicd.mise_tasks.clone())
                .unwrap_or_default()
        }));
        let cfg_base = cfg_snapshot.clone();
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let tab_val = active_tab.get();
            let enforce_val = enforce_be_first.get();
            let draft_now = targets_draft.borrow().clone();
            let snap_now = mise_snap.borrow().clone();
            let target_refs: Vec<_> = draft_now.iter().collect();
            let plan_res = resolve_deploy_plan(&target_refs, enforce_val);
            let can_save = plan_res.is_ok();

            let (o_t0, o_t1) = (owner.clone(), owner.clone());
            let (t_c0, t_c1) = (active_tab.clone(), active_tab.clone());
            let tab_bar = shell::segmented_wrap(cx)
                .child(
                    shell::segmented_item("cicd-orch-tab-dag", tab_val == 0, cx)
                        .child("原生依赖编排")
                        .on_click(move |_, w, cx| {
                            t_c0.set(0);
                            let _ = o_t0.update(cx, |_, cx| cx.notify());
                            w.refresh();
                        }),
                )
                .child(
                    shell::segmented_item("cicd-orch-tab-mise", tab_val == 1, cx)
                        .child(format!("mise 任务编排 ({})", snap_now.tasks.len()))
                        .on_click(move |_, w, cx| {
                            t_c1.set(1);
                            let _ = o_t1.update(cx, |_, cx| cx.notify());
                            w.refresh();
                        }),
                );

            let content: AnyElement = if tab_val == 0 {
                let ef_c = enforce_be_first.clone();
                let o_ef = owner.clone();
                let wave_banner: AnyElement = match &plan_res {
                    Ok(plan) => {
                        let summary = if draft_now.is_empty() {
                            "当前工作区尚无已登记目标".into()
                        } else {
                            format_plan_waves_summary(&target_refs, plan)
                        };
                        v_flex()
                            .w_full()
                            .p_2p5()
                            .gap_1()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(cx.theme().success.opacity(0.32))
                            .bg(cx.theme().success.opacity(0.06))
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        shell::icon("git-merge")
                                            .size(px(12.))
                                            .text_color(cx.theme().success),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().success)
                                            .child(format!(
                                                "拓扑发布波次（共 {} 波）",
                                                plan.waves.len()
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .line_height(px(17.))
                                    .whitespace_normal()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(summary),
                            )
                            .into_any_element()
                    }
                    Err(err_msg) => shell::dialog_notice(
                        "circle-alert",
                        err_msg.clone(),
                        shell::Tone::Danger,
                        cx,
                    )
                    .into_any_element(),
                };

                let all_ids: Vec<(String, String)> = draft_now
                    .iter()
                    .map(|t| (t.id.clone(), t.label.clone()))
                    .collect();
                let mut rows_col = v_flex().w_full().gap_2();
                for (tidx, tgt) in draft_now.iter().enumerate() {
                    let eff_stage = effective_deploy_stage(tgt);
                    let mut stage_seg = shell::segmented_wrap(cx);
                    for st in DeployStage::ALL {
                        let d_rc = targets_draft.clone();
                        let o_st = owner.clone();
                        stage_seg = stage_seg.child(
                            shell::segmented_item(
                                SharedString::from(format!("cicd-orch-st-{tidx}-{}", st.rank())),
                                tgt.deploy_stage == st,
                                cx,
                            )
                            .child(st.short_label())
                            .on_click(move |_, w, cx| {
                                if let Some(slot) = d_rc.borrow_mut().get_mut(tidx) {
                                    slot.deploy_stage = st;
                                }
                                let _ = o_st.update(cx, |_, cx| cx.notify());
                                w.refresh();
                            }),
                        );
                    }
                    let d_up = targets_draft.clone();
                    let d_dn = targets_draft.clone();
                    let o_up = owner.clone();
                    let o_dn = owner.clone();
                    let mut dep_chips = h_flex().w_full().flex_wrap().gap_1().items_center();
                    for (other_id, other_lbl) in &all_ids {
                        if other_id == &tgt.id {
                            continue;
                        }
                        let selected = tgt.deploy_depends_on.iter().any(|x| x == other_id);
                        let oid = other_id.clone();
                        let d_cp = targets_draft.clone();
                        let o_cp = owner.clone();
                        dep_chips = dep_chips.child(
                            Button::new(SharedString::from(format!(
                                "cicd-orch-ddep-{tidx}-{other_id}"
                            )))
                            .xsmall()
                            .when(selected, |b| b.primary())
                            .when(!selected, |b| b.outline())
                            .label(if selected {
                                format!("✓ {other_lbl}")
                            } else {
                                other_lbl.clone()
                            })
                            .on_click(move |_, w, cx| {
                                if let Some(slot) = d_cp.borrow_mut().get_mut(tidx) {
                                    if let Some(pos) =
                                        slot.deploy_depends_on.iter().position(|x| x == &oid)
                                    {
                                        slot.deploy_depends_on.remove(pos);
                                    } else {
                                        slot.deploy_depends_on.push(oid.clone());
                                    }
                                }
                                let _ = o_cp.update(cx, |_, cx| cx.notify());
                                w.refresh();
                            }),
                        );
                    }

                    let mut bdep_chips = h_flex().w_full().flex_wrap().gap_1().items_center();
                    for (other_id, other_lbl) in &all_ids {
                        if other_id == &tgt.id {
                            continue;
                        }
                        let selected = tgt.build_depends_on.iter().any(|x| x == other_id);
                        let oid = other_id.clone();
                        let d_cp = targets_draft.clone();
                        let o_cp = owner.clone();
                        bdep_chips = bdep_chips.child(
                            Button::new(SharedString::from(format!(
                                "cicd-orch-bdep-{tidx}-{other_id}"
                            )))
                            .xsmall()
                            .when(selected, |b| b.primary())
                            .when(!selected, |b| b.outline())
                            .label(if selected {
                                format!("✓ {other_lbl}")
                            } else {
                                other_lbl.clone()
                            })
                            .on_click(move |_, w, cx| {
                                if let Some(slot) = d_cp.borrow_mut().get_mut(tidx) {
                                    if let Some(pos) =
                                        slot.build_depends_on.iter().position(|x| x == &oid)
                                    {
                                        slot.build_depends_on.remove(pos);
                                    } else {
                                        slot.build_depends_on.push(oid.clone());
                                    }
                                }
                                let _ = o_cp.update(cx, |_, cx| cx.notify());
                                w.refresh();
                            }),
                        );
                    }

                    rows_col = rows_col.child(
                        v_flex()
                            .w_full()
                            .p_2p5()
                            .gap_1p5()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(cx.theme().border.opacity(0.75))
                            .bg(cx.theme().muted.opacity(0.14))
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(tgt.label.clone()),
                                    )
                                    .child(shell::badge(
                                        format!("生效: {}", eff_stage.short_label()),
                                        match eff_stage {
                                            DeployStage::Infra => shell::Tone::Warning,
                                            DeployStage::Backend => shell::Tone::Primary,
                                            DeployStage::Post => shell::Tone::Success,
                                            _ => shell::Tone::Neutral,
                                        },
                                        cx,
                                    ))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_color(cx.theme().muted_foreground)
                                            .child(format!("序 {}", tgt.deploy_order)),
                                    )
                                    .child(
                                        Button::new(("cicd-orch-up", tidx))
                                            .xsmall()
                                            .ghost()
                                            .icon(shell::icon("arrow-up").size(px(11.)))
                                            .tooltip("提前顺序（deploy_order - 10）")
                                            .on_click(move |_, w, cx| {
                                                if let Some(slot) =
                                                    d_up.borrow_mut().get_mut(tidx)
                                                {
                                                    slot.deploy_order =
                                                        slot.deploy_order.saturating_sub(10);
                                                }
                                                let _ = o_up.update(cx, |_, cx| cx.notify());
                                                w.refresh();
                                            }),
                                    )
                                    .child(
                                        Button::new(("cicd-orch-dn", tidx))
                                            .xsmall()
                                            .ghost()
                                            .icon(shell::icon("arrow-down").size(px(11.)))
                                            .tooltip("延后顺序（deploy_order + 10）")
                                            .on_click(move |_, w, cx| {
                                                if let Some(slot) =
                                                    d_dn.borrow_mut().get_mut(tidx)
                                                {
                                                    slot.deploy_order =
                                                        slot.deploy_order.saturating_add(10);
                                                }
                                                let _ = o_dn.update(cx, |_, cx| cx.notify());
                                                w.refresh();
                                            }),
                                    ),
                            )
                            .child(stage_seg)
                            .when(all_ids.len() > 1, |c| {
                                c.child(
                                    h_flex()
                                        .w_full()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            div()
                                                .w(px(56.))
                                                .flex_shrink_0()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("发布依赖"),
                                        )
                                        .child(div().flex_1().child(dep_chips)),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            div()
                                                .w(px(56.))
                                                .flex_shrink_0()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("构建依赖"),
                                        )
                                        .child(div().flex_1().child(bdep_chips)),
                                )
                            }),
                    );
                }

                v_flex()
                    .w_full()
                    .gap_2p5()
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(
                                Switch::new("cicd-orch-be-first")
                                    .checked(enforce_val)
                                    .on_click(move |checked, w, cx| {
                                        ef_c.set(*checked);
                                        let _ = o_ef.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                    }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .child("默认后端优先于前端发布（基础设施 → 后端服务 → 前端应用 → 后置任务 阶段闸门）"),
                            ),
                    )
                    .child(wave_banner)
                    .child(
                        v_flex()
                            .id("cicd-orch-targets-scroll")
                            .w_full()
                            .max_h(px(360.))
                            .overflow_y_scroll()
                            .pr_2()
                            .child(rows_col),
                    )
                    .into_any_element()
            } else {
                let mut tmp_cfg = cfg_base.clone();
                tmp_cfg.enforce_backend_before_frontend = enforce_val;
                tmp_cfg.targets = draft_now.clone();
                let generated_toml =
                    generate_mise_pipeline_toml(&tmp_cfg, tmp_cfg.environments.get(active_env_idx));
                let copy_toml = generated_toml.clone();
                let ms_ref = mise_snap.clone();
                let o_ref = owner.clone();
                let ws_ref = ws_root.clone();
                let tc_ref = cfg_base.toolchain.clone();
                let status_line = if !snap_now.mise_available {
                    "本机未检测到 mise 可执行文件（可点击顶部「工具链」查看或安装）。"
                        .to_owned()
                } else if !snap_now.has_config {
                    "当前工作区尚无 mise.toml / .mise/tasks，可将下方模板复制为 mise.toml 使用。"
                        .to_owned()
                } else {
                    format!("已发现 {} 个本地 mise 任务。", snap_now.tasks.len())
                };
                let mut task_rows = v_flex().w_full().gap_1p5();
                for (midx, task) in snap_now.tasks.iter().enumerate() {
                    let tname_dry = task.name.clone();
                    let tname_run = task.name.clone();
                    let o_dry = owner.clone();
                    let o_run = owner.clone();
                    let dep_summary = if !task.depends.is_empty() {
                        format!("depends: {}", task.depends.join(", "))
                    } else if !task.wait_for.is_empty() {
                        format!("wait_for: {}", task.wait_for.join(", "))
                    } else {
                        String::new()
                    };
                    task_rows = task_rows.child(
                        h_flex()
                            .w_full()
                            .px_2p5()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .rounded(px(7.))
                            .border_1()
                            .border_color(cx.theme().border.opacity(0.65))
                            .bg(cx.theme().muted.opacity(0.14))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_xs()
                                                    .font_family(cx.theme().mono_font_family.clone())
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(task.name.clone()),
                                            )
                                            .when(!dep_summary.is_empty(), |r| {
                                                r.child(shell::badge(
                                                    dep_summary.clone(),
                                                    shell::Tone::Neutral,
                                                    cx,
                                                ))
                                            }),
                                    )
                                    .when(!task.description.is_empty(), |c| {
                                        c.child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(task.description.clone()),
                                        )
                                    }),
                            )
                            .child(
                                Button::new(("cicd-mise-dry", midx))
                                    .xsmall()
                                    .outline()
                                    .label("预演 -n")
                                    .on_click(move |_, w, cx| {
                                        let tn = tname_dry.clone();
                                        w.close_dialog(cx);
                                        let _ = o_dry.update(cx, |v, cx| {
                                            v.start_mise_task(tn, vec!["-n".into()], cx);
                                        });
                                    }),
                            )
                            .child(
                                Button::new(("cicd-mise-run", midx))
                                    .xsmall()
                                    .primary()
                                    .label("运行")
                                    .on_click(move |_, w, cx| {
                                        let tn = tname_run.clone();
                                        w.close_dialog(cx);
                                        let _ = o_run.update(cx, |v, cx| {
                                            v.start_mise_task(tn, Vec::new(), cx);
                                        });
                                    }),
                            ),
                    );
                }
                v_flex()
                    .w_full()
                    .gap_2p5()
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(status_line),
                            )
                            .child(
                                Button::new("cicd-mise-refresh")
                                    .xsmall()
                                    .outline()
                                    .icon(shell::icon("refresh-cw").size(px(11.)))
                                    .label("刷新任务")
                                    .on_click(move |_, w, cx| {
                                        let refreshed = discover_mise_tasks(&ws_ref, &tc_ref);
                                        *ms_ref.borrow_mut() = refreshed.clone();
                                        let _ = o_ref.update(cx, |v, cx| {
                                            if let Some(o) = &mut v.ops {
                                                o.cicd.mise_tasks = refreshed;
                                            }
                                            cx.notify();
                                        });
                                        w.refresh();
                                    }),
                            ),
                    )
                    .when_some(snap_now.error.as_ref(), |c, err| {
                        c.child(shell::dialog_notice(
                            "triangle-alert",
                            err.clone(),
                            shell::Tone::Warning,
                            cx,
                        ))
                    })
                    .when(!snap_now.tasks.is_empty(), |c| {
                        c.child(
                            v_flex()
                                .id("cicd-mise-tasks-scroll")
                                .w_full()
                                .max_h(px(180.))
                                .overflow_y_scroll()
                                .pr_2()
                                .child(task_rows),
                        )
                    })
                    .child(
                        v_flex()
                            .w_full()
                            .gap_1p5()
                            .pt_1()
                            .border_t_1()
                            .border_color(cx.theme().border.opacity(0.6))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child("导出标准 mise.toml 编排模板"),
                                    )
                                    .child(
                                        Button::new("cicd-mise-copy-toml")
                                            .xsmall()
                                            .outline()
                                            .icon(shell::icon("copy").size(px(11.)))
                                            .label("复制 TOML")
                                            .on_click(move |_, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    copy_toml.clone(),
                                                ));
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("cicd-mise-toml-preview")
                                    .w_full()
                                    .max_h(px(200.))
                                    .overflow_y_scroll()
                                    .p_2p5()
                                    .rounded(px(7.))
                                    .border_1()
                                    .border_color(cx.theme().border.opacity(0.65))
                                    .bg(cx.theme().muted.opacity(0.24))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .line_height(px(16.))
                                    .whitespace_normal()
                                    .child(generated_toml),
                            ),
                    )
                    .into_any_element()
            };

            let o_save = owner.clone();
            let d_save = targets_draft.clone();
            let ef_save = enforce_be_first.clone();
            dialog
                .title("流水线依赖编排与 mise 任务")
                .description("原生 Rust DAG 调度默认保障后端服务先于前端发布并完成健康检查；也可协同工作区 mise 任务编排。")
                .width(px(760.))
                .child(v_flex().w_full().gap_2p5().child(tab_bar).child(content))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cicd-orch-cancel")
                                .small()
                                .label("关闭")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cicd-orch-save")
                                .small()
                                .primary()
                                .disabled(!can_save)
                                .label("保存编排")
                                .on_click(move |_, w, cx| {
                                    let updated = d_save.borrow().clone();
                                    let enforce = ef_save.get();
                                    w.close_dialog(cx);
                                    let _ = o_save.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.config.enforce_backend_before_frontend =
                                                enforce;
                                            ops.cicd.config.targets = updated;
                                        }
                                        v.persist_cicd_config("已保存流水线编排与依赖配置", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 在后台线程受控流式运行本地 `mise` 任务，输出脱敏并写入右侧总日志。
    pub(super) fn start_mise_task(
        &mut self,
        task_name: String,
        extra_args: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_root) = self.workspace_root_path().map(Path::to_path_buf) else {
            return;
        };
        let (Ok(db), Some(ops)) = (self.workspace_db(), &mut self.ops) else {
            return;
        };
        if ops.cicd.running {
            return;
        }
        let (log_root, _, _) = db.resolve_cicd_dirs(ops.key, &ops.cicd.config);
        let keep_logs = ops.cicd.config.keep_logs;
        let toolchain = ops.cicd.config.toolchain.clone();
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
        let log_view = ops.cicd.log_view.clone();
        let header = format!(
            "=== 启动 mise 任务 · {} {} ===",
            task_name,
            extra_args.join(" ")
        );
        log_view.update(cx, |lv, cx| {
            lv.reset_for_new_run(Vec::new(), Some(header), true, cx);
        });
        cx.notify();

        let task_clone = task_name.clone();
        std::thread::spawn(move || {
            let res = execute_mise_task(
                &ws_root,
                &task_clone,
                &extra_args,
                &log_root,
                keep_logs,
                manual_protected,
                &scrubber,
                &toolchain,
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
                if finished.is_none() && !batch.is_empty() {
                    cx.update(|cx| {
                        log_view.update(cx, |lv, cx| lv.append_summary_logs(batch, cx));
                    });
                    continue;
                }
                if let Some(res) = finished {
                    cx.update(|cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.cicd.running = false;
                                ops.cicd.cancel = None;
                                log_view.update(cx, |lv, cx| {
                                    lv.append_summary_logs(batch, cx);
                                    match res {
                                        Ok(r) => {
                                            lv.append_summary_logs(
                                                vec![format!(
                                                    "=== mise 任务结束 · 退出码 {} ({}ms) ===",
                                                    r.exit_code, r.elapsed_ms
                                                )],
                                                cx,
                                            );
                                            if r.passed {
                                                v.error = None;
                                                v.receipt =
                                                    Some(format!("mise 任务「{task_name}」通过"));
                                            } else if r.cancelled {
                                                v.error = None;
                                                v.receipt =
                                                    Some(format!("mise 任务「{task_name}」已中止"));
                                            } else {
                                                v.receipt = None;
                                                v.error = Some(format!(
                                                    "mise 任务「{task_name}」失败（退出码 {}），请查看右侧执行日志",
                                                    r.exit_code
                                                ));
                                            }
                                        }
                                        Err(e) => {
                                            lv.append_summary_logs(
                                                vec![format!("[错误] {e}")],
                                                cx,
                                            );
                                            v.error = Some(format!("执行 mise 任务失败 · {e}"));
                                        }
                                    }
                                    lv.set_running(false, cx);
                                });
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
