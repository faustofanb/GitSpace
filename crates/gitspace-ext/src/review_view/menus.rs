use super::*;

impl AiReviewView {
    /// Use the same worktree in the list, diff, commands and commit drawer.
    pub(super) fn open_commit_repo_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let mut items = Vec::new();
        for target in &self.commit_repos {
            let owner = cx.weak_entity();
            let selected = self.commit_target.as_ref() == Some(target);
            let target = target.clone();
            let (staged, total) = self.staged_count_for_repo(&target.repo_id);
            let work = self.repo_files(&target.repo_id).filter(|f| f.unstaged).count();
            let done = self.repo_files(&target.repo_id).filter(|f| f.reviewed).count();
            let label = format!("{} · 处理 {done}/{total} · 未暂存 {work} · 已暂存 {staged}", target.repo_id);
            let item = HostedMenuItem::action(HostedAction::new(label, move |cx| {
                let _ = owner.update(cx, |this, cx| this.switch_commit_target(Some(target.clone()), cx));
            }));
            items.push(if selected { item.with_icon("icons/check.svg") } else { item });
        }
        if !items.is_empty() {
            let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
        }
    }

    pub(super) fn open_worktree_app_menu(
        &mut self,
        worktree_path: PathBuf,
        repo_kind: String,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let (pref_editor, backup_editor, ext_git) = {
            let s = self.state_entity.read(cx);
            (
                resolve_editor_for_repo_kind(&s.settings, &repo_kind),
                s.settings.backup_editor_app.clone(),
                s.settings.external_git_app.clone(),
            )
        };
        let mut items = vec![HostedMenuItem::Header("用本机软件打开此工作树".into())];
        items.extend(build_open_with_app_items(
            worktree_path,
            Some(&pref_editor),
            Some(&backup_editor),
            Some(&ext_git),
            Some(self.context.window.clone()),
        ));
        let _ = self
            .context
            .window
            .open_menu(design::anchor_below(bounds), items, cx);
    }

    /// Native dropdown menu for switching active REQ tasks (enriched with Praxis status & aggregation link).
    pub(super) fn open_task_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let workdir = self.context.repository.workdir().to_path_buf();
        let (agg_label, tasks): (String, Vec<(String, String, String, Option<String>, usize, usize)>) = {
            let s = self.state_entity.read(cx);
            let agg_lbl = s.settings.aggregation_rule.mode.short_label_zh().to_string();
            let list = s
                .workspace_for_path(&workdir)
                .map(|ws| {
                    ws.overview
                        .active_tasks
                        .iter()
                        .map(|t| {
                            (
                                ws.config.id.clone(),
                                t.req_id.clone(),
                                t.title.clone(),
                                t.praxis.as_ref().map(|p| p.status_label_zh.clone()),
                                t.repos.len(),
                                t.total_dirty_files,
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            (agg_lbl, list)
        };

        let cur_req = self.bundle.as_ref().map(|b| b.req_id.clone());
        let mut items = vec![HostedMenuItem::Header(
            format!("切换跨仓需求（规则：{agg_label}）").into(),
        )];
        if tasks.is_empty() {
            items.push(
                HostedMenuItem::action(HostedAction::new("当前聚合规则下暂无匹配工作树", |_| {}))
                    .disabled(true),
            );
        } else {
            for (ws_id, req_id, title, status_zh, repo_cnt, dirty) in tasks {
                let is_cur = cur_req.as_deref() == Some(req_id.as_str());
                let short_title: String = title.chars().take(22).collect();
                let st_prefix = status_zh
                    .map(|s| format!("[{s}] "))
                    .unwrap_or_default();
                let lbl = format!("{st_prefix}{req_id} · {short_title}  ({repo_cnt} 仓 / {dirty} 改)");
                let owner = cx.weak_entity();
                let mut entry = HostedMenuItem::action(HostedAction::new(lbl, move |cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.state_entity.update(cx, |s, cx| {
                            s.selected_req.insert(ws_id.clone(), req_id.clone());
                            cx.notify();
                        });
                        this.reload_bundle(cx);
                    });
                }));
                if is_cur {
                    entry = entry.with_icon("icons/check.svg");
                }
                items.push(entry);
            }
        }
        let (known_ws, cur_ws_root) = {
            let s = self.state_entity.read(cx);
            (s.known_workspaces.clone(), s.find_workspace_root(&workdir))
        };
        let sibling_ws: Vec<_> = known_ws
            .into_iter()
            .filter(|kw| cur_ws_root.as_ref() != Some(&kw.root_dir))
            .collect();
        if !sibling_ws.is_empty() {
            items.push(HostedMenuItem::Separator);
            items.push(HostedMenuItem::Header("快速切换其他工作区".into()));
            let preserve = extension_id()
                .contribution(AI_REVIEW_VIEW)
                .ok()
                .map(gitcomet_extension_api::ViewTarget::Extension);
            for kw in sibling_ws {
                let win_sw = self.context.window.clone();
                let dir = kw.root_dir.clone();
                let pv = preserve.clone();
                items.push(
                    HostedMenuItem::action(HostedAction::new(
                        format!("{} · {} ({} 仓)", kw.id, kw.name, kw.repo_count),
                        move |cx| {
                            if let Err(err) = switch_to_workspace(dir.clone(), &win_sw, pv.clone(), cx) {
                                let _ = win_sw.notify(err, cx);
                            }
                        },
                    ))
                    .with_icon("icons/folder.svg"),
                );
            }
            let win_pick = self.context.window.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new("选择其他聚合目录…", move |cx| {
                    prompt_and_switch_workspace(win_pick.clone(), preserve.clone(), cx);
                }))
                .with_icon("icons/folder_plus.svg"),
            );
        }

        items.push(HostedMenuItem::Separator);
        let win_cfg = self.context.window.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("需求与工作树…", move |cx| {
                if let Ok(cid) = extension_id().contribution(SETTINGS_WORKFLOW_PAGE) {
                    let _ = win_cfg.open_settings_at(SettingsTarget::Extension(cid), cx);
                }
            }))
            .with_icon("icons/git_worktree.svg"),
        );
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// Unified View / Scope / Grouping / Engine dropdown menu (replaces 5 separate toolbar buttons).
    pub(super) fn open_view_options_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let mk_scope = |label: &'static str, target: ReviewScope, cur: ReviewScope, turn_on: bool| {
            let o = owner.clone();
            let item = HostedMenuItem::action(HostedAction::new(label, move |cx| {
                let _ = o.update(cx, |this, cx| {
                    this.selected_turn_filter = None;
                    this.scope = target;
                    this.reload_bundle(cx);
                });
            }));
            if !turn_on && cur == target { item.with_icon("icons/check.svg") } else { item }
        };
        let mk_grp = |label: &'static str, target: FileListGrouping, cur: FileListGrouping| {
            let o = owner.clone();
            let item = HostedMenuItem::action(HostedAction::new(label, move |cx| {
                let _ = o.update(cx, |this, cx| {
                    this.grouping = target;
                    cx.notify();
                });
            }));
            if cur == target { item.with_icon("icons/check.svg") } else { item }
        };

        let o_diff = owner.clone();
        let difftastic_item = HostedMenuItem::action(HostedAction::new("语义对比 (Difftastic)", move |cx| {
            let _ = o_diff.update(cx, |this, cx| {
                this.use_difftastic = !this.use_difftastic;
                if let Some(pane) = &this.diff_pane {
                    pane.set_engine_override(
                        Some(if this.use_difftastic {
                            DiffEngine::Difftastic
                        } else {
                            DiffEngine::LineByLine
                        }),
                        cx,
                    );
                }
                cx.notify();
            });
        }));
        let difftastic_item = if self.use_difftastic {
            difftastic_item.with_icon("icons/check.svg")
        } else {
            difftastic_item
        };

        let o_loc = owner.clone();
        let local_item = HostedMenuItem::action(HostedAction::new("过滤本地配置文件 (local_files)", move |cx| {
            let _ = o_loc.update(cx, |this, cx| {
                this.exclude_local_files = !this.exclude_local_files;
                this.reload_bundle(cx);
            });
        }));
        let local_item = if self.exclude_local_files {
            local_item.with_icon("icons/check.svg")
        } else {
            local_item
        };

        let o_unrev = owner.clone();
        let unrev_item = HostedMenuItem::action(HostedAction::new("仅显示未审阅文件", move |cx| {
            let _ = o_unrev.update(cx, |this, cx| {
                this.only_unreviewed = !this.only_unreviewed;
                this.sync_filter(cx);
            });
        }));
        let unrev_item = if self.only_unreviewed {
            unrev_item.with_icon("icons/check.svg")
        } else {
            unrev_item
        };

        let o_tree = owner.clone();
        let tree_item = HostedMenuItem::action(HostedAction::new("树形目录结构展示", move |cx| {
            let _ = o_tree.update(cx, |this, cx| this.toggle_tree_view(cx));
        }));
        let tree_item = if self.tree_view {
            tree_item.with_icon("icons/check.svg")
        } else {
            tree_item
        };

        let o_compact = owner.clone();
        let compact_item = HostedMenuItem::action(HostedAction::new("压缩空目录平展显示", move |cx| {
            let _ = o_compact.update(cx, |this, cx| this.toggle_compact_empty_dirs(cx));
        }));
        let compact_item = if self.compact_empty_dirs {
            compact_item.with_icon("icons/check.svg")
        } else {
            compact_item
        };

        let o_exp = owner.clone();
        let o_col = owner.clone();

        let turn_on = self.selected_turn_filter.is_some();
        let mut items = vec![
            HostedMenuItem::Header("对比范围".into()),
            mk_scope("工作区全部改动", ReviewScope::WorkingTree, self.scope, turn_on),
            mk_scope("仅已暂存改动", ReviewScope::StagedOnly, self.scope, turn_on),
            mk_scope("相对本地模板净改动", ReviewScope::NetAgainstTemplate, self.scope, turn_on),
        ];

        // Per-AI-Turn incremental delta review section!
        items.push(HostedMenuItem::Separator);
        items.push(HostedMenuItem::Header("按 AI 轮次增量对比".into()));
        if self.available_turns.is_empty() {
            let o_snap = owner.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new("拍下第 1 轮 AI 快照（开启增量审阅）", move |cx| {
                    let _ = o_snap.update(cx, |this, cx| this.checkpoint_current_task(cx));
                }))
                .with_icon("icons/clock.svg"),
            );
        } else {
            for t in self.available_turns.iter().rev().take(8) {
                let tn = t.turn_number;
                let files_n: usize = t.repos.iter().map(|r| r.files_changed).sum();
                let short_sum: String = t.summary.chars().take(24).collect();
                let lbl = if short_sum.is_empty() {
                    format!("仅看 Turn #{tn} 增量 ({files_n} 文件)")
                } else {
                    format!("Turn #{tn} · {short_sum} ({files_n} 改)")
                };
                let o_t = owner.clone();
                let is_cur = self.selected_turn_filter == Some(tn);
                let mut item = HostedMenuItem::action(HostedAction::new(lbl, move |cx| {
                    let _ = o_t.update(cx, |this, cx| {
                        this.selected_turn_filter = Some(tn);
                        this.reload_bundle(cx);
                    });
                }));
                if is_cur {
                    item = item.with_icon("icons/check.svg");
                }
                items.push(item);
            }
            let o_snap2 = owner.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new("立即拍一轮新 AI 快照…", move |cx| {
                    let _ = o_snap2.update(cx, |this, cx| this.checkpoint_current_task(cx));
                }))
                .with_icon("icons/plus.svg"),
            );
        }

        items.extend(vec![
            HostedMenuItem::Separator,
            HostedMenuItem::Header("文件分组".into()),
            mk_grp("按聚合子仓", FileListGrouping::ByRepo, self.grouping),
            mk_grp("按风险分级（P0 → P5）", FileListGrouping::RiskBucket, self.grouping),
            mk_grp("全部文件合并", FileListGrouping::FlatPath, self.grouping),
            HostedMenuItem::Separator,
            HostedMenuItem::Header("文件树显示".into()),
            tree_item,
            compact_item,
            HostedMenuItem::action(HostedAction::new("展开全部目录", move |cx| {
                let _ = o_exp.update(cx, |this, cx| this.expand_all_dirs(cx));
            }))
            .with_icon("icons/chevron_down.svg"),
            HostedMenuItem::action(HostedAction::new("折叠全部目录", move |cx| {
                let _ = o_col.update(cx, |this, cx| this.collapse_all_dirs(cx));
            }))
            .with_icon("icons/chevron_right.svg"),
            HostedMenuItem::Separator,
            HostedMenuItem::Header("审阅选项".into()),
            difftastic_item,
            local_item,
            unrev_item,
        ]);
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// AI collaboration & workspace utility overflow menu.
    pub(super) fn open_ai_actions_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let o1 = owner.clone();
        let o2 = owner.clone();
        let o3 = owner.clone();
        let o4 = owner.clone();
        let o5 = owner.clone();
        let o6 = owner.clone();
        let o7 = owner.clone();
        let default_agent = self
            .state_entity
            .read(cx)
            .settings
            .default_ai_agent()
            .cloned();

        let mut items = vec![
            HostedMenuItem::Header("AI 审阅与交付协同".into()),
            HostedMenuItem::action(HostedAction::new("提交前就绪度体检（风险 + 批注 + 暂存）", move |cx| {
                let _ = o5.update(cx, |this, cx| this.run_readiness_check(cx));
            }))
            .with_icon("icons/shield_alert.svg"),
            HostedMenuItem::action(HostedAction::new("AI 生成规范提交说明（填入提交框）", move |cx| {
                let _ = o6.update(cx, |this, cx| {
                    this.show_commit_drawer = true;
                    this.fill_ai_commit_draft(cx);
                });
            }))
            .with_icon("icons/git_commit.svg"),
            HostedMenuItem::action(HostedAction::new("运行当前子仓编译校验（工作区清单）", move |cx| {
                let _ = o7.update(cx, |this, cx| this.run_current_repo_typecheck(cx));
            }))
            .with_icon("icons/check.svg"),
        ];

        items.push(HostedMenuItem::Separator);
        items.push(HostedMenuItem::Header("外部 AI / Agent 引擎".into()));
        if let Some(agent) = default_agent {
            let o_open = owner.clone();
            let o_send = owner.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new(
                    format!("用 {} 打开当前需求工作树", agent.name),
                    move |cx| {
                        let _ = o_open.update(cx, |this, cx| {
                            this.launch_default_agent_on_worktree(false, cx);
                        });
                    },
                ))
                .with_icon("icons/terminal.svg"),
            );
            items.push(
                HostedMenuItem::action(HostedAction::new(
                    format!("发送审阅交接包至 {}（剪贴板 + 启动）", agent.name),
                    move |cx| {
                        let _ = o_send.update(cx, |this, cx| {
                            this.launch_default_agent_on_worktree(true, cx);
                        });
                    },
                ))
                .with_icon("icons/external_link.svg"),
            );
        }
        let win_agent_cfg = self.context.window.clone();
        items.push(
            HostedMenuItem::action(HostedAction::new("配置 AI / Agent 引擎与提交模板…", move |cx| {
                if let Ok(cid) = extension_id().contribution(SETTINGS_REVIEW_PAGE) {
                    let _ = win_agent_cfg.open_settings_at(SettingsTarget::Extension(cid), cx);
                }
            }))
            .with_icon("icons/cog.svg"),
        );

        items.extend(vec![
            HostedMenuItem::Separator,
            HostedMenuItem::action(HostedAction::new("复制 AI 审阅交接包（需求 + 批注 + 体检）", move |cx| {
                let _ = o1.update(cx, |this, cx| this.copy_feedback_prompt(cx));
            }))
            .with_icon("icons/copy.svg"),
            HostedMenuItem::action(HostedAction::new("拍一轮 AI 修改快照（影子轮次）", move |cx| {
                let _ = o2.update(cx, |this, cx| this.checkpoint_current_task(cx));
            }))
            .with_icon("icons/clock.svg"),
            HostedMenuItem::action(HostedAction::new("打开 / 收起 AI 轮次时间线", move |cx| {
                let _ = o3.update(cx, |this, cx| {
                    if let Ok(cid) = extension_id().contribution(AI_TURNS_PANEL) {
                        if this.context.window.is_bottom_panel_open(&this.context.repository, &cid, cx) {
                            let _ = this.context.window.close_bottom_panel(&this.context.repository, &cid, cx);
                        } else {
                            let _ = this.context.window.open_bottom_panel(&this.context.repository, &cid, cx);
                        }
                    }
                });
            }))
            .with_icon("icons/history.svg"),
            HostedMenuItem::Separator,
            HostedMenuItem::action(HostedAction::new("刷新当前需求变更", move |cx| {
                let _ = o4.update(cx, |this, cx| {
                    refresh_workspace_for(this.context.repository.workdir(), None, cx);
                    this.reload_bundle(cx);
                });
            }))
            .with_icon("icons/refresh.svg"),
        ]);
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }

    /// Right-click context menu on a directory row inside the file tree.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_dir_context_menu(
        &mut self,
        lane: Lane,
        collapse_key: String,
        full_rel_path: String,
        abs_dir_path: Option<PathBuf>,
        collapsed: bool,
        all_reviewed: bool,
        descendant_keys: Vec<(String, String)>,
        anchor: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let o_tog = owner.clone();
        let ck_tog = collapse_key;
        let o_rev = owner.clone();
        let keys_rev = descendant_keys;
        let copy_path = full_rel_path.clone();
        let win_copy = self.context.window.clone();
        let (settings_dir, default_editor, backup_editor, ext_git) = {
            let s = self.state_entity.read(cx);
            (
                s.settings.clone(),
                s.settings.external_editor_app.clone(),
                s.settings.backup_editor_app.clone(),
                s.settings.external_git_app.clone(),
            )
        };

        let mut items = vec![
            HostedMenuItem::Header(full_rel_path.into()),
            HostedMenuItem::action(HostedAction::new(
                if collapsed { "展开此目录" } else { "折叠此目录" },
                move |cx| {
                    let _ = o_tog.update(cx, |this, cx| {
                        if !this.collapsed_dirs.remove(&ck_tog) {
                            this.collapsed_dirs.insert(ck_tog.clone());
                        }
                        cx.notify();
                    });
                },
            ))
            .with_icon(if collapsed {
                "icons/chevron_down.svg"
            } else {
                "icons/chevron_right.svg"
            }),
            HostedMenuItem::action(HostedAction::new(
                if all_reviewed {
                    format!("取消目录下全部 {} 个文件已审", keys_rev.len())
                } else {
                    format!("标记目录下全部 {} 个文件为已审", keys_rev.len())
                },
                move |cx| {
                    let _ = o_rev.update(cx, |this, cx| {
                        this.mark_dir_files_reviewed(lane,keys_rev.clone(), !all_reviewed, cx);
                    });
                },
            ))
            .with_icon("icons/circle_check.svg"),
            HostedMenuItem::action(HostedAction::new("复制目录路径", move |cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_path.clone()));
                let _ = win_copy.notify("已复制目录路径", cx);
            }))
            .with_icon("icons/copy.svg"),
        ];

        if let Some(dir_abs) = abs_dir_path {
            items.push(HostedMenuItem::Separator);
            items.push(HostedMenuItem::Header("终端与快捷命令".into()));
            items.extend(build_terminal_and_command_items(
                dir_abs.clone(),
                "default",
                &[],
                &[],
                &settings_dir,
                Some(self.context.window.clone()),
                2,
            ));
            items.push(HostedMenuItem::Separator);
            items.push(HostedMenuItem::Header("用本机软件打开目录".into()));
            items.extend(build_open_with_app_items(
                dir_abs,
                Some(&default_editor),
                Some(&backup_editor),
                Some(&ext_git),
                Some(self.context.window.clone()),
            ));
        }

        let _ = self.context.window.open_menu(anchor, items, cx);
    }

    /// Context menu for any file (used by both right-click on file list rows AND top-right `···` menu).
    pub(super) fn open_file_context_menu(
        &mut self,
        lane: Lane,
        file: ReviewFileItem,
        anchor: Point<Pixels>,
        editor_name: String,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let abs_path = Path::new(&file.worktree_path).join(&file.rel_path);
        let wt_path = PathBuf::from(&file.worktree_path);
        let is_fully_staged = lane == Lane::Index || (file.staged && !file.unstaged);
        let (settings_file, ws_id_file, backup_editor, ext_git, repo_kind, tcmds, scmds) = {
            let s = self.state_entity.read(cx);
            let ws_opt = s.workspace_for_path(self.context.repository.workdir());
            let repo_cfg = ws_opt.and_then(|w| w.config.find_repo(&file.repo_id));
            (
                s.settings.clone(),
                ws_opt.map(|w| w.config.id.clone()),
                s.settings.backup_editor_app.clone(),
                s.settings.external_git_app.clone(),
                repo_cfg.map(|r| r.kind.clone()).unwrap_or_else(|| "default".to_string()),
                repo_cfg.map(|r| r.typecheck_commands.clone()).unwrap_or_default(),
                repo_cfg.map(|r| r.worktree_setup_commands.clone()).unwrap_or_default(),
            )
        };

        let f_stage = file.clone();
        let o_stage = owner.clone();
        let f_rev = file.clone();
        let o_rev = owner.clone();
        let f_full = file.clone();
        let o_full = owner.clone();
        let o_hist = owner.clone();
        let f_hist = file.clone();
        let f_disc = file.clone();
        let o_disc = owner.clone();
        let abs_ide = abs_path.clone();
        let abs_finder = abs_path.clone();
        let rel_copy = file.rel_path.clone();
        let editor_open = editor_name.clone();
        let win_finder = self.context.window.clone();
        let win_copy = self.context.window.clone();

        let mut items = vec![
            HostedMenuItem::action(HostedAction::new(
                if is_fully_staged { "取消暂存此文件" } else { "暂存此文件" },
                move |cx| {
                    let _ = o_stage.update(cx, |this, cx| this.stage_file_async(f_stage.clone(), is_fully_staged, cx));
                },
            ))
            .with_icon(if is_fully_staged { "icons/minus.svg" } else { "icons/plus.svg" }),
            HostedMenuItem::action(HostedAction::new(
                if file.reviewed { "标记为未审阅" } else { "标记为已审阅" },
                move |cx| {
                    let _ = o_rev.update(cx, |this, cx| this.toggle_file_reviewed(lane,&f_rev, cx));
                },
            ))
            .with_icon("icons/check.svg"),
            HostedMenuItem::Separator,
            HostedMenuItem::action(HostedAction::new("查看完整文件内容", move |cx| {
                let _ = o_full.update(cx, |this, cx| this.open_full_file_viewer(f_full.clone(), cx));
            }))
            .with_icon("icons/file.svg"),
            HostedMenuItem::action(HostedAction::new("查看文件提交历史", move |cx| {
                let _ = o_hist.update(cx, |this, cx| {
                    if this.selected_key.as_ref() != Some(&(f_hist.repo_id.clone(), f_hist.rel_path.clone())) {
                        this.open_lane_file(lane,&f_hist, cx);
                    }
                    this.toggle_file_history(cx);
                });
            }))
            .with_icon("icons/history.svg"),
            HostedMenuItem::action(HostedAction::new(
                format!("在 {} 中打开文件", app_display_name(&editor_open)),
                move |_| {
                    let _ = open_in_external_app(&editor_open, &abs_ide);
                },
            ))
            .with_icon("icons/open_external.svg"),
            HostedMenuItem::action(HostedAction::new("在访达中显示文件", move |cx| {
                let _ = win_finder.open_path(&abs_finder, cx);
            }))
            .with_icon("icons/folder.svg"),
            HostedMenuItem::action(HostedAction::new("复制相对路径", move |cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(rel_copy.clone()));
                let _ = win_copy.notify("已复制文件相对路径", cx);
            }))
            .with_icon("icons/copy.svg"),
            HostedMenuItem::Separator,
            HostedMenuItem::Header(format!("终端与命令 ({})", file.repo_id).into()),
        ];

        items.extend(build_terminal_and_command_items_for_repo(
            wt_path.clone(),
            ws_id_file.as_deref(),
            Some(&file.repo_id),
            &repo_kind,
            &tcmds,
            &scmds,
            &settings_file,
            Some(self.context.window.clone()),
            4,
        ));
        items.push(HostedMenuItem::Separator);
        items.push(HostedMenuItem::Header(format!("打开工作树 ({})", file.repo_id).into()));
        items.extend(build_open_with_app_items(
            wt_path,
            Some(&editor_name),
            Some(&backup_editor),
            Some(&ext_git),
            Some(self.context.window.clone()),
        ));
        items.push(HostedMenuItem::Separator);
        items.push(
            HostedMenuItem::action(HostedAction::new("丢弃未暂存改动", move |cx| {
                let _ = o_disc.update(cx, |this, cx| this.arm_or_discard_file(f_disc.clone(), cx));
            }))
            .with_icon("icons/undo.svg"),
        );

        let _ = self.context.window.open_menu(anchor, items, cx);
    }

    /// Dropdown menu listing changed symbols in current file to jump directly to a line.
    pub(super) fn open_symbols_menu(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let Some(cur) = self.current_file().cloned() else { return };
        let owner = cx.weak_entity();
        let mut items = vec![HostedMenuItem::Header("跳转变更符号".into())];
        for sym in cur.symbols.iter().take(20) {
            let line = sym.line.max(1) as u32;
            let lbl = format!("L{line}  {}", sym.name);
            let o = owner.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new(lbl, move |cx| {
                    let _ = o.update(cx, |this, cx| {
                        if let Some(pane) = &this.diff_pane {
                            pane.reveal(DiffLineSide::New, line, cx);
                        }
                    });
                }))
                .with_icon("icons/code.svg"),
            );
        }
        let _ = self.context.window.open_menu(design::anchor_below(bounds), items, cx);
    }
}

