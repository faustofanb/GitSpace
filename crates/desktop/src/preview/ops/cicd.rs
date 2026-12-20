//! 本地与远端一体化 CI/CD 工作台。支持按仓库独立配置构建命令、产物路径与发布目标，
//! 支持每个仓库自由选取「主检出 / 任务工作树 / 任意本地分支（隔离构建）」，
//! 具备 5 阶段状态进度、Dry-Run 预演、全构建闸门、流式日志与最近运行历史。

use super::*;
use gitspace_application::Registry;
use gitspace_workspace::{
    CheckoutOption, CicdEvent, CicdResources, CicdRunMode, CicdRunRecord, CicdSource,
    CicdTargetRequest, CicdWorkspaceConfig, DeployEnv, TargetRunRecord, TargetStage,
    execute_cicd_run, format_bytes, reconcile_cicd_targets, seed_cicd_targets,
};
use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Input, InputState},
    resizable::{ResizableState, h_resizable, resizable_panel},
    switch::Switch,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// 单个仓库可选的检出目录与全部本地分支快照。
#[derive(Clone, Debug, Default)]
pub(in crate::preview) struct RepoSourceChoices {
    pub(super) repo_root: PathBuf,
    pub(super) checkouts: Vec<CheckoutOption>,
    pub(super) branches: Vec<String>,
}

/// CI/CD 子视图模式（本地流水线 / 远端流水线）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CicdTab {
    #[default]
    Local,
    Remote,
}

/// 本区本地 CI/CD 运行时状态（严格隔离在单一工作区内）。
pub(super) struct CicdState {
    pub(super) tab: CicdTab,
    pub(super) config: CicdWorkspaceConfig,
    pub(super) active_env: usize,
    /// 各仓库当前选中的打包部署源码来源（键：`repo_rel`）。
    pub(super) sources: BTreeMap<String, CicdSource>,
    /// 各仓库可切换的工作树与本地分支清单（键：`repo_rel`）。
    pub(super) choices: BTreeMap<String, RepoSourceChoices>,
    /// 当前勾选的主目标 ID 集合。
    pub(super) selected: BTreeSet<String>,
    /// 当前勾选附属产物的目标 ID 集合。
    pub(super) extras: BTreeSet<String>,
    /// 正在运行或最近一次查看的运行记录。
    pub(super) live_targets: Vec<TargetRunRecord>,
    pub(super) live_logs: Vec<String>,
    pub(super) active_run: Option<CicdRunRecord>,
    pub(super) runs: Vec<CicdRunRecord>,
    pub(super) show_history: bool,
    pub(super) running: bool,
    pub(super) cancel: Option<Arc<AtomicBool>>,
    pub(super) panes: Entity<ResizableState>,
    pub(super) _sizing: Subscription,
}

impl CicdState {
    /// 在后台只读扫描本区已登记仓库的 CI/CD 配置、工作树、本地分支与最近运行记录。
    pub(super) fn scan(
        db: &LocalRegistry,
        catalog: &gitspace_application::Catalog,
        key: WorkspaceKey,
    ) -> io::Result<(CicdWorkspaceConfig, BTreeMap<String, RepoSourceChoices>, Vec<CicdRunRecord>)> {
        let entry = catalog.find(key)?;
        let profile = db.read(entry)?;
        let policy: Option<gitspace_domain::policy::Policy> = db
            .read_policy_draft_text(key)
            .ok()
            .and_then(|s| LocalRegistry::parse_policy(&s).ok());
        let port = LocalWorkspace::new(db.clone(), catalog.clone());
        let mut repo_pairs = Vec::new();
        let mut choices = BTreeMap::new();
        for co in &profile.repositories {
            let rel = co.relative_path.display().to_string();
            let display = crate::preview::format_repo_display(&entry.root.path, &co.relative_path);
            let root = entry.root.path.join(&co.relative_path);
            repo_pairs.push((rel.clone(), root.clone()));
            let checkouts = port.repo_checkout_options(co).unwrap_or_else(|_| {
                vec![CheckoutOption {
                    label: format!("主检出 · {display}"),
                    path: root.clone(),
                    branch: "当前".into(),
                    is_primary: true,
                }]
            });
            let branches = port.repo_local_branches(co).unwrap_or_default();
            choices.insert(
                rel,
                RepoSourceChoices {
                    repo_root: root,
                    checkouts,
                    branches,
                },
            );
        }
        let raw_cfg = db.load_cicd_config(key).unwrap_or_default();
        let cfg = if raw_cfg.targets.is_empty() {
            seed_cicd_targets(&entry.root.path, &repo_pairs, policy.as_ref())
        } else {
            reconcile_cicd_targets(raw_cfg, &entry.root.path, &repo_pairs, policy.as_ref())
        };
        let runs = db.load_cicd_runs(key).unwrap_or_default();
        Ok((cfg, choices, runs))
    }

    /// 构造新建状态并保留合理的默认选中与源码来源。
    pub(super) fn new(
        config: CicdWorkspaceConfig,
        choices: BTreeMap<String, RepoSourceChoices>,
        runs: Vec<CicdRunRecord>,
        cx: &mut Context<WorkspacePreview>,
    ) -> Self {
        let mut sources = BTreeMap::new();
        let mut selected = BTreeSet::new();
        let mut extras = BTreeSet::new();
        for t in &config.targets {
            if t.enabled {
                selected.insert(t.id.clone());
            }
            if t.extra_enabled {
                extras.insert(t.id.clone());
            }
            if let Some(ch) = choices.get(&t.repo_rel)
                && let Some(first) = ch.checkouts.first()
            {
                sources.insert(
                    t.repo_rel.clone(),
                    CicdSource::CurrentCheckout {
                        path: first.path.clone(),
                        label: first.label.clone(),
                    },
                );
            }
        }
        let active_run = runs.first().cloned();
        let live_targets = active_run
            .as_ref()
            .map(|r| r.targets.clone())
            .unwrap_or_default();
        let live_logs = active_run
            .as_ref()
            .map(|r| r.log_tail.clone())
            .unwrap_or_default();
        let panes = cx.new(|_| ResizableState::default());
        let sizing = cx.observe(&panes, |_, _, cx| cx.notify());
        Self {
            tab: CicdTab::Local,
            config,
            active_env: 0,
            sources,
            choices,
            selected,
            extras,
            live_targets,
            live_logs,
            active_run,
            runs,
            show_history: false,
            running: false,
            cancel: None,
            panes,
            _sizing: sizing,
        }
    }

