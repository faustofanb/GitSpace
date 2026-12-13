//! Sidebar provider and branch decorator for GitComet.
//!
//! Places the aggregated GitSpace workspace & active REQ section above built-in Worktrees,
//! keeps sub-repos collapsed by default so Worktrees & Local Branches stay visible without
//! clipping, highlights the selected REQ, adds right-click menus, decorates 3-tier governance
//! branches, and hides noisy other-customer remotes.

use std::path::PathBuf;

use gitcomet_extension_api::{
    BranchRowKey, BranchRowOverride, BranchRowPatch, BuiltinSection, HostedAction,
    HostedMenuItem, RepositoryViewContext, SidebarGroup, SidebarLine, SidebarOverrides,
    SidebarPlacement, SidebarRow, SidebarSectionRows, SidebarSpan, SidebarTone, ViewTarget,
};
use gitcomet_ui_kit::gpui::{App, ClipboardItem};

use gitspace_workspace::resolve_editor_for_repo_kind;

use crate::state::{
    build_open_with_app_items, build_terminal_and_command_items_for_repo, gitspace_state,
    notify_gitspace_changed, prompt_and_switch_workspace, switch_to_workspace, try_gitspace_state,
};
use crate::{
    AI_REVIEW_VIEW, AI_WORKSPACE_VIEW, ICON_MATRIX_PATH, ICON_REVIEW_PATH, ICON_WORKSPACE_PATH,
    WORKSPACE_HUB_VIEW, extension_id,
};

