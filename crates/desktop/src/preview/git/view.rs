//! 引用、提交与停靠差异。宽度不足时优先保留操作和当前所选对象。

use super::*;
use gpui_kit::component::tooltip::Tooltip;

/// 使用半行端点连接真实父子拓扑。越出栏宽的线条裁剪，不把不同泳道并在一起。
fn graph(lane: Lane) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, w, cx| {
            let x = |i: usize| bounds.origin.x + px(5. + i as f32 * 10.);
            let y = |offset| bounds.origin.y + px(offset);
            let mut path = PathBuilder::stroke(px(1.5));
            let mut segment = |a, top, b, bottom| {
                path.move_to(point(x(a), y(top)));
                path.line_to(point(x(b), y(bottom)));
            };
            if lane.incoming {
                segment(lane.node, 0., lane.node, 17.)
            }
            for (a, b) in lane.continuing {
                segment(a, 0., b, 34.)
            }
            for parent in lane.parents {
                segment(lane.node, 17., parent, 34.)
            }
            if let Ok(path) = path.build() {
                w.paint_path(path, cx.theme().muted_foreground)
            }
            w.paint_quad(
                fill(
                    Bounds::new(point(x(lane.node) - px(3.), y(14.)), size(px(6.), px(6.))),
                    cx.theme().foreground,
                )
                .corner_radii(px(3.)),
            );
        },
    )
    .w(px(76.))
    .h(px(34.))
}

/// 同一行同时保留新旧路径，避免把重命名误读为新增。
pub(in crate::preview) fn change_text(change: &Change) -> String {
    let path = change.path.display();
    match &change.previous {
        Some(p) => format!("{} → {path}", p.display()),
        None => path.to_string(),
    }
}

