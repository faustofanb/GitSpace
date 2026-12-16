//! Scoped command editing, saved groups and commit-message formats.

use super::*;
use std::collections::BTreeSet;

/// Use a readable stack name without hiding custom manifest kinds.
fn scope_name(scope: &CommandPresetScope) -> String {
    match scope {
        CommandPresetScope::Stack(kind) => PRESET_STACK_KINDS
            .iter()
            .find(|(key, _)| key == kind)
            .map(|(_, label)| (*label).to_owned())
            .unwrap_or_else(|| kind.clone()),
        CommandPresetScope::Repo(key) => format!("仓库 · {key}"),
        CommandPresetScope::Manifest => "项目清单".into(),
    }
}

impl GitSpaceSettingsView {
    /// Include configured scopes that are not open, and loaded repos with no presets yet.
    fn open_preset_scopes(&self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        let mut repos: BTreeSet<_> = state.settings.repo_id_command_presets.keys().cloned().collect();
        let mut stacks: BTreeSet<_> = state.settings.repo_command_presets.keys().cloned().collect();
        for ws in state.workspaces.values() {
            for repo in &ws.config.repositories {
                repos.insert(GitSpaceSettings::repo_preset_key(&ws.config.id, &repo.id));
                stacks.insert(repo.kind.clone());
            }
        }
        let mut scopes = Vec::new();
        for &(kind, _) in PRESET_STACK_KINDS {
            stacks.remove(kind);
            scopes.push(CommandPresetScope::Stack(kind.to_owned()));
        }
        scopes.extend(stacks.into_iter().map(CommandPresetScope::Stack));
        scopes.extend(repos.into_iter().map(CommandPresetScope::Repo));
        let mut items = vec![HostedMenuItem::Header("保存范围".into())];
        for scope in scopes {
            let owner = cx.weak_entity();
            let selected = scope == self.preset_scope;
            let mut item = HostedMenuItem::action(HostedAction::new(scope_name(&scope), move |cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.preset_scope = scope.clone();
                    cx.notify();
                });
            }));
            if selected {
                item = item.with_icon("icons/check.svg");
            }
            items.push(item);
        }
        let _ = self.context.host.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// Only publish changes accepted by both the current configuration and disk.
    fn persist_command(
        &mut self,
        notice: &'static str,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut GitSpaceSettings) -> std::io::Result<()>,
    ) -> bool {
        let result = self.state.update(cx, |s, cx| {
            let result = s.save_command_change(change);
            if result.is_ok() {
                cx.notify();
            }
            result
        });
        let ok = result.is_ok();
        self.saved_notice = Some(match result {
            Ok(()) => {
                notify_gitspace_changed(cx);
                notice.into()
            }
            Err(err) => format!("保存失败：{err}").into(),
        });
        cx.notify();
        ok
    }

    /// An edit retains its original index and contents, even when moved to a different scope.
    fn edit_preset(
        &mut self,
        editing: Option<(CommandPresetScope, usize, CommandPreset)>,
        cx: &mut Context<Self>,
    ) {
        let preset = editing.as_ref().map(|(_, _, p)| p);
        self.preset_run_target = preset.map(|p| p.target).unwrap_or_default();
        for (input, value) in [
            (&self.preset_cmd_input, preset.map(|p| &p.command)),
            (&self.preset_label_input, preset.map(|p| &p.label)),
            (&self.preset_dir_input, preset.map(|p| &p.working_dir)),
        ] {
            input.update(cx, |i, cx| i.set_text(value.cloned().unwrap_or_default(), cx));
        }
        self.preset_editing = editing;
        cx.notify();
    }

    /// Preserve the draft on invalid data, concurrent edits, and write failures.
    fn save_preset(&mut self, cx: &mut Context<Self>) {
        let command = self.preset_cmd_input.read(cx).text().trim().to_owned();
        let label = self.preset_label_input.read(cx).text().trim();
        let preset = CommandPreset {
            label: if label.is_empty() {
                GitSpaceSettings::suggest_label_for_command(&command)
            } else {
                label.to_owned()
            },
            command,
            target: self.preset_run_target,
            pinned: true,
            working_dir: self.preset_dir_input.read(cx).text().trim().to_owned(),
        };
        let scope = self.preset_scope.clone();
        let editing = self.preset_editing.clone();
        if self.persist_command("已保存命令", cx, |cfg| {
            cfg.save_command_edit(&scope, editing.as_ref(), preset)
        }) {
            self.edit_preset(None, cx);
        }
    }

    /// Keep one scope visible at a time; neither a long path nor a long command squeezes the actions.
    pub(super) fn preset_card(&self, cfg: &GitSpaceSettings, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.context.theme;
        let editing = self.preset_editing.is_some();
        let moving = self.preset_editing.as_ref().is_some_and(|(scope, _, _)| scope != &self.preset_scope);
        let label = if moving {
            "移动并保存"
        } else if editing {
            "保存修改"
        } else {
            "添加命令"
        };
        let target = self.preset_run_target;
        let toolbar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(design::dropdown_trigger(
                "gs_preset_scope",
                None,
                scope_name(&self.preset_scope),
                None,
                true,
                "选择通用、技术栈或仓库范围",
                theme,
                cx,
                |this, _, bounds, _, cx| this.open_preset_scopes(bounds, cx),
            ))
            .child(design::compact_action(
                "gs_preset_terminal",
                Some("icons/terminal.svg"),
                target.label_zh(),
                false,
                false,
                false,
                Some("切换运行终端".into()),
                theme,
                cx,
                |this, _, _, cx| {
                    this.preset_run_target = this.preset_run_target.toggle();
                    cx.notify();
                },
            ))
            .child(design::compact_action(
                "gs_preset_save",
                None,
                label,
                true,
                false,
                false,
                None,
                theme,
                cx,
                |this, _, _, cx| this.save_preset(cx),
            ))
            .child(design::compact_action(
                "gs_preset_clear",
                None,
                if editing { "取消" } else { "清空" },
                false,
                false,
                false,
                None,
                theme,
                cx,
                |this, _, _, cx| this.edit_preset(None, cx),
            ));
        let mut card = settings_card("gs_sec_cmd_presets", "快捷命令", theme).child(
            div()
                .px_2()
                .pb_2()
                .flex()
                .flex_col()
                .gap_2()
                .child(toolbar)
                .child(self.preset_label_input.clone())
                .child(self.preset_cmd_input.clone())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(self.preset_dir_input.clone()))
                        .child(design::compact_action(
                            "gs_cmd_pick",
                            None,
                            "选目录",
                            false,
                            false,
                            false,
                            None,
                            theme,
                            cx,
                            |this, _, _, cx| {
                                let dir = PathBuf::from(this.preset_dir_input.read(cx).text().trim());
                                crate::state::pick_command_directory(
                                    &this.preset_dir_input,
                                    (dir.is_absolute() && dir.is_dir()).then_some(dir),
                                    cx,
                                );
                            },
                        ))
                        .child(design::compact_action(
                            "gs_cmd_reset",
                            None,
                            "默认",
                            false,
                            false,
                            false,
                            Some("清空固定目录，跟随工作树或仓库".into()),
                            theme,
                            cx,
                            |this, _, _, cx| this.preset_dir_input.update(cx, |i, cx| i.set_text("", cx)),
                        )),
                ),
        );
        let presets = match &self.preset_scope {
            CommandPresetScope::Repo(key) => cfg.repo_id_command_presets.get(key),
            CommandPresetScope::Stack(key) => cfg.repo_command_presets.get(key),
            CommandPresetScope::Manifest => None,
        };
        let mut rows = presets.into_iter().flatten().enumerate().collect::<Vec<_>>();
        rows.sort_by_key(|(_, preset)| !preset.pinned);
        if rows.is_empty() {
            card = card.child(
                div()
                    .px_2()
                    .text_size(theme.ui_text(12.0))
                    .text_color(theme.colors.foreground.secondary)
                    .child("此范围暂无命令。切换上方范围可查看其他预设。"),
            );
        }
        for (idx, preset) in rows {
            let edit = (self.preset_scope.clone(), idx, preset.clone());
            let (pin_scope, _, pin_preset) = edit.clone();
            let (del_scope, _, del_preset) = edit.clone();
            let folder =
                if preset.working_dir.is_empty() { "跟随工作树或仓库" } else { &preset.working_dir };
            let actions = div()
                .flex()
                .items_center()
                .gap_1()
                .child(design::icon_toolbar_btn(
                    format!("gs_pin_{idx}"),
                    "icons/pin.svg",
                    if preset.pinned { "取消置顶" } else { "置顶" },
                    preset.pinned,
                    theme,
                    cx,
                    move |this, _, _, cx| {
                        if this.persist_command("已更新置顶状态", cx, |cfg| {
                            cfg.ensure_command_current(&pin_scope, idx, &pin_preset)?;
                            cfg.toggle_pin_command_preset(&pin_scope, idx);
                            Ok(())
                        }) && let Some((scope, i, old)) = &mut this.preset_editing
                            && scope == &pin_scope
                            && *i == idx
                            && old == &pin_preset
                        {
                            old.pinned = !old.pinned;
                        }
                    },
                ))
                .child(design::icon_toolbar_btn(
                    format!("gs_edit_{idx}"),
                    "icons/pencil.svg",
                    "编辑命令、目录和终端",
                    self.preset_editing.as_ref() == Some(&edit),
                    theme,
                    cx,
                    move |this, _, _, cx| this.edit_preset(Some(edit.clone()), cx),
                ))
                .child(design::icon_toolbar_btn(
                    format!("gs_remove_{idx}"),
                    "icons/trash.svg",
                    "删除命令",
                    false,
                    theme,
                    cx,
                    move |this, _, _, cx| {
                        if this.persist_command("已删除命令", cx, |cfg| {
                            cfg.ensure_command_current(&del_scope, idx, &del_preset)?;
                            cfg.remove_command_preset(&del_scope, idx);
                            Ok(())
                        }) && let Some((scope, i, _)) = &mut this.preset_editing
                            && scope == &del_scope
                        {
                            if *i == idx {
                                this.edit_preset(None, cx);
                            } else if *i > idx {
                                *i -= 1;
                            }
                        }
                    },
                ));
            card = card.child(
                div()
                    .border_t_1()
                    .border_color(theme.colors.stroke.subtle)
                    .p_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme.ui_text(12.0))
                            .text_color(theme.colors.foreground.secondary)
                            .child(
                                div()
                                    .text_color(theme.colors.foreground.primary)
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(format!("{} · {}", preset.label, preset.target.label_zh())),
                            )
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(preset.command.clone()),
                            )
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(format!("目录：{folder}")),
                            ),
                    )
                    .child(actions),
            );
        }
        card.into_any_element()
    }

    /// Display each saved step separately so its working directory remains identifiable.
    pub(super) fn compound_card(&self, cfg: &GitSpaceSettings, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.context.theme;
        let mut card = settings_card("gs_sec_compound_cmds", "联调组", theme);
        if cfg.compound_commands.values().all(Vec::is_empty) {
            card = card.child(
                div()
                    .px_2()
                    .text_size(theme.ui_text(12.0))
                    .text_color(theme.colors.foreground.secondary)
                    .child("在 AI 工作区的「终端命令」中保存联调组。"),
            );
        }
        for (workspace, groups) in &cfg.compound_commands {
            for (idx, group) in groups.iter().enumerate() {
                let key = workspace.clone();
                let old = group.clone();
                let mut row = div()
                    .border_t_1()
                    .border_color(theme.colors.stroke.subtle)
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_size(theme.ui_text(12.0))
                    .text_color(theme.colors.foreground.secondary)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .text_color(theme.colors.foreground.primary)
                                    .child(format!("{workspace} · {}", group.label)),
                            )
                            .child(design::icon_toolbar_btn(
                                format!("gs_remove_group_{workspace}_{idx}"),
                                "icons/trash.svg",
                                "删除联调组",
                                false,
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    this.persist_command("已移除联调组", cx, |cfg| {
                                        if !cfg.compound_commands_for_workspace(&key).contains(&old) {
                                            return Err(std::io::Error::other("联调组已变动，请重新选择"));
                                        }
                                        cfg.remove_compound_command(&key, &old.id);
                                        Ok(())
                                    });
                                },
                            )),
                    );
                for step in &group.steps {
                    let dir = if step.working_dir.is_empty() { "默认目录" } else { &step.working_dir };
                    row = row.child(div().child(format!(
                        "{} · {dir} · {}：{}",
                        step.repo_id,
                        step.target.label_zh(),
                        step.command
                    )));
                }
                card = card.child(row);
            }
        }
        card.into_any_element()
    }

    /// Built-in formats never overwrite the user's editable multiline template.
    pub(super) fn commit_template_card(&self, cfg: &GitSpaceSettings, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.context.theme;
        let scale = UiScale::current(cx);
        let mut formats = div().px_2().py_1().flex().flex_wrap().items_center().gap(px(5.0));
        for (i, preset) in [
            CommitMessagePreset::ConventionalWithReq,
            CommitMessagePreset::ConventionalSimple,
            CommitMessagePreset::ReqPrefix,
            CommitMessagePreset::MultilineDetailed,
            CommitMessagePreset::Custom,
        ]
        .into_iter()
        .enumerate()
        {
            formats = formats.child(design::compact_action(
                format!("gs_commit_format_{i}"),
                None,
                preset.label_zh(),
                false,
                cfg.commit_message_preset == preset,
                false,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    let mut cfg = this.state.read(cx).settings.clone();
                    cfg.commit_message_preset = preset;
                    this.persist_fields(cfg, "已切换提交格式", false, cx);
                },
            ));
        }
        let mut card = settings_card("gs_sec_commit_fmt", "提交说明", theme).child(formats);
        if cfg.commit_message_preset == CommitMessagePreset::Custom {
            card = card.child(
                div()
                    .px_2()
                    .py_1()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(theme.ui_text(11.5))
                            .text_color(theme.colors.foreground.secondary)
                            .child("占位符：{type}  {scope}  {title}  {req_id}  {repo}  {files_summary}"),
                    )
                    .child(self.commit_template_input.clone())
                    .child(div().flex().child(design::compact_action(
                        "gs_commit_tpl_save",
                        None,
                        "保存模板",
                        true,
                        false,
                        false,
                        None,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            let mut cfg = this.state.read(cx).settings.clone();
                            let template = this.commit_template_input.read(cx).text();
                            if template.trim().is_empty() {
                                this.saved_notice = Some("保存失败：模板不能为空".into());
                                cx.notify();
                                return;
                            }
                            cfg.commit_message_template = template.to_owned();
                            this.persist_fields(cfg, "已保存提交模板", false, cx);
                        },
                    ))),
            );
        } else {
            card = card.child(
                div()
                    .px_2()
                    .py_1()
                    .text_size(theme.ui_text(12.0))
                    .text_color(theme.colors.foreground.secondary)
                    .child(cfg.active_commit_template()),
            );
        }
        card.child(
            settings_toggle_row(
                "cfg_commit_multiline",
                "多行编辑与自动换行",
                cfg.commit_message_multiline,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    let mut cfg = this.state.read(cx).settings.clone();
                    cfg.commit_message_multiline = !cfg.commit_message_multiline;
                    this.persist_fields(cfg, "已更新提交框", false, cx);
                }),
            ),
        )
        .child(
            settings_toggle_row(
                "cfg_commit_include_req",
                "自动附带需求编号",
                cfg.commit_message_include_req_id,
                theme,
                scale,
            )
            .on_activate(
                false,
                ControlActivation::Action,
                cx.listener(|this, _, _, cx| {
                    let mut cfg = this.state.read(cx).settings.clone();
                    cfg.commit_message_include_req_id = !cfg.commit_message_include_req_id;
                    this.persist_fields(cfg, "已更新提交格式", false, cx);
                }),
            ),
        )
        .into_any_element()
    }
}
