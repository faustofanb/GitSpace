//! 仓库联动运维命令。按真实清单文件自动装配默认命令，支持 `policy.json`
//! 工作区/单仓级灵活覆写、禁用与新增，并在选定主检出或工作树内受控异步运行与中止。

use super::*;
use crate::preview::settings::SettingsSection;
use gitspace_application::Registry;
use gitspace_domain::{discovery::Override, jobs::command as valid_command};
use gitspace_workspace::{
    CommandOrigin, LiveLogBuffer, apply_command_origins, apply_repo_command_order,
    parse_diagnostic_locations, run_repo_command_streaming, upsert_repo_command_policy,
};
pub(in crate::preview) use gitspace_workspace::{RepoCommand, assemble_repo_commands};
use gpui_kit::component::{
    input::{Input, InputState},
    menu::ContextMenuExt,
    resizable::{ResizableState, h_resizable, resizable_panel},
    tooltip::Tooltip,
};
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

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
    /// 当前选中的检出索引。
    pub(super) active_co: usize,
    /// 装配后的命令集合（已合并自动装配 + 工作区层 + 单仓层）。
    pub(in crate::preview) commands: Vec<RepoCommand>,
    /// 探测到的技术特征文件（用于空态提示）。
    pub(super) detected: Vec<String>,
}

/// 最近一次运行结果快照（有界 800 行）。
#[derive(Clone, Debug, Default)]
pub(super) struct RunSnapshot {
    pub(super) repo_rel: String,
    pub(super) key: String,
    pub(super) cwd: PathBuf,
    pub(super) lines: Vec<String>,
    pub(super) exit_code: Option<i32>,
    pub(super) elapsed_ms: Option<u64>,
    pub(super) cancelled: bool,
    pub(super) error: Option<String>,
}

/// 运维「仓库命令」模式的 UI 状态。
pub(in crate::preview) struct RepoOpsState {
    pub(in crate::preview) repos: Vec<RepoOpsEntry>,
    pub(super) active_repo: usize,
    pub(super) selected_key: Option<String>,
    pub(super) origin_filter: Option<CommandOrigin>,
    pub(super) group_by_origin: bool,
    pub(super) collapsed_origins: BTreeSet<CommandOrigin>,
    pub(super) running: bool,
    pub(super) cancel: Option<Arc<AtomicBool>>,
    pub(super) run: Option<RunSnapshot>,
    pub(super) log_scroll: ScrollHandle,
    pub(super) log_follow: bool,
    pub(super) log_just_jumped: bool,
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

impl RepoOpsState {
    /// 根据已登记仓库、工作区 `policy.json` 草稿及各仓清单文件构建命令视图，并可选定位到指定工作树路径。
    pub(super) fn scan(
        db: &LocalRegistry,
        catalog: &gitspace_application::Catalog,
        key: WorkspaceKey,
        preferred_rel: Option<&str>,
        preferred_checkout: Option<&Path>,
    ) -> io::Result<(Vec<RepoOpsEntry>, usize)> {
        let entry = catalog.find(key)?;
        let profile = db.read(entry)?;
        let policy = db
            .read_policy_draft_text(key)
            .ok()
            .and_then(|raw| LocalRegistry::parse_policy(&raw).ok())
            .unwrap_or_default();
        let ui_state = db.load_ui_state(key).unwrap_or_default();
        let origins = db.load_command_origins(key).unwrap_or_default();
        let port = LocalWorkspace::new(db.clone(), catalog.clone());
        let canon_want = preferred_checkout.and_then(|p| p.canonicalize().ok());
        let mut repos = Vec::with_capacity(profile.repositories.len());
        for co in &profile.repositories {
            let rel = co.relative_path.display().to_string();
            let checkouts = port
                .repo_checkouts(co)
                .unwrap_or_else(|_| vec![(rel.clone(), entry.root.path.join(&co.relative_path))]);
            let root = checkouts
                .first()
                .map(|(_, p)| p.clone())
                .unwrap_or_else(|| entry.root.path.join(&co.relative_path));
            let active_co = preferred_checkout
                .and_then(|want| {
                    checkouts.iter().position(|(_, p)| {
                        p == want || canon_want.is_some() && p.canonicalize().ok() == canon_want
                    })
                })
                .unwrap_or(0);
            let (mut commands, detected) = assemble_repo_commands(&root, &rel, &policy);
            apply_command_origins(&mut commands, &rel, &origins);
            if let Some(order) = ui_state.repo_command_order.get(&rel) {
                apply_repo_command_order(&mut commands, order);
            }
            repos.push(RepoOpsEntry {
                rel,
                checkout: co.clone(),
                checkouts,
                active_co,
                commands,
                detected,
            });
        }
        let active_repo = preferred_rel
            .and_then(|want| repos.iter().position(|r| r.rel == want))
            .unwrap_or(0);
        Ok((repos, active_repo))
    }

