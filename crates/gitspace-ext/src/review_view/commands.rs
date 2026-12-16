//! Quick commands share workspace presets and always resolve against the task checkout.
use super::*;
use crate::state::execute_bound_command;
use gitspace_workspace::{
    CommandPreset, CommandPresetScope, CommandRunTarget, GitSpaceSettings, command_directory,
};

/// A preview can be edited before dispatch, including the launch directory and terminal.
pub(super) struct CommandEditor {
    repo: CommitTarget,
    original: Option<(CommandPresetScope, usize, CommandPreset)>,
    label: Entity<TextInput>,
    command: Entity<TextInput>,
    directory: Entity<TextInput>,
    target: CommandRunTarget,
}

impl CommandEditor {
    /// Keep normal typing out of review keyboard shortcuts.
    pub(super) fn focused(&self, window: &Window, cx: &App) -> bool {
        [&self.label, &self.command, &self.directory]
            .iter()
            .any(|input| input.read(cx).focus_handle().is_focused(window))
    }
}

/// Show a repository-specific override first, then stack suggestions and pinned extras.
fn shortcuts(
    settings: &GitSpaceSettings,
    repo: &CommitTarget,
    kind: &str,
    has_lamp_boot: bool,
    checks: &[String],
    setup: &[String],
) -> Vec<CommandPreset> {
    let key = GitSpaceSettings::repo_preset_key(&repo.workspace_id, &repo.repo_id);
    let saved = settings
        .repo_id_command_presets
        .get(&key)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut output = Vec::new();
    let defaults = match kind {
        "java-maven" => Some([
            "mvn -B -T 4 clean install -DskipTests -Dmaven.test.skip=true",
            if has_lamp_boot {
                "java -jar ./lamp-support/lamp-boot-server/target/lamp-boot-server.jar"
            } else {
                "mvn spring-boot:run"
            },
        ]),
        k if k.starts_with("pnpm") => Some(["pnpm install", "pnpm dev"]),
        _ => None,
    };
    if let Some(pair) = defaults {
        for (label, command) in ["编译安装", "运行"].into_iter().zip(pair) {
            let choice = saved
                .iter()
                .find(|p| p.label == label)
                .cloned()
                .unwrap_or_else(|| CommandPreset {
                    label: label.into(),
                    command: command.into(),
                    working_dir: String::new(),
                    target: CommandRunTarget::Embedded,
                    pinned: false,
                });
            output.push(choice);
        }
    }
    for cmd in settings.resolve_commands_for_repo(
        Some(&repo.workspace_id),
        Some(&repo.repo_id),
        kind,
        checks,
        setup,
    ) {
        let p = cmd.preset;
        if (p.pinned || matches!(cmd.scope, CommandPresetScope::Repo(_)) || output.is_empty())
            && !output.iter().any(|old| {
                old.command == p.command
                    && old.working_dir == p.working_dir
                    && old.target == p.target
            })
        {
            output.push(p);
        }
    }
    output
}

/// Create an editable, single-line command field without shell interpretation.
fn field(text: String, hint: &'static str, cx: &mut Context<AiReviewView>) -> Entity<TextInput> {
    cx.new(|cx| {
        let mut input = TextInput::new_inert(
            TextInputOptions {
                placeholder: hint.into(),
                ..Default::default()
            },
            cx,
        );
        input.set_text(text, cx);
        input
    })
}

impl AiReviewView {
    /// Editing a suggestion saves a private copy for this workspace and repository.
    fn edit_shortcut(
        &mut self,
        repo: CommitTarget,
        preset: Option<CommandPreset>,
        cx: &mut Context<Self>,
    ) {
        if !self.commit_repos.contains(&repo) {
            return;
        }
        let key = GitSpaceSettings::repo_preset_key(&repo.workspace_id, &repo.repo_id);
        let p = preset.unwrap_or_else(|| CommandPreset {
            label: String::new(),
            command: String::new(),
            working_dir: String::new(),
            target: Default::default(),
            pinned: true,
        });
        let original = self
            .state_entity
            .read(cx)
            .settings
            .repo_id_command_presets
            .get(&key)
            .and_then(|list| list.iter().position(|item| item == &p))
            .map(|i| (CommandPresetScope::Repo(key), i, p.clone()));
        self.debug_editor = Some(CommandEditor {
            repo,
            original,
            target: p.target,
            label: field(p.label, "名称", cx),
            command: field(p.command, "单行命令", cx),
            directory: field(p.working_dir, "目录留空跟随需求工作树，可填相对路径", cx),
        });
        cx.notify();
    }

