//! CI/CD v2 流水线运行控制、配置持久化、YAML 便携导入导出与 120ms 流式日志隔离轮询。

use super::*;
use gitspace_workspace::project_run_v2_to_v1;

impl WorkspacePreview {
    /// 从设置页或其他入口直达「运维 → CI/CD 编排画布」。
    pub(in crate::preview) fn open_ops_cicd(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(ops) = &mut self.ops {
            self.pending_cicd_view = None;
            ops.mode = Mode::Pipelines;
            ops.cicd.tab = CicdTab::Local;
            ops.cicd.view_mode = CicdViewMode::Studio;
            self.set_active_view(PrimaryView::Ops, cx);
            cx.notify();
            return;
        }
        self.pending_cicd_view = Some((CicdViewMode::Studio, None));
        self.open_ops_with_mode(Mode::Pipelines, w, cx);
    }

    /// 从设置页或其他入口直达「运维 → CI/CD → 统一配置中心」指定分类。
    pub(in crate::preview) fn open_ops_cicd_config(
        &mut self,
        section: CicdConfigSection,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ops) = &mut self.ops {
            self.pending_cicd_view = None;
            ops.mode = Mode::Pipelines;
            ops.cicd.tab = CicdTab::Local;
            ops.cicd.view_mode = CicdViewMode::Config;
            ops.cicd.config_section = section;
            ops.cicd.config_env_idx = ops.cicd.active_env;
            self.set_active_view(PrimaryView::Ops, cx);
            cx.notify();
            return;
        }
        self.pending_cicd_view = Some((CicdViewMode::Config, Some(section)));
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

    /// 持久化保存当前工作区 CI/CD v2 配置并同步 v1 兼容投影。
    pub(in crate::preview) fn persist_cicd_config_v2(&mut self, msg: &str, cx: &mut Context<Self>) {
        let (Ok(db), Some(ops)) = (self.workspace_db(), &mut self.ops) else {
            return;
        };
        ops.cicd.sync_v1_projection();
        let key = ops.key;
        let cfg = ops.cicd.config_v2.clone();
        match db.save_cicd_config_v2(key, &cfg) {
            Ok(()) => {
                self.error = None;
                self.receipt = Some(msg.to_owned());
            }
            Err(e) => {
                self.error = Some(format!("保存 CI/CD v2 配置失败 · {e}"));
            }
        }
        cx.notify();
    }

    /// 从通用节点模板向当前流水线添加一个新 DAG 节点。
    pub(super) fn add_dag_job_from_template(
        &mut self,
        tpl: JobTemplateKind,
        cx: &mut Context<Self>,
    ) {
        let new_id = {
            let Some(ops) = &mut self.ops else { return };
            let ssh_conn_id = ops
                .cicd
                .current_env_v2()
                .and_then(|e| e.first_ssh())
                .map(|(c, _)| c.id.clone())
                .unwrap_or_else(|| "ssh-default".into());
            let http_conn_id = ops
                .cicd
                .current_env_v2()
                .and_then(|e| e.first_http_api())
                .map(|(c, _)| c.id.clone())
                .unwrap_or_else(|| "api-default".into());
            let needs_repo = !matches!(
                tpl,
                JobTemplateKind::HttpWebhookTask
                    | JobTemplateKind::ApprovalGate
                    | JobTemplateKind::RemoteSshDeploy
                    | JobTemplateKind::SshUploadOnly
                    | JobTemplateKind::UniAppWgtPublish
            );
            let default_repo = needs_repo
                .then(|| ops.cicd.choices.keys().next().cloned())
                .flatten();
            let base_id = match tpl {
                JobTemplateKind::BuildAndUpload => "build",
                JobTemplateKind::RemoteSshDeploy => "deploy",
                JobTemplateKind::SshUploadOnly => "upload",
                JobTemplateKind::UniAppWgtBuild => "wgt-build",
                JobTemplateKind::UniAppWgtPublish => "wgt-publish",
                JobTemplateKind::JavaMavenService => "service",
                JobTemplateKind::WebFrontendStatic => "web",
                JobTemplateKind::UniAppH5 => "h5",
                JobTemplateKind::UniAppWgtOta => "wgt",
                JobTemplateKind::NativeBinary => "bin",
                JobTemplateKind::HttpWebhookTask => "notify",
                JobTemplateKind::CustomCommand => "cmd",
                JobTemplateKind::ApprovalGate => "approval",
            };
            let Some(pipe) = ops.cicd.active_pipeline_mut() else {
                return;
            };
            let job_id = studio::next_unique_job_id(pipe, base_id);
            let mut job = build_job_from_template(
                tpl,
                &job_id,
                tpl.label(),
                default_repo.as_deref(),
                &ssh_conn_id,
                &http_conn_id,
            );
            let count = pipe.jobs.len();
            if count == 0 {
                job.ui_pos = Some(cicd_v2::CanvasPos { x: 48.0, y: 48.0 });
            } else {
                let max_y = pipe
                    .jobs
                    .iter()
                    .enumerate()
                    .map(|(i, j)| studio::effective_node_pos(j, i).1)
                    .fold(48.0f32, f32::max);
                job.ui_pos = Some(cicd_v2::CanvasPos {
                    x: 48.0,
                    y: max_y + 124.0,
                });
            }
            if !pipe.stages.is_empty() {
                let stage_hint = match tpl {
                    JobTemplateKind::SshUploadOnly => "upload",
                    JobTemplateKind::RemoteSshDeploy
                    | JobTemplateKind::UniAppWgtPublish
                    | JobTemplateKind::HttpWebhookTask
                    | JobTemplateKind::ApprovalGate => "deploy-other",
                    _ => "build",
                };
                if pipe.stages.iter().any(|s| s.id == stage_hint) {
                    job.stage_id = Some(stage_hint.to_owned());
                } else {
                    job.stage_id = pipe.stages.first().map(|s| s.id.clone());
                }
            }
            pipe.jobs.push(job);
            cicd_v2::auto_layout_pipeline_with_stages(&pipe.stages, &mut pipe.jobs);
            ops.cicd.selected_edge = None;
            ops.cicd.selected_job_id = Some(job_id.clone());
            ops.cicd.inspector_collapsed = false;
            ops.cicd.inspector_tab = 1;
            job_id
        };
        self.persist_cicd_config_v2(&format!("已添加节点 {new_id}（来自模板）"), cx);
    }