/// Build GitSpace sidebar section placed at the top before built-in Worktrees.
pub fn sidebar_sections(context: &RepositoryViewContext, cx: &App) -> Vec<SidebarSectionRows> {
    let workdir = context.repository.workdir();
    let (cached, is_loading, settings, selected_req_id) = match try_gitspace_state(cx) {
        Some(g) => {
            let s = g.read(cx);
            let root = s.find_workspace_root(workdir);
            let loading = root.as_ref().is_some_and(|r| s.loading_roots.contains(r));
            let ws = s.workspace_for_path(workdir).cloned();
            let sel_req = ws.as_ref().and_then(|w| s.active_req_id(w));
            (ws, loading, s.settings.clone(), sel_req)
        }
        None => (
            None,
            false,
            gitspace_workspace::GitSpaceSettings::default(),
            None,
        ),
    };

    // By default the dedicated native GPUI `工作区` sidebar tab owns the rich workspace navigator,
    // keeping the native `分支` tab 100% pure and uncluttered (Worktrees / Local / Remote / Tags).
    // Users who prefer an inline summary inside `分支` can opt in via sidebar `[⚙]` or Settings.
    if !settings.layout.sidebar_inline_summary_in_branches {
        return Vec::new();
    }

    let Some(ws) = cached else {
        if is_loading {
            let loading_row = SidebarRow::new(
                "gitspace-loading",
                "正在扫描聚合工作空间…",
                HostedAction::new("加载中", |_| {}),
            )
            .with_icon(ICON_REVIEW_PATH)
            .with_icon_tone(SidebarTone::Accent);
            return vec![
                SidebarSectionRows::new("gitspace-workspace", "GitSpace", vec![loading_row])
                    .with_icon(ICON_REVIEW_PATH)
                    .with_placement(SidebarPlacement::Before(BuiltinSection::Worktrees)),
            ];
        }
        return Vec::new();
    };

    let window = context.window.clone();
    let repo_handle = context.repository.clone();
    let ws_id = ws.config.id.clone();
    let open_anns = try_gitspace_state(cx)
        .map(|g| g.read(cx).total_open_annotations(&ws_id))
        .unwrap_or(0);

    // 1. Compact workspace hub entry row (single clean summary line).
    let win_hub = window.clone();
    let repo_hub = repo_handle.clone();
    let cleanable_cnt = ws
        .hygiene
        .as_ref()
        .map(|h| {
            h.empty_worktree_dirs.len()
                + h.orphan_worktrees.len()
                + h.merged_task_branches.len()
        })
        .unwrap_or(0);

    let detail_text = if cleanable_cnt > 0 {
        format!(
            "已滤 {} 远端 · {} 项可清理 · {} 批注",
            ws.overview.total_filtered_remotes, cleanable_cnt, open_anns
        )
    } else {
        format!(
            "已滤 {} 远端 · {} 待审批注",
            ws.overview.total_filtered_remotes, open_anns
        )
    };

    let known_workspaces = try_gitspace_state(cx)
        .map(|g| g.read(cx).known_workspaces.clone())
        .unwrap_or_default();
    let cur_ws_root = std::fs::canonicalize(&ws.config.root_dir).unwrap_or_else(|_| ws.config.root_dir.clone());

    let win_ws_menu = window.clone();
    let known_menu = known_workspaces.clone();
    let cur_root_menu = cur_ws_root.clone();
    let win_aiws = window.clone();
    let repo_aiws = repo_handle.clone();
    let top_rows = vec![
        SidebarRow::new(
            "open-workspace-hub",
            format!(
                "{} · {} 仓 · {} 改动",
                ws.config.id,
                ws.overview.repositories.len(),
                ws.overview.total_dirty_files
            ),
            HostedAction::new("打开聚合工作台", move |cx| {
                if let Ok(cid) = extension_id().contribution(WORKSPACE_HUB_VIEW) {
                    let _ = win_hub.navigate(&repo_hub, ViewTarget::Extension(cid), cx);
                }
            }),
        )
        .with_icon(ICON_MATRIX_PATH)
        .with_icon_tone(SidebarTone::Accent)
        .with_detail(SidebarLine::new().with(SidebarSpan::text(detail_text, SidebarTone::Secondary)))
        .with_menu(move |_| {
            let mut items = vec![HostedMenuItem::Header("快速切换聚合工作区".into())];
            for kw in &known_menu {
                let is_cur = kw.root_dir == cur_root_menu;
                let dir = kw.root_dir.clone();
                let win_c = win_ws_menu.clone();
                let mut item = HostedMenuItem::action(HostedAction::new(
                    format!("{} · {} ({} 仓)", kw.id, kw.name, kw.repo_count),
                    move |cx| {
                        let _ = switch_to_workspace(dir.clone(), &win_c, None, cx);
                    },
                ));
                item = if is_cur {
                    item.with_icon("icons/check.svg")
                } else {
                    item.with_icon("icons/folder.svg")
                };
                items.push(item);
            }
            items.push(HostedMenuItem::Separator);
            let win_pick = win_ws_menu.clone();
            items.push(
                HostedMenuItem::action(HostedAction::new("选择其他聚合目录…", move |cx| {
                    prompt_and_switch_workspace(win_pick.clone(), None, cx);
                }))
                .with_icon("icons/folder_plus.svg"),
            );
            items
        }),
        SidebarRow::new(
            "open-ai-workspace",
            "AI 工作区 · 需求 / 知识库 / 图谱",
            HostedAction::new("打开 AI 工作区", move |cx| {
                if let Ok(cid) = extension_id().contribution(AI_WORKSPACE_VIEW) {
                    let _ = win_aiws.navigate(&repo_aiws, ViewTarget::Extension(cid), cx);
                }
            }),
        )
        .with_icon(ICON_WORKSPACE_PATH)
        .with_icon_tone(SidebarTone::Accent),
    ];

    // 2. Active cross-repo REQ task rows.
    let mut task_rows = Vec::new();
    for task in &ws.overview.active_tasks {
        let is_selected = selected_req_id.as_deref() == Some(task.req_id.as_str());
        let req_id = task.req_id.clone();
        let ws_id_click = ws_id.clone();
        let win_click = window.clone();
        let repo_click = repo_handle.clone();
        let repo_badges: String = task
            .repos
            .iter()
            .map(|r| r.repo_id.as_str())
            .collect::<Vec<_>>()
            .join(" + ");

        let action = HostedAction::new("进入跨仓智能审阅", move |cx| {
            let model = gitspace_state(cx);
            model.update(cx, |s, cx| {
                s.selected_req.insert(ws_id_click.clone(), req_id.clone());
                cx.notify();
            });
            notify_gitspace_changed(cx);
            if let Ok(cid) = extension_id().contribution(AI_REVIEW_VIEW) {
                let _ = win_click.navigate(&repo_click, ViewTarget::Extension(cid), cx);
            }
        });

        let tone = if is_selected {
            SidebarTone::Accent
        } else if task.has_detached {
            SidebarTone::Danger
        } else if task.total_dirty_files > 0 {
            SidebarTone::Warning
        } else {
            SidebarTone::Success
        };

        let label = match settings.layout.sidebar_req_title_mode {
            gitspace_workspace::SidebarReqTitleMode::TitleFirst
                if !task.title.trim().is_empty() && task.title != task.req_id =>
            {
                task.title.clone()
            }
            _ if task.title == task.req_id || task.title.is_empty() => task.req_id.clone(),
            _ => format!("{} · {}", task.req_id, task.title),
        };

        let detail_summary = if let Some(ref p) = task.praxis {
            if let Some(ref acc) = p.acceptance_label_zh {
                format!("{} · {acc} · {} 仓 ({repo_badges})", p.status_label_zh, task.repos.len())
            } else {
                format!("{} · {} 仓 ({repo_badges})", p.status_label_zh, task.repos.len())
            }
        } else {
            format!("{} 仓 ({repo_badges})", task.repos.len())
        };

        let mut row = SidebarRow::new(format!("req-{}", task.req_id), label, action)
            .with_icon(if is_selected {
                "icons/circle_check.svg"
            } else {
                ICON_REVIEW_PATH
            })
            .with_icon_tone(tone)
            .with_detail(SidebarLine::new().with(SidebarSpan::text(
                detail_summary,
                SidebarTone::Secondary,
            )));

        if task.total_dirty_files > 0 {
            row = row.with_trailing(SidebarSpan::text(
                format!("{} 改", task.total_dirty_files),
                SidebarTone::Warning,
            ));
        }

        let task_dir = task.task_dir.clone();
        let req_copy = task.req_id.clone();
        let ext_git = settings.external_git_app.clone();
        let backup_editor = settings.backup_editor_app.clone();
        let pref_editor = task
            .repos
            .first()
            .map(|r| resolve_editor_for_repo_kind(&settings, &r.repo_kind))
            .unwrap_or_else(|| settings.external_editor_app.clone());
        let first_wt = task.repos.first().map(|r| r.worktree_path.clone());
        let first_repo_kind = task
            .repos
            .first()
            .map(|r| r.repo_kind.clone())
            .unwrap_or_else(|| "default".to_string());
        let first_repo_cfg = task
            .repos
            .first()
            .and_then(|r| ws.config.find_repo(&r.repo_id));
        let first_tcmds = first_repo_cfg
            .map(|r| r.typecheck_commands.clone())
            .unwrap_or_default();
        let first_scmds = first_repo_cfg
            .map(|r| r.worktree_setup_commands.clone())
            .unwrap_or_default();
        let first_repo_id = task.repos.first().map(|r| r.repo_id.clone());
        let ws_id_task_menu = ws_id.clone();
        let settings_task = settings.clone();
        let win_menu = window.clone();
        row = row.with_menu(move |_| {
            let target_dir = first_wt.clone().unwrap_or_else(|| task_dir.clone());
            let mut items = vec![HostedMenuItem::Header("终端与快捷命令".into())];
            items.extend(build_terminal_and_command_items_for_repo(
                target_dir.clone(),
                Some(&ws_id_task_menu),
                first_repo_id.as_deref(),
                &first_repo_kind,
                &first_tcmds,
                &first_scmds,
                &settings_task,
                Some(win_menu.clone()),
                4,
            ));
            items.push(HostedMenuItem::Separator);
            items.push(HostedMenuItem::Header("打开工作树".into()));
            items.extend(build_open_with_app_items(
                target_dir,
                Some(&pref_editor),
                Some(&backup_editor),
                Some(&ext_git),
                Some(win_menu.clone()),
            ));
            let req_id_c = req_copy.clone();
            let win_c = win_menu.clone();
            items.push(HostedMenuItem::Separator);
            items.push(
                HostedMenuItem::action(HostedAction::new("复制需求 ID", move |cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(req_id_c.clone()));
                    let _ = win_c.notify("已复制需求 ID", cx);
                }))
                .with_icon("icons/copy.svg"),
            );
            items
        });
        task_rows.push(row);
    }

    // 3. Sibling repositories quick switcher (collapsed by default to keep sidebar uncluttered!).
    let mut repo_rows = Vec::new();
    for repo in &ws.overview.repositories {
        if !repo.exists {
            continue;
        }
        let repo_path: PathBuf = repo.abs_path.clone();
        let rp_open = repo_path.clone();
        let rp_menu = repo_path.clone();
        let pref_editor = resolve_editor_for_repo_kind(&settings, &repo.kind);
        let backup_editor = settings.backup_editor_app.clone();
        let ext_git = settings.external_git_app.clone();
        let win_open = window.clone();
        let win_repo_menu = window.clone();
        let repo_kind_menu = repo.kind.clone();
        let repo_cfg_opt = ws.config.find_repo(&repo.repo_id);
        let repo_tcmds = repo_cfg_opt
            .map(|r| r.typecheck_commands.clone())
            .unwrap_or_default();
        let repo_scmds = repo_cfg_opt
            .map(|r| r.worktree_setup_commands.clone())
            .unwrap_or_default();
        let ws_id_repo_menu = ws_id.clone();
        let repo_id_menu = repo.repo_id.clone();
        let settings_repo = settings.clone();
        let head_br = repo
            .worktrees
            .first()
            .and_then(|w| w.branch.as_deref())
            .unwrap_or("-");
        let mut row = SidebarRow::new(
            format!("repo-{}", repo.repo_id),
            format!("{} · {}", repo.repo_id, repo.name),
            HostedAction::new("在新页签打开此子仓", move |cx| {
                let _ = win_open.open_workspace(vec![rp_open.clone()], cx);
            }),
        )
        .with_icon("icons/folder.svg")
        .with_detail(
            SidebarLine::new().with(SidebarSpan::text(head_br.to_string(), SidebarTone::Secondary)),
        )
        .with_menu(move |_| {
            let mut items = vec![HostedMenuItem::Header("终端与快捷命令".into())];
            items.extend(build_terminal_and_command_items_for_repo(
                rp_menu.clone(),
                Some(&ws_id_repo_menu),
                Some(&repo_id_menu),
                &repo_kind_menu,
                &repo_tcmds,
                &repo_scmds,
                &settings_repo,
                Some(win_repo_menu.clone()),
                4,
            ));
            items.push(HostedMenuItem::Separator);
            items.push(HostedMenuItem::Header("打开仓库".into()));
            items.extend(build_open_with_app_items(
                rp_menu.clone(),
                Some(&pref_editor),
                Some(&backup_editor),
                Some(&ext_git),
                Some(win_repo_menu.clone()),
            ));
            items
        });
        if repo.total_dirty_files > 0 {
            row = row.with_trailing(SidebarSpan::text(
                format!("{} 改", repo.total_dirty_files),
                SidebarTone::Warning,
            ));
        }
        repo_rows.push(row);
    }

    let mut section = SidebarSectionRows::new(
        "gitspace-workspace",
        format!("GitSpace · {}", ws.config.name),
        top_rows,
    )
    .with_icon(ICON_REVIEW_PATH)
    .with_placement(SidebarPlacement::Before(BuiltinSection::Worktrees));

    if !task_rows.is_empty() {
        section = section.with_group(SidebarGroup::new(
            "active-reqs",
            format!("活跃跨仓需求 ({})", task_rows.len()),
            task_rows,
        ));
    }
    if !repo_rows.is_empty() {
        section = section.with_group(
            SidebarGroup::new(
                "workspace-repos",
                format!("聚合子仓 ({})", repo_rows.len()),
                repo_rows,
            )
            .collapsed_by_default(),
        );
    }

    // 4. Quick-switch sibling aggregate workspaces (collapsed by default so sidebar stays calm).
    let sibling_ws_rows: Vec<SidebarRow> = known_workspaces
        .iter()
        .filter(|kw| kw.root_dir != cur_ws_root)
        .map(|kw| {
            let dir = kw.root_dir.clone();
            let win_sw = window.clone();
            SidebarRow::new(
                format!("ws-{}", kw.id),
                format!("{} · {}", kw.id, kw.name),
                HostedAction::new("切换工作区", move |cx| {
                    let _ = switch_to_workspace(dir.clone(), &win_sw, None, cx);
                }),
            )
            .with_icon("icons/swap.svg")
            .with_trailing(SidebarSpan::text(
                format!("{} 仓", kw.repo_count),
                SidebarTone::Secondary,
            ))
        })
        .collect();
    if !sibling_ws_rows.is_empty() {
        section = section.with_group(
            SidebarGroup::new(
                "sibling-workspaces",
                format!("快速切换工作区 ({})", sibling_ws_rows.len()),
                sibling_ws_rows,
            )
            .collapsed_by_default(),
        );
    }

    vec![section]
}