    /// Reject stale edits from another window. A failed write keeps the editor open.
    fn save_shortcut(&mut self, remove: bool, cx: &mut Context<Self>) {
        let Some(ed) = &self.debug_editor else {
            return;
        };
        if !self.commit_repos.contains(&ed.repo) {
            return;
        }
        let key = GitSpaceSettings::repo_preset_key(&ed.repo.workspace_id, &ed.repo.repo_id);
        let preset = CommandPreset {
            label: ed.label.read(cx).text().trim().to_owned(),
            command: ed.command.read(cx).text().trim().to_owned(),
            working_dir: ed.directory.read(cx).text().trim().to_owned(),
            target: ed.target,
            pinned: true,
        };
        let old = ed.original.clone();
        let res = self.state_entity.update(cx, |state, cx| {
            state.save_command_change(|settings| {
                if remove {
                    if let Some((scope, i, expected)) = &old {
                        settings.ensure_command_current(scope, *i, expected)?;
                        settings.remove_command_preset(scope, *i);
                    }
                    return Ok(());
                }
                if preset.label.is_empty()
                    || settings
                        .repo_id_command_presets
                        .get(&key)
                        .is_some_and(|items| {
                            items.iter().enumerate().any(|(i, p)| {
                                p.label == preset.label && old.as_ref().is_none_or(|o| o.1 != i)
                            })
                        })
                {
                    return Err(std::io::Error::other("请填写本仓唯一的命令名称"));
                }
                settings.save_command_edit(&CommandPresetScope::Repo(key), old.as_ref(), preset)
            })?;
            cx.notify();
            Ok::<_, std::io::Error>(())
        });
        match res {
            Ok(()) => self.debug_editor = None,
            Err(err) => {
                let _ = self.context.window.notify(format!("保存失败 · {err}"), cx);
            }
        }
        cx.notify();
    }

    /// Recheck the selected requirement, checkout and displayed preset immediately before sending.
    fn launch_shortcut(&self, repo: &CommitTarget, p: &CommandPreset, cx: &mut Context<Self>) {
        let state = self.state_entity.read(cx);
        let valid = state
            .workspace_for_path(self.context.repository.workdir())
            .is_some_and(|ws| {
                ws.config.id == repo.workspace_id
                    && state.active_req_id(ws).as_ref() == Some(&repo.req_id)
                    && ws.overview.active_tasks.iter().any(|t| {
                        t.req_id == repo.req_id
                            && t.repos.iter().any(|r| {
                                r.repo_id == repo.repo_id && r.worktree_path == repo.worktree
                            })
                    })
                    && ws.config.find_repo(&repo.repo_id).is_some_and(|cfg| {
                        shortcuts(
                            &state.settings,
                            repo,
                            &cfg.kind,
                            self.lamp_boot_repos.contains(&repo.repo_id),
                            &cfg.typecheck_commands,
                            &cfg.worktree_setup_commands,
                        )
                        .contains(p)
                    })
            });
        if !valid
            || !self.commit_repos.contains(repo)
            || (self.commit_target.as_ref() != Some(repo) && !self.debug_all)
        {
            let _ = self
                .context
                .window
                .notify("需求、仓库或命令已变化，请重新核对", cx);
            return;
        }
        let app = state.settings.external_terminal_app.clone();
        let title = format!("{} · {}", repo.repo_id, p.label);
        execute_bound_command(
            &repo.worktree,
            &p.working_dir,
            Some(&p.command),
            Some(&title),
            p.target,
            &app,
            &self.context.window,
            cx,
        );
    }