    /// 导出当前活动流水线为不含明文凭据的 `.gitspace/pipelines/<id>.yaml`。
    pub(super) fn export_active_pipeline_yaml(&mut self, cx: &mut Context<Self>) {
        let Some(ws_root) = self.workspace_root_path().map(Path::to_path_buf) else {
            return;
        };
        let Some(pipe) = self.ops.as_ref().and_then(|o| o.cicd.active_pipeline()) else {
            return;
        };
        let dir = ws_root.join(".gitspace").join("pipelines");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.error = Some(format!("创建导出目录失败 · {e}"));
            cx.notify();
            return;
        }
        let path = dir.join(format!("{}.yaml", pipe.id));
        let yaml = cicd_v2::export_pipeline_yaml(pipe);
        match std::fs::write(&path, yaml) {
            Ok(()) => {
                self.error = None;
                self.receipt = Some(format!("已导出无凭据流水线 YAML · {}", path.display()));
            }
            Err(e) => {
                self.error = Some(format!("写入 YAML 失败 · {e}"));
            }
        }
        cx.notify();
    }

    /// 选择并导入 `.yaml` / `.yml` 流水线定义（自动拦截明文凭据与成环 DAG）。
    pub(super) fn import_pipeline_yaml_file(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择流水线 YAML 文件".into()),
        });
        let owner = cx.weak_entity();
        cx.spawn_in(w, async move |_, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    let raw = match std::fs::read_to_string(&path) {
                        Ok(s) => s,
                        Err(e) => {
                            v.error = Some(format!("读取 YAML 失败 · {e}"));
                            cx.notify();
                            return;
                        }
                    };
                    let mut imported = match cicd_v2::import_pipeline_yaml(&raw) {
                        Ok(p) => p,
                        Err(e) => {
                            v.error = Some(format!("导入流水线 YAML 失败 · {e}"));
                            cx.notify();
                            return;
                        }
                    };
                    if imported.jobs.iter().any(|j| j.ui_pos.is_none()) {
                        cicd_v2::auto_layout_pipeline_with_stages(
                            &imported.stages,
                            &mut imported.jobs,
                        );
                    }
                    let msg = format!("已导入流水线「{}」({})", imported.name, imported.id);
                    if let Some(ops) = &mut v.ops {
                        if let Some(pos) = ops
                            .cicd
                            .config_v2
                            .pipelines
                            .iter()
                            .position(|p| p.id == imported.id)
                        {
                            ops.cicd.config_v2.pipelines[pos] = imported.clone();
                        } else {
                            ops.cicd.config_v2.pipelines.push(imported.clone());
                        }
                        ops.cicd.config_v2.active_pipeline_id = Some(imported.id);
                        ops.cicd.selected_job_id = None;
                        ops.cicd.selected_edge = None;
                        ops.cicd.studio_pan = (0.0, 0.0);
                    }
                    v.persist_cicd_config_v2(&msg, cx);
                });
            });
        })
        .detach();
    }

    /// 增量重探当前工作区已登记仓库并补充新节点（完整保留既有流水线布局、连线与步骤）。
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
        let old = ops.cicd.config_v2.clone();
        let old_job_count: usize = old.pipelines.iter().map(|p| p.jobs.len()).sum();
        let reconciled = reconcile_v2_config(old, &entry.root.path, &repo_pairs, policy.as_ref());
        let new_job_count: usize = reconciled.pipelines.iter().map(|p| p.jobs.len()).sum();
        let added = new_job_count.saturating_sub(old_job_count);
        ops.cicd.config_v2 = reconciled;
        if ops.cicd.selected_job_id.as_deref().is_none_or(|id| {
            !ops.cicd
                .active_pipeline()
                .is_some_and(|p| p.jobs.iter().any(|j| j.id == id))
        }) {
            ops.cicd.selected_job_id = ops
                .cicd
                .active_pipeline()
                .and_then(|p| p.jobs.first())
                .map(|j| j.id.clone());
        }
        ops.cicd.sync_v1_projection();
        ops.cicd.bash_scripts = discover_bash_deploy_scripts(
            &entry.root.path,
            &ops.cicd.config_v2.external_bash_scripts,
        );
        ops.cicd.mise_tasks = discover_mise_tasks(&entry.root.path, &ops.cicd.config.toolchain);
        let msg = if added > 0 {
            format!("已增量探测仓库：新增 {added} 个节点（既有编排已保留）")
        } else {
            "仓库清单无新增节点，既有 DAG 编排未改动".to_owned()
        };
        self.persist_cicd_config_v2(&msg, cx);
    }

    /// 弹出危险确认对话框，用户明确同意后才用默认探测结果重置全部 DAG 流水线。
    pub(super) fn confirm_reset_cicd_pipelines(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.ops.as_ref().is_none_or(|o| o.cicd.running) {
            return;
        }
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o = owner.clone();
            dialog
                .title("重置全部 DAG 流水线？")
                .description("此操作将按当前仓库清单重新生成默认流水线，覆盖自定义节点布局、依赖连线与步骤修改；部署环境与执行器设置保持不变。")
                .width(px(500.))
                .child(shell::dialog_notice(
                    "triangle-alert",
                    "如需保留现有编排，请先取消并使用「增量探测新增仓库」或导出 YAML 备份。",
                    shell::Tone::Danger,
                    cx,
                ))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("reset-pipe-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("reset-pipe-confirm")
                                .small()
                                .danger()
                                .label("确认重置为默认 DAG")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| v.reset_cicd_pipelines_now(cx));
                                }),
                        ),
                )
        });
    }

    /// 执行经用户二次确认的默认 DAG 流水线重置（保留环境、执行器与外置脚本配置）。
    fn reset_cicd_pipelines_now(&mut self, cx: &mut Context<Self>) {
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
        let fresh = seed_v2_config(&entry.root.path, &repo_pairs, policy.as_ref());
        let old = ops.cicd.config_v2.clone();
        ops.cicd.config_v2 = CicdWorkspaceConfigV2 {
            schema_version: 2,
            runner: old.runner,
            environments: if old.environments.is_empty() {
                fresh.environments
            } else {
                old.environments
            },
            pipelines: fresh.pipelines,
            active_pipeline_id: fresh.active_pipeline_id,
            external_bash_scripts: old.external_bash_scripts,
        };
        ops.cicd.selected_job_id = ops
            .cicd
            .active_pipeline()
            .and_then(|p| p.jobs.first())
            .map(|j| j.id.clone());
        ops.cicd.selected_edge = None;
        ops.cicd.sync_v1_projection();
        ops.cicd.bash_scripts = discover_bash_deploy_scripts(
            &entry.root.path,
            &ops.cicd.config_v2.external_bash_scripts,
        );
        ops.cicd.mise_tasks = discover_mise_tasks(&entry.root.path, &ops.cicd.config.toolchain);
        self.persist_cicd_config_v2("已按当前仓库清单重置默认 DAG 流水线", cx);
    }

    /// 从当前工作区 `deploy/` 中的 `.conf`、脚本与锁定清单自动提取非密连接与规则至 v2 配置。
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
        let summary = extract_v2_from_deploy_dir(&ws_root, &mut ops.cicd.config_v2, &cur_branches);
        ops.cicd.bash_scripts =
            discover_bash_deploy_scripts(&ws_root, &ops.cicd.config_v2.external_bash_scripts);
        let msg = format!(
            "已提取部署配置：更新环境 {} 个、节点 {} 个（CD 规则 {} 个）、锁定清单 {} 条（未写入任何密码）",
            summary.environments_updated,
            summary.targets_updated,
            summary.cd_targets_updated,
            summary.lock_entries_found
        );
        self.persist_cicd_config_v2(&msg, cx);
    }

    /// 弹出 v2 DAG 流水线运行确认对话框（展示拓扑波次、连接档案、推送与脏分支风险）。
    pub(super) fn confirm_cicd_run_v2(
        &mut self,
        mode: CicdRunMode,
        only_job_ids: Option<BTreeSet<String>>,
        prior_run: Option<RunRecordV2>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ops) = &self.ops else { return };
        if ops.cicd.running {
            return;
        }
        let Some(env) = ops.cicd.current_env_v2().cloned() else {
            self.error = Some("请先在「配置 → 环境与连接」创建至少一个部署环境".into());
            cx.notify();
            return;
        };
        let Some(pipe) = ops.cicd.active_pipeline().cloned() else {
            self.error = Some("请先创建至少一条 DAG 流水线".into());
            cx.notify();
            return;
        };
        let selected_ids: BTreeSet<String> = match &only_job_ids {
            Some(only) => pipe
                .jobs
                .iter()
                .filter(|j| only.contains(&j.id))
                .map(|j| j.id.clone())
                .collect(),
            None => pipe
                .jobs
                .iter()
                .filter(|j| j.enabled)
                .map(|j| j.id.clone())
                .collect(),
        };
        if selected_ids.is_empty() {
            self.error = Some("请至少启用一个 DAG 节点".into());
            cx.notify();
            return;
        }
        let (pruned, _) = cicd_v2::prune_subgraph(&pipe.jobs, &selected_ids);
        let compiled = cicd_v2::compile_effective_jobs(&pipe.stages, &pruned);
        let analysis = match cicd_v2::validate_dag(&compiled) {
            Ok(a) => a,
            Err(e) => {
                self.error = Some(format!("DAG 校验未通过 · {}", e.message));
                cx.notify();
                return;
            }
        };
        let is_real_deploy = matches!(mode, CicdRunMode::BuildAndDeploy | CicdRunMode::DeployOnly);
        let approval_gates: Vec<(String, String)> = if mode == CicdRunMode::DryRun {
            Vec::new()
        } else {
            let step_runs = |step: &StepSpec| -> bool {
                let phase = step.kind.effective_phase(step.phase);
                match mode {
                    CicdRunMode::DryRun | CicdRunMode::BuildAndDeploy => true,
                    CicdRunMode::BuildOnly => matches!(
                        phase,
                        StepPhase::Preflight | StepPhase::Build | StepPhase::Verify
                    ),
                    CicdRunMode::DeployOnly => matches!(
                        phase,
                        StepPhase::Preflight | StepPhase::Verify | StepPhase::Deploy
                    ),
                }
            };
            let mut gates = Vec::new();
            for j in &pruned {
                for s in &j.steps {
                    if s.enabled
                        && step_runs(s)
                        && let StepKind::ApprovalGate(g) = &s.kind
                        && (!g.require_in_production_only || env.production)
                    {
                        let trimmed = g.message.trim();
                        let msg = if trimmed.is_empty() {
                            "执行前需人工确认".to_owned()
                        } else {
                            trimmed.to_owned()
                        };
                        gates.push((j.name.clone(), msg));
                    }
                }
            }
            gates
        };
        if is_real_deploy && ops.manual {
            self.error =
                Some("当前处于人工验收保护期，已拦截真实发布（可使用预演或仅构建）".into());
            cx.notify();
            return;
        }
        if ops.manual && !approval_gates.is_empty() {
            self.error = Some("当前处于人工验收保护期，包含人工审批闸门的步骤已被拦截".into());
            cx.notify();
            return;
        }

        let is_prod_deploy = env.production && is_real_deploy;
        let require_approval = (is_real_deploy && (env.production || env.require_approval))
            || !approval_gates.is_empty();
        let allow_push = ops.cicd.config_v2.runner.allow_ci_git_push;
        let any_bump_push = pruned.iter().any(|j| {
            j.steps.iter().any(|s| {
                s.enabled && matches!(&s.kind, StepKind::VersionBump(v) if v.auto_commit_push)
            })
        });
        let any_discard_dirty = pruned.iter().any(|j| {
            j.repo_binding
                .as_ref()
                .and_then(|r| r.dirty_policy)
                .unwrap_or(ops.cicd.config_v2.runner.dirty_branch_policy)
                == DirtyPolicyV2::DiscardAndContinue
        });
        let wave_count = analysis.waves.len();
        let summary_rows: Vec<(String, String)> = pruned
            .iter()
            .map(|j| {
                let src = j
                    .repo_binding
                    .as_ref()
                    .and_then(|rb| ops.cicd.sources.get(&rb.repo_rel).map(CicdSource::label))
                    .unwrap_or_else(|| {
                        if j.repo_binding.is_some() {
                            "默认主检出".into()
                        } else {
                            "无仓独立节点".into()
                        }
                    });
                (format!("{} ({})", j.name, j.id), src)
            })
            .collect();
        let conn_rows: Vec<(String, String)> = env
            .connections
            .iter()
            .map(|c| (format!("{} · {}", c.kind.label(), c.name), c.kind.summary()))
            .collect();
        let title = if prior_run.is_some() {
            format!("确认从失败点续跑 · {} · {}", env.name, mode.label())
        } else if is_prod_deploy {
            format!("确认正式环境{} · {}", mode.label(), env.name)
        } else {
            format!("确认{} · {} · {}", mode.label(), pipe.name, env.name)
        };
        let waves_summary = cicd_v2::format_dag_waves_summary(&compiled, &analysis);
        let barrier_summary: Vec<String> = cicd_v2::ordered_stages(&pipe.stages)
            .into_iter()
            .filter(|s| s.barrier)
            .map(|s| s.name)
            .collect();
        let barrier_note = if barrier_summary.is_empty() {
            "推进模式：全流式".into()
        } else {
            format!("同步栅栏：{}", barrier_summary.join("、"))
        };
        let rc = &ops.cicd.config_v2.runner;
        let desc = format!(
            "将按 DAG 拓扑分 {wave_count} 波调度执行 {} 个节点（并发池：构建 {} / 上传 {} / 部署 {} · {barrier_note}）；启动后自动切换至「战情」视图。\n{}",
            compiled.len(),
            rc.build_jobs.clamp(1, 8),
            rc.upload_jobs.clamp(1, 6),
            rc.deploy_jobs.clamp(1, 8),
            waves_summary
        );
        let input_states: Vec<(cicd_v2::PipelineInputSpec, Entity<InputState>)> = pipe
            .inputs
            .iter()
            .map(|spec| {
                let def = spec.default_value.clone().unwrap_or_default();
                let ph = if spec.required {
                    format!("必填 · {}", spec.key)
                } else {
                    format!("可选 · {}", spec.key)
                };
                let ent = cx.new(|cx| InputState::new(w, cx).default_value(def).placeholder(ph));
                (spec.clone(), ent)
            })
            .collect();
        let input_err: std::rc::Rc<std::cell::RefCell<Option<String>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let owner = cx.weak_entity();

        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let mut body = v_flex()
                .id("cicd-v2-confirm-scroll")
                .w_full()
                .max_h(px(520.))
                .overflow_y_scroll()
                .pr_1()
                .gap_2p5();
            if !approval_gates.is_empty() {
                let detail = approval_gates
                    .iter()
                    .map(|(jn, msg)| format!("• {jn}：{msg}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                body = body.child(shell::dialog_notice(
                    "shield-alert",
                    format!("检测到人工审批闸门，需确认后方可放行：\n{detail}"),
                    if is_prod_deploy {
                        shell::Tone::Danger
                    } else {
                        shell::Tone::Warning
                    },
                    cx,
                ));
            }
            if mode != CicdRunMode::BuildOnly && !conn_rows.is_empty() {
                let mut conn_card = v_flex()
                    .w_full()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted.opacity(0.25))
                    .overflow_hidden();
                for (i, (k, val)) in conn_rows.iter().enumerate() {
                    conn_card = conn_card.child(
                        h_flex()
                            .w_full()
                            .px_3()
                            .py_1p5()
                            .gap_2()
                            .when(i > 0, |r| {
                                r.border_t_1().border_color(cx.theme().border.opacity(0.5))
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(k.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(val.clone()),
                            ),
                    );
                }
                body = body.child(conn_card);
            }
            if !input_states.is_empty() {
                let mut inputs_card = v_flex()
                    .w_full()
                    .p_3()
                    .gap_2()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted.opacity(0.18))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("流水线输入参数"),
                    );
                for (spec, ent) in &input_states {
                    let lbl = if spec.required {
                        format!("{} * ({})", spec.label, spec.key)
                    } else {
                        format!("{} ({})", spec.label, spec.key)
                    };
                    inputs_card = inputs_card.child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .text_color(cx.theme().muted_foreground)
                                    .child(lbl),
                            )
                            .child(Input::new(ent).small()),
                    );
                }
                body = body.child(inputs_card);
            }
            if let Some(err_text) = input_err.borrow().as_ref() {
                body = body.child(shell::dialog_notice(
                    "circle-alert",
                    err_text.clone(),
                    shell::Tone::Danger,
                    cx,
                ));
            }
            if any_discard_dirty {
                body = body.child(shell::dialog_notice(
                    "triangle-alert",
                    "部分节点使用「丢弃未提交变更并继续」，执行前将运行 git reset --hard 与 git clean -fd。",
                    shell::Tone::Warning,
                    cx,
                ));
            }
            if any_bump_push {
                let msg = if allow_push {
                    "已授权 CI 自动推送：含 VersionBump 的节点将在升位后执行 git commit && git push。"
                } else {
                    "检测到节点勾选了 VersionBump 自动推送，但全局推送保护未开启，运行时将安全拦截推送。"
                };
                body = body.child(shell::dialog_notice(
                    "shield",
                    msg,
                    shell::Tone::Warning,
                    cx,
                ));
            }
            let mut job_list = v_flex()
                .id("cicd-v2-confirm-jobs")
                .w_full()
                .max_h(px(240.))
                .overflow_y_scroll()
                .rounded(px(7.))
                .border_1()
                .border_color(cx.theme().border);
            for (i, (lbl, src)) in summary_rows.iter().enumerate() {
                job_list = job_list.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .when(i > 0, |r| {
                            r.border_t_1().border_color(cx.theme().border.opacity(0.5))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(lbl.clone()),
                        )
                        .child(shell::badge(src.clone(), shell::Tone::Neutral, cx)),
                );
            }
            body = body.child(job_list);

            let o = owner.clone();
            let e_c = env.clone();
            let p_c = pipe.clone();
            let only_c = only_job_ids.clone();
            let prior_c = prior_run.clone();
            let inputs_c = input_states.clone();
            let err_c = input_err.clone();
            dialog
                .title(title.clone())
                .description(desc.clone())
                .width(px(640.))
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cicd-v2-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cicd-v2-confirm")
                                .small()
                                .when(is_prod_deploy, |b| b.danger())
                                .when(!is_prod_deploy, |b| b.primary())
                                .label(if require_approval {
                                    format!("审批并开始{}", mode.label())
                                } else {
                                    format!("开始{}", mode.label())
                                })
                                .on_click(move |_, w, cx| {
                                    let mut user_inputs = BTreeMap::new();
                                    let mut missing = Vec::new();
                                    for (spec, ent) in &inputs_c {
                                        let val = ent.read(cx).value().to_string();
                                        if spec.required && val.trim().is_empty() {
                                            missing.push(spec.label.clone());
                                        }
                                        user_inputs.insert(spec.key.clone(), val);
                                    }
                                    if !missing.is_empty() {
                                        *err_c.borrow_mut() = Some(format!(
                                            "请填写必填参数：{}",
                                            missing.join("、")
                                        ));
                                        let _ = o.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                        return;
                                    }
                                    *err_c.borrow_mut() = None;
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        v.start_cicd_run_v2(
                                            e_c.clone(),
                                            p_c.clone(),
                                            mode,
                                            only_c.clone(),
                                            prior_c.clone(),
                                            require_approval,
                                            user_inputs,
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
    }

    /// 在后台线程启动 v2 DAG 调度器，并通过 120ms 异步轮询增量刷新战情面板与日志实体。
    #[allow(clippy::too_many_arguments)]
    fn start_cicd_run_v2(
        &mut self,
        env: EnvironmentProfile,
        pipeline: PipelineSpec,
        mode: CicdRunMode,
        only_job_ids: Option<BTreeSet<String>>,
        prior_run: Option<RunRecordV2>,
        approval_granted: bool,
        user_inputs: BTreeMap<String, String>,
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
        let runner = ops.cicd.config_v2.runner.clone();
        let (log_root, artifact_root, cache_root) = db.resolve_cicd_dirs_v2(key, &runner);
        let job_sources = ops.cicd.build_job_sources();
        let mut inputs: BTreeMap<String, String> = pipeline
            .inputs
            .iter()
            .filter_map(|i| i.default_value.clone().map(|v| (i.key.clone(), v)))
            .collect();
        for (k, v) in user_inputs {
            inputs.insert(k, v);
        }
        let effective_policy = db.load_effective_policy(key);
        let generated_files_by_repo: BTreeMap<String, Vec<String>> = pipeline
            .jobs
            .iter()
            .filter_map(|j| j.repo_binding.as_ref().map(|b| b.repo_rel.clone()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter_map(|rel| {
                let pats =
                    gitspace_domain::policy::resolved_generated_files(&effective_policy, &rel);
                (!pats.is_empty()).then_some((rel, pats))
            })
            .collect();
        let ctx = CicdRunContextV2 {
            lock_path: db.cicd_lock_dir(key),
            tmp_root: db.cicd_tmp_root(key),
            log_root,
            artifact_root,
            cache_root,
            keep_logs: runner.keep_logs,
            keep_runs: runner.keep_runs,
            manual_protected: ops.manual,
            approval_granted,
            allow_ci_git_push: runner.allow_ci_git_push,
            cd_tools: CdToolOverrides::default(),
            inputs,
            only_job_ids: only_job_ids.clone(),
            prior_run,
            runner,
            generated_files_by_repo,
        };

        let selected_ids: BTreeSet<String> = match &only_job_ids {
            Some(only) => pipeline
                .jobs
                .iter()
                .filter(|j| only.contains(&j.id))
                .map(|j| j.id.clone())
                .collect(),
            None => pipeline
                .jobs
                .iter()
                .filter(|j| j.enabled)
                .map(|j| j.id.clone())
                .collect(),
        };
        let init_jobs: Vec<JobRunRecord> = pipeline
            .jobs
            .iter()
            .filter(|j| selected_ids.contains(&j.id))
            .map(|j| JobRunRecord {
                id: j.id.clone(),
                name: j.name.clone(),
                repo_rel: j
                    .repo_binding
                    .as_ref()
                    .map(|r| r.repo_rel.clone())
                    .unwrap_or_default(),
                status: JobStatus::Pending,
                steps: j
                    .steps
                    .iter()
                    .map(|s| StepRunRecord {
                        id: s.id.clone(),
                        name: s.name.clone(),
                        kind_label: s.kind.label().into(),
                        status: if s.enabled {
                            StepStatus::Pending
                        } else {
                            StepStatus::Skipped
                        },
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            })
            .collect();

        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<CicdRunEventV2>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<RunRecordV2>();

        ops.cicd.running = true;
        ops.cicd.cancelling = false;
        ops.cicd.cancel = Some(Arc::clone(&cancel));
        ops.cicd.view_mode = CicdViewMode::WarRoom;
        ops.cicd.live_jobs = init_jobs;
        ops.cicd.war_selected_job_id = None;
        ops.cicd.war_selected_step_id = None;
        let log_view = ops.cicd.log_view.clone();
        log_view.update(cx, |lv, cx| {
            lv.reset_for_new_run(
                Vec::new(),
                Some(format!(
                    "=== 启动流水线 · {} / {} / {} ===",
                    pipeline.name,
                    env.name,
                    mode.label()
                )),
                true,
                cx,
            );
        });
        self.runtime
            .publish(crate::preview::runtime::DomainEvent::CicdStageUpdated {
                env_name: env.name.clone(),
                running: true,
                passed: None,
            });
        cx.notify();

        std::thread::spawn(move || {
            let record =
                execute_pipeline_run(ctx, env, pipeline, mode, job_sources, cancel, &move |ev| {
                    let _ = tx.send(ev);
                });
            let _ = done_tx.send(record);
        });

        let owner = cx.weak_entity();
        cx.spawn_in(w, async move |_, cx| {
            let mut finished: Option<RunRecordV2> = None;
            let mut poll_tick = 0u32;
            let mut last_override_meta: Option<(String, u64)> = None;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                poll_tick = poll_tick.wrapping_add(1);
                let mut logs_batch = Vec::new();
                let mut job_events = Vec::new();
                let mut step_events = Vec::new();
                while let Ok(ev) = rx.try_recv() {
                    match ev {
                        CicdRunEventV2::Log(l) => logs_batch.push(l),
                        CicdRunEventV2::Job(j) => job_events.push(*j),
                        CicdRunEventV2::Step { job_id, step } => {
                            step_events.push((job_id, *step));
                        }
                    }
                }
                if finished.is_none()
                    && let Ok(rec) = done_rx.try_recv()
                {
                    finished = Some(rec);
                }
                let check_override = poll_tick.is_multiple_of(3) || finished.is_some();
                if job_events.is_empty() && step_events.is_empty() && finished.is_none() {
                    if !logs_batch.is_empty() || check_override {
                        let _ = cx.update(|_, cx| {
                            log_view.update(cx, |lv, cx| {
                                if !logs_batch.is_empty() {
                                    lv.append_summary_logs(logs_batch, cx);
                                }
                                if check_override {
                                    lv.refresh_override_file_log(&mut last_override_meta, cx);
                                }
                            });
                        });
                    }
                    continue;
                }

                let fin = finished.clone();
                let save_pair = cx
                    .update(|_, cx| {
                        owner.update(cx, |v, cx| {
                            let Some(ops) = &mut v.ops else { return None };
                            for j in job_events {
                                if let Some(slot) =
                                    ops.cicd.live_jobs.iter_mut().find(|x| x.id == j.id)
                                {
                                    *slot = j;
                                } else {
                                    ops.cicd.live_jobs.push(j);
                                }
                            }
                            for (jid, st) in step_events {
                                if let Some(job_slot) =
                                    ops.cicd.live_jobs.iter_mut().find(|x| x.id == jid)
                                {
                                    if let Some(ss) =
                                        job_slot.steps.iter_mut().find(|s| s.id == st.id)
                                    {
                                        *ss = st;
                                    } else {
                                        job_slot.steps.push(st);
                                    }
                                }
                            }
                            if let Some(rec) = fin {
                                let v1_rec = project_run_v2_to_v1(&rec);
                                ops.cicd.running = false;
                                ops.cicd.cancelling = false;
                                ops.cicd.cancel = None;
                                ops.cicd.live_jobs = rec.jobs.clone();
                                ops.cicd.active_run_v2 = Some(rec.clone());
                                ops.cicd.runs_v2.insert(0, rec.clone());
                                ops.cicd.runs_v2.truncate(30);
                                ops.cicd.live_targets = v1_rec.targets.clone();
                                ops.cicd.active_run = Some(v1_rec.clone());
                                ops.cicd.runs.insert(0, v1_rec);
                                ops.cicd.runs.truncate(30);

                                let mut focus_pair: Option<(String, String)> = None;
                                if rec.passed {
                                    let msg = format!(
                                        "CI/CD {}通过（{} · {} · {} 节点）",
                                        rec.mode_label,
                                        rec.pipeline_name,
                                        rec.env_name,
                                        rec.jobs.len()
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
                                } else if let Some(failed) =
                                    rec.jobs.iter().find(|j| j.status == JobStatus::Failed)
                                {
                                    ops.cicd.war_selected_job_id = Some(failed.id.clone());
                                    if let Some(fsid) = &failed.failed_step_id
                                        && let Some(st) =
                                            failed.steps.iter().find(|s| &s.id == fsid)
                                    {
                                        ops.cicd.war_selected_step_id = Some(st.id.clone());
                                        if let Some(ref lp) = st.log_path {
                                            focus_pair = Some((
                                                format!("{} · {}", failed.name, st.name),
                                                lp.clone(),
                                            ));
                                        }
                                    } else if let Some(ref lp) = failed.log_path {
                                        focus_pair = Some((failed.name.clone(), lp.clone()));
                                    }
                                    let reason =
                                        failed.error.as_deref().unwrap_or("请查看战情步骤日志");
                                    let err_msg = format!("CI/CD 失败 · {}：{reason}", failed.name);
                                    v.receipt = None;
                                    v.error = Some(err_msg.clone());
                                    v.last_toasted_receipt = None;
                                    v.last_toasted_error = v.error.clone();
                                    cx.emit(WorkspaceEvent::Notify {
                                        level: spatial::NotifyLevel::Error,
                                        title: format!("CI/CD 失败 · {}", failed.name),
                                        message: err_msg,
                                        action: spatial::NotifyAction::OpenCicd,
                                    });
                                }
                                let header = Some(format!(
                                    "{} · {} · {} · {}",
                                    rec.started_at,
                                    rec.pipeline_name,
                                    rec.env_name,
                                    if rec.passed {
                                        "通过"
                                    } else if rec.cancelled {
                                        "已中止"
                                    } else {
                                        "存在失败"
                                    }
                                ));
                                let tail = rec.log_tail.clone();
                                log_view.update(cx, |lv, cx| {
                                    lv.finish_run(Vec::new(), tail, header, None, cx);
                                    if let Some((lbl, path)) = focus_pair {
                                        lv.focus_file_log(lbl, path, cx);
                                    }
                                });
                                cx.notify();
                                Some((ops.key, rec))
                            } else {
                                if !logs_batch.is_empty() || check_override {
                                    log_view.update(cx, |lv, cx| {
                                        if !logs_batch.is_empty() {
                                            lv.append_summary_logs(logs_batch, cx);
                                        }
                                        if check_override {
                                            lv.refresh_override_file_log(
                                                &mut last_override_meta,
                                                cx,
                                            );
                                        }
                                    });
                                }
                                cx.notify();
                                None
                            }
                        })
                    })
                    .ok()
                    .and_then(Result::ok)
                    .flatten();
                if let Some((key, rec)) = save_pair {
                    let env_name = rec.env_name.clone();
                    let passed = rec.passed;
                    let _ = cx.update(|w, cx| {
                        let _ = owner.update(cx, |v, cx| {
                            if let Ok(db) = v.workspace_db() {
                                let _ = db.append_cicd_run_v2(key, rec);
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

    /// 立即向所有在途 CI/CD 构建与传输进程组发送中止信号。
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
                vec!["[GitSpace] 已发送中止指令，正在强制终止所有在途节点进程组…".to_owned()],
                cx,
            );
        });
        cx.emit(WorkspaceEvent::Notify {
            level: spatial::NotifyLevel::Warning,
            title: "正在中止 CI/CD".into(),
            message: "已发送中止指令，正在强制终止所有在途节点进程组…".into(),
            action: spatial::NotifyAction::OpenCicd,
        });
        cx.notify();
    }

    /// 清除面板上保留的上一次 CI/CD 执行结果态（历史记录完整保留）。
    pub(in crate::preview) fn clear_cicd_status(&mut self, cx: &mut Context<Self>) {
        let latest_id = {
            let Some(ops) = &mut self.ops else { return };
            if ops.cicd.running {
                return;
            }
            let id = ops
                .cicd
                .runs_v2
                .first()
                .map(|r| r.run_id.clone())
                .or_else(|| ops.cicd.active_run_v2.as_ref().map(|r| r.run_id.clone()))
                .or_else(|| ops.cicd.runs.first().map(|r| r.run_id.clone()));
            ops.cicd.live_jobs.clear();
            ops.cicd.active_run_v2 = None;
            ops.cicd.war_selected_job_id = None;
            ops.cicd.war_selected_step_id = None;
            ops.cicd.live_targets.clear();
            ops.cicd.active_run = None;
            let log_view = ops.cicd.log_view.clone();
            log_view.update(cx, |lv, cx| {
                lv.clear_state(cx);
            });
            ops.cicd.view_mode = CicdViewMode::Studio;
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