pub(super) struct AnnotationComposer {
    pub(super) title: SharedString,
    pub(super) severity: AnnotationSeverity,
    pub(super) input: Entity<TextInput>,
    pub(super) theme: AppTheme,
    pub(super) on_save: Box<dyn Fn(String, AnnotationSeverity, &mut App)>,
    pub(super) on_cancel: HostedAction,
}

impl Render for AnnotationComposer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let sev_chip = |id: &'static str, lbl: &'static str, sev: AnnotationSeverity, danger: bool, cx: &mut Context<Self>| {
            design::compact_action(
                id,
                None,
                lbl,
                false,
                self.severity == sev,
                danger && self.severity == sev,
                None,
                theme,
                cx,
                move |this, _, _, cx| {
                    this.severity = sev;
                    cx.notify();
                },
            )
        };
        let sev_bar = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(sev_chip("sev_blocker", "阻断", AnnotationSeverity::Blocker, true, cx))
            .child(sev_chip("sev_warn", "警告", AnnotationSeverity::Warning, false, cx))
            .child(sev_chip("sev_sug", "建议", AnnotationSeverity::Suggestion, false, cx))
            .child(sev_chip("sev_q", "疑问", AnnotationSeverity::Question, false, cx));

        design::smooth_enter(
            "gs_ann_composer_enter",
            design::elevated_card(theme)
                .mx_3()
                .my_2()
                .border_color(theme.colors.accent.solid.opacity(0.55))
                .shadow(design::accent_glow(theme.colors.accent.solid, theme))
                .text_size(theme.ui_text(12.0))
                .text_color(theme.colors.foreground.primary)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.colors.foreground.emphasis)
                                .child(self.title.clone()),
                        )
                        .child(sev_bar),
                )
                .child(self.input.clone())
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(Button::new("gitspace_ann_cancel", "取消").style(ButtonStyle::Subtle).on_click(
                            theme,
                            cx,
                            |this, _, _, cx| this.on_cancel.invoke(cx),
                        ))
                        .child(Button::new("gitspace_ann_save", "保存批注").style(ButtonStyle::Filled).on_click(
                            theme,
                            cx,
                            |this, _, _, cx| {
                                let text = this.input.read(cx).text().to_string();
                                let sev = this.severity;
                                (this.on_save)(text, sev, cx);
                            },
                        )),
                ),
        )
    }
}
