//! A command's scope selects presets; its working directory is independent of that scope.

use super::*;
use gitcomet_ui_kit::gpui::Div;
use gitspace_workflow::WorktreeBindingRecord;
use gitspace_workspace::{CompoundCommandGroup, command_directory};
use std::collections::BTreeMap;
use std::path::Path;

/// Keep user-defined labels from forcing an entire toolbar off screen.
fn short_label(label: &str) -> String {
    let mut chars = label.chars();
    let mut short = chars.by_ref().take(18).collect::<String>();
    if chars.next().is_some() {
        short.push('…');
    }
    short
}

/// Resolve the same directories as dispatch, including explicit paths outside the workspace.
fn group_summary(group: &CompoundCommandGroup, dirs: &BTreeMap<String, PathBuf>) -> String {
    group
        .steps
        .iter()
        .map(|step| {
            let base = dirs.get(&step.repo_id).map(PathBuf::as_path).unwrap_or(Path::new(""));
            let dir = command_directory(base, &step.working_dir);
            format!("{} · {}\n{}", step.repo_id, dir.display(), step.command)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl AiWorkspaceView {
    /// Keep the live draft on any failed edit or write, including stale menu actions.
    pub(super) fn change_commands(
        &mut self,
        success: &str,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut GitSpaceSettings) -> std::io::Result<()>,
    ) -> bool {
        let result = self.state_entity.update(cx, |s, cx| {
            s.save_command_change(edit)?;
            cx.notify();
            Ok::<_, std::io::Error>(())
        });
        let saved = result.is_ok();
        self.notice = Some(match result {
            Ok(()) => {
                notify_gitspace_changed(cx);
                (true, success.to_owned().into())
            }
            Err(err) => (false, format!("保存失败：{err}").into()),
        });
        cx.notify();
        saved
    }

    /// Dismiss the editor without discarding the runnable command and folder.
    pub(super) fn cancel_command_edit(&mut self, cx: &mut Context<Self>) {
        self.wf_show_save_cmd = false;
        self.wf_cmd_editing = None;
        self.wf_cmd_label_input.update(cx, |i, cx| i.set_text("", cx));
        cx.notify();
    }

    /// Show the selected worktree first in a compact summary, with the full list on demand.
    pub(super) fn worktree_list(
        &self,
        ws: &CachedWorkspace,
        trees: &[WorktreeBindingRecord],
        settings: &GitSpaceSettings,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.context.window.theme(cx);
        let selected =
            self.wf_cmd_target_repo.as_deref().or_else(|| trees.first().map(|t| t.repo_id.as_str()));
        let expanded = trees.len() <= 3 || self.wf_all_worktrees;
        let mut card = design::flat_card(theme).flex_shrink_0().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .text_size(theme.ui_text(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.colors.foreground.emphasis)
                .child(format!("关联工作树 · {}", trees.len()))
                .when(trees.len() > 3, |d| {
                    d.child(design::compact_action(
                        "wf_trees_expand",
                        None,
                        if expanded { "收起" } else { "展开全部" },
                        false,
                        false,
                        false,
                        None,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            this.wf_all_worktrees = !this.wf_all_worktrees;
                            cx.notify();
                        },
                    ))
                }),
        );
        for (idx, tree) in trees.iter().enumerate() {
            let active = Some(tree.repo_id.as_str()) == selected;
            if !expanded && !active {
                continue;
            }
            let repo = tree.repo_id.clone();
            let menu_repo = repo.clone();
            let term_path = tree.worktree_path.clone();
            let menu_path = term_path.clone();
            let agent_path = term_path.clone();
            let editor_path = term_path.clone();
            let kind = ws.config.find_repo(&repo).map(|r| r.kind.as_str()).unwrap_or("default");
            let editor = resolve_editor_for_repo_kind(settings, kind);
            let external = settings.external_terminal_app.clone();
            let tip = format!("{} · {}\n{}\n作为命令默认目录", repo, tree.branch, term_path.display());
            let actions = div()
                .flex()
                .items_center()
                .gap(px(3.0))
                .when_some(settings.default_ai_agent(), |d, agent| {
                    d.child(design::icon_toolbar_btn(
                        format!("wf_agent_{idx}"),
                        "icons/lightning.svg",
                        format!("启动 {}", agent.name),
                        false,
                        theme,
                        cx,
                        move |this, _, _, cx| this.launch_agent_for_dir(agent_path.clone(), cx),
                    ))
                })
                .child(design::icon_toolbar_btn(
                    format!("wf_term_{idx}"),
                    "icons/terminal.svg",
                    "打开终端",
                    false,
                    theme,
                    cx,
                    move |this, _, _, cx| {
                        open_terminal_or_run_command(&term_path, None, &external, &this.context.window, cx);
                    },
                ))
                .child(design::icon_toolbar_btn(
                    format!("wf_editor_{idx}"),
                    "icons/open_external.svg",
                    format!("用 {} 打开", app_display_name(&editor)),
                    false,
                    theme,
                    cx,
                    move |_, _, _, _| {
                        let _ = open_in_external_app(&editor, &editor_path);
                    },
                ))
                .child(design::dropdown_trigger(
                    format!("wf_more_{idx}"),
                    None,
                    "更多",
                    None,
                    false,
                    "快捷命令和打开方式",
                    theme,
                    cx,
                    move |this, _, bounds, _, cx| {
                        if let Some(ws) = this.active_workspace(cx) {
                            this.open_worktree_actions_menu(&ws, &menu_repo, menu_path.clone(), bounds, cx);
                        }
                    },
                ));
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(design::compact_action(
                        format!("wf_tree_{idx}"),
                        None,
                        short_label(&repo),
                        false,
                        active,
                        false,
                        Some(tip.into()),
                        theme,
                        cx,
                        move |this, _, _, cx| {
                            if !active {
                                this.select_command_repo(Some(repo.clone()), cx);
                            }
                        },
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(theme.colors.foreground.secondary)
                            .text_size(theme.ui_text(12.0))
                            .child(tree.branch.clone()),
                    )
                    .child(actions),
            );
        }
        card
    }

    /// Offer bound trees, ordinary repositories and the workspace even without an active task.
    pub(super) fn command_panel(
        &self,
        ws: &CachedWorkspace,
        trees: &[WorktreeBindingRecord],
        settings: &GitSpaceSettings,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.context.window.theme(cx);
        let cfg = &ws.config;
        let mut dirs: BTreeMap<_, _> =
            cfg.repositories.iter().map(|r| (r.id.clone(), r.abs_path.clone())).collect();
        // Don't fall back to the main checkout when a linked tree disappears on disk.
        for tree in trees {
            dirs.insert(tree.repo_id.clone(), tree.worktree_path.clone());
        }
        let id = self
            .wf_cmd_target_repo
            .as_deref()
            .or_else(|| trees.first().map(|t| t.repo_id.as_str()))
            .or_else(|| {
                cfg.repositories
                    .iter()
                    .find(|r| self.context.repository.workdir().starts_with(&r.abs_path))
                    .map(|r| r.id.as_str())
            })
            .or_else(|| cfg.repositories.first().map(|r| r.id.as_str()))
            .unwrap_or("");
        let repo = cfg.find_repo(id);
        let kind = repo.map(|r| r.kind.as_str()).unwrap_or("default");
        let base =
            if id.is_empty() { cfg.root_dir.clone() } else { dirs.get(id).cloned().unwrap_or_default() };
        let mut choices =
            trees.iter().map(|t| (t.repo_id.clone(), format!("工作树 · {}", t.repo_id))).collect::<Vec<_>>();
        choices.extend(
            cfg.repositories
                .iter()
                .filter(|r| !trees.iter().any(|t| t.repo_id == r.id))
                .map(|r| (r.id.clone(), format!("仓库 · {}", r.id))),
        );
        choices.push((String::new(), "工作区根目录".into()));
        let label = choices
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, label)| label.clone())
            .unwrap_or_else(|| format!("仓库不可用 · {id}"));
        let current = id.to_owned();
        let scope = design::dropdown_trigger_sized(
            "wf_cmd_base",
            Some("icons/git_worktree.svg"),
            label,
            None,
            true,
            180.0,
            "选择默认目录及可用预设，切换会清空当前命令",
            theme,
            cx,
            move |this, _, bounds, _, cx| {
                let mut items = Vec::new();
                for (key, label) in &choices {
                    let owner = cx.weak_entity();
                    let selected = key == &current;
                    let key = key.clone();
                    let mut item = HostedMenuItem::action(HostedAction::new(label.clone(), move |cx| {
                        if !selected {
                            let _ =
                                owner.update(cx, |this, cx| this.select_command_repo(Some(key.clone()), cx));
                        }
                    }));
                    if selected {
                        item = item.with_icon("icons/check.svg");
                    }
                    items.push(item);
                }
                let _ = this.context.window.open_menu(design::anchor_below(bounds), items, cx);
            },
        );
        let heading = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(theme.ui_text(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.colors.foreground.emphasis)
                    .child("终端命令"),
            )
            .child(scope)
            .child(design::compact_action(
                "wf_cmd_terminal",
                None,
                self.wf_cmd_run_target.label_zh(),
                false,
                false,
                false,
                Some(
                    format!("切换内置 / 外部终端（{}）", app_display_name(&settings.external_terminal_app))
                        .into(),
                ),
                theme,
                cx,
                |this, _, _, cx| {
                    this.wf_cmd_run_target = this.wf_cmd_run_target.toggle();
                    cx.notify();
                },
            ))
            .child(design::dropdown_trigger(
                "wf_cmd_history",
                Some("icons/clock.svg"),
                "历史",
                None,
                false,
                "填入最近的命令及目录",
                theme,
                cx,
                |this, _, bounds, _, cx| this.open_recent_commands_menu(bounds, cx),
            ));
        let pick_base = base.clone();
        let directory = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(div().flex_1().min_w_0().child(self.wf_cmd_dir_input.clone()))
            .child(design::compact_action(
                "wf_cmd_pick",
                None,
                "选目录",
                false,
                false,
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    let path = command_directory(&pick_base, this.wf_cmd_dir_input.read(cx).text());
                    crate::state::pick_command_directory(
                        &this.wf_cmd_dir_input,
                        path.is_dir().then_some(path),
                        cx,
                    );
                },
            ))
            .child(design::compact_action(
                "wf_cmd_reset",
                None,
                "默认",
                false,
                false,
                false,
                Some(format!("恢复跟随：{}", base.display()).into()),
                theme,
                cx,
                |this, _, _, cx| {
                    this.wf_cmd_dir_input.update(cx, |i, cx| i.set_text("", cx));
                },
            ));
        let enter = base.clone();
        let run = base.clone();
        let command = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .capture_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| {
                        if e.keystroke.key == "enter" {
                            cx.stop_propagation();
                            this.run_custom_command(&enter, cx);
                        }
                    }))
                    .child(self.wf_custom_cmd_input.clone()),
            )
            .child(design::compact_action(
                "wf_cmd_run",
                Some("icons/terminal.svg"),
                "运行",
                true,
                false,
                false,
                Some("命令留空时只打开终端".into()),
                theme,
                cx,
                move |this, _, _, cx| this.run_custom_command(&run, cx),
            ))
            .child(design::compact_action(
                "wf_cmd_toggle_save",
                None,
                if self.wf_show_save_cmd { "取消" } else { "保存为…" },
                false,
                false,
                false,
                None,
                theme,
                cx,
                |this, _, _, cx| {
                    if this.wf_show_save_cmd {
                        this.cancel_command_edit(cx);
                    } else {
                        this.wf_show_save_cmd = true;
                        cx.notify();
                    }
                },
            ));
        let mut card = design::flat_card(theme)
            .flex_shrink_0()
            .min_w_0()
            .capture_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" && this.wf_show_save_cmd {
                    cx.stop_propagation();
                    this.cancel_command_edit(cx);
                }
            }))
            .child(heading)
            .child(
                div()
                    .text_size(theme.ui_text(11.5))
                    .text_color(theme.colors.foreground.secondary)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(format!("默认目录：{}", base.display())),
            )
            .child(directory)
            .child(command);
        if self.wf_show_save_cmd {
            let repo_only = !id.is_empty() && self.wf_cmd_save_to_repo;
            let stack = match &self.wf_cmd_editing {
                Some((CommandPresetScope::Stack(stack), _, _)) => stack.as_str(),
                _ => kind,
            };
            let (workspace, repo_id, kind) = (cfg.id.clone(), id.to_owned(), kind.to_owned());
            card = card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().flex_1().min_w(px(128.0)).child(self.wf_cmd_label_input.clone()))
                    .when(!id.is_empty(), |d| {
                        d.child(design::compact_action(
                            "wf_cmd_repo",
                            None,
                            "仅此仓库",
                            false,
                            repo_only,
                            false,
                            None,
                            theme,
                            cx,
                            |this, _, _, cx| {
                                this.wf_cmd_save_to_repo = true;
                                cx.notify();
                            },
                        ))
                    })
                    .child(design::compact_action(
                        "wf_cmd_stack",
                        None,
                        if stack == "default" { "通用" } else { "同技术栈" },
                        false,
                        !repo_only,
                        false,
                        Some(stack.to_owned().into()),
                        theme,
                        cx,
                        |this, _, _, cx| {
                            this.wf_cmd_save_to_repo = false;
                            cx.notify();
                        },
                    ))
                    .child(design::compact_action(
                        "wf_cmd_save",
                        None,
                        if self.wf_cmd_editing.is_some() { "更新" } else { "保存" },
                        true,
                        false,
                        false,
                        None,
                        theme,
                        cx,
                        move |this, _, _, cx| {
                            this.save_current_command_preset(&workspace, &repo_id, &kind, cx)
                        },
                    )),
            );
        }
        let presets = settings.resolve_commands_for_repo(
            Some(&cfg.id),
            (!id.is_empty()).then_some(id),
            kind,
            repo.map(|r| r.typecheck_commands.as_slice()).unwrap_or_default(),
            repo.map(|r| r.worktree_setup_commands.as_slice()).unwrap_or_default(),
        );
        if !presets.is_empty() {
            card = card.child(self.preset_buttons(presets, &base, &settings.external_terminal_app, cx));
        }
        if let Some(groups) = self.compound_buttons(ws, trees, id, dirs, settings, cx) {
            card = card.child(groups);
        }
        card
    }

    /// Preset clicks always use their own directory and terminal, never the custom draft's.
    fn preset_buttons(
        &self,
        presets: Vec<ResolvedCommandPreset>,
        base: &Path,
        external: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.context.window.theme(cx);
        let count = presets.len();
        let mut row = div().flex().flex_wrap().items_center().gap(px(5.0));
        for (idx, resolved) in
            presets.into_iter().take(if self.wf_show_all_presets { count } else { 4 }).enumerate()
        {
            let preset = resolved.preset.clone();
            let cwd = base.to_owned();
            let menu_base = cwd.clone();
            let ext = external.to_owned();
            let menu_ext = ext.clone();
            let tip = format!(
                "{} · {} · {}\n{}\n{}\n右键编辑或切换终端",
                preset.label,
                resolved.scope.badge_zh(),
                preset.target.label_zh(),
                command_directory(base, &preset.working_dir).display(),
                preset.command
            );
            row = row.child(
                design::compact_action(
                    format!("wf_preset_{idx}"),
                    preset.pinned.then_some("icons/pin.svg"),
                    short_label(&preset.label),
                    false,
                    false,
                    false,
                    Some(tip.into()),
                    theme,
                    cx,
                    move |this, _, _, cx| {
                        execute_bound_command(
                            &cwd,
                            &preset.working_dir,
                            Some(&preset.command),
                            Some(&preset.label),
                            preset.target,
                            &ext,
                            &this.context.window,
                            cx,
                        );
                    },
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.open_preset_chip_menu(
                            resolved.clone(),
                            menu_base.clone(),
                            menu_ext.clone(),
                            e.position,
                            cx,
                        );
                    }),
                ),
            );
        }
        if count > 4 {
            row = row.child(design::compact_action(
                "wf_preset_more",
                None,
                if self.wf_show_all_presets { "收起".to_owned() } else { format!("更多 {}", count - 4) },
                false,
                false,
                false,
                None,
                theme,
                cx,
                |this, _, _, cx| {
                    this.wf_show_all_presets = !this.wf_show_all_presets;
                    cx.notify();
                },
            ));
        }
        row
    }

    /// Keep saved groups available with no bound trees. Only explicit paths can run without a base.
    fn compound_buttons(
        &self,
        ws: &CachedWorkspace,
        trees: &[WorktreeBindingRecord],
        active: &str,
        dirs: BTreeMap<String, PathBuf>,
        settings: &GitSpaceSettings,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let theme = self.context.window.theme(cx);
        let saved = settings.compound_commands_for_workspace(&ws.config.id);
        let pairs = trees
            .iter()
            .map(|t| {
                (
                    t.repo_id.clone(),
                    ws.config
                        .find_repo(&t.repo_id)
                        .map(|r| r.kind.clone())
                        .unwrap_or_else(|| "default".into()),
                )
            })
            .collect::<Vec<_>>();
        if pairs.len() < 2 && saved.is_empty() {
            return None;
        }
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .pt_2()
            .border_t_1()
            .border_color(theme.colors.stroke.subtle)
            .text_size(theme.ui_text(12.0))
            .text_color(theme.colors.foreground.secondary)
            .child("联调");
        let group =
            settings.synthesize_compound_group_for_repos(&ws.config.id, &pairs, None, self.wf_cmd_run_target);
        if group.steps.len() >= 2 {
            let tip = group_summary(&group, &dirs);
            let paths = dirs.clone();
            let external = settings.external_terminal_app.clone();
            row = row.child(design::compact_action(
                "wf_group_auto",
                Some("icons/lightning.svg"),
                format!("运行 {} 仓", group.steps.len()),
                false,
                false,
                false,
                Some(tip.into()),
                theme,
                cx,
                move |this, _, _, cx| {
                    execute_compound_group(
                        &group,
                        &paths,
                        Some(this.wf_cmd_run_target),
                        &external,
                        &this.context.window,
                        cx,
                    );
                },
            ));
        }
        if pairs.len() >= 2 {
            let workspace = ws.config.id.clone();
            let active = active.to_owned();
            row = row.child(design::compact_action(
                "wf_group_save",
                None,
                "保存联调组",
                false,
                false,
                false,
                Some("使用各工作树首条预设；当前仓有输入时改用输入的命令和目录".into()),
                theme,
                cx,
                move |this, _, _, cx| {
                    let command = this.wf_custom_cmd_input.read(cx).text().trim().to_owned();
                    let dir = this.wf_cmd_dir_input.read(cx).text().trim().to_owned();
                    let target = this.wf_cmd_run_target;
                    this.change_commands("已保存联调组", cx, |cfg| {
                        if !command.is_empty() && !pairs.iter().any(|(key, _)| key == &active) {
                            return Err(std::io::Error::other("当前目录不属于联调仓库，请切换或清空命令"));
                        }
                        let group = cfg.synthesize_compound_group_for_repos(
                            &workspace,
                            &pairs,
                            Some((&active, &command, &dir)),
                            target,
                        );
                        if group.steps.len() < 2 {
                            return Err(std::io::Error::other("至少需要两个仓库有可用命令"));
                        }
                        cfg.upsert_compound_command(&workspace, group);
                        Ok(())
                    });
                },
            ));
        }
        for (idx, group) in saved.into_iter().enumerate() {
            let paths = dirs.clone();
            let external = settings.external_terminal_app.clone();
            let workspace = ws.config.id.clone();
            let tip = format!("{}\n{}\n右键切换终端或删除", group.label, group_summary(&group, &dirs));
            let run = group.clone();
            let run_paths = paths.clone();
            let run_ext = external.clone();
            row = row.child(
                design::compact_action(
                    format!("wf_saved_group_{idx}"),
                    None,
                    short_label(&group.label),
                    false,
                    false,
                    false,
                    Some(tip.into()),
                    theme,
                    cx,
                    move |this, _, _, cx| {
                        execute_compound_group(&run, &run_paths, None, &run_ext, &this.context.window, cx);
                    },
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let mut items = vec![HostedMenuItem::Header(group.label.clone().into())];
                        for target in [CommandRunTarget::Embedded, CommandRunTarget::External] {
                            let win = this.context.window.clone();
                            let (group, paths, external) = (group.clone(), paths.clone(), external.clone());
                            items.push(HostedMenuItem::action(HostedAction::new(
                                format!("全部在{}运行", target.label_zh()),
                                move |cx| {
                                    execute_compound_group(&group, &paths, Some(target), &external, &win, cx);
                                },
                            )));
                        }
                        let owner = cx.weak_entity();
                        let (workspace, group) = (workspace.clone(), group.clone());
                        items.push(HostedMenuItem::Separator);
                        items.push(
                            HostedMenuItem::action(HostedAction::new("删除联调组", move |cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.change_commands("已删除联调组", cx, |cfg| {
                                        if !cfg.compound_commands_for_workspace(&workspace).contains(&group) {
                                            return Err(std::io::Error::other("联调组已变动，请重新选择"));
                                        }
                                        cfg.remove_compound_command(&workspace, &group.id);
                                        Ok(())
                                    });
                                });
                            }))
                            .with_icon("icons/trash.svg"),
                        );
                        let _ = this.context.window.open_menu(e.position, items, cx);
                    }),
                ),
            );
        }
        Some(row)
    }
}
