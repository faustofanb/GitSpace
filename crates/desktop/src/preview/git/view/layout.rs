//! Git 次级仓库页签条（含需求分组）与主视图骨架。

use super::*;

impl WorkspacePreview {
    /// 次级仓库页签条：支持同需求工作树自动归组（可折叠彩色边框组容器），与顶部应用级工作区标签明确区分视觉层级。
    pub(super) fn git_tabs(&self, p: &GitPage, cx: &Context<Self>) -> impl IntoElement + use<> {
        let dark = cx.theme().is_dark();
        let items = plan_tab_strip(&p.tabs, |co| self.checkout_req_group(p, co));
        let mut row = h_flex()
            .id("git-tabs")
            .h_full()
            .min_w_0()
            .flex_shrink_1()
            .items_center()
            .gap(px(4.))
            .overflow_x_scroll();

        for item in items {
            match item {
                TabStripItem::Group {
                    req_id,
                    title,
                    members,
                } => {
                    let color = git_tab_group_color(&req_id, cx);
                    let grp_key = shell::stable_key(&req_id);
                    let collapsed = p.collapsed_tab_groups.contains(&req_id);
                    let contains_active = members.iter().any(|&idx| {
                        p.tabs
                            .get(idx)
                            .is_some_and(|co| Self::same_checkout(co, &p.query.checkout))
                    });
                    let has_inactive_member = members.iter().any(|&idx| {
                        p.tabs
                            .get(idx)
                            .is_some_and(|co| !Self::same_checkout(co, &p.query.checkout))
                    });
                    let group_label = short_req_group_label(&req_id, &title);
                    let member_count = members.len();
                    let header_tip = if title.trim().is_empty() {
                        format!(
                            "{req_id}\n包含 {member_count} 个工作树页签 · 点击折叠/展开 · 右键管理"
                        )
                    } else {
                        format!(
                            "{req_id} · {title}\n包含 {member_count} 个工作树页签 · 点击折叠/展开 · 右键管理"
                        )
                    };
                    let req_toggle = req_id.clone();
                    let req_menu_toggle = req_id.clone();
                    let req_menu_open = req_id.clone();
                    let req_menu_close = req_id.clone();
                    let owner_menu = cx.weak_entity();
                    let header = h_flex()
                        .id(("git-tab-grp", grp_key))
                        .h_full()
                        .px(px(7.))
                        .gap(px(4.))
                        .flex_shrink_0()
                        .items_center()
                        .cursor_pointer()
                        .bg(color.opacity(if dark { 0.22 } else { 0.14 }))
                        .hover(|s| s.bg(color.opacity(if dark { 0.30 } else { 0.20 })))
                        .when(!collapsed, |h| {
                            h.border_r_1().border_color(color.opacity(if dark {
                                0.38
                            } else {
                                0.26
                            }))
                        })
                        .child(
                            shell::icon(if collapsed {
                                "chevron-right"
                            } else {
                                "chevron-down"
                            })
                            .size(px(11.))
                            .flex_shrink_0()
                            .text_color(color),
                        )
                        .when(collapsed && contains_active, |h| {
                            h.child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(color))
                        })
                        .child(
                            div()
                                .max_w(px(124.))
                                .truncate()
                                .text_size(crate::themes::type_scale(cx).caption)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(color)
                                .child(group_label),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(4.))
                                .h((crate::themes::type_scale(cx).micro + px(5.)).max(px(15.)))
                                .line_height(
                                    (crate::themes::type_scale(cx).micro + px(5.)).max(px(15.)),
                                )
                                .rounded_full()
                                .bg(color.opacity(if dark { 0.26 } else { 0.18 }))
                                .text_size(crate::themes::type_scale(cx).micro)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(color)
                                .child(member_count.to_string()),
                        )
                        .tooltip(move |w, cx| Tooltip::new(header_tip.clone()).build(w, cx))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.toggle_git_tab_group(&req_toggle, cx);
                        }))
                        .context_menu(move |mut menu, _, _| {
                            let o1 = owner_menu.clone();
                            let t1 = req_menu_toggle.clone();
                            let o2 = owner_menu.clone();
                            let t2 = req_menu_open.clone();
                            let o3 = owner_menu.clone();
                            let t3 = req_menu_close.clone();
                            menu = menu
                                .item(
                                    PopupMenuItem::new(if collapsed {
                                        "展开页签组"
                                    } else {
                                        "折叠页签组"
                                    })
                                    .icon(shell::menu_icon(if collapsed {
                                        "chevron-down"
                                    } else {
                                        "chevron-right"
                                    }))
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = o1.update(cx, |v, cx| {
                                                v.toggle_git_tab_group(&t1, cx);
                                            });
                                        },
                                    ),
                                )
                                .item(
                                    PopupMenuItem::new("查看需求详情")
                                        .icon(shell::menu_icon("book-open"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o2.update(cx, |v, cx| {
                                                v.jump_to_work(
                                                    WorkJump {
                                                        req_id: Some(t2.clone()),
                                                        repo: None,
                                                        kind: WorkJumpKind::View,
                                                    },
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                            if has_inactive_member {
                                menu = menu.separator().item(
                                    PopupMenuItem::new(if contains_active {
                                        "关闭组内其他页签"
                                    } else {
                                        "关闭整组页签"
                                    })
                                    .icon(shell::menu_icon("x"))
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = o3.update(cx, |v, cx| {
                                                v.close_git_tab_group(&t3, cx);
                                            });
                                        },
                                    ),
                                );
                            }
                            menu
                        });

                    let mut frame = h_flex()
                        .h(px(26.))
                        .flex_shrink_0()
                        .items_center()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(color.opacity(if dark { 0.42 } else { 0.30 }))
                        .bg(color.opacity(if dark { 0.12 } else { 0.07 }))
                        .overflow_hidden()
                        .child(header);

                    if !collapsed {
                        let mut members_row = h_flex()
                            .h_full()
                            .px(px(2.))
                            .gap(px(2.))
                            .items_center()
                            .flex_shrink_0();
                        for &i in &members {
                            let Some(co) = p.tabs.get(i) else { continue };
                            let co_key = shell::stable_key(&format!(
                                "{}:{}",
                                co.relative_path.display(),
                                co.git_dir.display()
                            ));
                            let active = Self::same_checkout(co, &p.query.checkout);
                            let path = self.repo_full_display(co.relative_path.as_path());
                            let label = self.repo_short_name(co.relative_path.as_path());
                            let tip = if title.trim().is_empty() {
                                format!("{req_id}\n{path}")
                            } else {
                                format!("{req_id} · {title}\n{path}")
                            };
                            let query = (!active).then(|| {
                                p.inactive
                                    .iter()
                                    .find(|t| Self::same_checkout(&t.query.checkout, co))
                                    .map(|t| t.query.clone())
                                    .unwrap_or_else(|| self.query_for_checkout(co.clone()))
                            });
                            let closed = co.clone();
                            let closed_mid = co.clone();
                            members_row = members_row.child(
                                h_flex()
                                    .id(("checkout-tab", co_key))
                                    .relative()
                                    .h(px(22.))
                                    .px(px(7.))
                                    .gap_1()
                                    .rounded(px(5.))
                                    .text_size(crate::themes::type_scale(cx).compact)
                                    .flex_shrink_0()
                                    .items_center()
                                    .when(active, |e| {
                                        e.bg(cx.theme().background)
                                            .border_1()
                                            .border_color(color.opacity(0.45))
                                            .text_color(cx.theme().foreground)
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(
                                                div()
                                                    .absolute()
                                                    .bottom_0()
                                                    .left(px(6.))
                                                    .right(px(6.))
                                                    .h(px(2.))
                                                    .rounded_t(px(2.))
                                                    .bg(color),
                                            )
                                    })
                                    .when(!active, |e| {
                                        e.text_color(cx.theme().muted_foreground)
                                            .hover(|s| s.bg(color.opacity(0.14)))
                                    })
                                    .child(shell::icon("panels-top-left").size(px(12.)).text_color(
                                        if active { color } else { color.opacity(0.75) },
                                    ))
                                    .child(div().max_w(px(184.)).truncate().child(label))
                                    .when(self.running_bg_for_checkout(co).is_some(), |e| {
                                        e.child(shell::pulse_dot(
                                            ("git-tab-live", co_key),
                                            cx.theme().success,
                                        ))
                                    })
                                    .when(self.is_ai_generating_for(co), |e| {
                                        e.child(
                                            gpui_kit::component::spinner::Spinner::new().xsmall(),
                                        )
                                    })
                                    .when(
                                        !self.is_ai_generating_for(co)
                                            && self.has_ready_ai_commit_for(co),
                                        |e| {
                                            e.child(
                                                div()
                                                    .size(px(6.))
                                                    .flex_shrink_0()
                                                    .rounded_full()
                                                    .bg(cx.theme().primary),
                                            )
                                        },
                                    )
                                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                    .when_some(query, |e, query| {
                                        e.cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Middle,
                                                cx.listener(move |v, _, _, cx| {
                                                    cx.stop_propagation();
                                                    v.close_git_tab(&closed_mid, cx);
                                                }),
                                            )
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                v.switch_git_tab(query.clone(), w, cx)
                                            }))
                                            .child(
                                                Button::new(("close-tab", co_key))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(shell::icon("x").size(px(11.)))
                                                    .tooltip("关闭后台工作树页签")
                                                    .on_click(cx.listener(move |v, _, _, cx| {
                                                        cx.stop_propagation();
                                                        v.close_git_tab(&closed, cx)
                                                    })),
                                            )
                                    }),
                            );
                        }
                        frame = frame.child(members_row);
                    }
                    row = row.child(frame);
                }
                TabStripItem::Standalone(i) => {
                    let Some(co) = p.tabs.get(i) else { continue };
                    let co_key = shell::stable_key(&format!(
                        "{}:{}",
                        co.relative_path.display(),
                        co.git_dir.display()
                    ));
                    let active = Self::same_checkout(co, &p.query.checkout);
                    let path = self.repo_full_display(co.relative_path.as_path());
                    let label = self.repo_short_name(co.relative_path.as_path());
                    let tip = match self.checkout_req_group(p, co) {
                        Some((req_id, title)) if !title.trim().is_empty() => {
                            format!("{req_id} · {title}\n{path}")
                        }
                        Some((req_id, _)) => format!("{req_id}\n{path}"),
                        None => path,
                    };
                    let query = (!active).then(|| {
                        p.inactive
                            .iter()
                            .find(|t| Self::same_checkout(&t.query.checkout, co))
                            .map(|t| t.query.clone())
                            .unwrap_or_else(|| self.query_for_checkout(co.clone()))
                    });
                    let closed = co.clone();
                    let closed_mid = co.clone();
                    row = row.child(
                        h_flex()
                            .id(("checkout-tab", co_key))
                            .relative()
                            .h(px(26.))
                            .px_2()
                            .gap_1()
                            .rounded(px(6.))
                            .text_size(crate::themes::type_scale(cx).compact)
                            .flex_shrink_0()
                            .items_center()
                            .when(active, |e| {
                                e.bg(cx.theme().background)
                                    .border_1()
                                    .border_color(cx.theme().border.opacity(0.85))
                                    .text_color(cx.theme().foreground)
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(
                                        div()
                                            .absolute()
                                            .bottom_0()
                                            .left(px(6.))
                                            .right(px(6.))
                                            .h(px(2.))
                                            .rounded_t(px(2.))
                                            .bg(cx.theme().primary),
                                    )
                            })
                            .when(!active, |e| {
                                e.text_color(cx.theme().muted_foreground)
                                    .hover(|s| s.bg(cx.theme().list_hover))
                            })
                            .child(
                                shell::icon(if co.git_dir == co.repo.common.path {
                                    "folder-git-2"
                                } else {
                                    "panels-top-left"
                                })
                                .size(px(13.)),
                            )
                            .child(div().max_w(px(206.)).truncate().child(label))
                            .when(self.running_bg_for_checkout(co).is_some(), |e| {
                                e.child(shell::pulse_dot(
                                    ("git-tab-live", co_key),
                                    cx.theme().success,
                                ))
                            })
                            .when(self.is_ai_generating_for(co), |e| {
                                e.child(gpui_kit::component::spinner::Spinner::new().xsmall())
                            })
                            .when(
                                !self.is_ai_generating_for(co) && self.has_ready_ai_commit_for(co),
                                |e| {
                                    e.child(
                                        div()
                                            .size(px(6.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(cx.theme().primary),
                                    )
                                },
                            )
                            .when(co.git_dir != co.repo.common.path, |e| {
                                e.child(
                                    div()
                                        .px(px(4.))
                                        .h((crate::themes::type_scale(cx).micro + px(5.))
                                            .max(px(15.)))
                                        .line_height(
                                            (crate::themes::type_scale(cx).micro + px(5.))
                                                .max(px(15.)),
                                        )
                                        .rounded(px(4.))
                                        .bg(cx.theme().link.opacity(0.14))
                                        .text_size(crate::themes::type_scale(cx).micro)
                                        .text_color(cx.theme().link)
                                        .child("树"),
                                )
                            })
                            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                            .when_some(query, |e, query| {
                                e.cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Middle,
                                        cx.listener(move |v, _, _, cx| {
                                            cx.stop_propagation();
                                            v.close_git_tab(&closed_mid, cx);
                                        }),
                                    )
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.switch_git_tab(query.clone(), w, cx)
                                    }))
                                    .child(
                                        Button::new(("close-tab", co_key))
                                            .ghost()
                                            .xsmall()
                                            .icon(shell::icon("x").size(px(11.)))
                                            .tooltip("关闭后台仓库页签")
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                cx.stop_propagation();
                                                v.close_git_tab(&closed, cx)
                                            })),
                                    )
                            }),
                    );
                }
            }
        }
        h_flex()
            .w_full()
            .h(px(34.))
            .px_3()
            .flex_shrink_0()
            .min_w_0()
            .items_center()
            .gap_1()
            .bg(cx.theme().muted.opacity(0.32))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(row)
            .child(
                shell::tool("add-repo-tab", "plus", "打开其他已登记仓库")
                    .xsmall()
                    .flex_shrink_0()
                    .on_click(cx.listener(|v, _, w, cx| v.pick_checkout(w, cx))),
            )
            .child(div().flex_1())
    }

    /// 渲染单仓 Git 主体视图（页签条、工具栏、引用栏与主工作区）。
    pub(in crate::preview) fn git_body(
        &self,
        p: &GitPage,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let docked = self.docked(w);
        let refs = p.layout.show_refs(w, docked);
        let focus =
            docked && p.layout.focus_diff && (p.detail.row.is_some() || p.mode == GitMode::Files);
        let width = w.viewport_size().width - px(64.);
        let right = (width * 0.435).max(px(360.));
        let left = (width * 0.185).clamp(px(218.), px(304.));
        let refs_target_w = if refs && !focus { left.as_f32() } else { 0.0 };
        let refs_cur_w = shell::spring_move_f32("git-refs-w", refs_target_w, w, cx);
        let room = if p.layout.bottom {
            width - px(refs_cur_w)
        } else {
            p.layout
                .panes
                .read(cx)
                .sizes()
                .first()
                .copied()
                .filter(|v| *v >= px(300.))
                .unwrap_or(width - px(refs_cur_w) - if docked { right } else { px(0.) })
        };
        let refs_focus = p.layout.refs_focus.clone();
        let list_focus = p.layout.list_focus.clone();
        let detail_focus = p.layout.detail_focus.clone();
        let list_pane_focused = list_focus.is_focused(w) || self.focus.is_focused(w);
        let inner_group = if p.mode == GitMode::Changes {
            let right_pane = pane(cx)
                .track_focus(&detail_focus)
                .child(self.diff_panel(p, cx));
            h_resizable("git-changes-split")
                .with_state(&p.layout.changes_split)
                .child(
                    resizable_panel()
                        .visible(!focus)
                        .size(px(340.))
                        .flex_grow_0()
                        .size_range(px(260.)..px(540.))
                        .child(
                            div()
                                .size_full()
                                .track_focus(&list_focus)
                                .child(self.changes_panel(p, list_pane_focused, cx)),
                        ),
                )
                .child(
                    resizable_panel()
                        .size_range(px(360.)..Pixels::MAX)
                        .child(right_pane),
                )
                .into_any_element()
        } else if p.layout.bottom {
            let vertical = v_resizable("git-bottom-split")
                .with_state(&p.layout.dock_split)
                .child(
                    resizable_panel()
                        .visible(!focus)
                        .size_range(px(160.)..Pixels::MAX)
                        .child(
                            div()
                                .size_full()
                                .track_focus(&list_focus)
                                .child(self.middle(p, room, list_pane_focused, cx)),
                        ),
                )
                .child(
                    resizable_panel()
                        .visible(docked)
                        .size((w.viewport_size().height * 0.42).max(px(240.)))
                        .size_range(px(170.)..Pixels::MAX)
                        .child(
                            div()
                                .size_full()
                                .track_focus(&detail_focus)
                                .child(self.git_details(p, cx)),
                        ),
                );
            h_flex()
                .size_full()
                .min_h_0()
                .when(refs_cur_w > 1.0, |row| {
                    let rf = refs_focus.clone();
                    row.child(
                        div()
                            .w(px(refs_cur_w))
                            .h_full()
                            .flex_shrink_0()
                            .overflow_hidden()
                            .border_r_1()
                            .border_color(cx.theme().border)
                            .opacity((refs_cur_w / left.as_f32()).clamp(0.0, 1.0))
                            .track_focus(&rf)
                            .child(div().w(left).h_full().child(self.reference_bar(p, w, cx))),
                    )
                })
                .child(div().flex_1().min_w_0().h_full().min_h_0().child(vertical))
                .into_any_element()
        } else {
            let main_split = h_resizable("git-columns")
                .with_state(&p.layout.panes)
                .child(
                    resizable_panel()
                        .visible(!focus)
                        .size_range(px(316.)..Pixels::MAX)
                        .child(
                            div()
                                .size_full()
                                .track_focus(&list_focus)
                                .child(self.middle(p, room, list_pane_focused, cx)),
                        ),
                )
                .child(
                    resizable_panel()
                        .visible(docked)
                        .size(right)
                        .size_range(px(346.)..Pixels::MAX)
                        .child(
                            div()
                                .size_full()
                                .track_focus(&detail_focus)
                                .child(self.git_details(p, cx)),
                        ),
                );
            h_flex()
                .size_full()
                .min_h_0()
                .when(refs_cur_w > 1.0, |row| {
                    let rf = refs_focus.clone();
                    row.child(
                        div()
                            .w(px(refs_cur_w))
                            .h_full()
                            .flex_shrink_0()
                            .overflow_hidden()
                            .border_r_1()
                            .border_color(cx.theme().border)
                            .opacity((refs_cur_w / left.as_f32()).clamp(0.0, 1.0))
                            .track_focus(&rf)
                            .child(div().w(left).h_full().child(self.reference_bar(p, w, cx))),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .min_h_0()
                        .child(main_split),
                )
                .into_any_element()
        };
        let group = div().size_full().min_h_0().min_w_0().child(inner_group);
        let main_panel = if p.term.open {
            let active_run = p
                .term
                .active_bg_run
                .and_then(|id| self.bg_run_by_id(id))
                .or_else(|| self.latest_bg_for_checkout(&p.snapshot.checkout));
            let active_run_id = active_run.map(|r| r.id);
            let active_term = active_run.map(|r| r.terminal.clone());
            let term_alive = active_run.is_some_and(|r| r.is_running());
            let term_is_shell = active_run.is_some_and(|r| r.is_shell);
            let term_running = active_run.is_some_and(|r| r.is_active_command());
            let term_cancelled = active_run.is_some_and(|r| r.is_cancelled(cx));
            let term_exit_code = active_run.and_then(|r| r.exit_code(cx));
            let term_elapsed_ms = active_run.map(|r| r.elapsed_ms(cx));
            let term_cmd_label = active_run
                .filter(|r| !r.is_shell && !r.display_cmd.trim().is_empty())
                .map(|r| r.display_cmd.clone());
            let cwd_full = active_run
                .map(|r| r.cwd.clone())
                .or_else(|| {
                    self.workspace_root_path()
                        .map(|r| r.join(&p.snapshot.checkout.relative_path))
                })
                .unwrap_or_else(|| p.snapshot.checkout.relative_path.clone());
            let cwd_full_str = cwd_full.display().to_string();
            let cwd_short_str = self
                .workspace_root_path()
                .and_then(|root| cwd_full.strip_prefix(root).ok())
                .map(|rel| {
                    let s = rel.display().to_string();
                    if s.is_empty() { ".".to_owned() } else { s }
                })
                .unwrap_or_else(|| cwd_full_str.clone());
            let term_status_badge = if term_running {
                let txt = term_elapsed_ms.map_or_else(
                    || "运行中".to_owned(),
                    |ms| format!("运行中 · {}", super::super::bg_jobs::format_bg_elapsed(ms)),
                );
                Some(shell::badge(txt, shell::Tone::Primary, cx))
            } else if term_is_shell && term_alive {
                Some(shell::badge("终端就绪", shell::Tone::Neutral, cx))
            } else if term_cancelled {
                Some(shell::badge("已中止", shell::Tone::Warning, cx))
            } else {
                term_exit_code.map(|code| {
                    let base = if code == 0 {
                        "退出 0".to_owned()
                    } else {
                        format!("退出 {code}")
                    };
                    let txt = term_elapsed_ms.map_or(base.clone(), |ms| {
                        format!("{base} · {}", super::super::bg_jobs::format_bg_elapsed(ms))
                    });
                    shell::badge(
                        txt,
                        if code == 0 {
                            shell::Tone::Success
                        } else {
                            shell::Tone::Danger
                        },
                        cx,
                    )
                })
            };

            // 当前检出的会话标签列表（若当前激活会话属于其他检出也一并展示）。
            let cur_co = &p.snapshot.checkout;
            let mut local_tabs: Vec<(u64, String, bool, bool, bool, Option<i32>)> = Vec::new();
            let mut other_sessions: Vec<(u64, bool, String, String, u64)> = Vec::new();
            for r in &self.bg_runs {
                let same_co = Self::same_checkout(&r.checkout, cur_co);
                let is_active_tab = active_run_id == Some(r.id);
                if same_co || is_active_tab {
                    local_tabs.push((
                        r.id,
                        r.title.clone(),
                        r.is_shell,
                        r.is_active_command(),
                        r.is_cancelled(cx),
                        r.exit_code(cx),
                    ));
                } else {
                    other_sessions.push((
                        r.id,
                        r.is_active_command(),
                        r.checkout_label.clone(),
                        r.title.clone(),
                        r.elapsed_ms(cx),
                    ));
                }
            }
            other_sessions.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));

            let term_body = if let Some(term_entity) = active_term.clone() {
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(term_entity)
                    .into_any_element()
            } else {
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap_2p5()
                    .bg(cx.theme().muted.opacity(0.14))
                    .child(
                        shell::icon("terminal")
                            .size(px(22.))
                            .text_color(cx.theme().muted_foreground.opacity(0.7)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("暂无活跃终端会话"),
                    )
                    .child(
                        Button::new("tm-start-shell")
                            .small()
                            .primary()
                            .icon(shell::icon("terminal").size(px(13.)))
                            .label("启动交互终端")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.ensure_active_terminal_shell(w, cx);
                            })),
                    )
                    .into_any_element()
            };

            let copy_term = active_term.clone();
            let expanded = p.term.expanded;
            let mut tab_strip = h_flex()
                .id("tm-tab-strip")
                .flex_1()
                .min_w_0()
                .h_full()
                .gap_1()
                .items_center()
                .overflow_x_scroll();
            if local_tabs.is_empty() {
                tab_strip = tab_strip.child(
                    h_flex()
                        .gap_1p5()
                        .px_1()
                        .items_center()
                        .child(
                            shell::icon("terminal")
                                .size(px(13.))
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(shell::title("单仓终端")),
                );
            } else {
                for (tid, t_title, t_is_shell, t_running, t_cancelled, t_exit) in local_tabs {
                    let is_act = active_run_id == Some(tid);
                    let dot_el: AnyElement = if t_running {
                        shell::pulse_dot(("tm-tab-dot", tid as usize), cx.theme().success)
                            .into_any_element()
                    } else if t_cancelled {
                        div()
                            .size(px(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(cx.theme().warning)
                            .into_any_element()
                    } else if let Some(code) = t_exit {
                        div()
                            .size(px(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(if code == 0 {
                                cx.theme().success
                            } else {
                                cx.theme().danger
                            })
                            .into_any_element()
                    } else if t_is_shell {
                        shell::icon("terminal")
                            .size(px(11.))
                            .flex_shrink_0()
                            .text_color(if is_act {
                                cx.theme().primary
                            } else {
                                cx.theme().muted_foreground
                            })
                            .into_any_element()
                    } else {
                        div()
                            .size(px(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(cx.theme().muted_foreground.opacity(0.5))
                            .into_any_element()
                    };
                    let t_tab_border = cx.theme().border;
                    let t_tab_bg = cx.theme().background;
                    let t_tab_hover = cx.theme().list_hover;
                    let t_tab_fg = if is_act {
                        cx.theme().foreground
                    } else {
                        cx.theme().muted_foreground
                    };
                    tab_strip = tab_strip.child(
                        h_flex()
                            .id(("tm-tab", tid as usize))
                            .flex_shrink_0()
                            .h(px(24.))
                            .pl_2()
                            .pr_1()
                            .gap_1p5()
                            .items_center()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(if is_act {
                                t_tab_border
                            } else {
                                transparent_black()
                            })
                            .when(is_act, |el| el.bg(t_tab_bg))
                            .when(!is_act, |el| el.hover(move |s| s.bg(t_tab_hover)))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(t_tab_fg)
                            .when(is_act, |el| el.font_weight(FontWeight::MEDIUM))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.focus_bg_run(tid, w, cx);
                            }))
                            .child(dot_el)
                            .child(div().max_w(px(140.)).truncate().child(t_title))
                            .child(
                                div()
                                    .id(("tm-tab-close", tid as usize))
                                    .size(px(16.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.))
                                    .text_color(cx.theme().muted_foreground)
                                    .hover(|s| {
                                        s.bg(cx.theme().muted).text_color(cx.theme().foreground)
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        cx.stop_propagation();
                                        v.close_background_run(tid, cx);
                                    }))
                                    .child(shell::icon("x").size(px(10.))),
                            ),
                    );
                }
            }
            tab_strip = tab_strip.child(
                Button::new("tm-new")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("plus").size(px(12.)))
                    .tooltip("保持当前任务后台运行，新建交互式终端会话")
                    .on_click(cx.listener(|v, _, w, cx| {
                        let (Some(p), Some(prof)) = (&v.git, &v.session.profile) else {
                            return;
                        };
                        let checkout = p.snapshot.checkout.clone();
                        let cwd = prof.workspace.root.path.join(&checkout.relative_path);
                        let id = v.start_terminal_session(checkout, cwd, w, cx);
                        if let Some(p) = &mut v.git {
                            p.term.active_bg_run = Some(id);
                            p.term.open = true;
                        }
                        cx.notify();
                    })),
            );
            if !other_sessions.is_empty() {
                let other_running = other_sessions.iter().any(|(_, running, _, _, _)| *running);
                let owner_sess = cx.weak_entity();
                tab_strip = tab_strip.child(shell::divider_v(cx)).child(
                    Button::new("tm-sessions")
                        .xsmall()
                        .ghost()
                        .when(other_running, |b| {
                            b.child(
                                div()
                                    .size(px(5.5))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(cx.theme().success),
                            )
                        })
                        .label(format!("其他 {}", other_sessions.len()))
                        .child(shell::icon("chevron-down").size(px(11.)))
                        .tooltip("切换查看其他检出的后台会话或中止运行中任务")
                        .dropdown_menu(move |mut menu, _, _| {
                            for (id, running, co_label, title, ms) in &other_sessions {
                                let st = if *running {
                                    format!(
                                        "运行中 {}",
                                        super::super::bg_jobs::format_bg_elapsed(*ms)
                                    )
                                } else {
                                    "已结束".into()
                                };
                                let o_sw = owner_sess.clone();
                                let sw_id = *id;
                                menu = menu.item(
                                    PopupMenuItem::new(format!("[{st}] {co_label} · {title}"))
                                        .icon(shell::icon("terminal"))
                                        .on_click(move |_, w, cx| {
                                            let _ = o_sw.update(cx, |v, cx| {
                                                v.focus_bg_run(sw_id, w, cx);
                                            });
                                        }),
                                );
                                if *running {
                                    let o_st = owner_sess.clone();
                                    let st_id = *id;
                                    menu =
                                        menu.item(
                                            PopupMenuItem::new(format!(
                                                "    停止 · {co_label} / {title}"
                                            ))
                                            .icon(shell::icon("x"))
                                            .on_click(move |_, _, cx| {
                                                let _ = o_st.update(cx, |v, cx| {
                                                    v.stop_background_run(st_id, cx);
                                                });
                                            }),
                                        );
                                }
                            }
                            menu
                        }),
                );
            }

            let top_bar = h_flex()
                .h(px(34.))
                .flex_shrink_0()
                .px_3()
                .gap_1p5()
                .items_center()
                .border_t_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted.opacity(0.32))
                .child(tab_strip)
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .items_center()
                        .when_some(term_status_badge, |b, badge| b.child(badge))
                        .when(term_running, |b| b.child(Spinner::new().xsmall()))
                        .when(active_run_id.is_some(), |b| b.child(shell::divider_v(cx)))
                        .when(term_running, |b| {
                            b.child(
                                Button::new("tm-stop")
                                    .xsmall()
                                    .outline()
                                    .icon(shell::icon("x").size(px(11.)))
                                    .label("中止")
                                    .tooltip("向当前进程组发送中止信号")
                                    .on_click(cx.listener(|v, _, _, cx| v.stop_repo_terminal(cx))),
                            )
                        })
                        .when_some(active_run_id, |b, rid| {
                            b.child(
                                shell::tool(
                                    "tm-restart",
                                    "rotate-ccw",
                                    "中止当前会话并按原目录与命令重新启动",
                                )
                                .xsmall()
                                .on_click(cx.listener(
                                    move |v, _, w, cx| {
                                        v.restart_background_run(rid, w, cx);
                                    },
                                )),
                            )
                        })
                        .child(
                            shell::tool(
                                "tm-nowrap",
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
                            shell::tool("tm-copy", "copy", "复制选区或当前终端屏幕内容")
                                .xsmall()
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(t) = &copy_term {
                                        let text = t.read(cx).copy_selection_or_screen();
                                        if !text.is_empty() {
                                            v.copy_with_receipt(text, "已复制终端内容", cx);
                                        }
                                    }
                                })),
                        )
                        .child(
                            shell::tool("tm-clear", "trash", "清空终端画面与回滚缓冲")
                                .xsmall()
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(id) = active_run_id {
                                        v.clear_bg_run_lines(id, cx);
                                    }
                                })),
                        )
                        .child(
                            shell::tool("tm-ext", "external-link", "在外部终端打开当前目录")
                                .xsmall()
                                .on_click(cx.listener(|v, _, _, cx| v.open_external_terminal(cx))),
                        )
                        .child(
                            shell::tool(
                                "tm-expand",
                                if expanded {
                                    "chevron-down"
                                } else {
                                    "chevron-up"
                                },
                                if expanded {
                                    "还原终端面板高度"
                                } else {
                                    "最大化终端面板"
                                },
                            )
                            .xsmall()
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.term.expanded = !p.term.expanded;
                                    cx.notify();
                                }
                            })),
                        )
                        .child(
                            shell::tool(
                                "tm-close",
                                "x",
                                "收起终端（运行中任务将在后台持续运行，可从底部状态栏随时找回）",
                            )
                            .xsmall()
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = &mut v.git {
                                    p.term.open = false;
                                    p.term.expanded = false;
                                    cx.notify();
                                }
                            })),
                        ),
                );

            let cwd_copy_val = cwd_full_str.clone();
            let cwd_tip_val = cwd_full_str;
            let meta_bar = active_run.is_some().then(|| {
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
                            .id("tm-cwd-copy")
                            .min_w_0()
                            .flex_1()
                            .gap_1()
                            .items_center()
                            .cursor_pointer()
                            .text_size(crate::themes::type_scale(cx).caption)
                            .text_color(cx.theme().muted_foreground)
                            .hover(|s| s.text_color(cx.theme().foreground))
                            .tooltip(move |w, cx| {
                                Tooltip::new(format!("{cwd_tip_val}\n点击复制完整路径"))
                                    .build(w, cx)
                            })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.copy_with_receipt(cwd_copy_val.clone(), "已复制终端工作目录", cx);
                            }))
                            .child(shell::icon("folder-open").size(px(11.)).flex_shrink_0())
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .truncate()
                                    .child(cwd_short_str),
                            ),
                    )
                    .when_some(term_cmd_label, |row, cmd_txt| {
                        let cmd_tip = cmd_txt.clone();
                        row.child(
                            div()
                                .id("tm-cmd-pill")
                                .flex_shrink_0()
                                .max_w(px(420.))
                                .h(px(17.))
                                .px_1p5()
                                .rounded(px(4.))
                                .bg(cx.theme().muted.opacity(0.75))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(crate::themes::type_scale(cx).caption)
                                .line_height(px(17.))
                                .text_color(cx.theme().foreground.opacity(0.82))
                                .truncate()
                                .tooltip(move |w, cx| Tooltip::new(cmd_tip.clone()).build(w, cx))
                                .child(format!("$ {cmd_txt}")),
                        )
                    })
            });

            let term_pane = shell::pane(cx)
                .child(top_bar)
                .when_some(meta_bar, |pane, bar| pane.child(bar))
                .child(term_body);
            div().flex_1().min_h_0().w_full().overflow_hidden().child(
                v_resizable("git-term-split")
                    .with_state(&self.git_term_split)
                    .child(
                        resizable_panel()
                            .visible(!expanded)
                            .size_range(px(160.)..Pixels::MAX)
                            .child(shell::pane(cx).child(group)),
                    )
                    .child(
                        resizable_panel()
                            .size(px(260.))
                            .size_range(px(130.)..px(720.))
                            .child(term_pane),
                    ),
            )
        } else {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(group)
        };
        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(self.git_tabs(p, cx))
            .child(self.git_toolbar(p, w, cx))
            .when(p.action_modal.open, |e| {
                e.child(shell::enter_slide(
                    SharedString::from(format!("action-bar-{}", p.action_modal.kind.key())),
                    self.action_bar(p, cx),
                    cx,
                ))
            })
            .when(p.mode == GitMode::Changes, |e| {
                e.child(self.changes_quick_bar(p, cx))
            })
            .child(main_panel)
            .into_any_element()
    }
}