/// Decorate built-in branch rows with 3-tier role badges and hide non-customer remotes.
pub fn sidebar_branch_overrides(
    context: &RepositoryViewContext,
    cx: &App,
) -> SidebarOverrides {
    let mut overrides = SidebarOverrides::new();
    let workdir = context.repository.workdir();
    let (hide_remotes, hide_merged, cached) = match try_gitspace_state(cx) {
        Some(g) => {
            let s = g.read(cx);
            (
                s.settings.hide_other_customer_remotes,
                s.settings.hide_merged_task_branches,
                s.workspace_for_path(workdir).cloned(),
            )
        }
        None => (true, true, None),
    };
    let Some(ws) = cached else {
        return overrides;
    };

    let canon_wd = std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf());
    let matching_repo = ws.overview.repositories.iter().find(|r| {
        let rc = std::fs::canonicalize(&r.abs_path).unwrap_or_else(|_| r.abs_path.clone());
        rc == canon_wd
            || r.worktrees.iter().any(|w| {
                std::fs::canonicalize(&w.path).unwrap_or_else(|_| w.path.clone()) == canon_wd
            })
    });
    let Some(tax) = matching_repo.and_then(|r| r.taxonomy.as_ref()) else {
        return overrides;
    };

    for br in &tax.release {
        overrides = overrides.with_branch(
            BranchRowKey::Local(br.name.clone()),
            BranchRowOverride::Decorate(
                BranchRowPatch::new()
                    .with_trailing(SidebarSpan::text("发布", SidebarTone::Danger))
                    .with_tooltip("生产/发布分支"),
            ),
        );
    }
    for br in &tax.upstream_template {
        overrides = overrides.with_branch(
            BranchRowKey::Local(br.name.clone()),
            BranchRowOverride::Decorate(
                BranchRowPatch::new()
                    .with_trailing(SidebarSpan::text("上游模板", SidebarTone::Accent))
                    .with_tooltip("上游集成模板分支"),
            ),
        );
    }
    for br in &tax.local_template {
        overrides = overrides.with_branch(
            BranchRowKey::Local(br.name.clone()),
            BranchRowOverride::Decorate(
                BranchRowPatch::new()
                    .with_trailing(SidebarSpan::text("本地模板", SidebarTone::Success))
                    .with_tooltip("本地开发模板分支（.worktrees/.templates）"),
            ),
        );
    }
    for br in &tax.archivable_tasks {
        if hide_merged {
            overrides = overrides.with_branch(
                BranchRowKey::Local(br.name.clone()),
                BranchRowOverride::Hide,
            );
        } else {
            overrides = overrides.with_branch(
                BranchRowKey::Local(br.name.clone()),
                BranchRowOverride::Decorate(
                    BranchRowPatch::new().with_trailing(SidebarSpan::text("已合可清", SidebarTone::Muted)),
                ),
            );
        }
    }
    if hide_remotes {
        for br in &tax.filtered_remotes {
            if let Some((remote, branch)) = br.name.split_once('/') {
                overrides = overrides.with_branch(
                    BranchRowKey::Remote {
                        remote: remote.to_string(),
                        branch: branch.to_string(),
                    },
                    BranchRowOverride::Hide,
                );
            }
        }
    }

    overrides
}
