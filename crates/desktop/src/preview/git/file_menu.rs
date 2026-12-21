//! Git 文件与目录右键菜单复用组件：「打开与定位」（惰性探测、过滤访达与默认编辑器去重）
//! 与「复制路径 / 文件名 / 文件全文 / 差异」。
use super::*;

/// 右键「打开与定位」菜单项的展示选项。
#[derive(Clone, Copy)]
pub(super) struct OpenMenuOpts {
    /// 目标是否为目录。
    pub(super) is_dir: bool,
    /// 目标在工作区是否已删除。
    pub(super) is_deleted: bool,
    /// 是否显示「在仓库文件中查看」。
    pub(super) allow_repo_files: bool,
}

/// 惰性向右键菜单追加「打开与定位」操作组（仅在菜单弹出时探测外部软件，不在列表渲染循环做磁盘 I/O）。
pub(super) fn append_open_and_locate_items(
    mut menu: PopupMenu,
    owner: &WeakEntity<WorkspacePreview>,
    rel_path: PathBuf,
    opts: OpenMenuOpts,
    w: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let OpenMenuOpts {
        is_dir,
        is_deleted,
        allow_repo_files,
    } = opts;
    let ctx_info = owner.upgrade().and_then(|v| {
        let view = v.read(cx);
        let (_, repo_rel, branch) = view.git_checkout_open_context()?;
        let abs = view.resolve_checkout_path(&rel_path)?;
        let resolved = view.resolved_openers_for(&repo_rel);
        Some((abs, repo_rel, branch, resolved))
    });
    let Some((abs, repo_rel, branch, resolved)) = ctx_info else {
        return menu;
    };
    if !is_dir && !is_deleted {
        let o_ed = owner.clone();
        let abs_ed = abs.clone();
        let rel_ed = repo_rel.clone();
        let default_editor_id = resolved.editor.as_ref().map(|e| e.id.clone());
        let ed_label = resolved
            .editor
            .as_ref()
            .map(|e| format!("用默认编辑器打开（{}）", e.name))
            .unwrap_or_else(|| "用默认编辑器打开".to_owned());
        menu = menu.item(
            PopupMenuItem::new(ed_label)
                .icon(shell::menu_icon("code"))
                .on_click(move |_, _, cx| {
                    let _ = o_ed.update(cx, |v, cx| {
                        v.open_file_in_external(abs_ed.clone(), &rel_ed, None, false, cx);
                    });
                }),
        );
        // 排除终端、访达（独立入口已提供）及顶层默认编辑器（避免重复展示）。
        let other_apps: Vec<gitspace_workspace::ExternalApp> = resolved
            .available
            .into_iter()
            .filter(|a| a.kind != gitspace_workspace::ExternalAppKind::Terminal)
            .filter(|a| a.id != "finder")
            .filter(|a| default_editor_id.as_deref() != Some(a.id.as_str()))
            .collect();
        let o_sub = owner.clone();
        let abs_sub = abs.clone();
        let rel_sub = repo_rel.clone();
        menu = menu.submenu_with_icon(
            Some(shell::menu_icon("external-link")),
            "用其他软件打开",
            w,
            cx,
            move |mut sub, _, _| {
                for app in &other_apps {
                    let o = o_sub.clone();
                    let abs_i = abs_sub.clone();
                    let rel_i = rel_sub.clone();
                    let aid = app.id.clone();
                    let icon_name = match app.kind {
                        gitspace_workspace::ExternalAppKind::Editor => "code",
                        _ => "external-link",
                    };
                    sub = sub.item(
                        PopupMenuItem::new(app.name.clone())
                            .icon(shell::menu_icon(icon_name))
                            .on_click(move |_, _, cx| {
                                let _ = o.update(cx, |v, cx| {
                                    v.open_file_in_external(
                                        abs_i.clone(),
                                        &rel_i,
                                        Some(&aid),
                                        false,
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                if !other_apps.is_empty() {
                    sub = sub.separator();
                }
                let o_sys = o_sub.clone();
                let abs_sys = abs_sub.clone();
                let rel_sys = rel_sub.clone();
                sub.item(
                    PopupMenuItem::new("系统默认应用")
                        .icon(shell::menu_icon("external-link"))
                        .on_click(move |_, _, cx| {
                            let _ = o_sys.update(cx, |v, cx| {
                                v.open_file_in_external(abs_sys.clone(), &rel_sys, None, true, cx);
                            });
                        }),
                )
            },
        );
    }
    let o_reveal = owner.clone();
    let abs_reveal = abs.clone();
    let reveal_label = if is_deleted {
        "在访达中显示所在目录"
    } else {
        "在访达中显示"
    };
    menu = menu.item(
        PopupMenuItem::new(reveal_label)
            .icon(shell::menu_icon("folder-open"))
            .on_click(move |_, _, cx| {
                let _ = o_reveal.update(cx, |v, cx| {
                    v.reveal_path_in_finder(abs_reveal.clone(), cx);
                });
            }),
    );
    let o_term = owner.clone();
    let abs_term = abs;
    let rel_term = repo_rel;
    let br_term = branch;
    let term_label = if is_dir {
        "在终端打开此目录"
    } else {
        "在终端打开所在目录"
    };
    menu = menu.item(
        PopupMenuItem::new(term_label)
            .icon(shell::menu_icon("square-terminal"))
            .on_click(move |_, _, cx| {
                let _ = o_term.update(cx, |v, cx| {
                    v.open_parent_in_terminal(
                        abs_term.clone(),
                        is_dir,
                        &rel_term,
                        br_term.as_deref(),
                        cx,
                    );
                });
            }),
    );
    if allow_repo_files && !is_dir && !is_deleted {
        let o_rf = owner.clone();
        let rf_path = rel_path;
        menu = menu.item(
            PopupMenuItem::new("在仓库文件中查看")
                .icon(shell::menu_icon("file-code"))
                .on_click(move |_, w, cx| {
                    let _ = o_rf.update(cx, |v, cx| {
                        v.open_in_repo_files(rf_path.clone(), w, cx);
                    });
                }),
        );
    }
    menu
}

/// 向右键菜单追加「复制路径 / 文件名 / 文件全文 / 差异」操作组（点击时才计算绝对路径或读取文件）。
pub(super) fn append_copy_path_items(
    mut menu: PopupMenu,
    owner: &WeakEntity<WorkspacePreview>,
    rel_path: PathBuf,
    is_dir: bool,
    is_deleted: bool,
    diff_row: Option<usize>,
) -> PopupMenu {
    let rel_str = rel_path.display().to_string();
    let o_rel = owner.clone();
    let rel_copy = rel_str.clone();
    menu = menu.item(
        PopupMenuItem::new(if is_dir {
            "复制目录路径"
        } else {
            "复制相对路径"
        })
        .icon(shell::menu_icon("copy"))
        .on_click(move |_, _, cx| {
            let _ = o_rel.update(cx, |v, cx| {
                v.copy_with_receipt(
                    rel_copy.clone(),
                    format!("已复制相对路径 · {rel_copy}"),
                    cx,
                );
            });
        }),
    );
    let o_abs = owner.clone();
    let rel_for_abs = rel_path.clone();
    menu = menu.item(
        PopupMenuItem::new(if is_dir {
            "复制目录绝对路径"
        } else {
            "复制绝对路径"
        })
        .icon(shell::menu_icon("copy"))
        .on_click(move |_, _, cx| {
            let _ = o_abs.update(cx, |v, cx| {
                if let Some(abs) = v.resolve_checkout_path(&rel_for_abs) {
                    let s = abs.display().to_string();
                    v.copy_with_receipt(s.clone(), format!("已复制绝对路径 · {s}"), cx);
                } else {
                    v.error = Some("无法解析该路径的绝对位置".into());
                    cx.notify();
                }
            });
        }),
    );
    if !is_dir {
        let name = rel_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        if !name.is_empty() {
            let o_name = owner.clone();
            menu = menu.item(
                PopupMenuItem::new("复制文件名")
                    .icon(shell::menu_icon("file-text"))
                    .on_click(move |_, _, cx| {
                        let _ = o_name.update(cx, |v, cx| {
                            v.copy_with_receipt(
                                name.clone(),
                                format!("已复制文件名 · {name}"),
                                cx,
                            );
                        });
                    }),
            );
        }
        if !is_deleted {
            let o_content = owner.clone();
            let rel_content = rel_path;
            menu = menu.item(
                PopupMenuItem::new("复制文件全文")
                    .icon(shell::menu_icon("clipboard-copy"))
                    .on_click(move |_, w, cx| {
                        let _ = o_content.update(cx, |v, cx| {
                            v.copy_checkout_file_content(rel_content.clone(), w, cx);
                        });
                    }),
            );
        }
    }
    if let Some(row) = diff_row {
        let o_diff = owner.clone();
        menu = menu.item(
            PopupMenuItem::new("复制此文件差异")
                .icon(shell::menu_icon("file-diff"))
                .on_click(move |_, w, cx| {
                    let _ = o_diff.update(cx, |v, cx| {
                        v.copy_file_diff(row, w, cx);
                    });
                }),
        );
    }
    menu
}