    /// 重新载入时保留用户当前已选的来源与勾选。
    pub(super) fn merge_refresh(
        &mut self,
        config: CicdWorkspaceConfig,
        choices: BTreeMap<String, RepoSourceChoices>,
        runs: Vec<CicdRunRecord>,
    ) {
        self.config = config;
        self.choices = choices;
        if self.active_env >= self.config.environments.len() {
            self.active_env = 0;
        }
        let valid_ids: BTreeSet<_> = self.config.targets.iter().map(|t| t.id.clone()).collect();
        self.selected.retain(|id| valid_ids.contains(id));
        self.extras.retain(|id| valid_ids.contains(id));
        for t in &self.config.targets {
            if !self.sources.contains_key(&t.repo_rel)
                && let Some(ch) = self.choices.get(&t.repo_rel)
                && let Some(first) = ch.checkouts.first()
            {
                self.sources.insert(
                    t.repo_rel.clone(),
                    CicdSource::CurrentCheckout {
                        path: first.path.clone(),
                        label: first.label.clone(),
                    },
                );
            }
        }
        if !self.running {
            self.runs = runs;
        }
    }

    /// 返回当前活动环境引用。
    fn current_env(&self) -> Option<&DeployEnv> {
        self.config.environments.get(self.active_env)
    }

    /// 构造本次待执行的目标请求（若传入 `only_ids` 则仅包含失败重试子集）。
    fn build_requests(&self, only_ids: Option<&BTreeSet<String>>) -> Vec<CicdTargetRequest> {
        let mut reqs = Vec::new();
        for t in &self.config.targets {
            let pick = match only_ids {
                Some(set) => set.contains(&t.id),
                None => self.selected.contains(&t.id),
            };
            if !pick {
                continue;
            }
            let Some(ch) = self.choices.get(&t.repo_rel) else {
                continue;
            };
            let source = self
                .sources
                .get(&t.repo_rel)
                .cloned()
                .or_else(|| {
                    ch.checkouts.first().map(|c| CicdSource::CurrentCheckout {
                        path: c.path.clone(),
                        label: c.label.clone(),
                    })
                });
            let Some(source) = source else { continue };
            let include_extra = self.extras.contains(&t.id) && t.extra_label.is_some();
            reqs.push(CicdTargetRequest {
                config: t.clone(),
                repo_root: ch.repo_root.clone(),
                source,
                include_extra,
            });
        }
        reqs
    }
}

/// 阶段徽章颜色映射。
fn stage_tone(stage: TargetStage) -> shell::Tone {
    match stage {
        TargetStage::Passed => shell::Tone::Success,
        TargetStage::Failed => shell::Tone::Danger,
        TargetStage::Building | TargetStage::Deploying | TargetStage::Preflight | TargetStage::Verifying => {
            shell::Tone::Primary
        }
        TargetStage::Cancelled | TargetStage::Skipped => shell::Tone::Warning,
        TargetStage::Pending => shell::Tone::Neutral,
    }
}

