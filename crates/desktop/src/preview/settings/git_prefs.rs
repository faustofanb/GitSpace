//! 设置页「Git 与排版」偏好分区视图。

use super::*;

impl WorkspacePreview {
    /// Git 与排版设置（原生 Switch + Checkbox 网格 + 分段控件）。
    pub(super) fn settings_git_prefs(&self, cx: &Context<Self>) -> Div {
        let bottom = self.ui_state.git_detail_bottom;
        let split = self.ui_state.git_split.unwrap_or(true);
        let wrap = self.ui_state.git_wrap.unwrap_or(true);
        let full = self.ui_state.git_full.unwrap_or(false);
        let tree_mode = self.ui_state.git_file_tree;
        let syntax_on = self.ui_state.git_syntax_highlight;
        let marker =
            super::git::diff::DiffMarkerStyle::from_key(&self.ui_state.git_diff_marker_style);
        let show_author = self.ui_state.git_show_author;
        let show_date = self.ui_state.git_show_date;
        let show_sha = self.ui_state.git_show_sha;
        let refs_visible = self.ui_state.git_refs_visible.unwrap_or(true);
        let wrap_wt = self.ui_state.git_worktree_wrap;
        let rel_time = self.ui_state.git_relative_time;
        let tab_w = self.ui_state.git_tab_width;
        let page_size = self.ui_state.git_page_size;
        let sort = self.ui_state.git_ref_sort.clone();
        let hidden = self.ui_state.git_ref_hidden.clone();
        let ignore_ws = self.ui_state.git_ignore_ws;
        let git_prefs = self.app_prefs.git.clone();

        let diff_card = card("差异与文件展示", None, None, cx)
            .child(card_row(
                "历史详情停靠位置",
                "仅作用于提交历史视图；「工作区变更」始终保持全高双栏。",
                {
                    let owner = cx.weak_entity();
                    shell::segmented_bar(
                        "set-dock-seg",
                        &["右侧", "下方"],
                        usize::from(bottom),
                        move |ix, _, cx| {
                            let is_bottom = ix == 1;
                            let _ = owner.update(cx, |v, cx| {
                                v.ui_state.git_detail_bottom = is_bottom;
                                if let Some(p) = &mut v.git {
                                    p.layout.bottom = is_bottom;
                                }
                                v.persist_ui_state(cx);
                                cx.notify();
                            });
                        },
                    )
                },
                false,
                cx,
            ))
            .child(card_row(
                "差异比较方式",
                "左右并排对比或单列统一视图。",
                {
                    let owner = cx.weak_entity();
                    shell::segmented_bar(
                        "set-diff-mode-seg",
                        &["左右对比", "统一视图"],
                        usize::from(!split),
                        move |ix, _, cx| {
                            let is_split = ix == 0;
                            let _ = owner.update(cx, |v, cx| {
                                v.ui_state.git_split = Some(is_split);
                                if let Some(p) = &mut v.git {
                                    p.layout.split = Some(is_split);
                                }
                                v.persist_ui_state(cx);
                                cx.notify();
                            });
                        },
                    )
                },
                false,
                cx,
            ))
            .child(card_row(
                "修改行标记方式",
                "选择使用行背景色、+- 符号或两者同时标示增删行。",
                {
                    use super::git::diff::DiffMarkerStyle;
                    let opts = [
                        DiffMarkerStyle::Both,
                        DiffMarkerStyle::ColorOnly,
                        DiffMarkerStyle::SignOnly,
                    ];
                    let labels = [opts[0].label(), opts[1].label(), opts[2].label()];
                    let cur_idx = opts.iter().position(|&o| o == marker).unwrap_or(0);
                    let owner = cx.weak_entity();
                    shell::segmented_bar(
                        "set-diff-marker-seg",
                        &labels,
                        cur_idx,
                        move |ix, _, cx| {
                            let opt = opts[ix];
                            let _ = owner.update(cx, |v, cx| {
                                v.ui_state.git_diff_marker_style = opt.as_key().into();
                                v.persist_ui_state(cx);
                                cx.notify();
                            });
                        },
                    )
                },
                false,
                cx,
            ))
            .child(card_row(
                "文件清单形式",
                "应用于变更文件、提交文件与仓库全部文件。",
                {
                    let owner = cx.weak_entity();
                    shell::segmented_bar(
                        "set-file-mode-seg",
                        &["目录树", "平铺列表"],
                        usize::from(!tree_mode),
                        move |ix, _, cx| {
                            let is_tree = ix == 0;
                            let _ = owner.update(cx, |v, cx| {
                                v.ui_state.git_file_tree = is_tree;
                                if let Some(p) = &mut v.git {
                                    p.file_tree_mode = is_tree;
                                }
                                v.persist_ui_state(cx);
                                cx.notify();
                            });
                        },
                    )
                },
                false,
                cx,
            ))
            .child(card_row(
                "Tab 展开宽度",
                "差异与代码预览中制表符占用的空格数。",
                {
                    let vals = [2u8, 4, 8];
                    let cur_idx = vals.iter().position(|&n| n == tab_w);
                    let owner = cx.weak_entity();
                    shell::segmented_bar_opt(
                        "tabw-seg",
                        &["2 空格", "4 空格", "8 空格"],
                        cur_idx,
                        move |ix, _, cx| {
                            let n = vals[ix];
                            let _ = owner.update(cx, |v, cx| {
                                v.ui_state.git_tab_width = n;
                                if let Some(p) = &mut v.git {
                                    p.apply_tab_width(n);
                                }
                                v.persist_ui_state(cx);
                                let mut next = v.app_prefs.clone();
                                next.git.default_tab_width = n;
                                v.save_app_prefs(next, cx);
                            });
                        },
                    )
                },
                false,
                cx,
            ))
            .child(card_row(
                "代码语法高亮",
                "为差异比较和文件预览启用多语言词法高亮。",
                Switch::new("sw-syntax")
                    .checked(syntax_on)
                    .on_change(cx.listener(|v, on: &bool, _, cx| {
                        v.ui_state.git_syntax_highlight = *on;
                        v.persist_ui_state(cx);
                        cx.notify();
                    })),
                false,
                cx,
            ))
            .child(card_row(
                "差异自动换行",
                "关闭后改为水平滚动保持长代码单行对齐。",
                Switch::new("sw-wrap").checked(wrap).on_change(cx.listener(
                    |v, on: &bool, _, cx| {
                        v.ui_state.git_wrap = Some(*on);
                        if let Some(p) = &mut v.git {
                            p.layout.wrap = *on;
                        }
                        v.persist_ui_state(cx);
                        cx.notify();
                    },
                )),
                false,
                cx,
            ))
            .child(card_row(
                "默认忽略空白差异",
                "忽略行尾与缩进空白变更，持久化为当前工作区默认。",
                Switch::new("sw-ignore-ws")
                    .checked(ignore_ws)
                    .on_change(cx.listener(|v, on: &bool, _, cx| {
                        v.ui_state.git_ignore_ws = *on;
                        if let Some(p) = &mut v.git {
                            p.layout.ignore_ws = *on;
                        }
                        v.persist_ui_state(cx);
                        let mut next = v.app_prefs.clone();
                        next.git.diff_ignore_whitespace = *on;
                        v.save_app_prefs(next, cx);
                    })),
                false,
                cx,
            ))
            .child(card_row(
                "差异上下文行数",
                "折叠状态下变更块上下保留的未修改参考行数（立即应用于当前差异页）。",
                {
                    let vals = [3u8, 5, 10];
                    let sel = vals.iter().position(|&n| n == git_prefs.diff_context_lines);
                    let owner = cx.weak_entity();
                    shell::segmented_bar_opt(
                        "diff-ctx-seg",
                        &["3 行", "5 行", "10 行"],
                        sel,
                        move |ix, _, cx| {
                            let lines = vals[ix];
                            let _ = owner.update(cx, |v, cx| {
                                let mut next = v.app_prefs.clone();
                                next.git.diff_context_lines = lines;
                                v.save_app_prefs(next, cx);
                                if let Some(p) = &mut v.git {
                                    p.detail.patch.set_context_lines(lines);
                                }
                                cx.notify();
                            });
                        },
                    )
                },
                false,
                cx,
            ))
            .child(card_row(
                "默认展开全部上下文",
                "关闭时自动折叠未修改行，聚焦实际变更块。",
                Switch::new("sw-full").checked(full).on_change(cx.listener(
                    |v, on: &bool, _, cx| {
                        v.ui_state.git_full = Some(*on);
                        if let Some(p) = &mut v.git {
                            p.layout.full = *on;
                        }
                        v.persist_ui_state(cx);
                        cx.notify();
                    },
                )),
                true,
                cx,
            ));

        let hist_card = card("提交历史列表", None, None, cx)
            .child(card_row(
                "单页增量加载条数",
                "接近列表底部时按此步长自动预取下一页提交。",
                {
                    let vals = [100usize, 200, 500];
                    let cur_idx = vals.iter().position(|&n| n == page_size);
                    let owner = cx.weak_entity();
                    shell::segmented_bar_opt(
                        "pgsz-seg",
                        &["100 条", "200 条", "500 条"],
                        cur_idx,
                        move |ix, _, cx| {
                            let n = vals[ix];
                            let _ = owner.update(cx, |v, cx| {
                                v.ui_state.git_page_size = n;
                                v.persist_ui_state(cx);
                                let mut next = v.app_prefs.clone();
                                next.git.default_page_size = n;
                                v.save_app_prefs(next, cx);
                            });
                        },
                    )
                },
                false,
                cx,
            ))
            .child(card_row(
                "相对时间格式",
                "开启后显示「今天 / 3 天前」，关闭显示绝对日期。",
                Switch::new("sw-rel-time")
                    .checked(rel_time)
                    .on_change(cx.listener(|v, on: &bool, _, cx| {
                        v.ui_state.git_relative_time = *on;
                        v.persist_ui_state(cx);
                        cx.notify();
                    })),
                false,
                cx,
            ))
            .child(checkbox_grid(
                vec![
                    Checkbox::new("col-author")
                        .small()
                        .checked(show_author)
                        .label("显示作者列")
                        .on_change(cx.listener(|v, on: &bool, _, cx| {
                            v.ui_state.git_show_author = *on;
                            v.persist_ui_state(cx);
                            cx.notify();
                        }))
                        .into_any_element(),
                    Checkbox::new("col-date")
                        .small()
                        .checked(show_date)
                        .label("显示日期列")
                        .on_change(cx.listener(|v, on: &bool, _, cx| {
                            v.ui_state.git_show_date = *on;
                            v.persist_ui_state(cx);
                            cx.notify();
                        }))
                        .into_any_element(),
                    Checkbox::new("col-sha")
                        .small()
                        .checked(show_sha)
                        .label("显示提交号列")
                        .on_change(cx.listener(|v, on: &bool, _, cx| {
                            v.ui_state.git_show_sha = *on;
                            v.persist_ui_state(cx);
                            cx.notify();
                        }))
                        .into_any_element(),
                ],
                3,
            ));

        let ref_checks: Vec<AnyElement> = DEFAULT_REF_GROUPS
            .iter()
            .enumerate()
            .map(|(idx, (key, label))| {
                let k = (*key).to_owned();
                let visible = !hidden.contains(&k);
                Checkbox::new(SharedString::from(format!("set-grp-{idx}")))
                    .small()
                    .checked(visible)
                    .label(*label)
                    .on_change(cx.listener(move |v, on: &bool, _, cx| {
                        v.ui_state.git_ref_hidden.retain(|x| x != &k);
                        if !*on {
                            v.ui_state.git_ref_hidden.push(k.clone());
                        }
                        v.persist_ui_state(cx);
                        v.rebuild_ref_tree(cx);
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();

        let ref_card = card(
            "左侧引用栏",
            Some("也可在引用栏标题处拖拽分组顺序。"),
            Some(
                Button::new("set-ref-reset")
                    .xsmall()
                    .ghost()
                    .label("恢复默认")
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.ui_state.git_ref_order.clear();
                        v.ui_state.git_ref_hidden.clear();
                        v.ui_state.git_ref_sort.clear();
                        v.ui_state.git_worktree_wrap = true;
                        v.persist_ui_state(cx);
                        v.rebuild_ref_tree(cx);
                        cx.notify();
                    }))
                    .into_any_element(),
            ),
            cx,
        )
        .child(card_row(
            "显示引用栏",
            "隐藏后将更多水平空间留给提交历史和差异。",
            Switch::new("sw-refs")
                .checked(refs_visible)
                .on_change(cx.listener(|v, on: &bool, _, cx| {
                    v.ui_state.git_refs_visible = Some(*on);
                    if let Some(p) = &mut v.git {
                        p.layout.refs = Some(*on);
                    }
                    v.persist_ui_state(cx);
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "工作树长名称换行",
            "避免长任务编号与中文标题被截断。",
            Switch::new("sw-wt-wrap")
                .checked(wrap_wt)
                .on_change(cx.listener(|v, on: &bool, _, cx| {
                    v.ui_state.git_worktree_wrap = *on;
                    v.persist_ui_state(cx);
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "分支排序方式",
            "控制本地/远端/标签分支同级顺序。",
            {
                let cur_idx = match sort.as_str() {
                    "current_first" => 1,
                    "name_desc" => 2,
                    _ => 0,
                };
                let owner = cx.weak_entity();
                shell::segmented_bar(
                    "set-ref-sort-seg",
                    &["名称升序", "当前置顶", "名称降序"],
                    cur_idx,
                    move |ix, _w, cx| {
                        let next = match ix {
                            1 => "current_first",
                            2 => "name_desc",
                            _ => "",
                        };
                        let _ = owner.update(cx, |v, cx| {
                            v.ui_state.git_ref_sort = next.into();
                            v.persist_ui_state(cx);
                            v.rebuild_ref_tree(cx);
                            cx.notify();
                        });
                    },
                )
            },
            false,
            cx,
        ))
        .child(
            div()
                .px_4()
                .pt_2p5()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground)
                .child("显示分组"),
        )
        .child(checkbox_grid(ref_checks, 3))
        .child({
            let ws_rules = self.ui_state.git_workspace_hidden_ref_rules.clone();
            let mut row = v_flex()
                .px_4()
                .py_2p5()
                .gap_1p5()
                .border_t_1()
                .border_color(cx.theme().border.opacity(0.45));
            let mut head_row = h_flex().items_center().justify_between().gap_2();
            head_row = head_row.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("工作区继承的隐藏分支规则（{}）", ws_rules.len())),
            );
            if !ws_rules.is_empty() {
                head_row = head_row.child(
                    Button::new("set-ws-hidden-clear")
                        .xsmall()
                        .ghost()
                        .label("清空全部")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.clear_workspace_hidden_ref_rules(w, cx);
                            cx.notify();
                        })),
                );
            }
            row = row.child(head_row);
            if ws_rules.is_empty() {
                row = row.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("暂无全局隐藏规则；可在 Git 引用栏菜单中将当前隐藏规则保存为工作区默认。"),
                );
            } else {
                let mut chips = h_flex().flex_wrap().gap_1p5();
                for (idx, rule) in ws_rules.into_iter().enumerate() {
                    let r_rm = rule.clone();
                    chips = chips.child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .h(px(22.))
                            .rounded(px(6.))
                            .bg(cx.theme().muted.opacity(0.55))
                            .text_xs()
                            .child(div().max_w(px(220.)).truncate().child(rule))
                            .child(
                                Button::new(SharedString::from(format!("ws-hide-rm-{idx}")))
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("x").size(px(11.)))
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.toggle_workspace_hidden_ref_rule(r_rm.clone(), w, cx);
                                    })),
                            ),
                    );
                }
                row = row.child(chips);
            }
            row
        });

        let behavior_card = card(
            "工作区与工作树行为",
            Some("控制 Git 页签复用、纯净模式以及建树时的默认初始化同步偏好。"),
            None,
            cx,
        )
        .child(card_row(
            "主仓/工作树切换复用已有页签",
            "开启时切回主仓或打开工作树优先跳转并保留原页签状态；关闭则重置筛选与滚动重新打开。",
            Switch::new("sw-git-reuse-tab")
                .checked(self.ui_state.git_reuse_tab)
                .on_change(cx.listener(|v, on: &bool, _, cx| {
                    v.ui_state.git_reuse_tab = *on;
                    v.persist_ui_state(cx);
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "纯净 Git 模式（不受仓库策略与需求锁定影响）",
            "开启后单仓 Git 操作跳过仓库策略、构建生成文件过滤、人工验收保护与需求锁定；不影响需求交付与 MCP 权限边界。",
            Switch::new("sw-git-pure-mode")
                .checked(self.ui_state.git_pure_mode)
                .on_change(cx.listener(|v, on: &bool, _, cx| {
                    v.ui_state.git_pure_mode = *on;
                    v.persist_ui_state(cx);
                    let mut next = v.app_prefs.clone();
                    next.git.default_pure_mode = *on;
                    v.save_app_prefs(next, cx);
                })),
            false,
            cx,
        ))
        .child(card_row(
            "建树默认自动同步初始化文件",
            "全局默认值：新建工作树时自动同步 init.copy / init.link 白名单（可被仓库策略 `worktree.auto_sync_init_files` 覆盖）。",
            Switch::new("sw-git-auto-sync-init")
                .checked(git_prefs.auto_sync_init_files)
                .on_change(cx.listener(|v, on: &bool, _, cx| {
                    let mut next = v.app_prefs.clone();
                    next.git.auto_sync_init_files = *on;
                    v.save_app_prefs(next, cx);
                    cx.notify();
                })),
            true,
            cx,
        ));

        let pull_all_branches = self.ui_state.git_pull_all_branches;
        let pull_strategy = self.ui_state.git_pull_strategy;
        let is_rebase = pull_strategy == gitspace_domain::history::PullStrategy::Rebase;
        let remote_sync_card = card("远端同步", None, None, cx)
            .child(card_row(
                "同步分支范围",
                "控制拉取或获取时仅同步当前分支对应的远端分支，还是同步全部远端分支；整合仅作用于当前分支。",
                {
                    let owner = cx.weak_entity();
                    shell::segmented_bar(
                        "set-pull-scope-seg",
                        &["仅当前分支", "全部远端分支"],
                        usize::from(pull_all_branches),
                        move |ix, _, cx| {
                            let all = ix == 1;
                            let _ = owner.update(cx, |v, cx| {
                                v.ui_state.git_pull_all_branches = all;
                                v.persist_ui_state(cx);
                                cx.notify();
                            });
                        },
                    )
                },
                false,
                cx,
            ))
            .child(card_row(
                "拉取整合方式",
                "控制本地与远端分叉时采用变基拉取还是合并拉取，默认变基以保持线性历史；可快进时均直接快进。",
                {
                    let owner = cx.weak_entity();
                    shell::segmented_bar(
                        "set-pull-strategy-seg",
                        &["变基拉取", "合并拉取"],
                        usize::from(!is_rebase),
                        move |ix, _, cx| {
                            let strategy = if ix == 0 {
                                gitspace_domain::history::PullStrategy::Rebase
                            } else {
                                gitspace_domain::history::PullStrategy::Merge
                            };
                            let _ = owner.update(cx, |v, cx| {
                                v.ui_state.git_pull_strategy = strategy;
                                v.persist_ui_state(cx);
                                let mut next = v.app_prefs.clone();
                                next.git.default_pull_strategy = strategy;
                                v.save_app_prefs(next, cx);
                            });
                        },
                    )
                },
                false,
                cx,
            ))
            .child(card_row(
                "获取自动清理已删远端引用（--prune）",
                "获取时自动移除远端已删除分支的本地跟踪引用。",
                Switch::new("sw-fetch-prune")
                    .checked(git_prefs.fetch_prune)
                    .on_change(cx.listener(|v, on: &bool, _, cx| {
                        let mut next = v.app_prefs.clone();
                        next.git.fetch_prune = *on;
                        v.save_app_prefs(next, cx);
                        cx.notify();
                    })),
                false,
                cx,
            ))
            .child(card_row(
                "获取同步远端标签（--tags）",
                "获取远端更新时一并拉取远端全部标签。",
                Switch::new("sw-fetch-tags")
                    .checked(git_prefs.fetch_tags)
                    .on_change(cx.listener(|v, on: &bool, _, cx| {
                        let mut next = v.app_prefs.clone();
                        next.git.fetch_tags = *on;
                        v.save_app_prefs(next, cx);
                        cx.notify();
                    })),
                false,
                cx,
            ))
            .child(card_row(
                "变基拉取自动储藏（--autostash）",
                "工作区有未提交修改时，拉取前自动临时储藏并在整合完成后恢复。",
                Switch::new("sw-pull-autostash")
                    .checked(git_prefs.pull_autostash)
                    .on_change(cx.listener(|v, on: &bool, _, cx| {
                        let mut next = v.app_prefs.clone();
                        next.git.pull_autostash = *on;
                        v.save_app_prefs(next, cx);
                        cx.notify();
                    })),
                false,
                cx,
            ))
            .child(card_row(
                "推送附带可达附注标签（--follow-tags）",
                "推送分支提交时自动一并推送关联的附注标签。",
                Switch::new("sw-push-follow-tags")
                    .checked(git_prefs.push_follow_tags)
                    .on_change(cx.listener(|v, on: &bool, _, cx| {
                        let mut next = v.app_prefs.clone();
                        next.git.push_follow_tags = *on;
                        v.save_app_prefs(next, cx);
                        cx.notify();
                    })),
                true,
                cx,
            ));

        scroll_column(
            "settings-git-prefs",
            vec![
                diff_card.into_any_element(),
                remote_sync_card.into_any_element(),
                behavior_card.into_any_element(),
                hist_card.into_any_element(),
                ref_card.into_any_element(),
            ],
            cx,
        )
    }
}