impl WorkspacePreview {
    /// 全部引用入口也用于解除已失效的单引用筛选。
    fn reference_bar(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        let mut q = p.query.clone();
        q.anchor = None;
        q.limit = 200;
        let busy = self.busy();
        shell::panel(cx)
            .w(px(206.))
            .flex_shrink_0()
            .child(
                shell::toolbar(cx)
                    .child(
                        shell::pill("all-refs", "所有引用".into(), p.query.anchor.is_none())
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, w, cx| v.open_git(q.clone(), w, cx))),
                    )
                    .child(shell::title(format!("{}", p.snapshot.refs.len()))),
            )
            .child(
                uniform_list(
                    "refs",
                    p.tree.len(),
                    cx.processor(move |view, range: std::ops::Range<usize>, _, cx| {
                        let Some(p) = &view.git else { return vec![] };
                        range
                            .filter_map(|i| {
                                let r = p.tree.get(i)?;
                                let mut q = p.query.clone();
                                q.anchor = r.target.clone();
                                q.limit = 200;
                                let enabled = q.anchor.is_some() && !busy;
                                let hint = r.hint.clone();
                                Some(
                                    shell::row(
                                        ("ref", i),
                                        enabled && p.query.anchor == r.target,
                                        false,
                                        cx,
                                    )
                                    .when(!enabled, |e| {
                                        e.cursor_default().hover(|s| s.bg(transparent_black()))
                                    })
                                    .when(r.heading, |e| {
                                        e.text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().muted_foreground)
                                    })
                                    .when(!r.heading, |e| {
                                        e.pl_4().tooltip(move |w, cx| {
                                            Tooltip::new(hint.clone()).build(w, cx)
                                        })
                                    })
                                    .child(
                                        div().flex_1().min_w_0().truncate().child(r.label.clone()),
                                    )
                                    .when(enabled, |e| {
                                        e.on_click(cx.listener(move |v, _, w, cx| {
                                            v.open_git(q.clone(), w, cx)
                                        }))
                                    }),
                                )
                            })
                            .collect()
                    }),
                )
                .flex_1()
                .min_h_0()
                .mx_1(),
            )
    }

    /// 以稳定的对象号联动文件详情。筛选后换用短号，避免连接不相邻的节点。
    fn history_list(&self, p: &GitPage, w: &Window, cx: &Context<Self>) -> AnyElement {
        if p.visible.is_empty() {
            return shell::empty(
                "git-branch",
                "没有匹配的提交",
                "可切换引用或清空搜索条件。",
                cx,
            )
            .into_any_element();
        }
        let busy = self.busy();
        let roomy = w.viewport_size().width >= px(1240.) || !self.docked(w);
        uniform_list(
            "commits",
            p.visible.len(),
            cx.processor(move |v, range: std::ops::Range<usize>, w, cx| {
                let Some(p) = &v.git else { return vec![] };
                range
                    .filter_map(|row| {
                        let i = *p.visible.get(row)?;
                        let c = p.snapshot.commits.get(i)?;
                        let selected = Some(i) == p.detail.commit;
                        let hint = format!("{}   {}   {}", c.oid.as_str(), c.author, c.time);
                        let lane = p
                            .graph
                            .get(i)
                            .filter(|l| l.node < 8 && p.snapshot.commits.len() == p.visible.len());
                        let left = if let Some(lane) = lane {
                            div()
                                .w(px(76.))
                                .h(px(34.))
                                .overflow_hidden()
                                .child(graph(lane.clone()))
                        } else {
                            div().w(px(76.)).text_xs().child(c.oid.short().to_owned())
                        };
                        Some(
                            shell::row(
                                ("commit", i),
                                selected,
                                selected && v.focus.is_focused(w),
                                cx,
                            )
                            .child(left.flex_shrink_0())
                            .child(shell::text(("subject", i), c.subject.clone()))
                            .when(roomy, |e| {
                                e.child(
                                    div()
                                        .w(px(88.))
                                        .truncate()
                                        .text_xs()
                                        .child(c.author.clone()),
                                )
                                .child(
                                    div()
                                        .w(px(80.))
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(c.time.chars().take(10).collect::<String>()),
                                )
                            })
                            .tooltip(move |w, cx| Tooltip::new(hint.clone()).build(w, cx))
                            .when(!busy, |e| {
                                e.on_click(
                                    cx.listener(move |v, _, w, cx| v.git_detail(Some(i), 0, w, cx)),
                                )
                            }),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(&p.scroll)
        .flex_1()
        .min_h_0()
        .mx_1()
        .into_any_element()
    }

    /// 历史与工作区共用文件行。冲突保留单独的状态，不把未合并文件归入已暂存。
    fn git_files(&self, p: &GitPage, cx: &Context<Self>) -> AnyElement {
        let busy = self.busy();
        if p.detail.files.is_empty() {
            return shell::empty(
                "inbox",
                "无文件差异",
                if p.history {
                    "请核对所选提交与父节点。"
                } else {
                    "当前检出位置无可见修改。"
                },
                cx,
            )
            .into_any_element();
        }
        uniform_list(
            "git-files",
            p.detail.files.len(),
            cx.processor(move |v, range: std::ops::Range<usize>, w, cx| {
                let Some(p) = &v.git else { return vec![] };
                range
                    .filter_map(|i| {
                        let f = p.detail.files.get(i)?;
                        let selected = p.detail.row == Some(i);
                        Some(
                            shell::row(
                                ("file", i),
                                selected,
                                selected && !p.history && v.focus.is_focused(w),
                                cx,
                            )
                            .child(
                                div()
                                    .w(px(18.))
                                    .text_color(if f.code == 'U' {
                                        cx.theme().danger
                                    } else {
                                        cx.theme().muted_foreground
                                    })
                                    .child(f.code.to_string()),
                            )
                            .when(!p.history, |e| {
                                e.child(div().text_xs().w(px(48.)).child(f.side.label()))
                            })
                            .child(shell::text(("git-file", i), change_text(f)))
                            .when(!busy, |e| {
                                e.on_click(cx.listener(move |v, _, w, cx| v.git_patch(i, w, cx)))
                            }),
                        )
                    })
                    .collect()
            }),
        )
        .flex_1()
        .min_h_0()
        .mx_1()
        .track_scroll(&p.files_scroll)
        .into_any_element()
    }

    /// 选择提交后始终标明比较到哪一个父对象，包含合并提交和初始提交。
    fn git_details(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        let mut panel = shell::panel(cx).flex_1();
        if let Some(i) = p.detail.commit {
            let c = &p.snapshot.commits[i];
            let mut header = shell::toolbar(cx).child(shell::text(
                "compare",
                format!("{}   {}   {}", c.oid.short(), c.author, c.subject),
            ));
            if c.parents.is_empty() {
                header = header.child("初始提交")
            } else {
                let list = c.parents.clone();
                let parent = p.detail.parent;
                let owner = cx.weak_entity();
                header = header.child(
                    Button::new("parents")
                        .small()
                        .ghost()
                        .disabled(self.busy() || list.len() == 1)
                        .label(format!("父 {}", list[parent].short()))
                        .child(shell::icon("chevron-down"))
                        .dropdown_menu(move |mut menu, _, _| {
                            for (n, oid) in list.iter().enumerate() {
                                let view = owner.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(format!("父 {}   {}", n + 1, oid.as_str()))
                                        .checked(n == parent)
                                        .on_click(move |_, w, cx| {
                                            let _ = view.update(cx, |v, cx| {
                                                v.git_detail(Some(i), n, w, cx)
                                            });
                                        }),
                                )
                            }
                            menu.scrollable(true)
                        }),
                )
            }
            panel = panel
                .child(header)
                .child(v_flex().h(px(142.)).child(self.git_files(p, cx)));
        }
        let Some(change) = p.detail.row.and_then(|i| p.detail.files.get(i)) else {
            return panel.child(shell::empty(
                "inbox",
                "无可显示的补丁",
                "选择有差异的文件。",
                cx,
            ));
        };
        panel = panel.child(
            shell::toolbar(cx)
                .child(div().text_xs().child(change.side.label()))
                .child(shell::text("patch-path", change_text(change))),
        );
        if let Some(message) = &p.detail.patch.warning {
            return panel.child(shell::field(0, "差异不可读", message.clone(), cx));
        }
        if p.detail.patch.lines.is_empty() {
            return panel.child(shell::empty(
                "inbox",
                "无文本差异",
                "可刷新后再次核对。",
                cx,
            ));
        }
        panel.child(
            uniform_list(
                "patch",
                p.detail.patch.lines.len(),
                cx.processor(|v, range: std::ops::Range<usize>, _, cx| {
                    let Some(p) = &v.git else { return vec![] };
                    range
                        .filter_map(|i| {
                            let line = p.detail.patch.lines.get(i)?;
                            let color = match line.as_bytes().first() {
                                Some(b'+') => cx.theme().success,
                                Some(b'-') => cx.theme().danger,
                                Some(b'@') => cx.theme().accent_foreground,
                                _ => cx.theme().foreground,
                            };
                            Some(
                                h_flex()
                                    .h(px(21.))
                                    .px_2()
                                    .text_xs()
                                    .text_color(color)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(shell::text(("line", i), line.clone())),
                            )
                        })
                        .collect()
                }),
            )
            .min_h_0()
            .flex_1()
            .track_scroll(&p.patch_scroll),
        )
    }

    /// 受控动作统一走策略预览。菜单只切换意图，不执行命令。
    fn git_actions(&self, p: &GitPage, cx: &Context<Self>) -> Div {
        let current = p.action;
        let owner = cx.weak_entity();
        let busy = self.busy();
        shell::toolbar(cx)
            .child(
                Button::new("action")
                    .small()
                    .ghost()
                    .disabled(busy)
                    .label(current.label())
                    .child(shell::icon("chevron-down"))
                    .dropdown_menu(move |mut menu, _, _| {
                        for a in GitAction::ALL {
                            let v = owner.clone();
                            menu = menu.item(
                                PopupMenuItem::new(a.label())
                                    .checked(current == a)
                                    .on_click(move |_, w, cx| {
                                        let _ = v.update(cx, |view, cx| {
                                            if !view.busy()
                                                && let Some(p) = &mut view.git
                                            {
                                                p.action = a;
                                                p.parameter =
                                                    GitPage::input(&p.snapshot, &p.query, a, w, cx);
                                                cx.notify()
                                            }
                                        });
                                    }),
                            );
                        }
                        menu.scrollable(true)
                    }),
            )
            .child(if current.parameter().is_some() {
                div()
                    .min_w_0()
                    .flex_1()
                    .child(Input::new(&p.parameter).small().disabled(busy))
            } else {
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(if current == GitAction::SaveStash {
                        "跟踪文件".into()
                    } else {
                        p.detail
                            .commit
                            .map(|i| p.snapshot.commits[i].oid.short().to_owned())
                            .unwrap_or_else(|| "请选提交".into())
                    })
            })
            .child(
                Button::new("preview-action")
                    .outline()
                    .small()
                    .label("核对影响")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.preview_action(w, cx))),
            )
    }

    /// 展示计划指纹和各层权限。即便通过本地检查，预览也不签发写入授权。
    pub(super) fn impact(&self, action: ActionPlan, w: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let plan = action.preview().clone();
        let Some(p) = &self.git else { return };
        let title = p.title();
        let counts = format!(
            "{} 条变更 · {} 处其他检出",
            p.snapshot.status.changes.len(),
            p.snapshot.occupied.len()
        );
        let parameter = plan.intent.parameter.clone();
        let target = plan
            .target
            .as_ref()
            .map_or("无本地目标", Oid::as_str)
            .to_owned();
        w.open_dialog(cx, move |dialog, _, cx| {
            let owner = owner.clone();
            let action = action.clone();
            let mut data = v_flex()
                .id("git-impact")
                .max_h(px(430.))
                .overflow_y_scroll()
                .gap_1()
                .child(shell::field(0, "当前范围", title.clone(), cx))
                .child(shell::field(
                    1,
                    "目标",
                    format!("{parameter}   {target}"),
                    cx,
                ))
                .child(shell::field(2, "本地状态", counts.clone(), cx))
                .child(div().px_3().child(plan.intent.action.effect()));
            for msg in &plan.reasons {
                data = data.child(
                    div()
                        .px_3()
                        .text_color(cx.theme().danger)
                        .child(msg.clone()),
                )
            }
            for line in &plan.trace {
                data = data.child(div().px_3().text_xs().child(line.clone()))
            }
            for line in action.detail() {
                data = data.child(div().px_3().text_sm().child(line.clone()))
            }
            data = data
                .child(shell::field(3, "快照摘要", plan.before.0.clone(), cx))
                .child(shell::field(4, "生效配置", plan.config.0.clone(), cx))
                .child(shell::field(5, "预览摘要", plan.digest.0.clone(), cx));
            dialog
                .title(format!("{} · 核对影响", plan.intent.action.label()))
                .w(px(640.))
                .child(data)
                .child("批准仅本次有效，五分钟内复核现场。冲突或远端状态不明时保留原状。")
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("git-back")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .when(plan.reasons.is_empty(), |f| {
                            f.child(
                                Button::new("git-approved")
                                    .small()
                                    .primary()
                                    .label(format!("本人确认{}", plan.intent.action.label()))
                                    .on_click(move |_, w, cx| {
                                        w.close_dialog(cx);
                                        let _ = owner.update(cx, |v, cx| {
                                            v.run_action(action.clone(), w, cx)
                                        });
                                    }),
                            )
                        }),
                )
        });
    }

    /// 中间栏承载操作、筛选和列表。窄屏详情展开后可从标题栏收起。
    pub(in crate::preview) fn git_body(
        &self,
        p: &GitPage,
        w: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let busy = self.busy();
        let docked = self.docked(w);
        let refs = !docked || w.viewport_size().width >= px(1160.);
        let mut bar = shell::toolbar(cx);
        if !p.snapshot.occupied.is_empty()
            || self
                .session
                .profile
                .as_ref()
                .is_some_and(|r| r.repositories.len() > 1)
        {
            bar = bar.child(
                Button::new("checkout")
                    .small()
                    .ghost()
                    .disabled(busy)
                    .icon(shell::icon("git-branch"))
                    .label("切仓")
                    .on_click(cx.listener(|v, _, w, cx| v.pick_checkout(w, cx))),
            );
        }
        bar = bar
            .child(
                shell::pill(
                    "status",
                    format!("变更 {}", p.snapshot.status.changes.len()),
                    !p.history,
                )
                .disabled(busy || !p.history)
                .on_click(cx.listener(|v, _, w, cx| v.git_detail(None, 0, w, cx))),
            )
            .child(
                shell::pill("history", format!("历史 {}", p.visible.len()), p.history)
                    .disabled(busy || p.history || p.visible.is_empty())
                    .on_click(cx.listener(|v, _, w, cx| {
                        if let Some(i) = v.git.as_ref().and_then(|p| p.visible.first().copied()) {
                            v.git_detail(Some(i), 0, w, cx)
                        }
                    })),
            )
            .child(shell::text(
                "ref-title",
                p.query
                    .anchor
                    .as_ref()
                    .map_or_else(|| head(&p.snapshot.head), |a| a.name.clone()),
            ))
            .child(
                shell::tool("git-refresh", "refresh-cw", "重新核对 Git   ⌘R")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.refresh(w, cx))),
            );
        let mut center = shell::panel(cx).flex_1().child(bar).when(
            p.query.checkout.git_dir == p.query.checkout.repo.common.path,
            |e| e.child(self.git_actions(p, cx)),
        );
        if !p.snapshot.commits.is_empty() {
            center = center.child(
                h_flex().p_2().gap_2().child(
                    Input::new(&p.search)
                        .small()
                        .prefix(shell::icon("search"))
                        .cleanable(true)
                        .disabled(busy),
                ),
            )
        }
        if p.history {
            center = center.child(self.history_list(p, w, cx));
            if p.snapshot.has_more {
                let mut query = p.query.clone();
                let limit = query.limit >= 10000;
                query.limit = (query.limit + 200).min(10000);
                center = center.child(
                    shell::toolbar(cx).child(
                        Button::new("more")
                            .small()
                            .ghost()
                            .disabled(busy || limit)
                            .label(if limit {
                                "已达一万条，请选择引用"
                            } else {
                                "再载入 200 条"
                            })
                            .on_click(
                                cx.listener(move |v, _, w, cx| v.open_git(query.clone(), w, cx)),
                            ),
                    ),
                );
            }
        } else {
            if let Some(op) = &p.snapshot.status.operation {
                center = center.child(
                    div()
                        .p_2()
                        .text_color(cx.theme().danger)
                        .child(format!("Git 状态 · {op}")),
                )
            }
            center = center.child(self.git_files(p, cx));
        }
        h_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .gap_2()
            .when(refs, |row| row.child(self.reference_bar(p, cx)))
            .child(center)
            .when(docked, |row| row.child(self.git_details(p, cx)))
            .into_any_element()
    }
}