    /// 供「运行结果」区域获取当前仓库与命令信息。
    fn current_repo(&self) -> Option<&RepoOpsEntry> {
        self.repos.get(self.active_repo)
    }

    fn current_command(&self) -> Option<&RepoCommand> {
        let repo = self.current_repo()?;
        let key = self.selected_key.as_deref()?;
        repo.commands.iter().find(|c| c.key == key)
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
            .map(|c| c.args.join(" "))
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
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let cur_kind = kind_state.read(cx).clone();
            let cur_repo_scope = *scope_state.read(cx);
            let mut scope_seg = shell::segmented_wrap(cx);
            for (is_r, id, label) in [
                (true, "rcd-scope-repo", "仅当前仓"),
                (false, "rcd-scope-ws", "工作区默认"),
            ] {
                let st = scope_state.clone();
                scope_seg = scope_seg.child(
                    shell::segmented_item(id, cur_repo_scope == is_r, cx)
                        .child(label)
                        .on_click(move |_, _, cx| {
                            st.update(cx, |v, cx| {
                                *v = is_r;
                                cx.notify();
                            });
                        }),
                );
            }
            let mut kind_seg = shell::segmented_wrap(cx);
            for (k, label) in [
                ("compile", "构建"),
                ("check", "检查"),
                ("test", "测试"),
                ("package", "打包"),
                ("service", "服务"),
            ] {
                let st = kind_state.clone();
                let k_own = k.to_owned();
                kind_seg = kind_seg.child(
                    shell::segmented_item(
                        SharedString::from(format!("rcd-kind-{k}")),
                        cur_kind == k,
                        cx,
                    )
                    .child(label)
                    .on_click(move |_, _, cx| {
                        st.update(cx, |v, cx| {
                            *v = k_own.clone();
                            cx.notify();
                        });
                    }),
                );
            }
            let id_save = id_input.clone();
            let args_save = args_input.clone();
            let kind_save = kind_state.clone();
            let scope_save = scope_state.clone();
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
                                        .child("可执行程序与参数（空格分隔，不支持 shell 包装）"),
                                )
                                .child(Input::new(&args_input).small()),
                        ),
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
                                    let name = id_save.read(cx).value().trim().to_owned();
                                    let args: Vec<String> = args_save
                                        .read(cx)
                                        .value()
                                        .split_whitespace()
                                        .map(str::to_owned)
                                        .collect();
                                    let kind = kind_save.read(cx).clone();
                                    let is_repo_scope = *scope_save.read(cx);
                                    if name.is_empty()
                                        || name.contains('.')
                                        || name.contains("::")
                                        || args.is_empty()
                                        || !valid_command(&args)
                                    {
                                        let _ = o_save.update(cx, |v, cx| {
                                            v.error = Some(
                                                "标识不能为空（不含 . 或 ::），且首项须为受允许的可执行程序名。".into(),
                                            );
                                            cx.notify();
                                        });
                                        return;
                                    }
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
        let (policy, origins) = match self.workspace_db().ok() {
            Some(db) => (
                db.read_policy_draft_text(ws_key)
                    .ok()
                    .and_then(|raw| LocalRegistry::parse_policy(&raw).ok())
                    .unwrap_or_default(),
                db.load_command_origins(ws_key).unwrap_or_default(),
            ),
            None => (Default::default(), Default::default()),
        };
        let (mut cmds, _) = assemble_repo_commands(&root, repo_rel, &policy);
        apply_command_origins(&mut cmds, repo_rel, &origins);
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

