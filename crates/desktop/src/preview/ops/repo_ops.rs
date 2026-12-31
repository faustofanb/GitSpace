//! 仓库联动运维命令。按真实清单文件自动装配默认命令，支持 `policy.json`
//! 工作区/单仓级灵活覆写、禁用与新增，并在选定主检出或工作树内受控异步运行与中止。

use super::*;
use crate::preview::settings::SettingsSection;
use gitspace_domain::{discovery::Override, jobs::validate_command_with_policy};
pub(in crate::preview) use gitspace_workspace::RepoCommand;
use gitspace_workspace::{CommandOrigin, apply_repo_command_order, upsert_repo_command_policy};
use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Input, InputState},
    menu::ContextMenuExt,
    resizable::{ResizableState, h_resizable, resizable_panel},
    tooltip::Tooltip,
};
use std::collections::BTreeSet;

/// 拖拽仓库命令排序时的载荷（Ops 列表与 Git 快捷命令栏共享）。
#[derive(Clone)]
pub(in crate::preview) struct DragRepoCommand {
    /// 所属仓库相对路径（禁止跨仓误拖）。
    pub(in crate::preview) repo_rel: String,
    /// 命令策略键（如 `job.build`、`service.dev`）。
    pub(in crate::preview) key: String,
    /// 展示短名。
    pub(in crate::preview) name: String,
    /// 中文类别标签。
    pub(in crate::preview) kind_label: &'static str,
}

/// 拖拽仓库命令时跟随指针的轻量预览卡片。
pub(in crate::preview) struct DragRepoCommandPreview {
    /// 展示短名。
    pub(in crate::preview) name: String,
    /// 中文类别标签。
    pub(in crate::preview) kind_label: &'static str,
}

impl Render for DragRepoCommandPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .px_2()
            .h(px(26.))
            .gap_1p5()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(cx.theme().primary.opacity(0.45))
            .bg(shell::elevated_bg(cx))
            .text_xs()
            .text_color(cx.theme().foreground)
            .child(shell::badge(self.kind_label, shell::Tone::Primary, cx))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(self.name.clone()),
            )
    }
}

/// 仓库命令类别徽章色调。
fn repo_cmd_kind_tone(cmd: &RepoCommand) -> shell::Tone {
    match cmd.kind_key.as_str() {
        "compile" | "package" => shell::Tone::Primary,
        "check" => shell::Tone::Neutral,
        "test" => shell::Tone::Success,
        "service" | "terminal" => shell::Tone::Warning,
        _ => shell::Tone::Neutral,
    }
}

/// 单个已登记仓库的检出列表及装配好的命令清单。
#[derive(Clone, Debug)]
pub(in crate::preview) struct RepoOpsEntry {
    /// 相对路径（策略覆写键）。
    pub(in crate::preview) rel: String,
    /// 主检出身份（供「在 Git 中查看」联动）。
    pub(super) checkout: gitspace_domain::CheckoutIdentity,
    /// 可执行目录列表：`[(标签, 绝对路径)]`（主检出 + 全部有效工作树）。
    pub(in crate::preview) checkouts: Vec<(String, PathBuf)>,
    /// 检出选项完整元数据（含 `is_primary` / `is_template` 标记）。
    pub(super) checkout_options: Vec<gitspace_workspace::CheckoutOption>,
    /// 当前仓库生效的 `checkout.default` 规则（若已配置）。
    pub(super) configured_default_checkout: Option<String>,
    /// 当前选中的检出索引。
    pub(super) active_co: usize,
    /// 装配后的命令集合（已合并自动装配 + 工作区层 + 单仓层）。
    pub(in crate::preview) commands: Vec<RepoCommand>,
    /// 探测到的技术特征文件（用于空态提示）。
    pub(super) detected: Vec<String>,
}

/// 运维「仓库命令」模式的 UI 状态（命令统一托管至工作区级 `bg_runs` PTY 终端）。
pub(in crate::preview) struct RepoOpsState {
    pub(in crate::preview) repos: Vec<RepoOpsEntry>,
    pub(super) active_repo: usize,
    pub(super) selected_key: Option<String>,
    /// 仅保存当前仓选中的单仓命令键，焦点与批量选择相互独立。
    pub(super) checked: BTreeSet<String>,
    pub(super) origin_filter: Option<CommandOrigin>,
    pub(super) group_by_origin: bool,
    pub(super) collapsed_origins: BTreeSet<CommandOrigin>,
    /// 当前右侧面板聚焦展示的工作区级后台会话编号。
    pub(in crate::preview) active_bg_run: Option<u64>,
    pub(super) panes: Entity<ResizableState>,
    pub(super) _sizing: Subscription,
}

/// 命令来源对应的图标名与徽章语义色。
fn origin_style(origin: CommandOrigin) -> (&'static str, shell::Tone) {
    match origin {
        CommandOrigin::Manual => ("user", shell::Tone::Primary),
        CommandOrigin::Repo => ("folder-git-2", shell::Tone::Success),
        CommandOrigin::Workspace => ("layers", shell::Tone::Neutral),
        CommandOrigin::Auto => ("package", shell::Tone::Neutral),
        CommandOrigin::Ai => ("bot", shell::Tone::Warning),
    }
}

/// 命令编辑明确区分删除策略与改变保留用途。
#[derive(Clone, Copy)]
enum CommandEdit {
    Remove,
    Lifetime(bool),
}

impl RepoOpsState {
    /// 根据已登记仓库、工作区 `policy.json` 草稿及各仓清单文件构建命令视图，并可选定位到指定工作树路径。
    pub(super) fn scan(
        db: &LocalRegistry,
        catalog: &gitspace_application::Catalog,
        key: WorkspaceKey,
        preferred_rel: Option<&str>,
        preferred_checkout: Option<&Path>,
    ) -> io::Result<(Vec<RepoOpsEntry>, usize)> {
        let (items, active_repo) = gitspace_workspace::facade::scan_repo_ops_workspace(
            db,
            catalog,
            key,
            preferred_rel,
            preferred_checkout,
        )?;
        let repos = items
            .into_iter()
            .map(|item| RepoOpsEntry {
                rel: item.rel,
                checkout: item.checkout,
                checkouts: item.checkouts,
                checkout_options: item.checkout_options,
                configured_default_checkout: item.configured_default_checkout,
                active_co: item.active_co,
                commands: item.commands,
                detected: item.detected,
            })
            .collect();
        Ok((repos, active_repo))
    }

    /// 供「运行结果」区域获取当前仓库信息。
    fn current_repo(&self) -> Option<&RepoOpsEntry> {
        self.repos.get(self.active_repo)
    }
}