/// 切分空格参数（保留引号内空格的极简实现，不经 shell 执行）。
fn split_argv(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in raw.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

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

    /// 打开保存当前工作区 CI/CD 配置。
    fn persist_cicd_config(&mut self, msg: &str, cx: &mut Context<Self>) {
        let (Ok(db), Some(ops)) = (self.workspace_db(), &self.ops) else {
            return;
        };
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
    fn rescan_cicd_targets(&mut self, cx: &mut Context<Self>) {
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
        let env_keep = ops.cicd.config.environments.clone();
        let res_keep = ops.cicd.config.resources.clone();
        ops.cicd.config = CicdWorkspaceConfig {
            schema_version: 1,
            environments: if env_keep.is_empty() {
                fresh.environments
            } else {
                env_keep
            },
            targets: fresh.targets,
            resources: res_keep,
        };
        self.persist_cicd_config("已按当前仓库清单重新探测构建目标", cx);
    }

    /// 弹出确认对话框，明确列出目标环境、每个仓库的实际源码来源、脏状态与风险。
    fn confirm_cicd_run(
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
        let requests = ops.cicd.build_requests(only_ids.as_ref());
        if requests.is_empty() {
            self.error = Some("请至少勾选一个仓库目标".into());
            cx.notify();
            return;
        }
        if mode == CicdRunMode::BuildAndDeploy && ops.manual {
            self.error = Some("当前处于人工验收保护期，已拦截真实发布（可使用预演或仅构建）".into());
            cx.notify();
            return;
        }
        let owner = cx.weak_entity();
        let title = if env.production && mode == CicdRunMode::BuildAndDeploy {
            format!("确认正式环境{} · {}", mode.label(), env.name)
        } else {
            format!("确认{} · {}", mode.label(), env.name)
        };
        let desc = if env.production && mode == CicdRunMode::BuildAndDeploy {
            "即将向正式环境执行打包并发布，任一目标构建失败将阻断全部发布。请逐仓核对源码来源（工作树或本地分支）。"
        } else if mode == CicdRunMode::DryRun {
            "仅执行配置、0600 权限、分支/工作树与已有制品校验，并透传预演参数，不执行耗时构建或真实上传。"
        } else if mode == CicdRunMode::BuildOnly {
            "按本机并发与堆内存预算在选定工作树或临时隔离分支目录内构建并校验制品，不触发发布。"
        } else {
            "按五段式流水线顺序执行：预检 → 全部构建 → 制品校验 → 受控发布。"
        };
        let summary: Vec<(String, String, bool)> = requests
            .iter()
            .map(|r| {
                let extra = if r.include_extra {
                    format!(" + {}", r.config.extra_label.as_deref().unwrap_or("附属产物"))
                } else {
                    String::new()
                };
                (
                    format!("{}{extra}", r.config.label),
                    r.source.label(),
                    matches!(r.source, CicdSource::LocalBranch { .. }),
                )
            })
            .collect();
        let is_prod_deploy = env.production && mode == CicdRunMode::BuildAndDeploy;
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let owner = owner.clone();
            let reqs = requests.clone();
            let env = env.clone();
            let mut body = v_flex()
                .w_full()
                .rounded(px(7.))
                .border_1()
                .border_color(cx.theme().border)
                .overflow_hidden();
            for (idx, (label, src, isolated)) in summary.iter().enumerate() {
                body = body.child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_2()
                        .gap_3()
                        .items_center()
                        .when(idx > 0, |r| {
                            r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(label.clone()),
                        )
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
                        v.start_cicd_run(env, mode, reqs, cx);
                    });
                });
            dialog
                .title(title.clone())
                .description(desc)
                .width(px(620.))
                .child(body)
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
        cx: &mut Context<Self>,
    ) {
        let (Ok(db), Some(ops)) = (self.workspace_db(), &mut self.ops) else {
            return;
        };
        if ops.cicd.running {
            return;
        }
        let key = ops.key;
        let lock_path = db.cicd_lock_dir(key);
        let tmp_root = db.cicd_tmp_root(key);
        let resources = ops.cicd.config.resources.clone();
        let manual = ops.manual;
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<CicdEvent>();
        ops.cicd.running = true;
        ops.cicd.cancel = Some(Arc::clone(&cancel));
        ops.cicd.live_logs.clear();
        ops.cicd.live_targets = requests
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
        cx.notify();

        let (done_tx, done_rx) = std::sync::mpsc::channel::<CicdRunRecord>();
        std::thread::spawn(move || {
            let record = execute_cicd_run(
                lock_path,
                tmp_root,
                env,
                mode,
                resources,
                requests,
                manual,
                cancel,
                &move |ev| {
                    let _ = tx.send(ev);
                },
            );
            let _ = done_tx.send(record);
        });

        let owner = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let mut finished: Option<CicdRunRecord> = None;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                let mut logs_batch = Vec::new();
                let mut targets_batch = Vec::new();
                while let Ok(ev) = rx.try_recv() {
                    match ev {
                        CicdEvent::Log(l) => logs_batch.push(l),
                        CicdEvent::Target(t) => targets_batch.push(t),
                    }
                }
                if finished.is_none()
                    && let Ok(rec) = done_rx.try_recv()
                {
                    finished = Some(rec);
                }
                let has_update = !logs_batch.is_empty()
                    || !targets_batch.is_empty()
                    || finished.is_some();
                if has_update {
                    let fin = finished.clone();
                    let alive = cx
                        .update(|cx| {
                            owner.update(cx, |v, cx| {
                                if let Some(ops) = &mut v.ops {
                                    for l in logs_batch {
                                        if ops.cicd.live_logs.len() >= 1000 {
                                            let drop_n = ops.cicd.live_logs.len() - 999;
                                            ops.cicd.live_logs.drain(..drop_n);
                                        }
                                        ops.cicd.live_logs.push(l);
                                    }
                                    for t in targets_batch {
                                        if let Some(slot) = ops
                                            .cicd
                                            .live_targets
                                            .iter_mut()
                                            .find(|x| x.id == t.id)
                                        {
                                            *slot = t;
                                        } else {
                                            ops.cicd.live_targets.push(t);
                                        }
                                    }
                                    let save_pair = if let Some(rec) = fin {
                                        ops.cicd.running = false;
                                        ops.cicd.cancel = None;
                                        ops.cicd.live_targets = rec.targets.clone();
                                        ops.cicd.live_logs = rec.log_tail.clone();
                                        ops.cicd.active_run = Some(rec.clone());
                                        ops.cicd.runs.insert(0, rec.clone());
                                        ops.cicd.runs.truncate(30);
                                        Some((ops.key, rec))
                                    } else {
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
                        .flatten();
                    if let Some((key, rec)) = alive {
                        let _ = cx.update(|cx| {
                            let _ = owner.update(cx, |v, _| {
                                if let Ok(db) = v.workspace_db() {
                                    let _ = db.append_cicd_run(key, rec);
                                }
                            });
                        });
                    }
                    let _ = finished.is_some();
                }
                if finished.is_some() {
                    break;
                }
            }
        })
        .detach();
    }

    /// 打开单仓 CI/CD 构建与产物配置弹窗。
    fn edit_cicd_target(&self, idx: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.ops.as_ref().and_then(|o| o.cicd.config.targets.get(idx)).cloned() else {
            return;
        };
        let label_in = cx.new(|cx| InputState::new(w, cx).default_value(target.label.clone()));
        let build_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.build_cmd.join(" "))
                .placeholder("如 mvn -B clean package -Dmaven.test.skip=true")
        });
        let art_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.artifact_path.clone())
                .placeholder("相对工作树路径，支持末段 * 通配，如 target/*.jar")
        });
        let extra_label_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.extra_label.clone().unwrap_or_default())
                .placeholder("留空表示无附属产物（如更新包）")
        });
        let extra_cmd_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.extra_build_cmd.join(" "))
                .placeholder("附属产物构建命令")
        });
        let extra_art_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.extra_artifact_path.clone())
                .placeholder("附属产物相对路径")
        });
        let key_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.deploy_target_key.clone())
                .placeholder("{target} 传参标识")
        });
        let dep_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.deploy_cmd_override.join(" "))
                .placeholder("留空继承环境默认发布脚本与参数")
        });
        let verify_state = std::rc::Rc::new(std::cell::Cell::new(target.verify_archive));
        let req_pri_state = std::rc::Rc::new(std::cell::Cell::new(target.extra_requires_primary));
        let owner = cx.weak_entity();
        let repo_rel = target.repo_rel.clone();
        let repo_label = match self.workspace_root_path() {
            Some(root) => crate::preview::format_repo_key_display(root, &repo_rel),
            None => repo_rel.clone(),
        };
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, verify_s, req_s) = (
                owner.clone(),
                verify_state.clone(),
                req_pri_state.clone(),
            );
            let (l, b, a, el, ec, ea, k, d) = (
                label_in.clone(),
                build_in.clone(),
                art_in.clone(),
                extra_label_in.clone(),
                extra_cmd_in.clone(),
                extra_art_in.clone(),
                key_in.clone(),
                dep_in.clone(),
            );
            let field = |name: &'static str, input: &Entity<InputState>| {
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(name),
                    )
                    .child(Input::new(input).small())
            };
            let v_chk = verify_s.clone();
            let r_chk = req_s.clone();
            let body = v_flex()
                .w_full()
                .gap_2p5()
                .child(field("显示名称", &label_in))
                .child(field("主构建命令（空格分隔参数，不经 shell）", &build_in))
                .child(field("主产物相对路径（支持末段 * 通配）", &art_in))
                .child(field("发布目标标识 {target}", &key_in))
                .child(field("单仓发布命令覆写（可选）", &dep_in))
                .child(field("附属产物名称（可选，留空禁用）", &extra_label_in))
                .child(field("附属构建命令（可选）", &extra_cmd_in))
                .child(field("附属产物相对路径（可选）", &extra_art_in))
                .child(
                    h_flex()
                        .gap_4()
                        .pt_1()
                        .child(
                            Checkbox::new("cicd-t-verify")
                                .label("校验归档头 / 目录非空")
                                .checked(verify_s.get())
                                .on_click(move |checked, _, _| v_chk.set(*checked)),
                        )
                        .child(
                            Checkbox::new("cicd-t-req-pri")
                                .label("勾选附属时联动勾选主产物")
                                .checked(req_s.get())
                                .on_click(move |checked, _, _| r_chk.set(*checked)),
                        ),
                );
            dialog
                .title(format!("单仓 CI/CD 配置 · {repo_label}"))
                .description("支持占位符 {env} {target} {artifact} {extra_artifact} {worktree} {branch} {commit} {dry_run_flag}。")
                .width(px(620.))
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cicd-t-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cicd-t-save")
                                .small()
                                .primary()
                                .label("保存配置")
                                .on_click(move |_, w, cx| {
                                    let (lb, bd, ar, exl, exc, exa, ky, dp) = (
                                        l.read(cx).value().trim().to_owned(),
                                        split_argv(&b.read(cx).value()),
                                        a.read(cx).value().trim().to_owned(),
                                        el.read(cx).value().trim().to_owned(),
                                        split_argv(&ec.read(cx).value()),
                                        ea.read(cx).value().trim().to_owned(),
                                        k.read(cx).value().trim().to_owned(),
                                        split_argv(&d.read(cx).value()),
                                    );
                                    let ver = verify_s.get();
                                    let rp = req_s.get();
                                    w.close_dialog(cx);
                                    let _ = owner.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(t) = ops.cicd.config.targets.get_mut(idx)
                                        {
                                            if !lb.is_empty() {
                                                t.label = lb;
                                            }
                                            t.build_cmd = bd;
                                            t.artifact_path = ar;
                                            t.extra_label = (!exl.is_empty()).then_some(exl);
                                            t.extra_build_cmd = exc;
                                            t.extra_artifact_path = exa;
                                            t.deploy_target_key = ky;
                                            t.deploy_cmd_override = dp;
                                            t.verify_archive = ver;
                                            t.extra_requires_primary = rp;
                                        }
                                        v.persist_cicd_config("已保存单仓 CI/CD 配置", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 打开环境配置弹窗（支持修改当前环境发布脚本、参数、外部配置文件 0600 校验）。
    fn edit_cicd_env(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((idx, env)) = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.current_env().map(|e| (o.cicd.active_env, e.clone())))
        else {
            return;
        };
        let name_in = cx.new(|cx| InputState::new(w, cx).default_value(env.name.clone()));
        let cfg_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(env.config_path.clone().unwrap_or_default())
                .placeholder("外部配置文件绝对路径（仅校验权限，不读取密码）")
        });
        let script_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(env.deploy_script.clone().unwrap_or_default())
                .placeholder("发布脚本路径，如 /path/to/deploy-local.sh")
        });
        let args_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(env.deploy_args.join(" "))
                .placeholder("{env} {target} {artifact} {dry_run_flag}")
        });
        let is_prod = std::rc::Rc::new(std::cell::Cell::new(env.production));
        let req_600 = std::rc::Rc::new(std::cell::Cell::new(env.require_0600));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, prod_s, mode_s) = (owner.clone(), is_prod.clone(), req_600.clone());
            let (n, c, s, a) = (
                name_in.clone(),
                cfg_in.clone(),
                script_in.clone(),
                args_in.clone(),
            );
            let p_c = prod_s.clone();
            let m_c = mode_s.clone();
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
            dialog
                .title(format!("环境配置 · {}", env.id))
                .description("不存储或读取明文凭据；配置外部文件后可开启 0600 权限检查。")
                .width(px(580.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .child(field("环境名称", &name_in))
                        .child(field("默认发布脚本路径", &script_in))
                        .child(field("默认参数模板", &args_in))
                        .child(field("外部配置文件路径（可选）", &cfg_in))
                        .child(
                            h_flex()
                                .gap_5()
                                .pt_1()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            Switch::new("cicd-env-prod")
                                                .checked(prod_s.get())
                                                .on_click(move |checked, _, _| p_c.set(*checked)),
                                        )
                                        .child(div().text_xs().child("正式环境（强警告）")),
                                )
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            Switch::new("cicd-env-600")
                                                .checked(req_s_val(&mode_s))
                                                .on_click(move |checked, _, _| m_c.set(*checked)),
                                        )
                                        .child(div().text_xs().child("校验 0600 权限")),
                                ),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cicd-env-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cicd-env-save")
                                .small()
                                .primary()
                                .label("保存环境")
                                .on_click(move |_, w, cx| {
                                    let name = n.read(cx).value().trim().to_owned();
                                    let cfg_p = c.read(cx).value().trim().to_owned();
                                    let script = s.read(cx).value().trim().to_owned();
                                    let args = split_argv(&a.read(cx).value());
                                    let prod = prod_s.get();
                                    let r600 = mode_s.get();
                                    w.close_dialog(cx);
                                    let _ = owner.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(e) = ops.cicd.config.environments.get_mut(idx)
                                        {
                                            if !name.is_empty() {
                                                e.name = name;
                                            }
                                            e.production = prod;
                                            e.require_0600 = r600;
                                            e.config_path = (!cfg_p.is_empty()).then_some(cfg_p);
                                            e.deploy_script = (!script.is_empty()).then_some(script);
                                            e.deploy_args = args;
                                        }
                                        v.persist_cicd_config("已保存环境配置", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 打开本机构建资源预算弹窗。
    fn edit_cicd_resources(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(res) = self.ops.as_ref().map(|o| o.cicd.config.resources.clone()) else {
            return;
        };
        let workers_in =
            cx.new(|cx| InputState::new(w, cx).default_value(res.build_workers.to_string()));
        let node_in =
            cx.new(|cx| InputState::new(w, cx).default_value(res.node_heap_mb.to_string()));
        let jvm_in = cx.new(|cx| InputState::new(w, cx).default_value(res.jvm_heap_mb.to_string()));
        let bg_nice = std::rc::Rc::new(std::cell::Cell::new(res.background_nice));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, bg_s) = (owner.clone(), bg_nice.clone());
            let (wk, nd, jv) = (workers_in.clone(), node_in.clone(), jvm_in.clone());
            let b_c = bg_s.clone();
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
            dialog
                .title("构建资源预算")
                .description("适配本机 16GB 内存上限，限制 Node / JVM 堆并降低后台构建优先级。")
                .width(px(460.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .child(field("工具工作线程数（1–8）", &workers_in))
                        .child(field("Node 堆上限 MiB（建议 ≤ 4096）", &node_in))
                        .child(field("JVM 堆上限 MiB（建议 ≤ 2048）", &jvm_in))
                        .child(
                            h_flex()
                                .gap_2()
                                .pt_1()
                                .items_center()
                                .child(
                                    Switch::new("cicd-res-nice")
                                        .checked(bg_s.get())
                                        .on_click(move |checked, _, _| b_c.set(*checked)),
                                )
                                .child(div().text_xs().child("后台低优先级调度（nice -n 10）")),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cicd-res-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cicd-res-save")
                                .small()
                                .primary()
                                .label("应用")
                                .on_click(move |_, w, cx| {
                                    let workers = wk
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .unwrap_or(2)
                                        .clamp(1, 8);
                                    let node_mb = nd
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .unwrap_or(4096)
                                        .clamp(512, 16384);
                                    let jvm_mb = jv
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .unwrap_or(2048)
                                        .clamp(512, 8192);
                                    let nice = bg_s.get();
                                    w.close_dialog(cx);
                                    let _ = owner.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.config.resources = CicdResources {
                                                build_jobs: 1,
                                                build_workers: workers,
                                                node_heap_mb: node_mb,
                                                jvm_heap_mb: jvm_mb,
                                                background_nice: nice,
                                                use_cache: true,
                                            };
                                        }
                                        v.persist_cicd_config("已更新构建资源预算", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 渲染「CI/CD」一级子视图（顶栏切换「本地流水线」与「远端流水线」）。
    pub(super) fn cicd_body(
        &self,
        ops: &Ops,
        top_bar: Div,
        filter: Stateful<Div>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let state = &ops.cicd;
        let tab_bar = shell::segmented_wrap(cx).children(
            [
                ("cicd-tab-local", "本地流水线", CicdTab::Local),
                ("cicd-tab-remote", "远端流水线", CicdTab::Remote),
            ]
            .into_iter()
            .map(|(id, label, tab)| {
                shell::segmented_item(id, state.tab == tab, cx)
                    .child(label)
                    .when(state.tab != tab, |el| {
                        el.on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(o) = &mut v.ops {
                                o.cicd.tab = tab;
                                cx.notify();
                            }
                        }))
                    })
            }),
        );
        if state.tab == CicdTab::Remote {
            let main = shell::pane(cx)
                .child(top_bar)
                .child(shell::toolbar(cx).child(tab_bar).child(div().flex_1()))
                .child(filter);
            return self.pipeline_body(ops, main, cx);
        }

        let busy = state.running;
        let env = state.current_env();
        let is_prod = env.is_some_and(|e| e.production);

        // 动作工具栏：环境选择 + 来源快捷 + 资源预算 + 执行按钮
        let mut env_pills = h_flex().gap_1().items_center();
        for (i, e) in state.config.environments.iter().enumerate() {
            let active = i == state.active_env;
            env_pills = env_pills.child(
                Button::new(("cicd-env", i))
                    .xsmall()
                    .rounded(px(14.))
                    .label(e.name.clone())
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.outline())
                    .disabled(busy)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.active_env = i;
                            cx.notify();
                        }
                    })),
            );
        }
        let failed_ids: BTreeSet<String> = state
            .live_targets
            .iter()
            .filter(|t| t.stage == TargetStage::Failed || t.stage == TargetStage::Skipped)
            .map(|t| t.id.clone())
            .collect();
        let mut action_bar = shell::toolbar(cx)
            .gap_2()
            .child(tab_bar)
            .child(shell::divider_v(cx))
            .child(env_pills)
            .child(
                Button::new("cicd-env-edit")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("settings").size(px(12.)))
                    .tooltip("配置当前环境发布脚本与 0600 校验")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.edit_cicd_env(w, cx))),
            )
            .child(
                Button::new("cicd-res-edit")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("cpu").size(px(12.)))
                    .label(format!(
                        "Node {}G · JVM {}G",
                        state.config.resources.node_heap_mb / 1024,
                        state.config.resources.jvm_heap_mb / 1024
                    ))
                    .tooltip("调整构建并发与内存预算")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.edit_cicd_resources(w, cx))),
            )
            .child(div().flex_1());

        if busy {
            let cancel_flag = state.cancel.clone();
            action_bar = action_bar
                .child(Spinner::new().xsmall())
                .child(
                    Button::new("cicd-stop")
                        .small()
                        .danger()
                        .label("中止")
                        .on_click(move |_, _, _| {
                            if let Some(f) = &cancel_flag {
                                f.store(true, Ordering::Relaxed);
                            }
                        }),
                );
        } else {
            if !failed_ids.is_empty() {
                let retry_set = failed_ids.clone();
                action_bar = action_bar.child(
                    Button::new("cicd-retry-failed")
                        .small()
                        .outline()
                        .icon(shell::icon("rotate-ccw").size(px(12.)))
                        .label(format!("重试失败 ({})", failed_ids.len()))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.confirm_cicd_run(
                                CicdRunMode::BuildAndDeploy,
                                Some(retry_set.clone()),
                                w,
                                cx,
                            );
                        })),
                );
            }
            action_bar = action_bar
                .child(
                    Button::new("cicd-dry-run")
                        .small()
                        .outline()
                        .label("预演")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.confirm_cicd_run(CicdRunMode::DryRun, None, w, cx)
                        })),
                )
                .child(
                    Button::new("cicd-build-only")
                        .small()
                        .outline()
                        .icon(shell::icon("package").size(px(12.)))
                        .label("仅构建")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.confirm_cicd_run(CicdRunMode::BuildOnly, None, w, cx)
                        })),
                )
                .child(
                    Button::new("cicd-deploy")
                        .small()
                        .when(is_prod, |b| b.danger())
                        .when(!is_prod, |b| b.primary())
                        .icon(shell::icon("rocket").size(px(12.)))
                        .label(if is_prod { "构建并发布（正式）" } else { "构建并发布" })
                        .disabled(ops.manual)
                        .tooltip(if ops.manual {
                            "人工验收保护中，已拦截真实发布"
                        } else {
                            "预检 → 全构建闸门 → 制品校验 → 发布"
                        })
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.confirm_cicd_run(CicdRunMode::BuildAndDeploy, None, w, cx)
                        })),
                );
        }

        // 左/主区：仓库目标矩阵 + 工作树/本地分支自由选取
        let list_header = h_flex()
            .flex_shrink_0()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!(
                        "仓库目标矩阵 · 已选 {} / {}",
                        state.selected.len(),
                        state.config.targets.len()
                    )),
            )
            .child(
                Button::new("cicd-sel-all")
                    .xsmall()
                    .ghost()
                    .label("全选")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.selected =
                                o.cicd.config.targets.iter().map(|t| t.id.clone()).collect();
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new("cicd-sel-none")
                    .xsmall()
                    .ghost()
                    .label("清空")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.selected.clear();
                            o.cicd.extras.clear();
                            cx.notify();
                        }
                    })),
            )
            .child(div().flex_1())
            .child(
                Button::new("cicd-src-primary")
                    .xsmall()
                    .ghost()
                    .label("全部主检出")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            for t in &o.cicd.config.targets {
                                if let Some(ch) = o.cicd.choices.get(&t.repo_rel)
                                    && let Some(first) = ch.checkouts.first()
                                {
                                    o.cicd.sources.insert(
                                        t.repo_rel.clone(),
                                        CicdSource::CurrentCheckout {
                                            path: first.path.clone(),
                                            label: first.label.clone(),
                                        },
                                    );
                                }
                            }
                            cx.notify();
                        }
                    })),
            )
            .when(!ops.groups.is_empty(), |b| {
                b.child(
                    Button::new("cicd-src-req")
                        .xsmall()
                        .ghost()
                        .label("对齐当前需求树")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(o) = &mut v.ops
                                && let Some(g) = o.groups.get(o.current)
                            {
                                for (repo, root) in &g.board.roots {
                                    let rel = o
                                        .cicd
                                        .choices
                                        .iter()
                                        .find(|(k, ch)| {
                                            *k == repo
                                                || ch
                                                    .repo_root
                                                    .file_name()
                                                    .and_then(|n| n.to_str())
                                                    == Some(repo.as_str())
                                        })
                                        .map(|(k, _)| k.clone())
                                        .unwrap_or_else(|| repo.clone());
                                    o.cicd.sources.insert(
                                        rel,
                                        CicdSource::CurrentCheckout {
                                            path: root.cwd.clone(),
                                            label: format!("需求树 · {}", root.binding.branch),
                                        },
                                    );
                                }
                                cx.notify();
                            }
                        })),
                )
            })
            .child(
                Button::new("cicd-rescan")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("refresh-cw").size(px(11.)))
                    .label("重探清单")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, _, cx| v.rescan_cicd_targets(cx))),
            );

        let mut target_list = v_flex()
            .id("cicd-targets-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();

        if state.config.targets.is_empty() {
            target_list = target_list.child(shell::empty(
                "package",
                "暂无仓库目标",
                "请先登记仓库，或点击「重探清单」自动生成默认打包配置。",
                cx,
            ));
        }

        for (idx, t) in state.config.targets.iter().enumerate() {
            let checked = state.selected.contains(&t.id);
            let extra_checked = state.extras.contains(&t.id);
            let live = state.live_targets.iter().find(|r| r.id == t.id);
            let source_label = state
                .sources
                .get(&t.repo_rel)
                .map(CicdSource::label)
                .unwrap_or_else(|| "未选择来源".into());
            let is_branch_src = matches!(
                state.sources.get(&t.repo_rel),
                Some(CicdSource::LocalBranch { .. })
            );
            let choices = state.choices.get(&t.repo_rel).cloned().unwrap_or_default();
            let owner = cx.weak_entity();
            let rel_for_menu = t.repo_rel.clone();
            let tid_chk = t.id.clone();
            let tid_ext = t.id.clone();
            let req_pri = t.extra_requires_primary;

            let src_btn = Button::new(("cicd-src-btn", idx))
                .xsmall()
                .outline()
                .disabled(busy)
                .icon(shell::icon(if is_branch_src { "git-branch" } else { "folder-git-2" }).size(px(12.)))
                .label(source_label)
                .dropdown_menu(move |mut menu, _, _| {
                    menu = menu.item(
                        PopupMenuItem::new("── 当前本地检出 / 工作树 ──").disabled(true),
                    );
                    for co in &choices.checkouts {
                        let (o, rel, path, label) = (
                            owner.clone(),
                            rel_for_menu.clone(),
                            co.path.clone(),
                            co.label.clone(),
                        );
                        menu = menu.item(
                            PopupMenuItem::new(co.label.clone())
                                .icon(shell::icon("folder-git-2"))
                                .on_click(move |_, _, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.sources.insert(
                                                rel.clone(),
                                                CicdSource::CurrentCheckout {
                                                    path: path.clone(),
                                                    label: label.clone(),
                                                },
                                            );
                                            cx.notify();
                                        }
                                    });
                                }),
                        );
                    }
                    if !choices.branches.is_empty() {
                        menu = menu.separator().item(
                            PopupMenuItem::new("── 选取本地分支（隔离构建） ──").disabled(true),
                        );
                        for br in &choices.branches {
                            let (o, rel, bname) =
                                (owner.clone(), rel_for_menu.clone(), br.clone());
                            menu = menu.item(
                                PopupMenuItem::new(br.clone())
                                    .icon(shell::icon("git-branch"))
                                    .on_click(move |_, _, cx| {
                                        let _ = o.update(cx, |v, cx| {
                                            if let Some(ops) = &mut v.ops {
                                                ops.cicd.sources.insert(
                                                    rel.clone(),
                                                    CicdSource::LocalBranch {
                                                        branch: bname.clone(),
                                                    },
                                                );
                                                cx.notify();
                                            }
                                        });
                                    }),
                            );
                        }
                    }
                    menu.scrollable(true).max_h(px(360.))
                });

            let cmd_preview = if t.build_cmd.is_empty() {
                "未配置构建命令".into()
            } else {
                t.build_cmd.join(" ")
            };
            let art_preview = if t.artifact_path.is_empty() {
                "未配置产物路径".into()
            } else {
                t.artifact_path.clone()
            };

            let mut row = h_flex()
                .w_full()
                .px_3()
                .py_2p5()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6))
                .when(checked, |r| r.bg(cx.theme().primary.opacity(0.04)))
                .child(
                    Checkbox::new(("cicd-chk", idx))
                        .checked(checked)
                        .disabled(busy)
                        .on_click(cx.listener(move |v, val: &bool, _, cx| {
                            if let Some(o) = &mut v.ops {
                                if *val {
                                    o.cicd.selected.insert(tid_chk.clone());
                                } else {
                                    o.cicd.selected.remove(&tid_chk);
                                    o.cicd.extras.remove(&tid_chk);
                                }
                                cx.notify();
                            }
                        })),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(t.label.clone()),
                                )
                                .when_some(live, |h, rec| {
                                    h.child(shell::badge(
                                        rec.stage.label(),
                                        stage_tone(rec.stage),
                                        cx,
                                    ))
                                })
                                .when_some(live.filter(|r| r.dirty), |h, _| {
                                    h.child(shell::badge("含未提交改动", shell::Tone::Warning, cx))
                                }),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(div().truncate().child(cmd_preview))
                                .child("→")
                                .child(div().truncate().child(art_preview)),
                        ),
                )
                .when_some(t.extra_label.as_ref(), |r, elabel| {
                    let elabel = elabel.clone();
                    r.child(
                        Checkbox::new(("cicd-ext", idx))
                            .label(elabel)
                            .checked(extra_checked)
                            .disabled(busy)
                            .on_click(cx.listener(move |v, val: &bool, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    if *val {
                                        o.cicd.extras.insert(tid_ext.clone());
                                        if req_pri {
                                            o.cicd.selected.insert(tid_ext.clone());
                                        }
                                    } else {
                                        o.cicd.extras.remove(&tid_ext);
                                    }
                                    cx.notify();
                                }
                            })),
                    )
                })
                .child(src_btn)
                .child(
                    Button::new(("cicd-cfg", idx))
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("wrench").size(px(12.)))
                        .tooltip("编辑此仓库的构建命令、产物路径与发布目标")
                        .disabled(busy)
                        .on_click(cx.listener(move |v, _, w, cx| v.edit_cicd_target(idx, w, cx))),
                );
            if let Some(rec) = live
                && let Some(sz) = rec.artifact_bytes
            {
                row = row.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .child(format_bytes(sz)),
                );
            }
            target_list = target_list.child(row);
        }

        let left_pane = shell::pane(cx).child(list_header).child(target_list);

        // 右区：5 阶段进度条 + 实时日志 + 可折叠历史
        let stage_summary = |s: TargetStage| {
            state.live_targets.iter().any(|t| t.stage == s)
        };
        let progress_bar = h_flex()
            .flex_shrink_0()
            .px_3()
            .py_2()
            .gap_1p5()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(shell::badge(
                "1 预检",
                if stage_summary(TargetStage::Preflight) {
                    shell::Tone::Primary
                } else {
                    shell::Tone::Neutral
                },
                cx,
            ))
            .child(shell::badge(
                "2 构建",
                if stage_summary(TargetStage::Building) {
                    shell::Tone::Primary
                } else {
                    shell::Tone::Neutral
                },
                cx,
            ))
            .child(shell::badge(
                "3 校验",
                if stage_summary(TargetStage::Verifying) {
                    shell::Tone::Primary
                } else {
                    shell::Tone::Neutral
                },
                cx,
            ))
            .child(shell::badge(
                "4 发布",
                if stage_summary(TargetStage::Deploying) {
                    shell::Tone::Primary
                } else {
                    shell::Tone::Neutral
                },
                cx,
            ))
            .child(div().flex_1())
            .child(
                Button::new("cicd-toggle-hist")
                    .xsmall()
                    .ghost()
                    .label(format!("历史 ({})", state.runs.len()))
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.show_history = !o.cicd.show_history;
                            cx.notify();
                        }
                    })),
            );

        let copy_logs = state.live_logs.join("\n");
        let log_bar = h_flex()
            .flex_shrink_0()
            .px_3()
            .py_1p5()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.6))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(
                        state
                            .active_run
                            .as_ref()
                            .map(|r| {
                                format!(
                                    "{} · {} · {}",
                                    r.started_at,
                                    r.env_name,
                                    if r.passed {
                                        "通过"
                                    } else if r.cancelled {
                                        "已中止"
                                    } else {
                                        "存在失败"
                                    }
                                )
                            })
                            .unwrap_or_else(|| "执行日志".into()),
                    ),
            )
            .child(div().flex_1())
            .child(
                Button::new("cicd-copy-log")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("copy").size(px(12.)))
                    .tooltip("复制完整输出")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_logs.clone()));
                    }),
            )
            .child(
                Button::new("cicd-clear-log")
                    .xsmall()
                    .ghost()
                    .label("清空")
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.live_logs.clear();
                            cx.notify();
                        }
                    })),
            );

        let mut right_pane = shell::pane(cx).child(progress_bar);

        if state.show_history {
            let mut hist = v_flex()
                .id("cicd-hist-list")
                .max_h(px(180.))
                .overflow_y_scroll()
                .border_b_1()
                .border_color(cx.theme().border);
            for (hidx, rec) in state.runs.iter().enumerate() {
                let rec_clone = rec.clone();
                hist = hist.child(
                    h_flex()
                        .id(("cicd-hist-row", hidx))
                        .w_full()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .cursor_pointer()
                        .hover(|s| s.bg(cx.theme().list_hover))
                        .child(shell::badge(
                            if rec.passed {
                                "通过"
                            } else if rec.cancelled {
                                "中止"
                            } else {
                                "失败"
                            },
                            if rec.passed {
                                shell::Tone::Success
                            } else if rec.cancelled {
                                shell::Tone::Warning
                            } else {
                                shell::Tone::Danger
                            },
                            cx,
                        ))
                        .child(div().text_xs().child(format!(
                            "{} · {} · {} ({} 仓)",
                            rec.started_at,
                            rec.env_name,
                            rec.mode.label(),
                            rec.targets.len()
                        )))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(o) = &mut v.ops {
                                o.cicd.active_run = Some(rec_clone.clone());
                                o.cicd.live_targets = rec_clone.targets.clone();
                                o.cicd.live_logs = rec_clone.log_tail.clone();
                                cx.notify();
                            }
                        })),
                );
            }
            right_pane = right_pane.child(hist);
        }

        // 逐目标精简结果摘要（含提交短号/错误信息）
        if !state.live_targets.is_empty() {
            let mut sum = v_flex()
                .flex_shrink_0()
                .px_3()
                .py_1p5()
                .gap_1()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6));
            for rec in &state.live_targets {
                let short_oid = if rec.commit_oid.len() >= 8 {
                    &rec.commit_oid[..8]
                } else {
                    &rec.commit_oid
                };
                sum = sum.child(
                    v_flex()
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .text_xs()
                                .child(shell::badge(rec.stage.label(), stage_tone(rec.stage), cx))
                                .child(div().font_weight(FontWeight::MEDIUM).child(rec.label.clone()))
                                .when(!rec.branch.is_empty(), |r| {
                                    r.child(
                                        div()
                                            .text_color(cx.theme().muted_foreground)
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .child(format!("{} {short_oid}", rec.branch)),
                                    )
                                }),
                        )
                        .when_some(rec.error.as_ref(), |v, err| {
                            v.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .child(err.clone()),
                            )
                        }),
                );
            }
            right_pane = right_pane.child(sum);
        }

        let mut log_el = v_flex()
            .id("cicd-log-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap(px(2.))
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .line_height(px(18.))
            .bg(cx.theme().muted.opacity(0.2));
        if state.live_logs.is_empty() {
            log_el = log_el.child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child("选择仓库目标及源码来源（主检出 / 工作树 / 任意本地分支），点击「预演」「仅构建」或「构建并发布」查看实时输出。"),
            );
        } else {
            for line in &state.live_logs {
                log_el = log_el.child(div().whitespace_normal().child(line.clone()));
            }
        }
        right_pane = right_pane.child(log_bar).child(log_el);

        let group = h_resizable("ops-cicd-columns")
            .with_state(&state.panes)
            .child(resizable_panel().size_range(px(420.)..Pixels::MAX).child(left_pane))
            .child(
                resizable_panel()
                    .size(px(420.))
                    .flex_grow_0()
                    .size_range(px(280.)..px(700.))
                    .child(right_pane),
            );

        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(top_bar)
            .child(action_bar)
            .child(div().flex_1().min_h_0().w_full().child(group))
            .into_any_element()
    }
}

/// 辅助读取 `Cell<bool>`，保持弹窗闭包简明。
fn req_s_val(cell: &std::rc::Rc<std::cell::Cell<bool>>) -> bool {
    cell.get()
}
