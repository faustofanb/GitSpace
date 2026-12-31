//! CI/CD 扩展交互弹窗：发布分支与挑提交（含线上版本对比）、外部独立 Bash 脚本解析与受控运行、服务器快捷运维与回滚确认。

use super::*;
use gitspace_workspace::{
    BashScriptTemplate, BranchCompareReport, CdToolOverrides, CicdSource, CommitDeployStatus,
    DeployedVersionInfo, EnvServerCredentials, ReleaseCheckoutStrategy, RemoteOpKind,
    SecretScrubber, compare_target_with_deployed, create_bash_script_from_template,
    describe_remote_failure, discover_bash_deploy_scripts,
    execute_external_bash_script_with_toolchain, execute_mise_task, execute_remote_op,
    install_tool_with_mise, load_env_from_conf, normalize_conf_prefix, read_bash_script_content,
    resolve_env_server_preview, save_bash_script_content,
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

/// 清洗并完整保留命令失败输出行（去除 ANSI/控制符与分隔行，不截断）。
fn format_tail_failure(prefix: &str, code: i32, lines: &[String]) -> String {
    let cleaned: Vec<String> = lines
        .iter()
        .map(|s| {
            gitspace_domain::strip_ansi_and_control(s)
                .trim_end()
                .to_owned()
        })
        .filter(|s| {
            let trimmed = s.trim();
            !trimmed.is_empty() && !trimmed.starts_with("===")
        })
        .collect();
    if cleaned.is_empty() {
        format!("{prefix}失败（退出码 {code}），请查看右侧执行日志")
    } else if cleaned.len() == 1 {
        format!("{prefix}失败（退出码 {code}）：{}", cleaned[0])
    } else {
        format!("{prefix}失败（退出码 {code}）：\n{}", cleaned.join("\n"))
    }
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

impl WorkspacePreview {
    /// 按仓库相对路径打开「发布分支 / 挑提交」交互弹窗（兼容 v2 节点源码绑定）。
    pub(super) fn open_release_branch_dialog_for_repo(
        &mut self,
        repo_rel: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let maybe_idx = if let Some(o) = &mut self.ops {
            if !o.cicd.config.targets.iter().any(|t| t.repo_rel == repo_rel) {
                o.cicd.sync_v1_projection();
            }
            o.cicd
                .config
                .targets
                .iter()
                .position(|t| t.repo_rel == repo_rel)
        } else {
            None
        };
        if let Some(idx) = maybe_idx {
            self.open_release_branch_dialog(idx, w, cx);
        } else {
            self.error = Some(format!(
                "当前投影目标中未找到仓库 {repo_rel}，请先保存节点绑定后重试"
            ));
            cx.notify();
        }
    }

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

            let mut body_inner = v_flex()
                .w_full()
                .min_w_0()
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
                        .w_full()
                        .flex_shrink_0()
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new("rel-mode-latest")
                                .xsmall()
                                .when(!state_snap.selective_mode, |b| b.primary())
                                .when(state_snap.selective_mode, |b| b.outline())
                                .label("模式 1：开发分支最新提交")
                                .on_click(move |_, w, cx| {
                                    d_m0.borrow_mut().selective_mode = false;
                                    let _ = o_m0.update(cx, |_, cx| cx.notify());
                                    w.refresh();
                                }),
                        )
                        .child(
                            Button::new("rel-mode-select")
                                .xsmall()
                                .when(state_snap.selective_mode, |b| b.primary())
                                .when(!state_snap.selective_mode, |b| b.outline())
                                .label("模式 2：挑提交新建发布分支")
                                .on_click(move |_, w, cx| {
                                    d_m1.borrow_mut().selective_mode = true;
                                    let _ = o_m1.update(cx, |_, cx| cx.notify());
                                    w.refresh();
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .flex_shrink_0()
                        .gap_2()
                        .items_end()
                        .child(
                            div()
                                .w(px(110.))
                                .flex_shrink_0()
                                .child(field("远端名", &remote_in)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(field("基准开发分支", &dev_in)),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1p5()
                                .pb_1()
                                .items_center()
                                .child(
                                    Switch::new("rel-fetch")
                                        .checked(state_snap.fetch_remote)
                                        .on_click(move |on, w, cx| {
                                            d_fetch.borrow_mut().fetch_remote = *on;
                                            let _ = o_fetch.update(cx, |_, cx| cx.notify());
                                            w.refresh();
                                        }),
                                )
                                .child(div().text_xs().child("构建前 fetch")),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .flex_shrink_0()
                        .flex_wrap()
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
                                .on_click(move |_, w, cx| {
                                    d_s0.borrow_mut().strategy_kind = 0;
                                    let _ = o_s0.update(cx, |_, cx| cx.notify());
                                    w.refresh();
                                }),
                        )
                        .child(
                            Button::new("rel-strat-wt")
                                .xsmall()
                                .when(state_snap.strategy_kind == 1, |b| b.primary())
                                .when(state_snap.strategy_kind != 1, |b| b.outline())
                                .label("按需隔离工作树")
                                .on_click(move |_, w, cx| {
                                    d_s1.borrow_mut().strategy_kind = 1;
                                    let _ = o_s1.update(cx, |_, cx| cx.notify());
                                    w.refresh();
                                }),
                        )
                        .child(
                            Button::new("rel-strat-inplace")
                                .xsmall()
                                .when(state_snap.strategy_kind == 2, |b| b.primary())
                                .when(state_snap.strategy_kind != 2, |b| b.outline())
                                .label("原地检出")
                                .on_click(move |_, w, cx| {
                                    d_s2.borrow_mut().strategy_kind = 2;
                                    let _ = o_s2.update(cx, |_, cx| cx.notify());
                                    w.refresh();
                                }),
                        ),
                )
                .when(state_snap.strategy_kind == 0, |v| {
                    let o_pick_rel = owner.clone();
                    let ri_pick = reusable_in.clone();
                    v.child(
                        h_flex()
                            .w_full()
                            .flex_shrink_0()
                            .gap_2()
                            .items_end()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(field("独立部署克隆目录绝对路径", &reusable_in)),
                            )
                            .child(
                                Button::new("rel-pick-rdir")
                                    .small()
                                    .outline()
                                    .flex_shrink_0()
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
                            .flex_shrink_0()
                            .gap_2()
                            .items_center()
                            .child(
                                Switch::new("rel-allow-reset")
                                    .checked(state_snap.allow_clean_reset)
                                    .on_click(move |on, w, cx| {
                                        d_rst.borrow_mut().allow_clean_reset = *on;
                                        let _ = o_rst.update(cx, |_, cx| cx.notify());
                                        w.refresh();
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
                            .flex_shrink_0()
                            .gap_2()
                            .items_center()
                            .child(
                                Switch::new("rel-keep-wt")
                                    .checked(state_snap.keep_worktree)
                                    .on_click(move |on, w, cx| {
                                        d_kwt.borrow_mut().keep_worktree = *on;
                                        let _ = o_kwt.update(cx, |_, cx| cx.notify());
                                        w.refresh();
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

                let commits_data = report.commits.clone();
                let commit_count = commits_data.len();
                let dropped_snap = state_snap.dropped_oids.clone();
                let draft_list = draft.clone();
                let owner_list = owner.clone();
                let list_h = ((commit_count.min(7) * 32) as f32).max(32.);
                let commit_list = div()
                    .id("rel-commit-list")
                    .w_full()
                    .h(px(list_h))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        uniform_list("rel-commit-uniform", commit_count, move |range, _, cx| {
                            let mut out = Vec::with_capacity(range.len());
                            for cidx in range {
                                let Some(item) = commits_data.get(cidx) else {
                                    continue;
                                };
                                let oid = item.commit.oid.clone();
                                let short = if oid.len() >= 8 { &oid[..8] } else { &oid };
                                let included = !dropped_snap.contains(&oid);
                                let d_chk = draft_list.clone();
                                let o_chk = owner_list.clone();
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
                                        CommitDeployStatus::PendingNew => {
                                            ("待部署", shell::Tone::Primary)
                                        }
                                        CommitDeployStatus::ServerOnly => {
                                            ("仅线上", shell::Tone::Warning)
                                        }
                                    }
                                };
                                out.push(
                                    h_flex()
                                        .w_full()
                                        .h(px(32.))
                                        .min_w_0()
                                        .flex_shrink_0()
                                        .px_2p5()
                                        .gap_2()
                                        .items_center()
                                        .when(cidx > 0, |r| {
                                            r.border_t_1()
                                                .border_color(cx.theme().border.opacity(0.6))
                                        })
                                        .child(
                                            Checkbox::new(("rel-c", cidx))
                                                .checked(included)
                                                .on_click(move |checked, w, cx| {
                                                    let mut dr = d_chk.borrow_mut();
                                                    if *checked {
                                                        dr.dropped_oids.remove(&oid_chk);
                                                    } else {
                                                        dr.dropped_oids.insert(oid_chk.clone());
                                                    }
                                                    drop(dr);
                                                    let _ = o_chk.update(cx, |_, cx| cx.notify());
                                                    w.refresh();
                                                }),
                                        )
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
                            out
                        })
                        .size_full(),
                    );

                body_inner = body_inner
                    .child(
                        h_flex()
                            .w_full()
                            .flex_shrink_0()
                            .gap_2()
                            .items_end()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(field("新建发布分支名", &new_br_in)),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap_1p5()
                                    .pb_1()
                                    .items_center()
                                    .child(
                                        Switch::new("rel-keep-br")
                                            .checked(state_snap.keep_branch)
                                            .on_click(move |on, w, cx| {
                                                d_kbr.borrow_mut().keep_branch = *on;
                                                let _ = o_kbr.update(cx, |_, cx| cx.notify());
                                                w.refresh();
                                            }),
                                    )
                                    .child(div().text_xs().child("保留新建分支")),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .flex_shrink_0()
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
                                    .on_click(move |_, w, cx| {
                                        d_all.borrow_mut().dropped_oids.clear();
                                        let _ = o_all.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                    }),
                            )
                            .child(
                                Button::new("rel-pick-pending")
                                    .xsmall()
                                    .ghost()
                                    .label("仅保留已部署")
                                    .on_click(move |_, w, cx| {
                                        let mut dr = d_pending.borrow_mut();
                                        dr.dropped_oids.clear();
                                        for c in &rep_for_pending {
                                            if c.status == CommitDeployStatus::PendingNew {
                                                dr.dropped_oids.insert(c.commit.oid.clone());
                                            }
                                        }
                                        drop(dr);
                                        let _ = o_pending.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                    }),
                            )
                            .child(
                                Button::new("rel-pick-restore")
                                    .xsmall()
                                    .ghost()
                                    .label("恢复上次剔除")
                                    .on_click(move |_, w, cx| {
                                        d_prev.borrow_mut().dropped_oids = prev_drop_copy.clone();
                                        let _ = o_prev.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                    }),
                            ),
                    )
                    .child(commit_list);
            }
            let body = div()
                .id("cicd-rel-picker-body")
                .w_full()
                .max_h(px(480.))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .pr_2()
                .child(body_inner);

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
                                            for pipe in &mut ops.cicd.config_v2.pipelines {
                                                for job in &mut pipe.jobs {
                                                    if let Some(rb) = job.repo_binding.as_mut()
                                                        && rb.repo_rel == rel_apply
                                                    {
                                                        rb.dev_branch = Some(dev_br.clone());
                                                        rb.remote_name = remote.clone();
                                                        if !rdir.is_empty() {
                                                            rb.reusable_deploy_dir =
                                                                Some(rdir.clone());
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        v.persist_cicd_config_v2("已应用发布分支来源配置", cx);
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
                                                        .config_v2
                                                        .external_bash_scripts
                                                        .contains(&created_s)
                                                        && !created
                                                            .starts_with(ws_root.join("deploy"))
                                                    {
                                                        ops.cicd
                                                            .config_v2
                                                            .external_bash_scripts
                                                            .push(created_s);
                                                    }
                                                    ops.cicd.bash_scripts =
                                                        discover_bash_deploy_scripts(
                                                            &ws_root,
                                                            &ops.cicd
                                                                .config_v2
                                                                .external_bash_scripts,
                                                        );
                                                }
                                                v.persist_cicd_config_v2(
                                                    "已创建外部 Bash 脚本",
                                                    cx,
                                                );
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

    /// 在后台线程执行 `mise` 安装命令并将实时输出流式写入右侧日志面板。
    pub(super) fn start_mise_install(&mut self, tool_spec: String, cx: &mut Context<Self>) {
        let cwd = self
            .workspace_root_path()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let Some(ops) = &mut self.ops else { return };
        if ops.cicd.running {
            return;
        }
        ops.cicd.view_mode = super::cicd::CicdViewMode::WarRoom;
        let tc = ops.cicd.config.toolchain.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<io::Result<i32>>();
        let run_gen = ops.cicd.run_gen.wrapping_add(1);
        ops.cicd.run_gen = run_gen;
        let ops_key = ops.key;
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

        let cancel_bg = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let res = install_tool_with_mise(&tool_spec, &cwd, &tc, &cancel_bg, &move |l| {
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
                if owner.upgrade().is_none() {
                    cancel.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
                let mut batch = Vec::new();
                while let Ok(line) = rx.try_recv() {
                    batch.push(line);
                }
                let finished = match done_rx.try_recv() {
                    Ok(res) => Some(res),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        Some(Err(io::Error::other("后台 mise 安装线程异常中断")))
                    }
                };
                if finished.is_none() && !batch.is_empty() {
                    let still_current = cx
                        .update(|cx| {
                            owner.update(cx, |v, cx| {
                                if v.ops.as_ref().is_some_and(|ops| {
                                    ops.key == ops_key && ops.cicd.run_gen == run_gen
                                }) {
                                    log_view.update(cx, |lv, cx| lv.append_summary_logs(batch, cx));
                                    true
                                } else {
                                    false
                                }
                            })
                        })
                        .unwrap_or(false);
                    if !still_current {
                        cancel.store(true, std::sync::atomic::Ordering::Release);
                        break;
                    }
                    continue;
                }
                if let Some(res) = finished {
                    cx.update(|cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if let Some(ops) = &mut v.ops
                                && ops.key == ops_key
                                && ops.cicd.run_gen == run_gen
                            {
                                ops.cicd.running = false;
                                ops.cicd.cancel = None;
                                log_view.update(cx, |lv, cx| {
                                    lv.append_summary_logs(batch, cx);
                                    match &res {
                                        Ok(code) => {
                                            let err_detail = (*code != 0).then(|| {
                                                format_tail_failure(
                                                    "mise 安装",
                                                    *code,
                                                    lv.live_logs(),
                                                )
                                            });
                                            lv.append_summary_logs(
                                                vec![format!("=== mise 结束 · 退出码 {code} ===")],
                                                cx,
                                            );
                                            if *code == 0 {
                                                v.error = None;
                                                v.receipt = Some("mise 安装完成".into());
                                            } else {
                                                v.receipt = None;
                                                v.error = err_detail;
                                            }
                                        }
                                        Err(e) => {
                                            lv.append_summary_logs(vec![format!("[错误] {e}")], cx);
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
            match load_env_from_conf(Path::new(cfg_path), &prefix, env.require_0600) {
                Ok((_, loaded)) => creds = loaded,
                Err(e) => {
                    self.error = Some(format!("读取外部凭据配置失败，已阻止启动脚本 · {e}"));
                    cx.notify();
                    return;
                }
            }
        }
        let scrubber = SecretScrubber::from_credentials(&creds);

        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let (done_tx, done_rx) =
            std::sync::mpsc::channel::<io::Result<gitspace_workspace::BashScriptRunResult>>();

        let run_gen = ops.cicd.run_gen.wrapping_add(1);
        ops.cicd.run_gen = run_gen;
        let ops_key = ops.key;
        ops.cicd.running = true;
        ops.cicd.cancel = Some(Arc::clone(&cancel));
        ops.cicd.view_mode = super::cicd::CicdViewMode::WarRoom;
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

        let cancel_bg = Arc::clone(&cancel);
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
                &cancel_bg,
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
                if owner.upgrade().is_none() {
                    cancel.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
                let mut batch = Vec::new();
                while let Ok(line) = rx.try_recv() {
                    batch.push(line);
                }
                let finished = match done_rx.try_recv() {
                    Ok(res) => Some(res),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        Some(Err(io::Error::other("后台 Bash 脚本线程异常中断")))
                    }
                };
                if finished.is_none() && !batch.is_empty() {
                    let still_current = cx
                        .update(|cx| {
                            owner.update(cx, |v, cx| {
                                if v.ops.as_ref().is_some_and(|ops| {
                                    ops.key == ops_key && ops.cicd.run_gen == run_gen
                                }) {
                                    log_view.update(cx, |lv, cx| lv.append_summary_logs(batch, cx));
                                    true
                                } else {
                                    false
                                }
                            })
                        })
                        .unwrap_or(false);
                    if !still_current {
                        cancel.store(true, std::sync::atomic::Ordering::Release);
                        break;
                    }
                    continue;
                }
                if let Some(res) = finished {
                    cx.update(|cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if let Some(ops) = &mut v.ops
                                && ops.key == ops_key
                                && ops.cicd.run_gen == run_gen
                            {
                                ops.cicd.running = false;
                                ops.cicd.cancel = None;
                                log_view.update(cx, |lv, cx| {
                                    lv.append_summary_logs(batch, cx);
                                    match res {
                                        Ok(r) => {
                                            lv.append_summary_logs(
                                                vec![format!(
                                                    "=== 外部脚本结束 · 退出码 {} ({}ms) ===",
                                                    r.exit_code, r.elapsed_ms
                                                )],
                                                cx,
                                            );
                                            if r.passed {
                                                v.error = None;
                                                v.receipt = Some("外部 Bash 脚本执行通过".into());
                                            } else if r.cancelled {
                                                v.error = None;
                                                v.receipt = Some("外部 Bash 脚本已中止".into());
                                            } else {
                                                v.receipt = None;
                                                v.error = Some(format_tail_failure(
                                                    "外部 Bash 脚本",
                                                    r.exit_code,
                                                    &r.log_tail,
                                                ));
                                            }
                                        }
                                        Err(e) => {
                                            lv.append_summary_logs(vec![format!("[错误] {e}")], cx);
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
        let run_gen = ops.cicd.run_gen.wrapping_add(1);
        ops.cicd.run_gen = run_gen;
        let ops_key = ops.key;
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
        let cancel_bg = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let res = execute_remote_op(
                &server,
                &creds,
                &CdToolOverrides::default(),
                &scrubber,
                op,
                &cancel_bg,
            );
            let _ = done_tx.send(res);
        });

        let owner = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                if owner.upgrade().is_none() {
                    cancel.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
                let finished = match done_rx.try_recv() {
                    Ok(res) => Some(res),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        Some(Err(io::Error::other("后台远端运维线程异常中断")))
                    }
                };
                if let Some(res) = finished {
                    cx.update(|cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if let Some(ops) = &mut v.ops
                                && ops.key == ops_key
                                && ops.cicd.run_gen == run_gen
                            {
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
            match load_env_from_conf(Path::new(cfg_path), &prefix, env.require_0600) {
                Ok((_, loaded)) => creds = loaded,
                Err(e) => {
                    self.error = Some(format!("读取外部凭据配置失败，已阻止启动 mise 任务 · {e}"));
                    cx.notify();
                    return;
                }
            }
        }
        let scrubber = SecretScrubber::from_credentials(&creds);
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let (done_tx, done_rx) =
            std::sync::mpsc::channel::<io::Result<gitspace_workspace::BashScriptRunResult>>();

        let run_gen = ops.cicd.run_gen.wrapping_add(1);
        ops.cicd.run_gen = run_gen;
        let ops_key = ops.key;
        ops.cicd.running = true;
        ops.cicd.cancel = Some(Arc::clone(&cancel));
        ops.cicd.view_mode = super::cicd::CicdViewMode::WarRoom;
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
        let cancel_bg = Arc::clone(&cancel);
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
                &cancel_bg,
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
                if owner.upgrade().is_none() {
                    cancel.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
                let mut batch = Vec::new();
                while let Ok(line) = rx.try_recv() {
                    batch.push(line);
                }
                let finished = match done_rx.try_recv() {
                    Ok(res) => Some(res),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        Some(Err(io::Error::other("后台 mise 任务线程异常中断")))
                    }
                };
                if finished.is_none() && !batch.is_empty() {
                    let still_current = cx
                        .update(|cx| {
                            owner.update(cx, |v, cx| {
                                if v.ops.as_ref().is_some_and(|ops| {
                                    ops.key == ops_key && ops.cicd.run_gen == run_gen
                                }) {
                                    log_view.update(cx, |lv, cx| lv.append_summary_logs(batch, cx));
                                    true
                                } else {
                                    false
                                }
                            })
                        })
                        .unwrap_or(false);
                    if !still_current {
                        cancel.store(true, std::sync::atomic::Ordering::Release);
                        break;
                    }
                    continue;
                }
                if let Some(res) = finished {
                    cx.update(|cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if let Some(ops) = &mut v.ops
                                && ops.key == ops_key
                                && ops.cicd.run_gen == run_gen
                            {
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
                                                v.error = Some(format_tail_failure(
                                                    &format!("mise 任务「{task_name}」"),
                                                    r.exit_code,
                                                    &r.log_tail,
                                                ));
                                            }
                                        }
                                        Err(e) => {
                                            lv.append_summary_logs(vec![format!("[错误] {e}")], cx);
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