impl WorkspacePreview {
    /// 打开「新增/编辑仓库运维命令」配置弹窗并双向写入本区 `policy.json` 草稿。
    pub(in crate::preview) fn open_repo_cmd_dialog(
        &mut self,
        repo_rel: String,
        existing: Option<RepoCommand>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_edit = existing.is_some();
        let initial_id = existing.as_ref().map_or("", |c| c.name.as_str()).to_owned();
        let initial_args = existing
            .as_ref()
            .map(|c| gitspace_workspace::repo_ops::format_command_args_input(&c.args))
            .unwrap_or_default();
        let initial_kind = existing
            .as_ref()
            .map_or("compile", |c| c.kind_key.as_str())
            .to_owned();
        let initial_scope_repo = existing
            .as_ref()
            .is_none_or(|c| !c.ws_override || c.repo_override);

        let id_input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("标识，如 build / dev / test")
                .default_value(initial_id)
        });
        let args_input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("命令与参数，如 mvn -DskipTests compile")
                .default_value(initial_args)
        });
        let kind_state = cx.new(|_| initial_kind);
        let scope_state = cx.new(|_| initial_scope_repo);
        let error_state = cx.new(|_| Option::<String>::None);
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let cur_kind = kind_state.read(cx).clone();
            let cur_repo_scope = *scope_state.read(cx);
            let cur_error = error_state.read(cx).clone();
            let scope_state_cb = scope_state.clone();
            let err_scope_cb = error_state.clone();
            let scope_seg = shell::segmented_bar(
                "rcd-scope-seg",
                &["仅当前仓", "工作区默认"],
                usize::from(!cur_repo_scope),
                move |ix, _, cx| {
                    scope_state_cb.update(cx, |v, cx| {
                        *v = ix == 0;
                        cx.notify();
                    });
                    err_scope_cb.update(cx, |e, cx| {
                        if e.take().is_some() {
                            cx.notify();
                        }
                    });
                },
            );
            let kinds = ["compile", "check", "test", "package", "service"];
            let kind_idx = kinds.iter().position(|&k| k == cur_kind).unwrap_or(0);
            let kind_state_cb = kind_state.clone();
            let err_kind_cb = error_state.clone();
            let kind_seg = shell::segmented_bar(
                "rcd-kind-seg",
                &["构建", "检查", "测试", "打包", "服务"],
                kind_idx,
                move |ix, _, cx| {
                    kind_state_cb.update(cx, |v, cx| {
                        *v = kinds[ix].to_owned();
                        cx.notify();
                    });
                    err_kind_cb.update(cx, |e, cx| {
                        if e.take().is_some() {
                            cx.notify();
                        }
                    });
                },
            );
            let id_save = id_input.clone();
            let args_save = args_input.clone();
            let kind_save = kind_state.clone();
            let scope_save = scope_state.clone();
            let err_save = error_state.clone();
            let o_save = owner.clone();
            let repo_save = repo_rel.clone();
            dialog
                .w(px(540.))
                .title(if is_edit {
                    format!("编辑命令 · {repo_rel}")
                } else {
                    format!("新增命令 · {repo_rel}")
                })
                .child(
                    v_flex()
                        .gap_3()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(64.))
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("作用域"),
                                )
                                .child(scope_seg),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(64.))
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("类别"),
                                )
                                .child(kind_seg),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("命令标识"),
                                )
                                .child(Input::new(&id_input).small()),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(
                                            "可执行程序与参数（支持引号分组，不支持 shell 包装）",
                                        ),
                                )
                                .child(Input::new(&args_input).small()),
                        )
                        .when_some(cur_error, |col, msg| {
                            col.child(
                                div()
                                    .w_full()
                                    .px_2p5()
                                    .py_2()
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(cx.theme().danger.opacity(0.45))
                                    .bg(cx.theme().danger.opacity(0.08))
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .whitespace_normal()
                                    .child(msg),
                            )
                        }),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("rcd-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("rcd-save")
                                .small()
                                .primary()
                                .label("保存并刷新")
                                .on_click(move |_, w, cx| {
                                    err_save.update(cx, |e, cx| {
                                        if e.take().is_some() {
                                            cx.notify();
                                        }
                                    });
                                    let name = id_save.read(cx).value().trim().to_owned();
                                    let parsed_args =
                                        gitspace_workspace::repo_ops::parse_command_args_input(
                                            args_save.read(cx).value().as_str(),
                                        );
                                    let kind = kind_save.read(cx).clone();
                                    let is_repo_scope = *scope_save.read(cx);
                                    let (cmd_policy, extra_allowed) = o_save
                                        .update(cx, |v, _| {
                                            let key = v.workspace_key()?;
                                            let db = v.workspace_db().ok()?;
                                            let pol =
                                                gitspace_workspace::repo_ops::read_ops_policy(
                                                    &db, key,
                                                )
                                                .ok()?;
                                            let global = db.load_global_policy_layer().ok();
                                            let scope_repo = if is_repo_scope {
                                                repo_save.as_str()
                                            } else {
                                                ""
                                            };
                                            let (cmd_pol, _) = pol
                                                .effective_ops_command_policy(
                                                    global.as_ref(),
                                                    scope_repo,
                                                )
                                                .unwrap_or((
                                                    gitspace_domain::jobs::CommandPolicy::Strict,
                                                    "默认".into(),
                                                ));
                                            let mut extra = Vec::new();
                                            let repo_layer = is_repo_scope
                                                .then(|| pol.repositories.get(&repo_save))
                                                .flatten();
                                            for layer in [
                                                global.as_ref(),
                                                Some(&pol.preset),
                                                Some(&pol.workspace),
                                                repo_layer,
                                            ]
                                            .into_iter()
                                            .flatten()
                                            {
                                                if let Some(Override::Set(vs)) =
                                                    layer.get("ops.allowed_executables")
                                                {
                                                    extra.extend(vs.iter().cloned());
                                                }
                                            }
                                            Some((cmd_pol, extra))
                                        })
                                        .ok()
                                        .flatten()
                                        .unwrap_or_default();
                                    let validate_res = if name.is_empty()
                                        || name.contains('.')
                                        || name.contains("::")
                                    {
                                        Err("标识不能为空且不能包含 . 或 ::".into())
                                    } else if kind != "service" && name == "install" {
                                        Err("标识「install」为保留字段（job.install），请改用其他标识（如 deps）或在「工具链」中配置 installer".into())
                                    } else {
                                        match &parsed_args {
                                            Ok(args) => validate_command_with_policy(
                                                args,
                                                cmd_policy,
                                                &extra_allowed,
                                            ),
                                            Err(err) => Err(err.clone()),
                                        }
                                    };
                                    if let Err(reason) = validate_res {
                                        err_save.update(cx, |e, cx| {
                                            *e = Some(reason);
                                            cx.notify();
                                        });
                                        return;
                                    }
                                    let args = parsed_args.unwrap_or_default();
                                    let policy_key = if kind == "service" {
                                        format!("service.{name}")
                                    } else {
                                        format!("job.{name}")
                                    };
                                    let values = if kind == "service" {
                                        args
                                    } else {
                                        let mut v = vec![kind];
                                        v.extend(args);
                                        v
                                    };
                                    let repo = repo_save.clone();
                                    w.close_dialog(cx);
                                    let _ = o_save.update(cx, |v, cx| {
                                        v.update_repo_policy(
                                            repo,
                                            is_repo_scope,
                                            policy_key,
                                            Some(Override::Set(values)),
                                            Some(Some(CommandOrigin::Manual)),
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
    }

    /// 读取指定仓库当前完整的命令策略键顺序（含自定义排序）。
    fn full_repo_command_keys(&self, repo_rel: &str) -> Vec<String> {
        if let Some(repo) = self
            .ops
            .as_ref()
            .and_then(|ops| ops.repo_ops.repos.iter().find(|r| r.rel == repo_rel))
        {
            return repo.commands.iter().map(|c| c.key.clone()).collect();
        }
        let Some(prof) = &self.session.profile else {
            return vec![];
        };
        let ws_key = prof.workspace.key;
        let root = prof.workspace.root.path.join(repo_rel);
        let Ok(db) = self.workspace_db() else {
            return vec![];
        };
        let Ok(policy) = gitspace_workspace::repo_ops::read_ops_policy(&db, ws_key) else {
            return vec![];
        };
        let (mut cmds, _) = gitspace_workspace::repo_ops::assemble_repo_commands_full(
            &db, ws_key, &root, repo_rel, &policy,
        );
        if let Some(order) = self.ui_state.repo_command_order.get(repo_rel) {
            apply_repo_command_order(&mut cmds, order);
        }
        cmds.into_iter().map(|c| c.key).collect()
    }

    /// 持久化仓库命令自定义顺序，并即时同步运维页列表与 Git 快捷命令栏。
    fn commit_repo_command_order(
        &mut self,
        repo_rel: &str,
        order: Vec<String>,
        receipt: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ui_state
            .repo_command_order
            .insert(repo_rel.to_owned(), order.clone());
        self.persist_ui_state(cx);
        if let Some(ops) = &mut self.ops
            && let Some(repo) = ops.repo_ops.repos.iter_mut().find(|r| r.rel == repo_rel)
        {
            apply_repo_command_order(&mut repo.commands, &order);
        }
        self.refresh_changes_context(w, cx);
        self.receipt = Some(receipt.into());
        cx.notify();
    }

    /// 拖拽重排仓库命令顺序，并同步至 Git 快捷命令栏。
    pub(in crate::preview) fn reorder_repo_command(
        &mut self,
        repo_rel: &str,
        from_key: &str,
        to_key: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from_key == to_key {
            return;
        }
        let mut order = self.full_repo_command_keys(repo_rel);
        let Some(from_idx) = order.iter().position(|k| k == from_key) else {
            return;
        };
        let Some(to_idx) = order.iter().position(|k| k == to_key) else {
            return;
        };
        let item = order.remove(from_idx);
        order.insert(to_idx, item);
        self.commit_repo_command_order(repo_rel, order, "已更新命令顺序并同步至快捷命令", w, cx);
    }

    /// 相对移动或置顶仓库命令（`delta == isize::MIN` 表示置顶到首位）。
    pub(in crate::preview) fn move_repo_command(
        &mut self,
        repo_rel: &str,
        key: &str,
        delta: isize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut order = self.full_repo_command_keys(repo_rel);
        let Some(pos) = order.iter().position(|k| k == key) else {
            return;
        };
        if delta == isize::MIN {
            if pos == 0 {
                return;
            }
            let item = order.remove(pos);
            order.insert(0, item);
        } else {
            let next = pos as isize + delta;
            if next < 0 || next as usize >= order.len() {
                return;
            }
            order.swap(pos, next as usize);
        }
        self.commit_repo_command_order(repo_rel, order, "已更新命令顺序并同步至快捷命令", w, cx);
    }

    /// 清除指定仓库的自定义命令顺序，恢复默认分类排序。
    pub(in crate::preview) fn reset_repo_command_order(
        &mut self,
        repo_rel: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ui_state.repo_command_order.remove(repo_rel).is_none() {
            return;
        }
        self.persist_ui_state(cx);
        self.refresh_changes_context(w, cx);
        self.receipt = Some("已恢复默认命令顺序".into());
        if self.ops.is_some()
            && let Some(ws_key) = self.workspace_key()
            && let Ok(db) = self.workspace_db()
        {
            let catalog = self.session.catalog.clone();
            let repo_owned = repo_rel.to_owned();
            let task = cx.background_spawn(async move {
                RepoOpsState::scan(&db, &catalog, ws_key, Some(&repo_owned), None)
            });
            cx.spawn_in(w, async move |owner, cx| {
                let res = task.await;
                let _ = cx.update(|_, cx| {
                    let _ = owner.update(cx, |v, cx| {
                        if let Ok((mut repos, active_repo)) = res {
                            for repo in &mut repos {
                                if let Some(order) = v.ui_state.repo_command_order.get(&repo.rel) {
                                    apply_repo_command_order(&mut repo.commands, order);
                                }
                            }
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.repos = repos;
                                ops.repo_ops.active_repo = active_repo;
                            }
                            cx.notify();
                        }
                    });
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// 手动调整某条命令的来源分类标记（`Manual` / `Ai` / 清除恢复策略默认）。
    fn set_repo_command_origin(
        &mut self,
        repo_rel: String,
        is_repo_scope: bool,
        policy_key: String,
        origin: Option<CommandOrigin>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_key) = self.workspace_key() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let catalog = self.session.catalog.clone();
        let scope_key = if is_repo_scope {
            repo_rel.clone()
        } else {
            String::new()
        };
        let task = cx.background_spawn(async move {
            db.set_command_origin(ws_key, &scope_key, &policy_key, origin)?;
            RepoOpsState::scan(&db, &catalog, ws_key, Some(&repo_rel), None)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    match res {
                        Ok((mut repos, active_repo)) => {
                            for repo in &mut repos {
                                if let Some(order) = v.ui_state.repo_command_order.get(&repo.rel) {
                                    apply_repo_command_order(&mut repo.commands, order);
                                }
                            }
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.repos = repos;
                                ops.repo_ops.active_repo = active_repo;
                            }
                            v.refresh_changes_context(w, cx);
                            v.receipt = Some(match origin {
                                Some(o) => format!("已归类为「{}」", o.label()),
                                None => "已恢复默认来源归类".into(),
                            });
                        }
                        Err(e) => {
                            v.error = Some(format!("更新来源分类失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 删除前展示确切作用域和全部命令，工作区级共享项只能单独确认。
    fn confirm_remove_commands(
        &self,
        repo: String,
        targets: Vec<RepoCommand>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_key) = self.workspace_key() else {
            return;
        };
        let Some(first) = targets.first() else { return };
        let shared = !first.repo_override;
        let count = targets.len();
        let scope = if shared {
            "工作区共享配置，影响所有继承它的仓库".to_owned()
        } else {
            format!("仅当前仓库 · {repo}")
        };
        let labels = targets
            .iter()
            .map(|c| {
                let effect = if c.repo_override && c.ws_override {
                    "恢复工作区配置"
                } else if c.has_auto_default {
                    "恢复自动识别"
                } else {
                    "删除命令"
                };
                format!("{}  ·  {effect}", c.key)
            })
            .collect::<Vec<_>>();
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o = owner.clone();
            let repo = repo.clone();
            let targets = targets.clone();
            dialog
                .title(format!("确认移除 {count} 条命令配置"))
                .width(px(580.))
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .text_sm()
                        .child(scope.clone())
                        .child(shell::dialog_scroll_card(
                            "ops-remove-preview",
                            px(240.),
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap_1()
                                .children(labels.iter().map(|line| {
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .whitespace_normal()
                                        .child(line.clone())
                                })),
                            cx,
                        ))
                        .child(
                            "保留代码、历史记录和运行中的进程。存在引用或配置已变化时整批取消。",
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("ops-remove-cancel")
                                .small()
                                .outline()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("ops-remove-ok")
                                .small()
                                .danger()
                                .label("确认移除")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if v.workspace_key() == Some(ws_key) {
                                            v.apply_selected_commands(
                                                repo.clone(),
                                                targets.clone(),
                                                CommandEdit::Remove,
                                                w,
                                                cx,
                                            );
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 后台统一维护单条和多条命令。切区后丢弃旧回调，不切换用户当前检出。
    fn apply_selected_commands(
        &mut self,
        repo: String,
        targets: Vec<RepoCommand>,
        action: CommandEdit,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Some(current) = self
            .ops
            .as_ref()
            .and_then(|o| o.repo_ops.current_repo())
            .filter(|r| r.rel == repo)
        else {
            return;
        };
        let selected_checkout = current
            .checkouts
            .get(current.active_co)
            .map(|(_, p)| p.clone());
        let Some(root) = self.workspace_root_path().map(|p| p.join(&repo)) else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let catalog = self.session.catalog.clone();
        let rel = repo.clone();
        let task = cx.background_spawn(async move {
            let count = targets.len();
            let mut removed = BTreeSet::new();
            let receipt = match action {
                CommandEdit::Remove => {
                    let outcomes = gitspace_workspace::repo_ops::delete_selected_commands(
                        &db, key, &rel, &root, &targets,
                    )
                    .map_err(io::Error::other)?;
                    removed.extend(
                        outcomes
                            .into_iter()
                            .filter(|r| r.removed_completely)
                            .map(|r| r.policy_key),
                    );
                    format!(
                        "已删除 {} 条命令，恢复 {} 条继承配置",
                        removed.len(),
                        count - removed.len()
                    )
                }
                CommandEdit::Lifetime(temporary) => {
                    db.set_commands_temporary(key, &rel, &root, &targets, temporary)?;
                    format!(
                        "已将 {count} 条命令标为{}",
                        if temporary { "临时" } else { "长期" }
                    )
                }
            };
            let sig_seq = db
                .emit_refresh_signal_with_paths(
                    key,
                    &["ops", "git"],
                    Some(&rel),
                    Some("desktop_repo_ops"),
                    &[],
                )
                .ok()
                .map(|s| s.seq);
            let (repos, active) =
                RepoOpsState::scan(&db, &catalog, key, Some(&rel), selected_checkout.as_deref())?;
            Ok::<_, io::Error>((repos, active, removed, receipt, sig_seq))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let result = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(key) {
                        return;
                    }
                    match result {
                        Ok((mut repos, active, removed, receipt, sig_seq)) => {
                            if let Some(seq) = sig_seq {
                                v.watch.note_self_signal_seq(seq, &["ops", "git"]);
                            }
                            if let Some(order) = v.ui_state.repo_command_order.get_mut(&repo) {
                                order.retain(|k| !removed.contains(k));
                            }
                            if let Some(ops) = &mut v.ops {
                                let state = &mut ops.repo_ops;
                                let Some(selected) = state.current_repo() else {
                                    return;
                                };
                                let Some(idx) = repos.iter().position(|r| r.rel == selected.rel)
                                else {
                                    return;
                                };
                                if let Some((_, path)) = selected.checkouts.get(selected.active_co)
                                    && let Some(ci) =
                                        repos[idx].checkouts.iter().position(|(_, p)| p == path)
                                {
                                    repos[idx].active_co = ci;
                                }
                                state.repos = repos;
                                state.active_repo = idx;
                                if idx == active {
                                    state.checked.clear();
                                    if state
                                        .selected_key
                                        .as_ref()
                                        .is_some_and(|k| removed.contains(k))
                                    {
                                        state.selected_key = None;
                                    }
                                    if state.origin_filter.is_some_and(|f| {
                                        !state.repos[idx].commands.iter().any(|c| c.origin == f)
                                    }) {
                                        state.origin_filter = None;
                                    }
                                }
                            }
                            v.reload_git_quick_commands(cx);
                            v.refresh_changes_context(w, cx);
                            v.receipt = Some(receipt);
                        }
                        Err(e) => v.error = Some(format!("命令维护失败 · {e}")),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 异步写入单条命令覆写或恢复到本区 `policy.json` 草稿并即时重新装配命令清单。
    #[allow(clippy::too_many_arguments)]
    fn update_repo_policy(
        &mut self,
        repo_rel: String,
        repo_scope: bool,
        policy_key: String,
        value: Option<Override>,
        origin_mark: Option<Option<CommandOrigin>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_key) = self.workspace_key() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let catalog = self.session.catalog.clone();
        let task = cx.background_spawn(async move {
            upsert_repo_command_policy(&db, ws_key, &repo_rel, repo_scope, &policy_key, value)?;
            if let Some(mark) = origin_mark {
                let scope_key = if repo_scope { repo_rel.as_str() } else { "" };
                db.set_command_origin(ws_key, scope_key, &policy_key, mark)?;
            }
            let sig_seq = db
                .emit_refresh_signal_with_paths(
                    ws_key,
                    &["ops", "git"],
                    Some(&repo_rel),
                    Some("desktop_repo_ops"),
                    &[],
                )
                .ok()
                .map(|s| s.seq);
            let scanned = RepoOpsState::scan(&db, &catalog, ws_key, Some(&repo_rel), None)?;
            Ok::<_, io::Error>((scanned.0, scanned.1, sig_seq))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(ws_key) {
                        return;
                    }
                    match res {
                        Ok((mut repos, active_repo, sig_seq)) => {
                            if let Some(seq) = sig_seq {
                                v.watch.note_self_signal_seq(seq, &["ops", "git"]);
                            }
                            for repo in &mut repos {
                                if let Some(order) = v.ui_state.repo_command_order.get(&repo.rel) {
                                    apply_repo_command_order(&mut repo.commands, order);
                                }
                            }
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.repos = repos;
                                ops.repo_ops.active_repo = active_repo;
                            }
                            v.refresh_changes_context(w, cx);
                            v.receipt = Some("已更新命令配置并重新装配".into());
                        }
                        Err(e) => {
                            v.error = Some(format!("保存命令配置失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 运行仓库联动命令前的核对确认框。
    fn confirm_repo_command(
        &self,
        repo_rel: String,
        cwd: PathBuf,
        cmd: RepoCommand,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cmd_text = cmd.args.join(" ");
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o_run = owner.clone();
            let repo = repo_rel.clone();
            let dir = cwd.clone();
            let c = cmd.clone();
            let fields = [
                ("目标仓库", repo_rel.clone()),
                ("工作目录", cwd.display().to_string()),
                ("命令与参数", cmd_text.clone()),
                ("配置来源", cmd.source.clone()),
            ];
            let mut card = v_flex()
                .w_full()
                .rounded(px(7.))
                .border_1()
                .border_color(cx.theme().border)
                .overflow_hidden();
            for (i, (k, v)) in fields.iter().enumerate() {
                card = card.child(
                    h_flex()
                        .px_3()
                        .py_1p5()
                        .gap_3()
                        .items_start()
                        .when(i > 0, |r| {
                            r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                        })
                        .child(
                            div()
                                .w(px(76.))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(*k),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .whitespace_normal()
                                .child(v.clone()),
                        ),
                );
            }
            dialog
                .width(px(600.))
                .title(format!("运行命令 · {} / {}", repo_rel, cmd.name))
                .description("将在本机选定检出目录内执行以下程序，可随时点击「中止」终止。")
                .child(card)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("rc-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("rc-go")
                                .small()
                                .primary()
                                .label("确认运行")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let r = repo.clone();
                                    let d = dir.clone();
                                    let cc = c.clone();
                                    let _ = o_run.update(cx, |v, cx| {
                                        v.spawn_repo_command(r, d, cc, w, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 将仓库命令启动为工作区级 PTY 会话，并同步选中至「仓库命令」右栏与「服务与终端」页。
    #[allow(clippy::too_many_arguments)]
    fn launch_repo_bg_run(
        &mut self,
        cmd_key: String,
        title: String,
        cmd_text: String,
        checkout: gitspace_domain::CheckoutIdentity,
        cwd: PathBuf,
        args: Vec<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.start_background_run(Some(title), cmd_text, checkout, cwd, Ok(args), w, cx);
        if let Some(ops) = &mut self.ops {
            ops.repo_ops.selected_key = Some(cmd_key);
            ops.repo_ops.active_bg_run = Some(id);
            ops.selected_bg_run = Some(id);
        }
        cx.notify();
    }

    /// 统一通过工作区级 `bg_runs` 启动仓库命令（支持框选复制、交互输入、多任务并行与跨视图同步）。
    fn spawn_repo_command(
        &mut self,
        repo_rel: String,
        cwd: PathBuf,
        cmd: RepoCommand,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cmd.args.is_empty() {
            return;
        }
        let cmd_text = cmd.args.join(" ");
        if let Some((existing_id, focus)) = self
            .bg_runs
            .iter()
            .find(|r| r.is_running() && !r.is_shell && r.cwd == cwd && r.display_cmd == cmd_text)
            .map(|r| (r.id, r.terminal.read(cx).focus_handle()))
        {
            if let Some(ops) = &mut self.ops {
                ops.repo_ops.selected_key = Some(cmd.key);
                ops.repo_ops.active_bg_run = Some(existing_id);
                ops.selected_bg_run = Some(existing_id);
            }
            self.receipt = Some("相同命令已在后台运行，已定位至实时终端".into());
            w.focus(&focus, cx);
            cx.notify();
            return;
        }
        let repo_info = self
            .ops
            .as_ref()
            .and_then(|o| o.repo_ops.repos.iter().find(|r| r.rel == repo_rel))
            .map(|r| {
                let is_primary = r.checkouts.first().is_some_and(|(_, p)| p == &cwd);
                (r.checkout.clone(), is_primary)
            });
        let Some((primary_co, is_primary_cwd)) = repo_info else {
            return;
        };
        let repo_short = self.repo_short_name(Path::new(&repo_rel));
        let title = format!("{repo_short} · {}", cmd.name);
        if is_primary_cwd {
            self.launch_repo_bg_run(cmd.key, title, cmd_text, primary_co, cwd, cmd.args, w, cx);
            return;
        }
        let Ok(db) = self.workspace_db() else {
            self.launch_repo_bg_run(cmd.key, title, cmd_text, primary_co, cwd, cmd.args, w, cx);
            return;
        };
        let catalog = self.session.catalog.clone();
        let ticket = self.ticket;
        let primary_resolve = primary_co.clone();
        let primary_fallback = primary_co;
        let wt_cwd = cwd.clone();
        let cmd_key = cmd.key;
        let cmd_args = cmd.args;
        let task = cx.background_spawn(async move {
            let port = LocalWorkspace::new(db, catalog);
            port.resolve_worktree(&primary_resolve, &wt_cwd)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.ticket != ticket {
                        return;
                    }
                    let co = res.unwrap_or(primary_fallback);
                    v.launch_repo_bg_run(cmd_key, title, cmd_text, co, cwd, cmd_args, w, cx);
                });
            });
        })
        .detach();
    }

    /// 渲染运维视图「仓库命令」三栏工作台（左：已登记仓，中：工作树+命令清单，右：详情与输出）。
    pub(super) fn repo_ops_body(&self, ops: &Ops, top_bar: Div, cx: &Context<Self>) -> AnyElement {
        let state = &ops.repo_ops;
        let busy = self.busy();

        // 左栏：已登记仓库列表
        let mut repo_list = v_flex()
            .id("ops-repo-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_1p5()
            .gap(px(2.));
        for (i, r) in state.repos.iter().enumerate() {
            let active = i == state.active_repo;
            let count = r.commands.iter().filter(|c| !c.disabled).count();
            let co_open = r.checkout.clone();
            repo_list = repo_list.child(
                shell::row(("ops-repo", i), active, false, cx)
                    .h(px(34.))
                    .px_2()
                    .gap_1p5()
                    .child(
                        shell::icon("folder-git-2")
                            .size(px(14.))
                            .flex_shrink_0()
                            .text_color(if active {
                                cx.theme().primary
                            } else {
                                cx.theme().muted_foreground
                            }),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .when(active, |e| e.font_weight(FontWeight::SEMIBOLD))
                                    .truncate()
                                    .child(match self.workspace_root_path() {
                                        Some(root) => {
                                            crate::preview::format_repo_key_display(root, &r.rel)
                                        }
                                        None => r.rel.clone(),
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(crate::themes::type_scale(cx).micro)
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(format!("{} 个检出", r.checkouts.len())),
                            ),
                    )
                    .child(shell::count_badge(count, cx))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(ops) = &mut v.ops {
                            ops.repo_ops.checked.clear();
                            ops.repo_ops.origin_filter = None;
                            ops.repo_ops.active_repo = i;
                            ops.repo_ops.selected_key = ops
                                .repo_ops
                                .repos
                                .get(i)
                                .and_then(|r| r.commands.first().map(|c| c.key.clone()));
                            cx.notify();
                        }
                        let _ = &co_open;
                    })),
            );
        }
        let left_pane = shell::pane(cx)
            .bg(cx.theme().sidebar.opacity(0.6))
            .child(shell::section_header(
                "已登记仓库",
                Some(state.repos.len()),
                cx,
            ))
            .child(repo_list);

        // 中栏：当前仓库检出切换 + 命令列表
        let mut center_pane = shell::pane(cx);
        if let Some(repo) = state.current_repo() {
            let repo_rel = repo.rel.clone();
            let repo_rel_set = repo_rel.clone();
            let repo_rel_add = repo_rel.clone();
            let git_co = repo.checkout.clone();
            let active_co_path = repo
                .checkouts
                .get(repo.active_co)
                .map(|(_, p)| p.clone())
                .unwrap_or_default();

            let active_co_label = repo
                .checkouts
                .get(repo.active_co)
                .map(|(l, _)| l.as_str())
                .unwrap_or_default();
            let is_linked_wt = repo.active_co > 0;
            let active_co_idx = repo.active_co;
            let tpl_co_idx = repo.checkouts.iter().enumerate().find_map(|(ci, (l, p))| {
                (ci != active_co_idx
                    && (crate::preview::git::commands::is_template_worktree_path(p)
                        || l.starts_with("模板工作树")))
                .then_some((ci, p.clone()))
            });
            let checkouts_for_menu = repo.checkouts.clone();
            let owner_for_menu = cx.weak_entity();
            let repo_rel_for_default = repo.rel.clone();
            let ws_root_for_default = self
                .session
                .profile
                .as_ref()
                .map(|p| p.workspace.root.path.clone());
            let cur_default_opt = repo.configured_default_checkout.clone();
            let cur_co_opts = repo.checkout_options.clone();
            let active_default_rule = cur_co_opts.get(active_co_idx).and_then(|o| {
                if o.is_primary {
                    Some("primary".to_owned())
                } else if o.is_template {
                    Some("template".to_owned())
                } else {
                    ws_root_for_default
                        .as_deref()
                        .and_then(|wr| o.path.strip_prefix(wr).ok())
                        .map(|p| p.display().to_string().replace('\\', "/"))
                }
            });
            let default_co_idx = ws_root_for_default
                .as_deref()
                .zip(cur_co_opts.first())
                .map(|(wr, primary)| {
                    gitspace_workspace::pick_default_checkout(
                        &primary.path,
                        Some(wr),
                        &cur_co_opts,
                        cur_default_opt.as_deref(),
                    )
                })
                .unwrap_or(0);
            let owner_for_default = owner_for_menu.clone();
            let co_bar = h_flex()
                .id("ops-co-bar")
                .flex_shrink_0()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().muted_foreground)
                        .child("目标目录"),
                )
                .child(
                    Button::new("ops-co-dropdown")
                        .xsmall()
                        .outline()
                        .icon(
                            shell::icon(if is_linked_wt {
                                "git-branch"
                            } else {
                                "folder-git-2"
                            })
                            .size(px(12.)),
                        )
                        .label(format!(
                            "{} ▾",
                            super::cicd::truncate_chars(active_co_label, 28)
                        ))
                        .tooltip(active_co_path.display().to_string())
                        .dropdown_menu(move |mut menu, _, _| {
                            for (ci, (label, path)) in checkouts_for_menu.iter().enumerate() {
                                let o = owner_for_menu.clone();
                                let is_cur = ci == active_co_idx;
                                let is_default = ci == default_co_idx && cur_default_opt.is_some();
                                let is_tpl =
                                    crate::preview::git::commands::is_template_worktree_path(path)
                                        || label.starts_with("模板工作树");
                                let req_suffix = if is_tpl {
                                    None
                                } else {
                                    super::super::work::extract_req_from_worktree(
                                        label.split(" · ").nth(1).unwrap_or(label),
                                        path,
                                    )
                                    .map(|(id, _)| id)
                                };
                                let mut display_label = if is_tpl && !label.contains("本地开发")
                                {
                                    format!("{label}（本地开发）")
                                } else if let Some(ref id) = req_suffix {
                                    if label.contains(id.as_str()) {
                                        label.clone()
                                    } else {
                                        format!("[{id}] {label}")
                                    }
                                } else {
                                    label.clone()
                                };
                                if is_default {
                                    display_label.push_str(" · 默认");
                                }
                                let item_label = if is_cur {
                                    format!("✓ {display_label}")
                                } else {
                                    display_label
                                };
                                let icon_name = if is_cur {
                                    "check"
                                } else if ci == 0 {
                                    "folder-git-2"
                                } else if is_tpl {
                                    "cpu"
                                } else {
                                    "git-branch"
                                };
                                menu = menu.item(
                                    PopupMenuItem::new(item_label)
                                        .icon(shell::icon(icon_name))
                                        .on_click(move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                if let Some(ops) = &mut v.ops
                                                    && let Some(r) = ops
                                                        .repo_ops
                                                        .repos
                                                        .get_mut(ops.repo_ops.active_repo)
                                                {
                                                    r.active_co = ci;
                                                    cx.notify();
                                                }
                                            });
                                        }),
                                );
                            }
                            if let Some(rule) = active_default_rule.clone() {
                                let o_set = owner_for_default.clone();
                                let rel_set = repo_rel_for_default.clone();
                                menu = menu.separator().item(
                                    PopupMenuItem::new("将当前目录设为默认工作目录")
                                        .icon(shell::icon("pin"))
                                        .on_click(move |_, w, cx| {
                                            let _ =
                                                o_set.update(cx, |v, cx| {
                                                    v.update_repo_policy_override(
                                                    rel_set.clone(),
                                                    "checkout.default",
                                                    Some(gitspace_domain::discovery::Override::Set(
                                                        vec![rule.clone()],
                                                    )),
                                                    w,
                                                    cx,
                                                );
                                                });
                                        }),
                                );
                            }
                            if cur_default_opt.is_some() {
                                let o_clr = owner_for_default.clone();
                                let rel_clr = repo_rel_for_default.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("恢复自动主检出")
                                        .icon(shell::icon("rotate-ccw"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o_clr.update(cx, |v, cx| {
                                                v.update_repo_policy_override(
                                                    rel_clr.clone(),
                                                    "checkout.default",
                                                    None,
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                            }
                            menu.scrollable(true).max_h(px(360.))
                        }),
                )
                .when_some(tpl_co_idx, |bar, (ci, tpl_path)| {
                    bar.child(
                        Button::new("ops-co-template-quick")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("cpu").size(px(12.)))
                            .label("模板环境")
                            .tooltip(format!(
                                "快速切换至本地开发模板工作树\n{}",
                                tpl_path.display()
                            ))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(ops) = &mut v.ops
                                    && let Some(r) =
                                        ops.repo_ops.repos.get_mut(ops.repo_ops.active_repo)
                                {
                                    r.active_co = ci;
                                    cx.notify();
                                }
                            })),
                    )
                })
                .child(shell::count_badge(repo.checkouts.len(), cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(active_co_path.display().to_string()),
                )
                .when(
                    self.ui_state.repo_command_order.contains_key(&repo_rel),
                    |bar| {
                        let r_reset = repo_rel.clone();
                        bar.child(
                            Button::new("ops-reset-cmd-order")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("rotate-ccw").size(px(12.)))
                                .label("恢复默认排序")
                                .tooltip("清除本仓自定义命令顺序，恢复默认分类排序")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.reset_repo_command_order(&r_reset, w, cx);
                                })),
                        )
                    },
                );

            let linked_req = super::super::work::extract_req_from_worktree(
                active_co_label
                    .split(" · ")
                    .nth(1)
                    .unwrap_or(active_co_label),
                &active_co_path,
            );
            let wt_path_for_git = active_co_path.clone();
            let primary_co_for_git = git_co.clone();
            let sub_bar = h_flex()
                .flex_shrink_0()
                .px_3()
                .h(px(36.))
                .gap_1p5()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(repo_rel.clone()),
                )
                .when_some(linked_req, |bar, (req_id, _)| {
                    let r_jump = repo_rel.clone();
                    bar.child(
                        Button::new("ops-linked-req")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("link").size(px(12.)))
                            .label(format!("需求 {req_id}"))
                            .tooltip("跳转到该工作树对应的需求详情")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.jump_to_work(
                                    WorkJump {
                                        req_id: Some(req_id.clone()),
                                        repo: Some(r_jump.clone()),
                                        kind: WorkJumpKind::View,
                                    },
                                    w,
                                    cx,
                                );
                            })),
                    )
                })
                .child(self.open_menu_button(
                    "ops-repo-open-ext",
                    active_co_path.clone(),
                    repo_rel.clone(),
                    None,
                    true,
                    cx,
                ))
                .child(
                    Button::new("ops-open-git")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("git-branch").size(px(12.)))
                        .label(if is_linked_wt {
                            "Git 工作树"
                        } else {
                            "在 Git 中查看"
                        })
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if is_linked_wt {
                                let Ok(db) = v.workspace_db() else { return };
                                let catalog = v.session.catalog.clone();
                                let primary = primary_co_for_git.clone();
                                let fallback = primary_co_for_git.clone();
                                let wt = wt_path_for_git.clone();
                                let task = cx.background_spawn(async move {
                                    let port = LocalWorkspace::new(db, catalog);
                                    port.resolve_worktree(&primary, &wt)
                                });
                                cx.spawn_in(w, async move |owner, cx| {
                                    let res = task.await;
                                    let _ = cx.update(|w, cx| {
                                        let _ = owner.update(cx, |v, cx| match res {
                                            Ok(co) => {
                                                let q = v.query_for_checkout(co);
                                                v.open_git(q, w, cx);
                                            }
                                            Err(_) => {
                                                let q = v.query_for_checkout(fallback);
                                                v.open_git(q, w, cx);
                                            }
                                        });
                                    });
                                })
                                .detach();
                            } else {
                                let q = v.query_for_checkout(git_co.clone());
                                v.open_git(q, w, cx);
                            }
                        })),
                )
                .child(
                    Button::new("ops-goto-cicd")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("rocket").size(px(12.)))
                        .label("去 CI/CD")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.open_ops_with_mode(Mode::Pipelines, w, cx);
                        })),
                )
                .child(
                    Button::new("ops-repo-settings")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("settings").size(px(12.)))
                        .label("策略配置")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.open_settings_section_scoped(
                                SettingsSection::Automation,
                                Some(repo_rel_set.clone()),
                                w,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("ops-add-cmd")
                        .xsmall()
                        .primary()
                        .icon(shell::icon("plus").size(px(12.)))
                        .label("新增命令")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.open_repo_cmd_dialog(repo_rel_add.clone(), None, w, cx);
                        })),
                );

            let mut origin_counts: std::collections::BTreeMap<CommandOrigin, usize> =
                std::collections::BTreeMap::new();
            let mut ai_targets = Vec::new();
            for cmd in &repo.commands {
                *origin_counts.entry(cmd.origin).or_insert(0) += 1;
                if cmd.origin == CommandOrigin::Ai
                    && cmd.temporary
                    && cmd.repo_override
                    && !cmd.ws_override
                    && !cmd.has_auto_default
                {
                    ai_targets.push(cmd.clone());
                }
            }
            let cur_filter = state
                .origin_filter
                .filter(|o| origin_counts.contains_key(o));
            let selected_cmds: Vec<_> = repo
                .commands
                .iter()
                .filter(|c| c.repo_override && state.checked.contains(&c.key))
                .cloned()
                .collect();
            let eligible: BTreeSet<_> = repo
                .commands
                .iter()
                .filter(|c| {
                    c.repo_override
                        && cur_filter.is_none_or(|f| c.origin == f)
                        && !(cur_filter.is_none()
                            && state.group_by_origin
                            && state.collapsed_origins.contains(&c.origin))
                })
                .map(|c| c.key.clone())
                .collect();
            let selected_count = selected_cmds.len();
            let checked_items = std::rc::Rc::new(selected_cmds.clone());
            let all_checked = !eligible.is_empty() && eligible.is_subset(&state.checked);
            let bulk_bar = {
                let r_del = repo_rel.clone();
                let r_tmp = repo_rel.clone();
                let r_keep = repo_rel.clone();
                let tmp_items = selected_cmds.clone();
                let keep_items = selected_cmds.clone();
                let del_items = selected_cmds.clone();
                h_flex()
                    .id("ops-bulk-actions")
                    .min_h(px(30.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .overflow_x_scroll()
                    .child(
                        Button::new("ops-select-visible")
                            .xsmall()
                            .ghost()
                            .disabled(eligible.is_empty())
                            .label(if all_checked {
                                "取消全选"
                            } else {
                                "全选当前列表"
                            })
                            .tooltip("只选择当前可见的单仓配置，跳过自动识别和工作区共享命令")
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(ops) = &mut v.ops {
                                    if all_checked {
                                        ops.repo_ops.checked.clear()
                                    } else {
                                        ops.repo_ops.checked = eligible.clone()
                                    }
                                    cx.notify();
                                }
                            })),
                    )
                    .child(div().text_xs().child(format!("已选 {selected_count}")))
                    .child(
                        Button::new("ops-mark-tmp")
                            .xsmall()
                            .ghost()
                            .label("标为临时")
                            .disabled(selected_count == 0)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.apply_selected_commands(
                                    r_tmp.clone(),
                                    tmp_items.clone(),
                                    CommandEdit::Lifetime(true),
                                    w,
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new("ops-keep")
                            .xsmall()
                            .ghost()
                            .label("转为长期")
                            .disabled(selected_count == 0)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.apply_selected_commands(
                                    r_keep.clone(),
                                    keep_items.clone(),
                                    CommandEdit::Lifetime(false),
                                    w,
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new("ops-remove-selected")
                            .xsmall()
                            .danger()
                            .label("删除选中")
                            .disabled(selected_count == 0)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.confirm_remove_commands(r_del.clone(), del_items.clone(), w, cx)
                            })),
                    )
                    .child(
                        Button::new("ops-unselect")
                            .xsmall()
                            .ghost()
                            .label("取消选择")
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(ops) = &mut v.ops {
                                    ops.repo_ops.checked.clear();
                                    cx.notify();
                                }
                            })),
                    )
            };
            let group_by_origin = state.group_by_origin;
            let total_all = repo.commands.len();
            let mut filter_pills = h_flex()
                .id("ops-origin-filters")
                .flex_1()
                .min_w_0()
                .gap_1()
                .items_center()
                .overflow_x_scroll()
                .child(
                    Button::new("ops-orig-all")
                        .xsmall()
                        .when(cur_filter.is_none(), |b| b.outline())
                        .when(cur_filter.is_some(), |b| b.ghost())
                        .label(format!("全部 {total_all}"))
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.checked.clear();
                                ops.repo_ops.origin_filter = None;
                                cx.notify();
                            }
                        })),
                );
            for origin in CommandOrigin::ALL {
                let cnt = origin_counts.get(&origin).copied().unwrap_or(0);
                if cnt == 0 {
                    continue;
                }
                let active = cur_filter == Some(origin);
                let (icon_name, _) = origin_style(origin);
                filter_pills = filter_pills.child(
                    Button::new(SharedString::from(format!("ops-orig-{:?}", origin)))
                        .xsmall()
                        .when(active, |b| b.outline())
                        .when(!active, |b| b.ghost())
                        .icon(shell::icon(icon_name).size(px(11.)))
                        .label(format!("{} {cnt}", origin.label()))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.checked.clear();
                                ops.repo_ops.origin_filter =
                                    if ops.repo_ops.origin_filter == Some(origin) {
                                        None
                                    } else {
                                        Some(origin)
                                    };
                                cx.notify();
                            }
                        })),
                );
            }
            let view_toggle = {
                let owner = cx.weak_entity();
                shell::segmented_bar(
                    "ops-view-seg",
                    &["按来源分类", "快捷排序"],
                    usize::from(!group_by_origin),
                    move |ix, _, cx| {
                        let grouped = ix == 0;
                        let _ = owner.update(cx, |v, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.group_by_origin = grouped;
                                ops.repo_ops.checked.clear();
                                if !grouped {
                                    ops.repo_ops.origin_filter = None;
                                }
                                cx.notify();
                            }
                        });
                    },
                )
            };
            let filter_bar = h_flex()
                .flex_shrink_0()
                .h(px(30.))
                .px_2p5()
                .gap_1p5()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6))
                .bg(cx.theme().muted.opacity(0.14))
                .child(filter_pills)
                .when(!ai_targets.is_empty(), |bar| {
                    let r_clean = repo_rel.clone();
                    let t_clean = ai_targets.clone();
                    bar.child(
                        Button::new("ops-clean-ai")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(11.)))
                            .label(format!("清理 AI 临时 ({})", t_clean.len()))
                            .tooltip("只清理本仓 AI 新增的独立临时命令，保留长期命令和共享配置")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.confirm_remove_commands(r_clean.clone(), t_clean.clone(), w, cx);
                            })),
                    )
                })
                .child(view_toggle);

            let mut cmd_list = v_flex()
                .id("ops-cmd-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_2()
                .gap_1p5();
            if repo.commands.is_empty() {
                let extra = (!repo.detected.is_empty())
                    .then(|| format!("已识别：{}", repo.detected.join("、")));
                cmd_list = cmd_list.child(
                    v_flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .child(shell::empty(
                            "terminal",
                            "暂无可用命令",
                            "点击右上角「新增命令」自定义，或前往「策略配置」导入模板。",
                            cx,
                        ))
                        .when_some(extra, |col, txt| {
                            col.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(txt),
                            )
                        }),
                );
            } else {
                let has_custom_order = self.ui_state.repo_command_order.contains_key(&repo_rel);
                let mut quick_slots: std::collections::BTreeMap<String, usize> =
                    std::collections::BTreeMap::new();
                let mut enabled_seen = 0usize;
                for cmd in &repo.commands {
                    if cmd.show_in_shortcuts && !cmd.hidden && !cmd.disabled && !cmd.args.is_empty()
                    {
                        if enabled_seen < 4 {
                            quick_slots.insert(cmd.key.clone(), enabled_seen + 1);
                        }
                        enabled_seen += 1;
                    }
                }
                let total_cmds = repo.commands.len();
                let has_any_repo_ov = repo.commands.iter().any(|cmd| cmd.repo_override);
                let render_cmd_card = |ci: usize, cmd: &RepoCommand| -> AnyElement {
                    let selected = state.selected_key.as_deref() == Some(cmd.key.as_str());
                    let manual_blocked = ops.manual && !cmd.allowed_under_manual();
                    let cmd_str = cmd.args.join(" ");
                    let cmd_running_id = self
                        .bg_runs
                        .iter()
                        .find(|r| {
                            r.is_running()
                                && !r.is_shell
                                && r.cwd == active_co_path
                                && r.display_cmd == cmd_str
                        })
                        .map(|r| r.id);
                    let cmd_any_bg_id = cmd_running_id.or_else(|| {
                        self.bg_runs
                            .iter()
                            .rev()
                            .find(|r| {
                                !r.is_shell && r.cwd == active_co_path && r.display_cmd == cmd_str
                            })
                            .map(|r| r.id)
                    });
                    let can_run = !busy && !cmd.disabled && !manual_blocked && !cmd.args.is_empty();
                    let quick_slot = quick_slots.get(&cmd.key).copied();
                    let sel_key = cmd.key.clone();
                    let c_run = cmd.clone();
                    let r_run = repo_rel.clone();
                    let d_run = active_co_path.clone();
                    let c_edit = cmd.clone();
                    let r_edit = repo_rel.clone();
                    let k_toggle = cmd.key.clone();
                    let r_toggle = repo_rel.clone();
                    let is_disabled = cmd.disabled;
                    let checked = state.checked.contains(&cmd.key);
                    let check_key = cmd.key.clone();
                    let owner_check = cx.weak_entity();
                    let remove_label = if !cmd.repo_override && cmd.ws_override {
                        "删除共享配置"
                    } else if cmd.has_auto_default || cmd.ws_override {
                        "移除覆写"
                    } else {
                        "删除命令"
                    };
                    let ctx_label = if checked && selected_count > 1 {
                        format!("删除选中（{selected_count}）")
                    } else {
                        remove_label.to_owned()
                    };
                    let ctx_items = if checked && selected_count > 1 {
                        checked_items.clone()
                    } else {
                        std::rc::Rc::new(vec![cmd.clone()])
                    };
                    let toggle_cmd = cmd.clone();
                    let has_override = cmd.repo_override;
                    let is_repo_ov = cmd.repo_override;
                    let has_any_ov = cmd.repo_override || cmd.ws_override;
                    let drag_payload = DragRepoCommand {
                        repo_rel: repo_rel.clone(),
                        key: cmd.key.clone(),
                        name: cmd.name.clone(),
                        kind_label: cmd.kind_label(),
                    };
                    let drop_repo = repo_rel.clone();
                    let drop_key = cmd.key.clone();
                    let ctx_repo = repo_rel.clone();
                    let ctx_key = cmd.key.clone();
                    let owner_ctx = cx.weak_entity();
                    let dot_color = cx.theme().muted_foreground.opacity(0.55);
                    let grip = v_flex()
                        .id(SharedString::from(format!("ops-grip-{ci}")))
                        .flex_shrink_0()
                        .gap(px(3.))
                        .px(px(2.))
                        .py(px(3.))
                        .cursor_grab()
                        .tooltip(|w, cx| {
                            Tooltip::new("拖动调整排序（前 4 条启用命令会优先显示在快捷命令栏）")
                                .build(w, cx)
                        })
                        .children((0..3).map(|_| {
                            h_flex()
                                .gap(px(3.))
                                .child(div().size(px(2.5)).rounded_full().bg(dot_color))
                                .child(div().size(px(2.5)).rounded_full().bg(dot_color))
                        }));
                    let (orig_icon, orig_tone) = origin_style(cmd.origin);
                    let src_tone = if cmd.disabled {
                        shell::Tone::Danger
                    } else {
                        orig_tone
                    };
                    let src_badge = if cmd.origin == CommandOrigin::Ai && !cmd.disabled {
                        h_flex()
                            .flex_shrink_0()
                            .h(px(19.))
                            .px(px(6.))
                            .gap(px(3.))
                            .items_center()
                            .rounded(px(5.))
                            .bg(cx.theme().warning.opacity(0.14))
                            .text_color(cx.theme().warning)
                            .text_size(crate::themes::type_scale(cx).caption)
                            .font_weight(FontWeight::MEDIUM)
                            .child(shell::icon(orig_icon).size(px(11.)))
                            .child(cmd.source.clone())
                            .into_any_element()
                    } else {
                        shell::badge(cmd.source.clone(), src_tone, cx).into_any_element()
                    };

                    h_flex()
                        .id(SharedString::from(format!("ops-rcmd-{ci}")))
                        .w_full()
                        .px_3()
                        .py_2()
                        .gap_2p5()
                        .items_center()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(if selected {
                            cx.theme().primary.opacity(0.45)
                        } else {
                            cx.theme().border
                        })
                        .bg(if selected {
                            cx.theme().list_active
                        } else {
                            cx.theme().background
                        })
                        .when(!selected, |e| e.hover(|s| s.bg(cx.theme().list_hover)))
                        .cursor_pointer()
                        .on_drag(drag_payload, |drag, _, _, cx| {
                            cx.stop_propagation();
                            cx.new(|_| DragRepoCommandPreview {
                                name: drag.name.clone(),
                                kind_label: drag.kind_label,
                            })
                        })
                        .drag_over::<DragRepoCommand>(|style, _, _, cx| {
                            style
                                .border_t_2()
                                .border_color(cx.theme().primary)
                                .bg(cx.theme().primary.opacity(0.06))
                        })
                        .on_drop(cx.listener(move |v, drag: &DragRepoCommand, w, cx| {
                            if drag.repo_rel == drop_repo {
                                v.reorder_repo_command(&drag.repo_rel, &drag.key, &drop_key, w, cx);
                            }
                        }))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.selected_key = Some(sel_key.clone());
                                if let Some(rid) = cmd_any_bg_id {
                                    ops.repo_ops.active_bg_run = Some(rid);
                                    ops.selected_bg_run = Some(rid);
                                }
                                cx.notify();
                            }
                        }))
                        .context_menu(move |mut menu, _, _| {
                            let o_top = owner_ctx.clone();
                            let o_up = owner_ctx.clone();
                            let o_down = owner_ctx.clone();
                            let o_reset = owner_ctx.clone();
                            let r_top = ctx_repo.clone();
                            let k_top = ctx_key.clone();
                            let r_up = ctx_repo.clone();
                            let k_up = ctx_key.clone();
                            let r_down = ctx_repo.clone();
                            let k_down = ctx_key.clone();
                            let r_reset = ctx_repo.clone();
                            menu = menu
                                .item(
                                    PopupMenuItem::new("置顶（显示到快捷命令第一位）")
                                        .icon(shell::icon("pin"))
                                        .disabled(ci == 0)
                                        .on_click(move |_, w, cx| {
                                            let _ = o_top.update(cx, |v, cx| {
                                                v.move_repo_command(
                                                    &r_top,
                                                    &k_top,
                                                    isize::MIN,
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new("上移")
                                        .icon(shell::icon("arrow-up"))
                                        .disabled(ci == 0)
                                        .on_click(move |_, w, cx| {
                                            let _ = o_up.update(cx, |v, cx| {
                                                v.move_repo_command(&r_up, &k_up, -1, w, cx);
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new("下移")
                                        .icon(shell::icon("arrow-down"))
                                        .disabled(ci + 1 >= total_cmds)
                                        .on_click(move |_, w, cx| {
                                            let _ = o_down.update(cx, |v, cx| {
                                                v.move_repo_command(&r_down, &k_down, 1, w, cx);
                                            });
                                        }),
                                );
                            if has_any_ov {
                                let o_del = owner_ctx.clone();
                                let r_del = ctx_repo.clone();
                                let items = ctx_items.clone();
                                menu = menu.separator().item(
                                    PopupMenuItem::new(ctx_label.clone())
                                        .icon(shell::icon("trash"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o_del.update(cx, |v, cx| {
                                                v.confirm_remove_commands(r_del.clone(), items.to_vec(), w, cx);
                                            });
                                        }),
                                );
                                let o_m = owner_ctx.clone();
                                let o_a = owner_ctx.clone();
                                let o_c = owner_ctx.clone();
                                let r_m = ctx_repo.clone();
                                let k_m = ctx_key.clone();
                                let r_a = ctx_repo.clone();
                                let k_a = ctx_key.clone();
                                let r_c = ctx_repo.clone();
                                let k_c = ctx_key.clone();
                                menu = menu
                                    .separator()
                                    .item(
                                        PopupMenuItem::new("归类为「手动维护」")
                                            .icon(shell::icon("user"))
                                            .on_click(move |_, w, cx| {
                                                let _ = o_m.update(cx, |v, cx| {
                                                    v.set_repo_command_origin(
                                                        r_m.clone(),
                                                        is_repo_ov,
                                                        k_m.clone(),
                                                        Some(CommandOrigin::Manual),
                                                        w,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new("归类为「AI 新增」")
                                            .icon(shell::icon("bot"))
                                            .on_click(move |_, w, cx| {
                                                let _ = o_a.update(cx, |v, cx| {
                                                    v.set_repo_command_origin(
                                                        r_a.clone(),
                                                        is_repo_ov,
                                                        k_a.clone(),
                                                        Some(CommandOrigin::Ai),
                                                        w,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new("恢复默认来源归类")
                                            .icon(shell::icon("rotate-ccw"))
                                            .on_click(move |_, w, cx| {
                                                let _ = o_c.update(cx, |v, cx| {
                                                    v.set_repo_command_origin(
                                                        r_c.clone(),
                                                        is_repo_ov,
                                                        k_c.clone(),
                                                        None,
                                                        w,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    );
                            }
                            if has_custom_order {
                                menu = menu.separator().item(
                                    PopupMenuItem::new("恢复默认排序")
                                        .icon(shell::icon("rotate-ccw"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o_reset.update(cx, |v, cx| {
                                                v.reset_repo_command_order(&r_reset, w, cx);
                                            });
                                        }),
                                );
                            }
                            menu
                        })
                        .child(grip)
                        .when(has_any_repo_ov, |row| {
                            row.child(
                                h_flex()
                                    .w(px(16.))
                                    .flex_shrink_0()
                                    .justify_center()
                                    .items_center()
                                    .when(is_repo_ov, |slot| {
                                        slot.child(
                                            Checkbox::new(("ops-check", ci))
                                                .checked(checked)
                                                .on_click(move |value, _, cx| {
                                                    cx.stop_propagation();
                                                    let _ = owner_check.update(cx, |v, cx| {
                                                        if let Some(ops) = &mut v.ops {
                                                            if *value {
                                                                ops.repo_ops
                                                                    .checked
                                                                    .insert(check_key.clone());
                                                            } else {
                                                                ops.repo_ops
                                                                    .checked
                                                                    .remove(&check_key);
                                                            }
                                                            cx.notify();
                                                        }
                                                    });
                                                }),
                                        )
                                    }),
                            )
                        })
                        .child(
                            shell::badge(cmd.kind_label(), repo_cmd_kind_tone(cmd), cx)
                                .min_w(px(42.)),
                        )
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
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .when(is_disabled, |d| {
                                                    d.text_color(cx.theme().muted_foreground)
                                                })
                                                .child(cmd.name.clone()),
                                        )
                                        .when_some(quick_slot, |row, slot| {
                                            row.child(shell::badge(
                                                format!("快捷 #{slot}"),
                                                shell::Tone::Primary,
                                                cx,
                                            ))
                                        })
                                        .child(src_badge)
                                        .when(cmd.temporary, |row| {
                                            row.child(shell::badge("临时", shell::Tone::Warning, cx))
                                        })
                                        .when(!cmd.temporary && cmd.origin == CommandOrigin::Ai, |row| {
                                            row.child(shell::badge("长期", shell::Tone::Neutral, cx))
                                        }),
                                )
                                .child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .truncate()
                                        .child(if cmd.args.is_empty() {
                                            "（已清空或禁用）".into()
                                        } else {
                                            cmd.args.join(" ")
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1()
                                .child(
                                    Button::new(SharedString::from(format!("ops-edit-{ci}")))
                                        .xsmall()
                                        .ghost()
                                        .label("编辑")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            cx.stop_propagation();
                                            v.open_repo_cmd_dialog(
                                                r_edit.clone(),
                                                Some(c_edit.clone()),
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("ops-dis-{ci}")))
                                        .xsmall()
                                        .ghost()
                                        .label(if has_override {
                                            remove_label
                                        } else if is_disabled {
                                            "已禁用"
                                        } else {
                                            "禁用"
                                        })
                                        .disabled(!has_override && is_disabled)
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            cx.stop_propagation();
                                            if has_override {
                                                v.confirm_remove_commands(
                                                    r_toggle.clone(), vec![toggle_cmd.clone()], w, cx,
                                                );
                                            } else {
                                                v.update_repo_policy(
                                                    r_toggle.clone(), true, k_toggle.clone(),
                                                    Some(Override::Disable), None, w, cx,
                                                );
                                            }
                                        })),
                                )
                                .child(if let Some(rid) = cmd_running_id {
                                    let sel_k = cmd.key.clone();
                                    Button::new(SharedString::from(format!("ops-run-{ci}")))
                                        .xsmall()
                                        .outline()
                                        .icon(shell::icon("terminal").size(px(12.)))
                                        .label("运行中")
                                        .tooltip("点击在右侧查看该运行中终端，也可前往「服务与终端」管理")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            cx.stop_propagation();
                                            if let Some(ops) = &mut v.ops {
                                                ops.repo_ops.selected_key = Some(sel_k.clone());
                                                ops.repo_ops.active_bg_run = Some(rid);
                                                ops.selected_bg_run = Some(rid);
                                            }
                                            if let Some(run) = v.bg_run_by_id(rid) {
                                                let fh = run.terminal.read(cx).focus_handle();
                                                w.focus(&fh, cx);
                                            }
                                            cx.notify();
                                        }))
                                } else {
                                    Button::new(SharedString::from(format!("ops-run-{ci}")))
                                        .xsmall()
                                        .primary()
                                        .icon(shell::icon("play").size(px(12.)))
                                        .label("运行")
                                        .disabled(!can_run)
                                        .tooltip(if manual_blocked {
                                            "人工验收保护中，仅允许运行构建（compile）"
                                        } else if cmd.disabled {
                                            "该命令已被禁用"
                                        } else {
                                            "在选定目录内核对并启动内置 PTY 终端"
                                        })
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            cx.stop_propagation();
                                            v.confirm_repo_command(
                                                r_run.clone(),
                                                d_run.clone(),
                                                c_run.clone(),
                                                w,
                                                cx,
                                            );
                                        }))
                                }),
                        )
                        .into_any_element()
                };

                if cur_filter.is_none() && group_by_origin {
                    for origin in CommandOrigin::ALL {
                        let members: Vec<(usize, &RepoCommand)> = repo
                            .commands
                            .iter()
                            .enumerate()
                            .filter(|(_, c)| c.origin == origin)
                            .collect();
                        if members.is_empty() {
                            continue;
                        }
                        let collapsed = state.collapsed_origins.contains(&origin);
                        let (icon_name, _) = origin_style(origin);
                        let header = h_flex()
                            .id(SharedString::from(format!("ops-grp-{:?}", origin)))
                            .w_full()
                            .h(px(26.))
                            .px_2()
                            .mt_1()
                            .gap_1p5()
                            .items_center()
                            .rounded(px(5.))
                            .bg(if origin == CommandOrigin::Ai {
                                cx.theme().warning.opacity(0.08)
                            } else {
                                cx.theme().muted.opacity(0.32)
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(ops) = &mut v.ops {
                                    ops.repo_ops.checked.clear();
                                    if !ops.repo_ops.collapsed_origins.remove(&origin) {
                                        ops.repo_ops.collapsed_origins.insert(origin);
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(
                                shell::icon(if collapsed {
                                    "chevron-right"
                                } else {
                                    "chevron-down"
                                })
                                .size(px(12.))
                                .text_color(cx.theme().muted_foreground),
                            )
                            .child(shell::icon(icon_name).size(px(12.)).text_color(
                                if origin == CommandOrigin::Ai {
                                    cx.theme().warning
                                } else {
                                    cx.theme().muted_foreground
                                },
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground.opacity(0.9))
                                    .child(origin.label()),
                            )
                            .child(shell::count_badge(members.len(), cx))
                            .child(div().flex_1())
                            .when(
                                origin == CommandOrigin::Ai && !ai_targets.is_empty(),
                                |row| {
                                    let r_clean = repo_rel.clone();
                                    let t_clean = ai_targets.clone();
                                    row.child(
                                        Button::new("ops-grp-clean-ai")
                                            .xsmall()
                                            .ghost()
                                            .label("清理 AI 临时")
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                cx.stop_propagation();
                                                v.confirm_remove_commands(
                                                    r_clean.clone(),
                                                    t_clean.clone(),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    )
                                },
                            );
                        cmd_list = cmd_list.child(header);
                        if !collapsed {
                            for (ci, cmd) in members {
                                cmd_list = cmd_list.child(render_cmd_card(ci, cmd));
                            }
                        }
                    }
                } else {
                    if !group_by_origin && cur_filter.is_none() {
                        cmd_list = cmd_list.child(
                            h_flex()
                                .w_full()
                                .px_1()
                                .pb_1()
                                .gap_1p5()
                                .items_center()
                                .text_size(crate::themes::type_scale(cx).caption)
                                .text_color(cx.theme().muted_foreground)
                                .child(shell::icon("info").size(px(12.)))
                                .child(
                                    "拖动命令可调整排序，前 4 条启用命令将优先显示在 Git 快捷命令栏",
                                ),
                        );
                    }
                    for (ci, cmd) in repo.commands.iter().enumerate() {
                        if let Some(f) = cur_filter
                            && cmd.origin != f
                        {
                            continue;
                        }
                        cmd_list = cmd_list.child(render_cmd_card(ci, cmd));
                    }
                }
            }
            center_pane = center_pane
                .child(sub_bar)
                .child(co_bar)
                .child(filter_bar)
                .when(selected_count > 0, |pane| pane.child(bulk_bar))
                .child(cmd_list);
        } else {
            center_pane = center_pane.child(shell::empty(
                "folder-git-2",
                "当前工作区无已登记仓库",
                "请先登记仓库后再运行或配置运维命令。",
                cx,
            ));
        }

        // 右栏：复用工作区级原生 PTY 终端（支持框选复制、交互输入、多任务并行与「服务与终端」互通）
        let current_repo = state.current_repo();
        let active_run = state
            .active_bg_run
            .and_then(|id| self.bg_run_by_id(id))
            .or_else(|| {
                let repo = current_repo?;
                let active_path = repo.checkouts.get(repo.active_co).map(|(_, p)| p);
                if let Some(p) = active_path
                    && let Some(hit) = self
                        .bg_runs
                        .iter()
                        .rev()
                        .find(|r| !r.is_shell && &r.cwd == p)
                {
                    return Some(hit);
                }
                self.bg_runs
                    .iter()
                    .rev()
                    .find(|r| !r.is_shell && r.checkout.repo.common == repo.checkout.repo.common)
            });

        let right_pane: Div = if let Some(run) = active_run {
            let rid = run.id;
            let is_run = run.is_running();
            let is_cancel = run.is_cancelled(cx);
            let exit_code = run.exit_code(cx);
            let ms = run.elapsed_ms(cx);
            let term = run.terminal.clone();
            let copy_term = term.clone();
            let scroll_term = term.clone();
            let ext_cwd = run.cwd.clone();
            let cwd_full = run.cwd.display().to_string();
            let cwd_short = self
                .workspace_root_path()
                .and_then(|root| run.cwd.strip_prefix(root).ok())
                .map(|rel| {
                    let s = rel.display().to_string();
                    if s.is_empty() { ".".to_owned() } else { s }
                })
                .unwrap_or_else(|| cwd_full.clone());
            let badge_txt = if is_run {
                format!(
                    "运行中 · {}",
                    crate::preview::bg_jobs::format_bg_elapsed(ms)
                )
            } else if is_cancel {
                "已中止".into()
            } else {
                match exit_code {
                    Some(0) => format!(
                        "退出 0 · {}",
                        crate::preview::bg_jobs::format_bg_elapsed(ms)
                    ),
                    Some(c) => format!("退出 {c}"),
                    None => "已结束".into(),
                }
            };
            let badge_tone = if is_run {
                shell::Tone::Primary
            } else if is_cancel {
                shell::Tone::Warning
            } else if exit_code == Some(0) {
                shell::Tone::Success
            } else if exit_code.is_some() {
                shell::Tone::Danger
            } else {
                shell::Tone::Neutral
            };
            let cwd_copy = cwd_full.clone();
            let cwd_tip = cwd_full.clone();
            let cmd_label = (!run.is_shell && !run.display_cmd.trim().is_empty())
                .then(|| run.display_cmd.clone());

            shell::pane(cx)
                .child(
                    shell::toolbar(cx)
                        .px_3()
                        .gap_1p5()
                        .child(shell::icon("terminal").size(px(14.)))
                        .child(shell::title(run.title.clone()))
                        .child(shell::badge(badge_txt, badge_tone, cx))
                        .when(is_run, |b| b.child(Spinner::new().xsmall()))
                        .child(div().flex_1())
                        .child(
                            Button::new("ops-rcmd-to-svc")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("terminal").size(px(12.)))
                                .label("服务与终端")
                                .tooltip("在「服务与终端」页全屏查看与管理全部后台会话")
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(ops) = &mut v.ops {
                                        ops.selected_bg_run = Some(rid);
                                        ops.mode = Mode::Services;
                                        cx.notify();
                                    }
                                })),
                        )
                        .when(is_run, |b| {
                            b.child(
                                Button::new("ops-rcmd-stop")
                                    .xsmall()
                                    .outline()
                                    .icon(shell::icon("x").size(px(11.)))
                                    .label("中止")
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.stop_background_run(rid, cx);
                                    })),
                            )
                        })
                        .child(
                            shell::tool("ops-rcmd-restart", "rotate-ccw", "重启此会话")
                                .xsmall()
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.restart_background_run(rid, w, cx);
                                })),
                        )
                        .child(
                            shell::tool("ops-rcmd-latest", "arrow-down", "滚动到终端最新输出")
                                .xsmall()
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    scroll_term.update(cx, |t, cx| t.scroll_to_bottom(cx));
                                })),
                        )
                        .child(
                            shell::tool(
                                "ops-rcmd-nowrap",
                                if self.ui_state.terminal_nowrap {
                                    "move-horizontal"
                                } else {
                                    "text-wrap"
                                },
                                if self.ui_state.terminal_nowrap {
                                    "当前不换行（点击切换自动换行）"
                                } else {
                                    "切换终端不换行水平滚动（触控板左右滑或 Shift+滚轮）"
                                },
                            )
                            .xsmall()
                            .when(self.ui_state.terminal_nowrap, Button::primary)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.toggle_terminal_nowrap(cx);
                            })),
                        )
                        .child(
                            shell::tool(
                                "ops-rcmd-copy",
                                "copy",
                                "复制选中内容（未选中时复制当前终端屏幕）",
                            )
                            .xsmall()
                            .on_click(cx.listener(
                                move |v, _, _, cx| {
                                    let text = copy_term.read(cx).copy_selection_or_screen();
                                    if !text.is_empty() {
                                        v.copy_with_receipt(text, "已复制终端内容", cx);
                                    }
                                },
                            )),
                        )
                        .child(
                            shell::tool(
                                "ops-rcmd-term",
                                "square-terminal",
                                "在当前仓库默认终端打开此目录",
                            )
                            .xsmall()
                            .on_click(cx.listener(
                                move |v, _, _, cx| {
                                    let rel = v.repo_rel_for_dir(&ext_cwd);
                                    v.open_path_in_external(
                                        ext_cwd.clone(),
                                        &rel,
                                        None,
                                        None,
                                        true,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            shell::tool("ops-rcmd-clear", "trash", "清空终端画面与回滚缓冲")
                                .xsmall()
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.clear_bg_run_lines(rid, cx);
                                })),
                        ),
                )
                .child(
                    h_flex()
                        .h(px(24.))
                        .flex_shrink_0()
                        .px_3()
                        .gap_2()
                        .items_center()
                        .border_b_1()
                        .border_color(cx.theme().border.opacity(0.5))
                        .bg(cx.theme().muted.opacity(0.16))
                        .child(
                            h_flex()
                                .id("ops-rcmd-cwd")
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .items_center()
                                .cursor_pointer()
                                .text_size(crate::themes::type_scale(cx).caption)
                                .text_color(cx.theme().muted_foreground)
                                .hover(|s| s.text_color(cx.theme().foreground))
                                .tooltip(move |w, cx| {
                                    Tooltip::new(format!("{cwd_tip}\n点击复制完整路径"))
                                        .build(w, cx)
                                })
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.copy_with_receipt(cwd_copy.clone(), "已复制终端工作目录", cx);
                                }))
                                .child(shell::icon("folder-open").size(px(11.)).flex_shrink_0())
                                .child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .truncate()
                                        .child(cwd_short),
                                ),
                        )
                        .when_some(cmd_label, |row, cmd_txt| {
                            let tip = cmd_txt.clone();
                            row.child(
                                div()
                                    .id("ops-rcmd-cmd")
                                    .flex_shrink_0()
                                    .max_w(px(300.))
                                    .h(px(17.))
                                    .px_1p5()
                                    .rounded(px(4.))
                                    .bg(cx.theme().muted.opacity(0.75))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .line_height(px(17.))
                                    .text_color(cx.theme().foreground.opacity(0.82))
                                    .truncate()
                                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                    .child(format!("$ {cmd_txt}")),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .child(term),
                )
        } else {
            shell::pane(cx)
                .child(shell::toolbar(cx).px_3().child(shell::title("执行输出")))
                .child(shell::empty(
                    "terminal",
                    "等待执行",
                    "点击任意命令的「运行」即在内置 PTY 终端中启动，支持框选复制、交互输入并自动同步至「服务与终端」。",
                    cx,
                ))
        };

        let group = h_resizable("ops-repo-columns")
            .with_state(&state.panes)
            .child(
                resizable_panel()
                    .size(px(220.))
                    .flex_grow_0()
                    .size_range(px(176.)..px(320.))
                    .child(left_pane),
            )
            .child(
                resizable_panel()
                    .size_range(px(340.)..Pixels::MAX)
                    .child(center_pane),
            )
            .child(
                resizable_panel()
                    .size(px(360.))
                    .flex_grow_0()
                    .size_range(px(260.)..px(600.))
                    .child(right_pane),
            );

        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(top_bar)
            .child(div().flex_1().min_h_0().w_full().child(group))
            .into_any_element()
    }
}