    /// Keep command text, resolved folder and launch target together. Only the named button executes.
    pub(super) fn command_panel(
        &self,
        theme: AppTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut panel = div()
            .id("review_commands")
            .max_h(px(184.))
            .overflow_y_scroll()
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.colors.stroke.subtle)
            .bg(theme.colors.surface.panel)
            .text_size(theme.ui_text(11.5))
            .px_2()
            .py_1();
        if let Some(ed) = &self.debug_editor {
            let mut actions = div()
                .flex()
                .items_center()
                .gap_1()
                .child(format!(
                    "{} / {} 专属",
                    ed.repo.workspace_id, ed.repo.repo_id
                ))
                .child(div().w(px(118.)).child(ed.label.clone()))
                .child(div().min_w_0().flex_1().child(ed.directory.clone()))
                .child(design::compact_action(
                    "review_cmd_target",
                    None,
                    ed.target.label_zh(),
                    false,
                    false,
                    false,
                    None,
                    theme,
                    cx,
                    |this, _, _, cx| {
                        if let Some(ed) = &mut this.debug_editor {
                            ed.target = ed.target.toggle();
                        }
                        cx.notify();
                    },
                ));
            if ed.original.is_some() {
                actions = actions.child(design::compact_action(
                    "review_cmd_delete",
                    None,
                    "移除专属",
                    false,
                    false,
                    true,
                    Some("移除本仓预设，保留默认建议".into()),
                    theme,
                    cx,
                    |this, _, _, cx| this.save_shortcut(true, cx),
                ));
            }
            return panel.child(actions).child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pt_1()
                    .child(div().min_w_0().flex_1().child(ed.command.clone()))
                    .child(design::compact_action(
                        "review_cmd_save",
                        None,
                        "保存",
                        true,
                        false,
                        false,
                        None,
                        theme,
                        cx,
                        |this, _, _, cx| this.save_shortcut(false, cx),
                    ))
                    .child(design::compact_action(
                        "review_cmd_cancel",
                        None,
                        "取消",
                        false,
                        false,
                        false,
                        None,
                        theme,
                        cx,
                        |this, _, _, cx| {
                            this.debug_editor = None;
                            cx.notify();
                        },
                    )),
            );
        }
        for (idx, repo) in self.commit_repos.iter().enumerate() {
            if !self.debug_all && Some(repo) != self.commit_target.as_ref() {
                continue;
            }
            let state = self.state_entity.read(cx);
            let Some(cfg) = state
                .workspace_for_path(self.context.repository.workdir())
                .and_then(|ws| ws.config.find_repo(&repo.repo_id))
            else {
                continue;
            };
            let commands = shortcuts(
                &state.settings,
                repo,
                &cfg.kind,
                self.lamp_boot_repos.contains(&repo.repo_id),
                &cfg.typecheck_commands,
                &cfg.worktree_setup_commands,
            );
            let add_repo = repo.clone();
            let mut header = div()
                .flex()
                .gap_1()
                .items_center()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(repo.repo_id.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(theme.colors.foreground.secondary)
                        .child(repo.worktree.display().to_string()),
                )
                .child(design::compact_action(
                    format!("add_cmd_{idx}"),
                    None,
                    "＋ 命令",
                    false,
                    false,
                    false,
                    None,
                    theme,
                    cx,
                    move |this, _, _, cx| this.edit_shortcut(add_repo.clone(), None, cx),
                ));
            if self.commit_repos.len() > 1 && (!self.debug_all || idx == 0) {
                header = header.child(design::compact_action(
                    "cmd_preview_all",
                    None,
                    if self.debug_all {
                        "仅当前仓"
                    } else {
                        "预览各仓"
                    },
                    false,
                    self.debug_all,
                    false,
                    None,
                    theme,
                    cx,
                    |this, _, _, cx| {
                        this.debug_all = !this.debug_all;
                        cx.notify();
                    },
                ));
            }
            panel = panel.child(header);
            for (i, p) in commands.into_iter().enumerate() {
                let run_repo = repo.clone();
                let edit_repo = repo.clone();
                let launch = p.clone();
                let cwd = command_directory(&repo.worktree, &p.working_dir);
                let dir = if p.working_dir.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", cwd.display())
                };
                panel = panel.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .py(px(1.))
                        .child(design::compact_action(
                            format!("run_cmd_{idx}_{i}"),
                            None,
                            format!("▶ {}", p.label),
                            false,
                            false,
                            false,
                            Some(
                                format!("{} · {} · {}", repo.repo_id, cwd.display(), p.command)
                                    .into(),
                            ),
                            theme,
                            cx,
                            move |this, _, _, cx| this.launch_shortcut(&run_repo, &launch, cx),
                        ))
                        .child(div().flex_1().min_w_0().child(p.command.clone()))
                        .child(
                            div()
                                .text_color(theme.colors.foreground.secondary)
                                .child(format!("{}{dir}", p.target.label_zh())),
                        )
                        .child(design::compact_action(
                            format!("edit_cmd_{idx}_{i}"),
                            None,
                            "配置",
                            false,
                            false,
                            false,
                            None,
                            theme,
                            cx,
                            move |this, _, _, cx| {
                                this.edit_shortcut(edit_repo.clone(), Some(p.clone()), cx)
                            },
                        )),
                );
            }
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Defaults reflect the requested toolchains. Saved bindings follow a new task checkout.
    #[test]
    fn repo_shortcuts_use_bound_checkout_and_isolate_overrides() {
        let mut cfg = GitSpaceSettings::default();
        let mut repo = CommitTarget {
            workspace_id: "haomei".into(),
            req_id: "r1".into(),
            repo_id: "backend".into(),
            worktree: "/r1/backend".into(),
        };
        let generic = shortcuts(&cfg, &repo, "java-maven", false, &[], &[]);
        assert_eq!(generic[1].command, "mvn spring-boot:run");
        let list = shortcuts(&cfg, &repo, "java-maven", true, &[], &[]);
        assert_eq!(
            list[0].command,
            "mvn -B -T 4 clean install -DskipTests -Dmaven.test.skip=true"
        );
        assert_eq!(
            list[1].command,
            "java -jar ./lamp-support/lamp-boot-server/target/lamp-boot-server.jar"
        );
        let mut run = list[1].clone();
        run.command = "java -jar server.jar".into();
        run.working_dir = "target".into();
        run.target = CommandRunTarget::External;
        cfg.save_command_edit(
            &CommandPresetScope::Repo(GitSpaceSettings::repo_preset_key("haomei", "backend")),
            None,
            run.clone(),
        )
        .unwrap();
        repo.worktree = "/r2/backend".into();
        repo.req_id = "r2".into();
        let saved = shortcuts(&cfg, &repo, "java-maven", true, &[], &[]);
        assert_eq!(saved[1], run);
        assert_eq!(
            command_directory(&repo.worktree, &saved[1].working_dir),
            PathBuf::from("/r2/backend/target")
        );
        repo.repo_id = "mes-pad".into();
        let front = shortcuts(&cfg, &repo, "pnpm-uniapp", false, &[], &[]);
        assert_eq!(front[0].command, "pnpm install");
        assert_eq!(front[1].command, "pnpm dev");
        assert!(!front.contains(&run));
    }
}