    /// 弹窗确认后批量清理指定仓库下所有标记为「AI 新增」的命令覆写。
    fn confirm_clean_ai_commands(
        &self,
        repo_rel: String,
        targets: Vec<(bool, String, String)>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() {
            return;
        }
        let owner = cx.weak_entity();
        let count = targets.len();
        let names_preview: String = targets
            .iter()
            .take(8)
            .map(|(_, _, name)| name.as_str())
            .collect::<Vec<_>>()
            .join("、");
        let suffix = if count > 8 { " 等" } else { "" };
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o_go = owner.clone();
            let repo = repo_rel.clone();
            let list = targets.clone();
            dialog
                .title(format!("清理 {count} 条 AI 新增命令"))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .text_xs()
                        .child(
                            "将从策略草稿中移除以下由 AI 新增的命令覆写（不影响手动维护与自动装配命令）：",
                        )
                        .child(
                            div()
                                .p_2()
                                .rounded(px(6.))
                                .bg(cx.theme().muted.opacity(0.45))
                                .font_family(cx.theme().mono_font_family.clone())
                                .whitespace_normal()
                                .child(format!("{names_preview}{suffix}")),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cai-cancel")
                                .small()
                                .outline()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cai-confirm")
                                .small()
                                .danger()
                                .label(format!("确认清理 ({count})"))
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let repo_in = repo.clone();
                                    let list_in = list.clone();
                                    let _ = o_go.update(cx, |v, cx| {
                                        let Some(ws_key) = v.workspace_key() else {
                                            return;
                                        };
                                        let Ok(db) = v.workspace_db() else { return };
                                        let catalog = v.session.catalog.clone();
                                        let task = cx.background_spawn(async move {
                                            for (is_repo, key, _) in &list_in {
                                                let scope_rel = if *is_repo {
                                                    repo_in.as_str()
                                                } else {
                                                    ""
                                                };
                                                upsert_repo_command_policy(
                                                    &db,
                                                    ws_key,
                                                    &repo_in,
                                                    *is_repo,
                                                    key,
                                                    None,
                                                )?;
                                                let _ = db.set_command_origin(
                                                    ws_key,
                                                    scope_rel,
                                                    key,
                                                    None,
                                                );
                                            }
                                            RepoOpsState::scan(
                                                &db,
                                                &catalog,
                                                ws_key,
                                                Some(&repo_in),
                                                None,
                                            )
                                        });
                                        cx.spawn_in(w, async move |owner, cx| {
                                            let res = task.await;
                                            let _ = cx.update(|w, cx| {
                                                let _ = owner.update(cx, |v, cx| {
                                                    match res {
                                                        Ok((mut repos, active_repo)) => {
                                                            for r in &mut repos {
                                                                if let Some(order) = v
                                                                    .ui_state
                                                                    .repo_command_order
                                                                    .get(&r.rel)
                                                                {
                                                                    apply_repo_command_order(
                                                                        &mut r.commands,
                                                                        order,
                                                                    );
                                                                }
                                                            }
                                                            if let Some(ops) = &mut v.ops {
                                                                ops.repo_ops.repos = repos;
                                                                ops.repo_ops.active_repo =
                                                                    active_repo;
                                                                if ops.repo_ops.origin_filter
                                                                    == Some(CommandOrigin::Ai)
                                                                {
                                                                    ops.repo_ops.origin_filter =
                                                                        None;
                                                                }
                                                            }
                                                            v.refresh_changes_context(w, cx);
                                                            v.receipt = Some(format!(
                                                                "已清理 {count} 条 AI 新增命令"
                                                            ));
                                                        }
                                                        Err(e) => {
                                                            v.error = Some(format!(
                                                                "清理 AI 命令失败 · {e}"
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
                let _ = db.set_command_origin(ws_key, scope_key, &policy_key, mark);
            }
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

    /// 后台受控执行仓库命令，继承登录 Shell / `mise` 工具链并支持取消令牌回收。
    fn spawn_repo_command(
        &mut self,
        repo_rel: String,
        cwd: PathBuf,
        cmd: RepoCommand,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let toolchain = self
            .workspace_db()
            .ok()
            .and_then(|db| {
                self.workspace_key()
                    .and_then(|k| db.load_cicd_config(k).ok())
            })
            .map(|c| c.toolchain)
            .unwrap_or_default();
        let Some(ops) = &mut self.ops else { return };
        if ops.repo_ops.running {
            return;
        }
        if cmd.args.is_empty() {
            return;
        }
        let cmd_args = cmd.args.clone();
        let cwd_bg = cwd.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let live = LiveLogBuffer::new(800);
        let live_bg = live.clone();
        let live_poll = live.clone();
        let cmd_text = cmd.args.join(" ");
        let header_lines = vec![
            format!("$ {cmd_text}"),
            format!("# 工作目录：{}", cwd.display()),
        ];
        let header_poll = header_lines.clone();
        let started = std::time::Instant::now();
        let ticket = self.ticket;
        ops.repo_ops.running = true;
        ops.repo_ops.cancel = Some(cancel);
        ops.repo_ops.selected_key = Some(cmd.key.clone());
        ops.repo_ops.log_follow = true;
        ops.repo_ops.log_just_jumped = true;
        ops.repo_ops.log_scroll.scroll_to_bottom();
        ops.repo_ops.run = Some(RunSnapshot {
            repo_rel: repo_rel.clone(),
            key: cmd.key.clone(),
            cwd: cwd.clone(),
            lines: header_lines.clone(),
            exit_code: None,
            elapsed_ms: Some(0),
            cancelled: false,
            error: None,
        });
        cx.notify();

        let task = cx.background_spawn(async move {
            run_repo_command_streaming(
                &cwd_bg,
                &cmd_args,
                &toolchain,
                None,
                Some(&cancel_bg),
                Some(&live_bg),
            )
        });

        // 每 100ms 将后台实时日志增量同步至输出面板并自动滚动至底部。
        cx.spawn_in(w, async move |owner, cx| {
            let mut last_rev = 0usize;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                let rev = live_poll.revision();
                let keep = cx.update(|_, cx| {
                    owner.update(cx, |v, cx| {
                        if v.ticket != ticket {
                            return false;
                        }
                        let Some(ops) = &mut v.ops else {
                            return false;
                        };
                        if !ops.repo_ops.running {
                            return false;
                        }
                        if let Some(run) = &mut ops.repo_ops.run {
                            let elapsed = started.elapsed().as_millis() as u64;
                            run.elapsed_ms = Some(elapsed);
                            if rev != last_rev {
                                if ops.repo_ops.log_follow {
                                    if ops.repo_ops.log_just_jumped {
                                        ops.repo_ops.log_just_jumped = false;
                                    } else if !shell::is_scroll_near_bottom(
                                        &ops.repo_ops.log_scroll,
                                    ) {
                                        ops.repo_ops.log_follow = false;
                                    }
                                }
                                let (chunk, _) = live_poll.snapshot();
                                let mut combined = header_poll.clone();
                                combined.extend(chunk);
                                run.lines = combined;
                                if ops.repo_ops.log_follow {
                                    ops.repo_ops.log_scroll.scroll_to_bottom();
                                }
                                last_rev = rev;
                            }
                            cx.notify();
                        }
                        true
                    })
                });
                if !matches!(keep, Ok(Ok(true))) {
                    break;
                }
            }
        })
        .detach();

        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(ops) = &mut v.ops {
                        ops.repo_ops.running = false;
                        ops.repo_ops.cancel = None;
                        if let Some(run) = &mut ops.repo_ops.run {
                            match res {
                                Ok(out) => {
                                    let mut combined = header_lines.clone();
                                    combined.extend(out.lines);
                                    if out.cancelled {
                                        combined.push("（已手动中止）".into());
                                    } else if combined.len() == header_lines.len() {
                                        combined.push(format!(
                                            "（执行完成，无输出，退出码 {}）",
                                            out.exit_code.unwrap_or(-1)
                                        ));
                                    }
                                    run.lines = combined;
                                    run.exit_code = out.exit_code;
                                    run.elapsed_ms = Some(out.elapsed_ms);
                                    run.cancelled = out.cancelled;
                                }
                                Err(e) => {
                                    run.error = Some(e.to_string());
                                    run.lines.push(format!("启动失败 · {e}"));
                                }
                            }
                            if ops.repo_ops.log_follow {
                                ops.repo_ops.log_scroll.scroll_to_bottom();
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 渲染运维视图「仓库命令」三栏工作台（左：已登记仓，中：工作树+命令清单，右：详情与输出）。
    pub(super) fn repo_ops_body(&self, ops: &Ops, top_bar: Div, cx: &Context<Self>) -> AnyElement {
        let state = &ops.repo_ops;
        let busy = self.busy();
        let running = state.running;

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
                                    .text_size(px(10.))
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(format!("{} 个检出", r.checkouts.len())),
                            ),
                    )
                    .child(shell::count_badge(count, cx))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(ops) = &mut v.ops {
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
                        .label(format!("{active_co_label} ▾"))
                        .tooltip(active_co_path.display().to_string())
                        .dropdown_menu(move |mut menu, _, _| {
                            for (ci, (label, path)) in checkouts_for_menu.iter().enumerate() {
                                let o = owner_for_menu.clone();
                                let is_cur = ci == active_co_idx;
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
                                let display_label = if is_tpl && !label.contains("本地开发") {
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
                            menu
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
            let mut ai_targets: Vec<(bool, String, String)> = Vec::new();
            for cmd in &repo.commands {
                *origin_counts.entry(cmd.origin).or_insert(0) += 1;
                if cmd.origin == CommandOrigin::Ai && (cmd.repo_override || cmd.ws_override) {
                    ai_targets.push((cmd.repo_override, cmd.key.clone(), cmd.name.clone()));
                }
            }
            let cur_filter = state.origin_filter;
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
            let view_toggle = shell::segmented_wrap(cx)
                .child(
                    shell::segmented_item("ops-view-grouped", group_by_origin, cx)
                        .child("按来源分类")
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.group_by_origin = true;
                                cx.notify();
                            }
                        })),
                )
                .child(
                    shell::segmented_item("ops-view-flat", !group_by_origin, cx)
                        .child("快捷排序")
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.group_by_origin = false;
                                ops.repo_ops.origin_filter = None;
                                cx.notify();
                            }
                        })),
                );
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
                            .label(format!("清理 AI ({})", t_clean.len()))
                            .tooltip("批量移除本仓所有 AI 新增的命令覆写")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.confirm_clean_ai_commands(
                                    r_clean.clone(),
                                    t_clean.clone(),
                                    w,
                                    cx,
                                );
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
                    if !cmd.disabled && !cmd.args.is_empty() {
                        if enabled_seen < 4 {
                            quick_slots.insert(cmd.key.clone(), enabled_seen + 1);
                        }
                        enabled_seen += 1;
                    }
                }
                let total_cmds = repo.commands.len();
                let render_cmd_card = |ci: usize, cmd: &RepoCommand| -> AnyElement {
                    let selected = state.selected_key.as_deref() == Some(cmd.key.as_str());
                    let manual_blocked = ops.manual && !cmd.allowed_under_manual();
                    let can_run = !busy
                        && !running
                        && !cmd.disabled
                        && !manual_blocked
                        && !cmd.args.is_empty();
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
                            .text_size(px(11.))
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
                        .child(shell::badge(cmd.kind_label(), repo_cmd_kind_tone(cmd), cx))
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
                                        .child(src_badge),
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
                                        .label(if is_disabled || has_override {
                                            "恢复"
                                        } else {
                                            "禁用"
                                        })
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            cx.stop_propagation();
                                            let clearing = is_disabled || has_override;
                                            let val = if clearing {
                                                None
                                            } else {
                                                Some(Override::Disable)
                                            };
                                            let orig_mark =
                                                if clearing { Some(None) } else { None };
                                            v.update_repo_policy(
                                                r_toggle.clone(),
                                                true,
                                                k_toggle.clone(),
                                                val,
                                                orig_mark,
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("ops-run-{ci}")))
                                        .xsmall()
                                        .primary()
                                        .icon(shell::icon("play").size(px(12.)))
                                        .label(if running && selected {
                                            "运行中"
                                        } else {
                                            "运行"
                                        })
                                        .disabled(!can_run)
                                        .tooltip(if manual_blocked {
                                            "人工验收保护中，仅允许运行构建（compile）"
                                        } else if cmd.disabled {
                                            "该命令已被禁用"
                                        } else {
                                            "在选定目录内核对并运行"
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
                                        })),
                                ),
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
                                            .label("清理")
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                cx.stop_propagation();
                                                v.confirm_clean_ai_commands(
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
                                .text_size(px(11.))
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
                .child(cmd_list);
        } else {
            center_pane = center_pane.child(shell::empty(
                "folder-git-2",
                "当前工作区无已登记仓库",
                "请先登记仓库后再运行或配置运维命令。",
                cx,
            ));
        }

        // 右栏：命令详情与实时输出日志
        let mut right_pane = shell::pane(cx);
        let run_snap = state.run.as_ref();
        let active_cmd = state.current_command();
        let header_title = run_snap
            .map(|r| format!("{} · {}", r.repo_rel, r.key))
            .or_else(|| active_cmd.map(|c| c.name.clone()))
            .unwrap_or_else(|| "执行输出".into());
        let mut r_bar = shell::toolbar(cx)
            .px_3()
            .gap_1p5()
            .child(shell::title(header_title));
        if running {
            let cancel_flag = state.cancel.clone();
            r_bar = r_bar.child(Spinner::new().xsmall()).child(
                Button::new("ops-rcmd-stop")
                    .xsmall()
                    .outline()
                    .label("中止")
                    .on_click(move |_, _, _| {
                        if let Some(flag) = &cancel_flag {
                            flag.store(true, Ordering::Relaxed);
                        }
                    }),
            );
        }
        if let Some(snap) = run_snap {
            let copy_text = snap.lines.join("\n");
            let ext_cwd = snap.cwd.clone();
            let following = state.log_follow;
            r_bar = r_bar
                .child(
                    Button::new("ops-rcmd-follow")
                        .xsmall()
                        .when(following, |b| b.outline())
                        .when(!following, |b| b.ghost())
                        .label(if following {
                            "跟随中"
                        } else {
                            "自动滚底"
                        })
                        .tooltip("切换输出自动跟随最新行")
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.log_follow = !ops.repo_ops.log_follow;
                                if ops.repo_ops.log_follow {
                                    ops.repo_ops.log_just_jumped = true;
                                    ops.repo_ops.log_scroll.scroll_to_bottom();
                                }
                                cx.notify();
                            }
                        })),
                )
                .child(
                    Button::new("ops-rcmd-latest")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("arrow-down").size(px(12.)))
                        .label("最新")
                        .tooltip("跳转到最新一行并恢复自动跟随")
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.log_follow = true;
                                ops.repo_ops.log_just_jumped = true;
                                ops.repo_ops.log_scroll.scroll_to_bottom();
                                cx.notify();
                            }
                        })),
                )
                .child(
                    Button::new("ops-rcmd-copy")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("copy").size(px(12.)))
                        .tooltip("复制完整输出")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.copy_with_receipt(copy_text.clone(), "已复制命令输出", cx);
                        })),
                )
                .child(
                    Button::new("ops-rcmd-term")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("square-terminal").size(px(12.)))
                        .tooltip("在当前仓库默认终端打开此目录")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let rel = v.repo_rel_for_dir(&ext_cwd);
                            v.open_path_in_external(ext_cwd.clone(), &rel, None, None, true, cx);
                        })),
                )
                .child(
                    Button::new("ops-rcmd-clear")
                        .xsmall()
                        .ghost()
                        .label("清空")
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.run = None;
                                cx.notify();
                            }
                        })),
                );
        }
        right_pane = right_pane.child(r_bar);
        if let Some(snap) = run_snap {
            let status_badge = if running {
                shell::badge("运行中", shell::Tone::Primary, cx)
            } else if snap.cancelled {
                shell::badge("已中止", shell::Tone::Warning, cx)
            } else if snap.error.is_some() || snap.exit_code.is_some_and(|c| c != 0) {
                shell::badge(
                    format!("退出 {}", snap.exit_code.unwrap_or(-1)),
                    shell::Tone::Danger,
                    cx,
                )
            } else {
                shell::badge("退出 0 · 通过", shell::Tone::Success, cx)
            };
            let meta = h_flex()
                .flex_shrink_0()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6))
                .child(status_badge)
                .when_some(snap.elapsed_ms, |b, ms| {
                    b.child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{ms} ms")),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .child(snap.cwd.display().to_string()),
                );
            let diag_locs = parse_diagnostic_locations(&snap.cwd, &snap.lines, 8);
            let code_px = f32::from(cx.theme().mono_font_size).clamp(10.0, 20.0);
            let mut log = v_flex()
                .id("ops-rcmd-log")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&state.log_scroll)
                .on_scroll(cx.listener(|v, ev: &ScrollEvent, _, cx| {
                    if let Some(ops) = &mut v.ops {
                        let dy = ev.delta.pixel_delta(px(18.)).y;
                        if dy > px(0.) && ops.repo_ops.log_follow {
                            ops.repo_ops.log_follow = false;
                            cx.notify();
                        } else if dy < px(0.)
                            && !ops.repo_ops.log_follow
                            && shell::is_scroll_near_bottom(&ops.repo_ops.log_scroll)
                        {
                            ops.repo_ops.log_follow = true;
                            cx.notify();
                        }
                    }
                }))
                .p_3()
                .pr(px(16.))
                .gap(px(2.))
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(code_px))
                .line_height(px((code_px * 1.55).round()))
                .bg(cx.theme().muted.opacity(0.2));
            for line in &snap.lines {
                let lower = line.to_lowercase();
                let item = div().whitespace_normal();
                let item = if line.starts_with("$ ") {
                    item.text_color(cx.theme().primary)
                        .font_weight(FontWeight::MEDIUM)
                } else if line.starts_with("# ") {
                    item.text_color(cx.theme().muted_foreground)
                } else if line.contains("[ERROR]")
                    || line.starts_with("启动失败")
                    || lower.contains("error:")
                    || lower.contains("build failure")
                {
                    item.text_color(cx.theme().danger)
                } else if line.contains("[WARNING]") || lower.contains("warning:") {
                    item.text_color(cx.theme().warning)
                } else {
                    item
                };
                log = log.child(item.child(line.clone()));
            }
            right_pane = right_pane.child(meta);
            if !diag_locs.is_empty() {
                let mut loc_bar = h_flex()
                    .flex_shrink_0()
                    .px_3()
                    .py_1p5()
                    .gap_1p5()
                    .flex_wrap()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("定位："),
                    );
                for (li, (rel_label, abs_path, line_no)) in diag_locs.into_iter().enumerate() {
                    let preview_label = format!("{rel_label}:{line_no}");
                    loc_bar = loc_bar.child(
                        Button::new(("ops-rcmd-loc", li))
                            .xsmall()
                            .ghost()
                            .label(preview_label.clone())
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.preview_repo_diag_file(
                                    abs_path.clone(),
                                    preview_label.clone(),
                                    line_no,
                                    w,
                                    cx,
                                );
                            })),
                    );
                }
                right_pane = right_pane.child(loc_bar);
            }
            right_pane = right_pane.child(shell::log_scroll_box(
                "ops-rcmd-log-vbar",
                &state.log_scroll,
                log,
            ));
        } else {
            right_pane = right_pane.child(shell::empty(
                "terminal",
                "等待执行",
                "在中间列表点击任意命令的「运行」即可查看实时输出、耗时与退出码。",
                cx,
            ));
        }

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

    /// 只读弹窗预览命令报错定位到的源码片段（限制 1 MiB）。
    fn preview_repo_diag_file(
        &self,
        path: PathBuf,
        title: String,
        line_no: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(meta) = std::fs::metadata(&path) else {
            return;
        };
        if !meta.is_file() || meta.len() > 1024 * 1024 {
            return;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let ed = cx.new(|cx| {
            EditorState::new(w, cx)
                .line_number(true)
                .searchable(true)
                .soft_wrap(false)
                .default_value(text)
        });
        let jump_line = line_no.saturating_sub(1);
        ed.update(cx, |s, cx| {
            s.set_cursor_position(
                gpui_kit::component::input::Position {
                    line: jump_line as u32,
                    character: 0,
                },
                w,
                cx,
            );
        });
        w.open_dialog(cx, move |dialog, _, _| {
            dialog
                .w(px(760.))
                .title(title.clone())
                .child(Editor::new(&ed).h(px(460.)))
        });
    }
}
