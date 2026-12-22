//! CI/CD 流水线运行控制、配置持久化与 120ms 流式日志隔离轮询。

use super::*;

impl WorkspacePreview {
    /// 从设置页或其他入口直达「运维 → CI/CD」。
    pub(in crate::preview) fn open_ops_cicd(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(ops) = &mut self.ops {
            ops.mode = Mode::Pipelines;
            ops.cicd.tab = CicdTab::Local;
            self.set_active_view(PrimaryView::Ops, cx);
            cx.notify();
            return;
        }
        self.open_ops_with_mode(Mode::Pipelines, w, cx);
    }

    /// 调用系统原生文件/目录选择窗口，并将选中的路径回填至指定输入框。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::preview) fn pick_path_into_input(
        &self,
        input: Entity<InputState>,
        files: bool,
        directories: bool,
        prompt: &'static str,
        base_strip: Option<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files,
            directories,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        let owner = cx.weak_entity();
        cx.spawn_in(w, async move |_, cx| {
            let picked = picker.await;
            let _ = cx.update(|w, cx| {
                if let Ok(Ok(Some(paths))) = picked
                    && let Some(path) = paths.into_iter().next()
                {
                    let display = if let Some(ref base) = base_strip
                        && let Ok(rel) = path.strip_prefix(base)
                    {
                        rel.display().to_string()
                    } else {
                        path.display().to_string()
                    };
                    input.update(cx, |s, cx| s.set_value(display, w, cx));
                    let _ = owner.update(cx, |_, cx| cx.notify());
                }
            });
        })
        .detach();
    }

    /// 打开保存当前工作区 CI/CD 配置。
    pub(in crate::preview) fn persist_cicd_config(&mut self, msg: &str, cx: &mut Context<Self>) {
        let (Ok(db), Some(ops)) = (self.workspace_db(), &mut self.ops) else {
            return;
        };
        ops.cicd.refresh_env_previews();
        let key = ops.key;
        let cfg = ops.cicd.config.clone();
        match db.save_cicd_config(key, &cfg) {
            Ok(()) => {
                self.error = None;
                self.receipt = Some(msg.to_owned());
            }
            Err(e) => {
                self.error = Some(format!("保存 CI/CD 配置失败 · {e}"));
            }
        }
        cx.notify();
    }

    /// 一键重探所有已登记仓库清单（保留已配好的环境与未清空的自定义命令）。
    pub(super) fn rescan_cicd_targets(&mut self, cx: &mut Context<Self>) {
        let (Ok(db), Some(ops)) = (self.workspace_db(), &mut self.ops) else {
            return;
        };
        let key = ops.key;
        let Ok(entry) = self.session.catalog.find(key) else {
            return;
        };
        let policy: Option<gitspace_domain::policy::Policy> = db
            .read_policy_draft_text(key)
            .ok()
            .and_then(|s| LocalRegistry::parse_policy(&s).ok());
        let repo_pairs: Vec<(String, PathBuf)> = ops
            .cicd
            .choices
            .iter()
            .map(|(rel, ch)| (rel.clone(), ch.repo_root.clone()))
            .collect();
        let fresh = seed_cicd_targets(&entry.root.path, &repo_pairs, policy.as_ref());
        let old_cfg = ops.cicd.config.clone();
        ops.cicd.config = CicdWorkspaceConfig {
            schema_version: 1,
            environments: if old_cfg.environments.is_empty() {
                fresh.environments
            } else {
                old_cfg.environments
            },
            targets: fresh.targets,
            resources: old_cfg.resources,
            log_dir: old_cfg.log_dir,
            artifact_dir: old_cfg.artifact_dir,
            deploy_repos_root: old_cfg.deploy_repos_root,
            keep_runs: old_cfg.keep_runs,
            keep_logs: old_cfg.keep_logs,
            cache_enabled: old_cfg.cache_enabled,
            pull_before_primary_build: old_cfg.pull_before_primary_build,
            fail_fast: old_cfg.fail_fast,
            dirty_branch_policy: old_cfg.dirty_branch_policy,
            external_bash_scripts: old_cfg.external_bash_scripts,
            toolchain: old_cfg.toolchain,
            enforce_backend_before_frontend: old_cfg.enforce_backend_before_frontend,
        };
        ops.cicd.bash_scripts =
            discover_bash_deploy_scripts(&entry.root.path, &ops.cicd.config.external_bash_scripts);
        ops.cicd.mise_tasks = discover_mise_tasks(&entry.root.path, &ops.cicd.config.toolchain);
        self.persist_cicd_config("已按当前仓库清单重新探测构建目标与外部脚本", cx);
    }

    /// 从当前工作区 `deploy/` 中的 `.conf`、脚本与锁定清单自动提取非密 CI/CD 配置。
    pub(super) fn extract_deploy_config(&mut self, cx: &mut Context<Self>) {
        let Some(ws_root) = self.workspace_root_path().map(Path::to_path_buf) else {
            return;
        };
        let Some(ops) = &mut self.ops else { return };
        let mut cur_branches = BTreeMap::new();
        for (rel, ch) in &ops.cicd.choices {
            if let Some(br) = ch
                .checkouts
                .iter()
                .find(|c| c.is_primary)
                .map(|c| c.branch.clone())
                .filter(|b| !b.is_empty() && b != "当前" && b != "游离")
            {
                cur_branches.insert(rel.clone(), br);
            }
        }
        let summary =
            extract_cicd_config_from_deploy_dir(&ws_root, &mut ops.cicd.config, &cur_branches);
        ops.cicd.bash_scripts =
            discover_bash_deploy_scripts(&ws_root, &ops.cicd.config.external_bash_scripts);
        let msg = format!(
            "已提取部署配置：更新环境 {} 个、目标 {} 个（CD 规则 {} 个）、锁定清单 {} 条（未写入任何密码）",
            summary.environments_updated,
            summary.targets_updated,
            summary.cd_targets_updated,
            summary.lock_entries_found
        );
        self.persist_cicd_config(&msg, cx);
    }

    /// 弹出确认对话框，明确列出目标环境、每个仓库的实际源码来源、脏状态与风险。
    pub(super) fn confirm_cicd_run(
        &mut self,
        mode: CicdRunMode,
        only_ids: Option<BTreeSet<String>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ops) = &self.ops else { return };
        if ops.cicd.running {
            return;
        }
        let Some(env) = ops.cicd.current_env().cloned() else {
            self.error = Some("请先配置至少一个部署环境".into());
            cx.notify();
            return;
        };
        let mut requests = ops.cicd.build_requests(only_ids.as_ref());
        if requests.is_empty() {
            self.error = Some("请至少勾选一个仓库目标".into());
            cx.notify();
            return;
        }
        let target_refs: Vec<_> = requests.iter().map(|r| &r.config).collect();
        if let Err(msg) = resolve_build_plan(
            &target_refs,
            ops.cicd.config.enforce_backend_before_frontend,
        ) {
            self.error = Some(msg);
            cx.notify();
            return;
        }
        let deploy_plan = match resolve_deploy_plan(
            &target_refs,
            ops.cicd.config.enforce_backend_before_frontend,
        ) {
            Ok(p) => p,
            Err(msg) => {
                self.error = Some(msg);
                cx.notify();
                return;
            }
        };
        let ordered_requests: Vec<_> = deploy_plan
            .ordered_indices
            .iter()
            .map(|&idx| requests[idx].clone())
            .collect();
        let wave_count = deploy_plan.waves.len();
        let enforce_be_first = ops.cicd.config.enforce_backend_before_frontend;
        requests = ordered_requests;
        let is_real_deploy = matches!(mode, CicdRunMode::BuildAndDeploy | CicdRunMode::DeployOnly);
        if is_real_deploy && ops.manual {
            self.error =
                Some("当前处于人工验收保护期，已拦截真实发布（可使用预演或仅构建）".into());
            cx.notify();
            return;
        }
        let owner = cx.weak_entity();
        let title = if env.production && is_real_deploy {
            format!("确认正式环境{} · {}", mode.label(), env.name)
        } else {
            format!("确认{} · {}", mode.label(), env.name)
        };
        let any_pull_primary = mode != CicdRunMode::DeployOnly
            && requests.iter().any(|r| {
                matches!(r.source, CicdSource::CurrentCheckout { .. })
                    && r.config
                        .should_pull_primary(ops.cicd.config.pull_before_primary_build)
                    && ops
                        .cicd
                        .choices
                        .get(&r.config.repo_rel)
                        .and_then(|c| c.checkouts.iter().find(|co| co.is_primary))
                        .is_some_and(|co| match &r.source {
                            CicdSource::CurrentCheckout { path, .. } => path == &co.path,
                            _ => false,
                        })
            });
        let desc = if env.production && is_real_deploy {
            if any_pull_primary {
                "即将向正式环境执行发布，标记「构建前拉取远程」的主检出将先执行 ff-only 拉取，任一目标失败将阻断全部发布。"
            } else {
                "即将向正式环境执行发布，任一目标构建或上传失败将阻断全部发布。请逐仓核对源码来源（工作树或本地分支）。"
            }
        } else if mode == CicdRunMode::DryRun {
            if any_pull_primary {
                "仅执行配置、0600 权限、分支/工作树与已有制品校验（主检出仅做远程拉取预检，不改写代码），不执行耗时构建或真实上传。"
            } else {
                "仅执行配置、0600 权限、分支/工作树与已有制品校验，并透传预演参数，不执行耗时构建或真实上传。"
            }
        } else if mode == CicdRunMode::BuildOnly {
            if any_pull_primary {
                "标记「构建前拉取远程」的主检出将先执行 ff-only 拉取（脏工作区或分叉将安全拦截），再按资源预算构建并校验制品。"
            } else {
                "按本机并发与堆内存预算在选定工作树或临时隔离分支目录内构建并校验制品，不触发发布。"
            }
        } else if mode == CicdRunMode::DeployOnly {
            "跳过编译构建，直接校验既有制品后按编排顺序执行并发上传与串行远端部署。"
        } else if any_pull_primary {
            "按五段式流水线顺序执行：预检（含主检出 ff-only 拉取） → 依赖构建 → 制品校验 → 并发上传 → 拓扑串行发布。"
        } else {
            "按五段式流水线顺序执行：预检 → 依赖构建 → 制品校验 → 并发上传 → 拓扑串行发布。"
        };
        let summary: Vec<(String, String, bool, bool)> = requests
            .iter()
            .enumerate()
            .map(|(order_idx, r)| {
                let extra = if r.include_extra {
                    format!(
                        " + {}",
                        r.config.extra_label.as_deref().unwrap_or("附属产物")
                    )
                } else {
                    String::new()
                };
                let will_pull_primary = mode != CicdRunMode::DeployOnly
                    && r.config
                        .should_pull_primary(ops.cicd.config.pull_before_primary_build)
                    && ops
                        .cicd
                        .choices
                        .get(&r.config.repo_rel)
                        .and_then(|c| c.checkouts.iter().find(|co| co.is_primary))
                        .is_some_and(|co| match &r.source {
                            CicdSource::CurrentCheckout { path, .. } => path == &co.path,
                            _ => false,
                        });
                let stage_tag = effective_deploy_stage(&r.config).short_label();
                (
                    format!(
                        "#{} · {} · {}{extra}",
                        order_idx + 1,
                        stage_tag,
                        r.config.label
                    ),
                    r.source.label(),
                    matches!(
                        r.source,
                        CicdSource::LocalBranch { .. }
                            | CicdSource::DevBranchLatest { .. }
                            | CicdSource::SelectiveReleaseBranch { .. }
                    ),
                    will_pull_primary,
                )
            })
            .collect();
        let env_preview = ops.cicd.current_env_preview().cloned();
        let is_prod_deploy = env.production && is_real_deploy;
        let fail_fast = ops.cicd.config.fail_fast;
        let any_discard_dirty = requests.iter().any(|r| {
            r.config
                .effective_dirty_policy(ops.cicd.config.dirty_branch_policy)
                == DirtyBranchPolicy::DiscardAndContinue
        });
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let owner = owner.clone();
            let reqs = requests.clone();
            let env = env.clone();
            let target_card = if mode != CicdRunMode::BuildOnly {
                let mut rows: Vec<(&'static str, String)> = Vec::new();
                if let Some(ref pv) = env_preview {
                    let s = &pv.server;
                    rows.push((
                        "目标服务器",
                        format!(
                            "{}@{}:{}（{}{}）",
                            s.user.trim(),
                            s.host.trim(),
                            s.port,
                            s.auth_mode.label(),
                            if s.use_sudo { " + sudo" } else { "" }
                        ),
                    ));
                    rows.push(("上传目录", s.remote_upload_dir.clone()));
                    if !s.remote_app_dir.trim().is_empty() {
                        rows.push(("应用目录", s.remote_app_dir.clone()));
                    }
                    let use_local = pv.from_conf_fallback
                        && env
                            .deploy_script
                            .as_deref()
                            .is_some_and(|x| !x.trim().is_empty());
                    if use_local {
                        rows.push((
                            "执行脚本",
                            format!("本地脚本 · {}", env.deploy_script.as_deref().unwrap_or("-")),
                        ));
                    } else if !s.remote_script.trim().is_empty() {
                        rows.push((
                            "执行脚本",
                            format!(
                                "{} {}",
                                s.remote_script.trim(),
                                s.remote_script_args.join(" ")
                            )
                            .trim()
                            .to_owned(),
                        ));
                    }
                    if let Some(ref cp) = pv.conf_path {
                        rows.push(("凭据文件", cp.clone()));
                    }
                } else if let Some(ref ls) = env.deploy_script
                    && !ls.trim().is_empty()
                {
                    rows.push(("本地脚本", ls.clone()));
                } else {
                    rows.push(("部署目标", "尚未配置服务器或发布脚本".into()));
                }
                let mut card = v_flex()
                    .w_full()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted.opacity(0.3))
                    .overflow_hidden();
                for (ridx, (k, val)) in rows.into_iter().enumerate() {
                    card = card.child(
                        h_flex()
                            .w_full()
                            .px_3()
                            .py_1p5()
                            .gap_2()
                            .items_center()
                            .when(ridx > 0, |r| {
                                r.border_t_1().border_color(cx.theme().border.opacity(0.5))
                            })
                            .child(
                                div()
                                    .w(px(72.))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(k),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .truncate()
                                    .child(val),
                            ),
                    );
                }
                Some(card)
            } else {
                None
            };
            let mut body = v_flex()
                .w_full()
                .rounded(px(7.))
                .border_1()
                .border_color(cx.theme().border)
                .overflow_hidden();
            let policy_badges = v_flex()
                .w_full()
                .gap_1p5()
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_1p5()
                        .items_center()
                        .child(shell::badge(
                            if fail_fast {
                                "原子整体构建 · 失败全停"
                            } else {
                                "独立并行构建"
                            },
                            if fail_fast {
                                shell::Tone::Primary
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        ))
                        .when(wave_count > 0, |row| {
                            row.child(shell::badge(
                                if enforce_be_first {
                                    format!("后端优先 · 共 {wave_count} 波")
                                } else {
                                    format!("按依赖 · 共 {wave_count} 波")
                                },
                                shell::Tone::Success,
                                cx,
                            ))
                        })
                        .when(any_discard_dirty, |row| {
                            row.child(shell::badge(
                                "脏工作区将自动丢弃",
                                shell::Tone::Warning,
                                cx,
                            ))
                        }),
                )
                .when(any_discard_dirty, |col| {
                    col.child(shell::dialog_notice(
                        "triangle-alert",
                        "部分目标已设置为「丢弃未提交变更并继续」，执行前将运行 git reset --hard 与 git clean -fd（保留 .gitignore 依赖与 .env）。",
                        shell::Tone::Warning,
                        cx,
                    ))
                });
            for (idx, (label, src, isolated, will_pull)) in summary.iter().enumerate() {
                body = body.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .when(idx > 0, |r| {
                            r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(label.clone()),
                        )
                        .when(*will_pull, |r| {
                            r.child(shell::badge("构建前拉取远程", shell::Tone::Warning, cx))
                        })
                        .child(shell::badge(
                            src.clone(),
                            if *isolated {
                                shell::Tone::Primary
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        )),
                );
            }
            let confirm_btn = Button::new("cicd-confirm-go")
                .small()
                .when(is_prod_deploy, |b| b.danger())
                .when(!is_prod_deploy, |b| b.primary())
                .label(format!("开始{}", mode.label()))
                .on_click(move |_, w, cx| {
                    let reqs = reqs.clone();
                    let env = env.clone();
                    w.close_dialog(cx);
                    let _ = owner.update(cx, |v, cx| {
                        v.start_cicd_run(env, mode, reqs, w, cx);
                    });
                });
            dialog
                .title(title.clone())
                .description(desc)
                .width(px(660.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .when_some(target_card, |v, c| v.child(c))
                        .child(policy_badges)
                        .child(body),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cicd-confirm-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(confirm_btn),
                )
        });
    }

    /// 在后台线程启动五段式本地 CI/CD 执行并通过 channel 流式刷新界面日志与阶段状态。
    fn start_cicd_run(
        &mut self,
        env: DeployEnv,
        mode: CicdRunMode,
        requests: Vec<CicdTargetRequest>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ops.as_ref().is_none_or(|o| o.cicd.running) {
            return;
        }
        if self.ui_state.cicd_dismissed_run_id.is_some() {
            self.ui_state.cicd_dismissed_run_id = None;
            self.persist_ui_state(cx);
        }
        let (Ok(db), Some(ops)) = (self.workspace_db(), &mut self.ops) else {
            return;
        };
        let key = ops.key;
        let (log_root, artifact_root, cache_root) = db.resolve_cicd_dirs(key, &ops.cicd.config);
        let ctx = CicdRunContext {
            lock_path: db.cicd_lock_dir(key),
            tmp_root: db.cicd_tmp_root(key),
            log_root,
            artifact_root,
            cache_root,
            keep_logs: ops.cicd.config.keep_logs,
            keep_runs: ops.cicd.config.keep_runs,
            manual_protected: ops.manual,
            cd_tools: CdToolOverrides::default(),
            toolchain: ops.cicd.config.toolchain.clone(),
            pull_before_primary_build: ops.cicd.config.pull_before_primary_build,
            fail_fast: ops.cicd.config.fail_fast,
            dirty_branch_policy: ops.cicd.config.dirty_branch_policy,
            enforce_backend_before_frontend: ops.cicd.config.enforce_backend_before_frontend,
        };
        let resources = ops.cicd.config.resources.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<CicdEvent>();
        ops.cicd.running = true;
        ops.cicd.cancelling = false;
        let run_env_name = env.name.clone();
        self.runtime
            .publish(crate::preview::runtime::DomainEvent::CicdStageUpdated {
                env_name: run_env_name,
                running: true,
                passed: None,
            });
        ops.cicd.war_room = true;
        ops.cicd.cancel = Some(Arc::clone(&cancel));
        let initial_targets: Vec<TargetRunRecord> = requests
            .iter()
            .map(|r| TargetRunRecord {
                id: r.config.id.clone(),
                repo_rel: r.config.repo_rel.clone(),
                label: r.config.label.clone(),
                source_label: r.source.label(),
                stage: TargetStage::Pending,
                ..Default::default()
            })
            .collect();
        ops.cicd.live_targets = initial_targets.clone();
        let log_view = ops.cicd.log_view.clone();
        log_view.update(cx, |lv, cx| {
            lv.reset_for_new_run(initial_targets, None, true, cx);
        });
        cx.notify();

        let (done_tx, done_rx) = std::sync::mpsc::channel::<CicdRunRecord>();
        std::thread::spawn(move || {
            let record = execute_cicd_run_with_context(
                ctx,
                env,
                mode,
                resources,
                requests,
                cancel,
                &move |ev| {
                    let _ = tx.send(ev);
                },
            );
            let _ = done_tx.send(record);
        });

        let owner = cx.weak_entity();
        cx.spawn_in(w, async move |_, cx| {
            let mut finished: Option<CicdRunRecord> = None;
            let mut poll_tick = 0u32;
            let mut last_tab_meta: Option<(String, RepoLogStage, String, u64)> = None;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                poll_tick = poll_tick.wrapping_add(1);
                let mut logs_batch = Vec::new();
                let mut targets_batch = Vec::new();
                while let Ok(ev) = rx.try_recv() {
                    match ev {
                        CicdEvent::Log(l) => logs_batch.push(l),
                        CicdEvent::Target(t) => targets_batch.push(*t),
                    }
                }
                if finished.is_none()
                    && let Ok(rec) = done_rx.try_recv()
                {
                    finished = Some(rec);
                }
                let check_tab_log = poll_tick.is_multiple_of(3) || finished.is_some();
                // 高频纯日志增量仅更新并重绘独立日志实体，不触发 WorkspacePreview 全树重绘。
                if targets_batch.is_empty() && finished.is_none() {
                    if !logs_batch.is_empty() || check_tab_log {
                        let _ = cx.update(|_window, cx| {
                            log_view.update(cx, |lv, cx| {
                                if !logs_batch.is_empty() {
                                    lv.append_summary_logs(logs_batch, cx);
                                }
                                if check_tab_log {
                                    lv.refresh_active_tab_log(&mut last_tab_meta, cx);
                                }
                            });
                        });
                    }
                    continue;
                }
                let fin = finished.clone();
                let alive = cx
                    .update(|_window, cx| {
                        owner.update(cx, |v, cx| {
                            if let Some(ops) = &mut v.ops {
                                let had_new_logs = !logs_batch.is_empty();
                                for t in targets_batch {
                                    if let Some(slot) =
                                        ops.cicd.live_targets.iter_mut().find(|x| x.id == t.id)
                                    {
                                        *slot = t;
                                    } else {
                                        ops.cicd.live_targets.push(t);
                                    }
                                }
                                let save_pair = if let Some(rec) = fin {
                                    ops.cicd.running = false;
                                    ops.cicd.cancelling = false;
                                    ops.cicd.cancel = None;
                                    ops.cicd.live_targets = rec.targets.clone();
                                    ops.cicd.active_run = Some(rec.clone());
                                    ops.cicd.runs.insert(0, rec.clone());
                                    ops.cicd.runs.truncate(30);
                                    let mut auto_open_failed = None;
                                    if rec.passed {
                                        let msg = format!(
                                            "CI/CD {}通过（{} · {} 仓）",
                                            rec.mode.label(),
                                            rec.env_name,
                                            rec.targets.len()
                                        );
                                        v.error = None;
                                        v.receipt = Some(msg.clone());
                                        v.last_toasted_error = None;
                                        v.last_toasted_receipt = v.receipt.clone();
                                        cx.emit(WorkspaceEvent::Notify {
                                            level: spatial::NotifyLevel::Success,
                                            title: "CI/CD 执行通过".into(),
                                            message: msg,
                                            action: spatial::NotifyAction::OpenCicd,
                                        });
                                    } else if rec.cancelled {
                                        let msg = "CI/CD 执行已中止".to_owned();
                                        v.error = None;
                                        v.receipt = Some(msg.clone());
                                        v.last_toasted_error = None;
                                        v.last_toasted_receipt = v.receipt.clone();
                                        cx.emit(WorkspaceEvent::Notify {
                                            level: spatial::NotifyLevel::Warning,
                                            title: "CI/CD 已中止".into(),
                                            message: msg,
                                            action: spatial::NotifyAction::OpenCicd,
                                        });
                                    } else if let Some(failed) = rec
                                        .targets
                                        .iter()
                                        .find(|t| t.stage == TargetStage::Failed)
                                    {
                                        if let Some((stage, _)) = failed_log_stage_for(failed) {
                                            auto_open_failed = Some((failed.id.clone(), stage));
                                        }
                                        let reason = failed
                                            .error
                                            .as_deref()
                                            .unwrap_or("请查看右侧目标日志");
                                        let err_msg =
                                            format!("CI/CD 失败 · {}：{reason}", failed.label);
                                        v.receipt = None;
                                        v.error = Some(err_msg.clone());
                                        v.last_toasted_receipt = None;
                                        v.last_toasted_error = v.error.clone();
                                        cx.emit(WorkspaceEvent::Notify {
                                            level: spatial::NotifyLevel::Error,
                                            title: format!("CI/CD 失败 · {}", failed.label),
                                            message: err_msg,
                                            action: spatial::NotifyAction::OpenCicd,
                                        });
                                    } else {
                                        let err_msg = "CI/CD 执行失败，请查看右侧总日志诊断汇总"
                                            .to_owned();
                                        v.receipt = None;
                                        v.error = Some(err_msg.clone());
                                        v.last_toasted_receipt = None;
                                        v.last_toasted_error = v.error.clone();
                                        cx.emit(WorkspaceEvent::Notify {
                                            level: spatial::NotifyLevel::Error,
                                            title: "CI/CD 执行失败".into(),
                                            message: err_msg,
                                            action: spatial::NotifyAction::OpenCicd,
                                        });
                                    }
                                    let header = Some(CicdLogView::format_run_header(&rec));
                                    let targets_snap = rec.targets.clone();
                                    let log_tail = rec.log_tail.clone();
                                    log_view.update(cx, |lv, cx| {
                                        lv.finish_run(
                                            targets_snap,
                                            log_tail,
                                            header,
                                            auto_open_failed,
                                            cx,
                                        );
                                    });
                                    Some((ops.key, rec))
                                } else {
                                    let targets_snap = ops.cicd.live_targets.clone();
                                    log_view.update(cx, |lv, cx| {
                                        if had_new_logs {
                                            lv.append_summary_logs(logs_batch, cx);
                                        }
                                        lv.sync_targets(targets_snap, true, None, cx);
                                        if check_tab_log {
                                            lv.refresh_active_tab_log(&mut last_tab_meta, cx);
                                        }
                                    });
                                    None
                                };
                                cx.notify();
                                save_pair
                            } else {
                                None
                            }
                        })
                    })
                    .ok()
                    .and_then(Result::ok)
                    .flatten();
                if let Some((key, rec)) = alive {
                    let env_name = rec.env_name.clone();
                    let passed = rec.passed;
                    let _ = cx.update(|w, cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if let Ok(db) = v.workspace_db() {
                                let _ = db.append_cicd_run(key, rec);
                            }
                            v.dispatch_domain_event(
                                crate::preview::runtime::DomainEvent::CicdStageUpdated {
                                    env_name,
                                    running: false,
                                    passed: Some(passed),
                                },
                                w,
                                cx,
                            );
                        });
                    });
                }
                if finished.is_some() {
                    break;
                }
            }
        })
        .detach();
    }

    /// 立即向所有在途 CI/CD 构建与传输进程组发送中止信号并给予即时界面反馈。
    pub(in crate::preview) fn abort_cicd_run(&mut self, cx: &mut Context<Self>) {
        let Some(ops) = &mut self.ops else { return };
        if !ops.cicd.running || ops.cicd.cancelling {
            return;
        }
        if let Some(flag) = &ops.cicd.cancel {
            flag.store(true, Ordering::SeqCst);
        }
        ops.cicd.cancelling = true;
        let log_view = ops.cicd.log_view.clone();
        log_view.update(cx, |lv, cx| {
            lv.append_summary_logs(
                vec!["[GitSpace] 已发送中止指令，正在强制终止所有在途构建进程组…".to_owned()],
                cx,
            );
        });
        cx.emit(WorkspaceEvent::Notify {
            level: spatial::NotifyLevel::Warning,
            title: "正在中止 CI/CD".into(),
            message: "已发送中止指令，正在强制终止所有在途构建进程组…".into(),
            action: spatial::NotifyAction::OpenCicd,
        });
        cx.notify();
    }

    /// 清除面板上保留的上一次 CI/CD 执行结果态（持久化忽略当前记录 ID，历史记录完整保留）。
    pub(in crate::preview) fn clear_cicd_status(&mut self, cx: &mut Context<Self>) {
        let latest_id = {
            let Some(ops) = &mut self.ops else { return };
            if ops.cicd.running {
                return;
            }
            let id = ops
                .cicd
                .runs
                .first()
                .or(ops.cicd.active_run.as_ref())
                .map(|r| r.run_id.clone());
            ops.cicd.live_targets.clear();
            ops.cicd.active_run = None;
            let log_view = ops.cicd.log_view.clone();
            log_view.update(cx, |lv, cx| {
                lv.clear_state(cx);
            });
            ops.cicd.war_room = false;
            ops.cicd.summary_height = None;
            ops.cicd.cancelling = false;
            id
        };
        if let Some(id) = latest_id {
            self.ui_state.cicd_dismissed_run_id = Some(id);
            self.persist_ui_state(cx);
        }
        if self
            .error
            .as_deref()
            .is_some_and(|e| e.starts_with("CI/CD"))
        {
            self.error = None;
            self.last_toasted_error = None;
        }
        self.runtime.clear_cicd_status();
        cx.emit(WorkspaceEvent::Notify {
            level: spatial::NotifyLevel::Info,
            title: "已清除 CI/CD 状态".into(),
            message: "已清理当前面板状态，历史记录仍保留在「历史」抽屉中。".into(),
            action: spatial::NotifyAction::OpenCicd,
        });
        cx.notify();
    }
}
