//! 设置页「外部软件、快捷键与第三方 AI Agent」分区视图。

use super::*;

impl WorkspacePreview {
    /// 唤起系统原生文件选择器选取第三方软件（`.app` 包或可执行文件），自动推断名称与分类并立即添加。
    fn pick_external_app(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if w.has_active_dialog(cx) {
            return;
        }
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("选取第三方软件".into()),
        });
        cx.spawn_in(w, async move |owner, cx| {
            let result = picker.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            let mut entry = gitspace_workspace::infer_app_from_path(&path);
                            if let Some(s) = &mut v.settings {
                                let custom_args: Vec<String> = s
                                    .inputs
                                    .app_args
                                    .read(cx)
                                    .value()
                                    .split_whitespace()
                                    .map(str::to_owned)
                                    .collect();
                                if !custom_args.is_empty() {
                                    entry.args = custom_args;
                                }
                                let added_name = entry.name.clone();
                                if let Some(pos) =
                                    s.external_apps.apps.iter().position(|a| a.id == entry.id)
                                {
                                    s.external_apps.apps[pos] = entry;
                                } else {
                                    s.external_apps.apps.push(entry);
                                }
                                s.inputs.app_args.update(cx, |i, cx| i.set_value("", w, cx));
                                v.save_external_apps_cfg(
                                    &format!("已添加第三方软件 · {added_name}"),
                                    Some(w),
                                    cx,
                                );
                            }
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        if let Some(s) = &mut v.settings {
                            s.notice = Some((format!("无法选取软件 · {e}"), true));
                            cx.notify();
                        }
                    }
                    Err(_) => {}
                });
            });
        })
        .detach();
    }

    /// 保存全局第三方软件与终端偏好，立即生效并提示状态。
    fn save_external_apps_cfg(
        &mut self,
        msg: &str,
        w: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let db = self.workspace_db();
        let Some(page) = &mut self.settings else {
            return;
        };
        let cfg = page.external_apps.clone();
        match db.and_then(|d| d.save_external_apps(&cfg).map_err(|e| e.to_string())) {
            Ok(()) => {
                // 同步就地更新自定义列表缓存（复用已有探测结果，避免阻塞 UI 线程）。
                let mut merged: Vec<_> = page
                    .cached_available_apps
                    .iter()
                    .filter(|a| !a.custom)
                    .cloned()
                    .collect();
                for custom in &cfg.apps {
                    if let Some(pos) = merged.iter().position(|a| a.id == custom.id) {
                        merged[pos] = custom.clone();
                    } else {
                        merged.push(custom.clone());
                    }
                }
                page.cached_available_apps = merged;
                page.notice = Some((msg.to_owned(), false));
                if let Some(win) = w {
                    self.refresh_settings_external_apps_cache(false, win, cx);
                }
            }
            Err(e) => {
                page.notice = Some((format!("保存外部软件配置失败 · {e}"), true));
            }
        }
        cx.notify();
    }

    /// 外部软件与终端设置视图：全局默认、自动探测与自定义软件管理、以及按仓库覆写。
    pub(super) fn settings_external_apps(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        use gitspace_workspace::{ExternalApp, ExternalAppKind};
        let available = &page.cached_available_apps;
        let terminals: Vec<&ExternalApp> = available
            .iter()
            .filter(|a| a.kind == ExternalAppKind::Terminal)
            .collect();
        let editors: Vec<&ExternalApp> = available
            .iter()
            .filter(|a| a.kind == ExternalAppKind::Editor)
            .collect();

        // 1. 全局默认打开偏好卡片
        let mut term_pills = h_flex().gap_1p5().flex_wrap().items_center();
        let def_term = page.external_apps.default_terminal.as_deref();
        for (idx, app) in terminals.iter().enumerate() {
            let active = def_term == Some(app.id.as_str()) || (def_term.is_none() && idx == 0);
            let aid = app.id.clone();
            term_pills = term_pills.child(
                Button::new(("ext-def-term", idx))
                    .xsmall()
                    .rounded(px(14.))
                    .label(app.name.clone())
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.outline())
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if let Some(s) = &mut v.settings {
                            s.external_apps.default_terminal = Some(aid.clone());
                        }
                        v.save_external_apps_cfg("已更新全局默认终端", Some(w), cx);
                    })),
            );
        }
        let mut ed_pills = h_flex().gap_1p5().flex_wrap().items_center();
        let def_ed = page.external_apps.default_editor.as_deref();
        for (idx, app) in editors.iter().enumerate() {
            let active = def_ed == Some(app.id.as_str()) || (def_ed.is_none() && idx == 0);
            let aid = app.id.clone();
            ed_pills = ed_pills.child(
                Button::new(("ext-def-ed", idx))
                    .xsmall()
                    .rounded(px(14.))
                    .label(app.name.clone())
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.outline())
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if let Some(s) = &mut v.settings {
                            s.external_apps.default_editor = Some(aid.clone());
                        }
                        v.save_external_apps_cfg("已更新全局默认编辑器", Some(w), cx);
                    })),
            );
        }
        let defaults_card = card(
            "全局默认打开方式",
            Some("未单独覆盖的仓库将默认继承以下选择；编辑器未指定时还会按仓库技术栈自动推荐对应 IDE。"),
            None,
            cx,
        )
        .child(card_row(
            "默认终端",
            "用于 Git、运维与需求工作树的「在终端打开」。",
            term_pills,
            false,
            cx,
        ))
        .child(card_row(
            "默认编辑器 / IDE",
            "作为未命中专项 IDE 规则时的通用回退。",
            ed_pills,
            true,
            cx,
        ));

        // 2. 已识别与自定义软件卡片
        let mut apps_card = card(
            "已识别与自定义软件",
            Some(
                "只读探测系统 /Applications 中已安装软件；可添加任意第三方终端、IDE 或自定义可执行命令（结构化传参，不拼接 shell）。",
            ),
            None,
            cx,
        );
        for (idx, app) in available.iter().enumerate() {
            let kind_badge = shell::badge(
                app.kind.label(),
                if app.kind == ExternalAppKind::Terminal {
                    shell::Tone::Warning
                } else if app.kind == ExternalAppKind::Editor {
                    shell::Tone::Primary
                } else {
                    shell::Tone::Neutral
                },
                cx,
            );
            let origin_badge = shell::badge(
                if app.custom { "自定义" } else { "已探测" },
                if app.custom {
                    shell::Tone::Success
                } else {
                    shell::Tone::Neutral
                },
                cx,
            );
            let mut right = h_flex()
                .gap_1p5()
                .items_center()
                .child(kind_badge)
                .child(origin_badge);
            if app.custom {
                let edit_app = app.clone();
                let del_id = app.id.clone();
                right = right
                    .child(
                        Button::new(("ext-edit", idx))
                            .xsmall()
                            .ghost()
                            .label("编辑")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_external_app_edit_dialog(edit_app.clone(), w, cx);
                            })),
                    )
                    .child(
                        Button::new(("ext-del", idx))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(12.)))
                            .tooltip("移除自定义软件")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if let Some(s) = &mut v.settings {
                                    s.external_apps.apps.retain(|a| a.id != del_id);
                                    if s.external_apps.default_terminal.as_deref()
                                        == Some(del_id.as_str())
                                    {
                                        s.external_apps.default_terminal = None;
                                    }
                                    if s.external_apps.default_editor.as_deref()
                                        == Some(del_id.as_str())
                                    {
                                        s.external_apps.default_editor = None;
                                    }
                                }
                                v.save_external_apps_cfg("已移除自定义软件", Some(w), cx);
                            })),
                    );
            }
            apps_card = apps_card.child(card_row(
                app.name.clone(),
                app.target.clone(),
                right,
                false,
                cx,
            ));
        }
        apps_card = apps_card.child(
            h_flex()
                .w_full()
                .px_4()
                .py_3()
                .gap_2p5()
                .items_center()
                .child(
                    Button::new("ext-pick-app-btn")
                        .small()
                        .primary()
                        .icon(shell::icon("folder-open").size(px(13.)))
                        .label("选择软件…")
                        .on_click(cx.listener(|v, _, w, cx| v.pick_external_app(w, cx))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&page.inputs.app_args).small()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("选 .app 或程序即可自动识别"),
                ),
        );

        // 3. 策略层级打开方式覆盖卡片（全局/工作区/单仓）
        let open_ed_layer = policy_layer_from(&page.global_policy, &page.policy, &page.scope);
        let open_ed_ov = open_ed_layer
            .and_then(|l| l.get("open.editor"))
            .and_then(|ov| match ov {
                Override::Set(v) => v.first().map(String::as_str),
                _ => None,
            });
        let open_tm_ov =
            open_ed_layer
                .and_then(|l| l.get("open.terminal"))
                .and_then(|ov| match ov {
                    Override::Set(v) => v.first().map(String::as_str),
                    _ => None,
                });
        let scope_ed_label = open_ed_ov
            .map(|id| {
                editors
                    .iter()
                    .find(|a| a.id == id)
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| id.to_owned())
            })
            .unwrap_or_else(|| "继承 / 自动装配".into());
        let scope_tm_label = open_tm_ov
            .map(|id| {
                terminals
                    .iter()
                    .find(|a| a.id == id)
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| id.to_owned())
            })
            .unwrap_or_else(|| "继承 / 自动装配".into());
        let ed_scope_items: Vec<_> = editors.iter().map(|a| (*a).clone()).collect();
        let tm_scope_items: Vec<_> = terminals.iter().map(|a| (*a).clone()).collect();
        let owner_scope = cx.weak_entity();
        let owner_scope_t = cx.weak_entity();
        let scope_open_card = card(
            "策略层级默认打开方式（open.editor / open.terminal）",
            Some("按上方编辑层级覆写全局默认、工作区默认或当前单仓，未覆写时继承上层或按技术栈自动推荐。"),
            None,
            cx,
        )
        .child(card_row(
            "默认编辑器（策略）",
            "写入对应层级的 open.editor。",
            Button::new("ext-scope-ed-btn")
                .xsmall()
                .outline()
                .icon(shell::icon("code").size(px(12.)))
                .label(scope_ed_label)
                .dropdown_menu(move |mut menu, _, _| {
                    let o_inh = owner_scope.clone();
                    menu = menu.item(PopupMenuItem::new("恢复继承 / 自动装配").on_click(
                        move |_, w, cx| {
                            let _ = o_inh.update(cx, |v, cx| {
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope)
                                        .remove("open.editor");
                                });
                                v.refresh_settings_external_apps_cache(false, w, cx);
                            });
                        },
                    ));
                    menu = menu.separator();
                    for app in &ed_scope_items {
                        let (o, aid) = (owner_scope.clone(), app.id.clone());
                        menu = menu.item(PopupMenuItem::new(app.name.clone()).on_click(
                            move |_, w, cx| {
                                let _ = o.update(cx, |v, cx| {
                                    v.mutate_policy(w, cx, |global, pol, scope| {
                                        policy_layer_mut_from(global, pol, scope).insert(
                                            "open.editor".into(),
                                            Override::Set(vec![aid.clone()]),
                                        );
                                    });
                                    v.refresh_settings_external_apps_cache(false, w, cx);
                                });
                            },
                        ));
                    }
                    menu
                }),
            false,
            cx,
        ))
        .child(card_row(
            "默认终端（策略）",
            "写入对应层级的 open.terminal。",
            Button::new("ext-scope-tm-btn")
                .xsmall()
                .outline()
                .icon(shell::icon("square-terminal").size(px(12.)))
                .label(scope_tm_label)
                .dropdown_menu(move |mut menu, _, _| {
                    let o_inh = owner_scope_t.clone();
                    menu = menu.item(PopupMenuItem::new("恢复继承全局默认").on_click(
                        move |_, w, cx| {
                            let _ = o_inh.update(cx, |v, cx| {
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope)
                                        .remove("open.terminal");
                                });
                                v.refresh_settings_external_apps_cache(false, w, cx);
                            });
                        },
                    ));
                    menu = menu.separator();
                    for app in &tm_scope_items {
                        let (o, aid) = (owner_scope_t.clone(), app.id.clone());
                        menu = menu.item(PopupMenuItem::new(app.name.clone()).on_click(
                            move |_, w, cx| {
                                let _ = o.update(cx, |v, cx| {
                                    v.mutate_policy(w, cx, |global, pol, scope| {
                                        policy_layer_mut_from(global, pol, scope).insert(
                                            "open.terminal".into(),
                                            Override::Set(vec![aid.clone()]),
                                        );
                                    });
                                    v.refresh_settings_external_apps_cache(false, w, cx);
                                });
                            },
                        ));
                    }
                    menu
                }),
            true,
            cx,
        ));

        // 4. 各仓库打开方式自动装配与单仓覆写卡片
        let mut repos_card = card(
            "各仓库打开方式覆盖",
            Some(
                "按仓库写入 policy.json 的 open.editor / open.terminal，点击底部「保存并生效」后生效。",
            ),
            None,
            cx,
        );
        if let Some(prof) = &self.session.profile
            && !prof.repositories.is_empty()
        {
            let total = prof.repositories.len();
            for (idx, repo) in prof.repositories.iter().enumerate() {
                let rel = repo.relative_path.display().to_string();
                let cached = page.cached_repo_openers.get(&rel);
                let ed_name = cached
                    .and_then(|r| r.editor.as_ref())
                    .map(|a| a.name.as_str())
                    .unwrap_or(if page.probing_apps {
                        "探测中…"
                    } else {
                        "未配置"
                    });
                let tm_name = cached
                    .and_then(|r| r.terminal.as_ref())
                    .map(|a| a.name.as_str())
                    .unwrap_or(if page.probing_apps {
                        "探测中…"
                    } else {
                        "未配置"
                    });
                let owner = cx.weak_entity();
                let rel_ed = rel.clone();
                let ed_list: Vec<_> = editors.iter().map(|a| (*a).clone()).collect();
                let ed_btn = Button::new(("ext-repo-ed", idx))
                    .xsmall()
                    .outline()
                    .icon(shell::icon("code").size(px(12.)))
                    .label(ed_name.to_owned())
                    .dropdown_menu(move |mut menu, _, _| {
                        let o_inh = owner.clone();
                        let r_inh = rel_ed.clone();
                        menu = menu.item(PopupMenuItem::new("恢复自动装配 / 继承").on_click(
                            move |_, w, cx| {
                                let _ = o_inh.update(cx, |v, cx| {
                                    v.mutate_policy(w, cx, |_, pol, _| {
                                        if let Some(layer) = pol.repositories.get_mut(&r_inh) {
                                            layer.remove("open.editor");
                                        }
                                    });
                                    v.refresh_settings_external_apps_cache(false, w, cx);
                                });
                            },
                        ));
                        menu = menu.separator();
                        for app in &ed_list {
                            let (o, r, aid) = (owner.clone(), rel_ed.clone(), app.id.clone());
                            menu = menu.item(PopupMenuItem::new(app.name.clone()).on_click(
                                move |_, w, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        v.mutate_policy(w, cx, |_, pol, _| {
                                            pol.repositories.entry(r.clone()).or_default().insert(
                                                "open.editor".into(),
                                                Override::Set(vec![aid.clone()]),
                                            );
                                        });
                                        v.refresh_settings_external_apps_cache(false, w, cx);
                                    });
                                },
                            ));
                        }
                        menu
                    });
                let owner_t = cx.weak_entity();
                let rel_t = rel.clone();
                let tm_list: Vec<_> = terminals.iter().map(|a| (*a).clone()).collect();
                let tm_btn = Button::new(("ext-repo-tm", idx))
                    .xsmall()
                    .outline()
                    .icon(shell::icon("square-terminal").size(px(12.)))
                    .label(tm_name.to_owned())
                    .dropdown_menu(move |mut menu, _, _| {
                        let o_inh = owner_t.clone();
                        let r_inh = rel_t.clone();
                        menu = menu.item(PopupMenuItem::new("恢复继承全局默认").on_click(
                            move |_, w, cx| {
                                let _ = o_inh.update(cx, |v, cx| {
                                    v.mutate_policy(w, cx, |_, pol, _| {
                                        if let Some(layer) = pol.repositories.get_mut(&r_inh) {
                                            layer.remove("open.terminal");
                                        }
                                    });
                                    v.refresh_settings_external_apps_cache(false, w, cx);
                                });
                            },
                        ));
                        menu = menu.separator();
                        for app in &tm_list {
                            let (o, r, aid) = (owner_t.clone(), rel_t.clone(), app.id.clone());
                            menu = menu.item(PopupMenuItem::new(app.name.clone()).on_click(
                                move |_, w, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        v.mutate_policy(w, cx, |_, pol, _| {
                                            pol.repositories.entry(r.clone()).or_default().insert(
                                                "open.terminal".into(),
                                                Override::Set(vec![aid.clone()]),
                                            );
                                        });
                                        v.refresh_settings_external_apps_cache(false, w, cx);
                                    });
                                },
                            ));
                        }
                        menu
                    });
                let repo_label = match self.workspace_root_path() {
                    Some(root) => super::format_repo_key_display(root, &rel),
                    None => rel.clone(),
                };
                let ed_src = cached
                    .map(|r| r.editor_source.as_str())
                    .unwrap_or("探测中…");
                let tm_src = cached
                    .map(|r| r.terminal_source.as_str())
                    .unwrap_or("探测中…");
                repos_card = repos_card.child(card_row(
                    repo_label,
                    format!("编辑器来源：{ed_src} · 终端来源：{tm_src}"),
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(ed_btn)
                        .child(tm_btn),
                    idx + 1 == total,
                    cx,
                ));
            }
        } else {
            repos_card = repos_card.child(
                div()
                    .px_4()
                    .py_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("当前工作区暂无已登记仓库。"),
            );
        }

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-external-apps-scroll",
                vec![
                    self.scope_bar(page, cx).into_any_element(),
                    defaults_card.into_any_element(),
                    scope_open_card.into_any_element(),
                    apps_card.into_any_element(),
                    repos_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(page, cx))
    }

    /// 原地编辑自定义外部软件对话框（名称、类别、路径与参数模板）。
    fn open_external_app_edit_dialog(
        &mut self,
        app: gitspace_workspace::ExternalApp,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gitspace_workspace::ExternalAppKind;
        let name_in = cx.new(|cx| InputState::new(w, cx).default_value(app.name.clone()));
        let target_in = cx.new(|cx| InputState::new(w, cx).default_value(app.target.clone()));
        let args_in = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("可选参数模板（支持 {dir} {repo} {branch}）")
                .default_value(app.args.join(" "))
        });
        let kind_state = cx.new(|_| app.kind);
        let owner = cx.weak_entity();
        let app_id = app.id.clone();
        w.open_dialog(cx, move |dialog, _, cx| {
            let kind = *kind_state.read(cx);
            let k_idx = match kind {
                ExternalAppKind::Editor => 0,
                ExternalAppKind::Terminal => 1,
                ExternalAppKind::Other => 2,
            };
            let k_cb = kind_state.clone();
            let o_ok = owner.clone();
            let aid = app_id.clone();
            let n_in = name_in.clone();
            let t_in = target_in.clone();
            let a_in = args_in.clone();
            let ks_ok = kind_state.clone();
            dialog
                .w(px(500.))
                .title(format!("编辑自定义软件 · {}", app.name))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("软件类别"),
                                )
                                .child(shell::segmented_bar(
                                    "ext-edit-kind",
                                    &["编辑器 / IDE", "终端", "其他"],
                                    k_idx,
                                    move |ix, _, cx| {
                                        let next = match ix {
                                            0 => ExternalAppKind::Editor,
                                            1 => ExternalAppKind::Terminal,
                                            _ => ExternalAppKind::Other,
                                        };
                                        k_cb.update(cx, |s, cx| {
                                            *s = next;
                                            cx.notify();
                                        });
                                    },
                                )),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("显示名称"),
                                )
                                .child(Input::new(&name_in).small()),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("应用路径或可执行命令"),
                                )
                                .child(Input::new(&target_in).small()),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("参数模板（空格分隔）"),
                                )
                                .child(Input::new(&args_in).small()),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("ext-edit-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("ext-edit-save")
                                .small()
                                .primary()
                                .label("保存")
                                .on_click(move |_, w, cx| {
                                    let name = n_in.read(cx).value().trim().to_owned();
                                    let target = t_in.read(cx).value().trim().to_owned();
                                    let args: Vec<String> = a_in
                                        .read(cx)
                                        .value()
                                        .split_whitespace()
                                        .map(str::to_owned)
                                        .collect();
                                    let next_kind = *ks_ok.read(cx);
                                    if name.is_empty() || target.is_empty() {
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if let Some(s) = &mut v.settings
                                            && let Some(item) = s
                                                .external_apps
                                                .apps
                                                .iter_mut()
                                                .find(|a| a.id == aid)
                                        {
                                            item.name = name.clone();
                                            item.target = target;
                                            item.args = args;
                                            item.kind = next_kind;
                                        }
                                        v.save_external_apps_cfg(
                                            &format!("已更新自定义软件 · {name}"),
                                            Some(w),
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
    }

    /// 快捷键分组卡片编辑器（支持自定义重绑、语法/冲突校验与恢复默认，实时写入 `custom_shortcuts`）。
    pub(super) fn settings_shortcuts(&self, cx: &Context<Self>) -> Div {
        let overrides = &self.ui_state.custom_shortcuts;
        let groups = ["工作区与窗口", "Git 视图", "文档与知识库"];
        let mut cards = Vec::new();
        if !overrides.is_empty() {
            cards.push(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("已自定义 {} 项快捷键", overrides.len())),
                    )
                    .child(
                        Button::new("sc-reset-all")
                            .xsmall()
                            .outline()
                            .label("恢复全部默认")
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.ui_state.custom_shortcuts.clear();
                                super::super::shortcuts::apply_workspace_shortcuts(
                                    &v.ui_state.custom_shortcuts,
                                    cx,
                                );
                                v.persist_ui_state(cx);
                                v.receipt = Some("已恢复全部默认快捷键".into());
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        for group in groups {
            let rows: Vec<_> = super::super::shortcuts::SHORTCUT_SPECS
                .iter()
                .filter(|s| s.group == group)
                .collect();
            let mut c = card(group, None, None, cx);
            let len = rows.len();
            for (i, spec) in rows.into_iter().enumerate() {
                let eff_key = super::super::shortcuts::effective_shortcut_key(spec, overrides);
                let is_custom = overrides.contains_key(spec.id);
                let display = super::super::shortcuts::format_shortcut_display(eff_key);
                let spec_copy = *spec;
                let cur_key = eff_key.to_owned();
                let reset_id = spec.id;
                c = c.child(
                    h_flex()
                        .w_full()
                        .py_2p5()
                        .px_4()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .when(i + 1 < len, |r| {
                            r.border_b_1().border_color(cx.theme().border.opacity(0.55))
                        })
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .items_center()
                                .child(div().text_sm().truncate().child(spec.label))
                                .when(is_custom, |row| {
                                    row.child(shell::badge("自定义", shell::Tone::Primary, cx))
                                }),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1p5()
                                .items_center()
                                .child(shell::kbd_hint(display, "", cx))
                                .child(
                                    Button::new(SharedString::from(format!("sc-edit-{}", spec.id)))
                                        .xsmall()
                                        .ghost()
                                        .label("修改")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.open_shortcut_edit_dialog(
                                                spec_copy,
                                                cur_key.clone(),
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                                .when(is_custom, |bar| {
                                    bar.child(
                                        Button::new(SharedString::from(format!(
                                            "sc-reset-{}",
                                            spec.id
                                        )))
                                        .xsmall()
                                        .ghost()
                                        .label("恢复默认")
                                        .on_click(
                                            cx.listener(move |v, _, _, cx| {
                                                v.ui_state.custom_shortcuts.remove(reset_id);
                                                super::super::shortcuts::apply_workspace_shortcuts(
                                                    &v.ui_state.custom_shortcuts,
                                                    cx,
                                                );
                                                v.persist_ui_state(cx);
                                                v.receipt = Some("已恢复该快捷键默认值".into());
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                }),
                        ),
                );
            }
            cards.push(c.into_any_element());
        }
        let fixed: &[(&str, &str)] = &[
            ("⌘1–9", "按顺序切换工作区标签"),
            ("⌃Tab / ⌘⌥→", "切换至下一个工作区"),
            ("⌃⇧Tab / ⌘⌥←", "切换至上一个工作区"),
            ("[ / ]", "Git 视图切换上一处 / 下一处变更块"),
            ("Space", "Git 视图预览暂存或取消暂存当前文件"),
        ];
        let mut fixed_card = card("固定导航键（不可重绑）", None, None, cx);
        for (i, &(keys, desc)) in fixed.iter().enumerate() {
            fixed_card = fixed_card.child(
                h_flex()
                    .w_full()
                    .py_2()
                    .px_4()
                    .items_center()
                    .justify_between()
                    .when(i + 1 < fixed.len(), |r| {
                        r.border_b_1().border_color(cx.theme().border.opacity(0.55))
                    })
                    .child(div().text_sm().child(desc))
                    .child(shell::kbd_hint(keys, "", cx)),
            );
        }
        cards.push(fixed_card.into_any_element());
        scroll_column("settings-shortcuts", cards, cx)
    }

    /// 弹出单个快捷键修改对话框（实时预览按键符号，保存前校验修饰键语法与同区冲突）。
    fn open_shortcut_edit_dialog(
        &mut self,
        spec: super::super::shortcuts::ShortcutSpec,
        current_key: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("例如 cmd-shift-k / ctrl-alt-p")
                .default_value(current_key)
        });
        let err_state = cx.new(|_| Option::<String>::None);
        let owner = cx.weak_entity();
        let existing_overrides = self.ui_state.custom_shortcuts.clone();
        w.open_dialog(cx, move |dialog, _, cx| {
            let t = cx.theme();
            let raw = input.read(cx).value().to_string();
            let preview_hint = match super::super::shortcuts::validate_shortcut_spec(&raw) {
                Ok(norm) => match super::super::shortcuts::check_shortcut_conflict(
                    spec.id,
                    &norm,
                    &existing_overrides,
                ) {
                    Some(conflict) => (
                        format!("与「{conflict}」冲突"),
                        t.danger,
                    ),
                    None => (
                        format!(
                            "有效键位：{}（{norm}）",
                            super::super::shortcuts::format_shortcut_display(&norm)
                        ),
                        t.success,
                    ),
                },
                Err(msg) => (msg, t.muted_foreground),
            };
            let err_text = err_state.read(cx).clone();
            let input_ok = input.clone();
            let err_ok = err_state.clone();
            let owner_ok = owner.clone();
            dialog
                .w(px(460.))
                .title(format!("修改快捷键 · {}", spec.label))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .child(
                            div()
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .child("输入连字符分隔的键位（如 cmd-shift-k、ctrl-alt-p），至少含 cmd/ctrl/alt。"),
                        )
                        .child(Input::new(&input))
                        .child(div().text_xs().text_color(preview_hint.1).child(preview_hint.0))
                        .when_some(err_text, |el, msg| {
                            el.child(div().text_xs().text_color(t.danger).child(msg))
                        }),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("sc-dlg-cancel")
                                .outline()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("sc-dlg-save")
                                .primary()
                                .label("保存")
                                .on_click(move |_, w, cx| {
                                    let val = input_ok.read(cx).value().to_string();
                                    let norm = match super::super::shortcuts::validate_shortcut_spec(&val) {
                                        Ok(n) => n,
                                        Err(e) => {
                                            err_ok.update(cx, |s, cx| {
                                                *s = Some(e);
                                                cx.notify();
                                            });
                                            return;
                                        }
                                    };
                                    let conflict = owner_ok
                                        .read_with(cx, |v, _| {
                                            super::super::shortcuts::check_shortcut_conflict(
                                                spec.id,
                                                &norm,
                                                &v.ui_state.custom_shortcuts,
                                            )
                                        })
                                        .ok()
                                        .flatten();
                                    if let Some(other) = conflict {
                                        err_ok.update(cx, |s, cx| {
                                            *s = Some(format!("与「{other}」冲突，请更换键位"));
                                            cx.notify();
                                        });
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = owner_ok.update(cx, |v, cx| {
                                        if norm == spec.default_key {
                                            v.ui_state.custom_shortcuts.remove(spec.id);
                                        } else {
                                            v.ui_state
                                                .custom_shortcuts
                                                .insert(spec.id.to_owned(), norm.clone());
                                        }
                                        super::super::shortcuts::apply_workspace_shortcuts(
                                            &v.ui_state.custom_shortcuts,
                                            cx,
                                        );
                                        v.persist_ui_state(cx);
                                        v.receipt = Some(format!(
                                            "已更新「{}」为 {}",
                                            spec.label,
                                            super::super::shortcuts::format_shortcut_display(&norm)
                                        ));
                                        cx.notify();
                                    });
                                }),
                        ),
                )
        });
    }

    /// 弹出原生目录选择器绑定已有文档库目录（如 `<工作区>/knowledge`）。
    pub(super) fn pick_existing_vault(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(prof) = self.session.profile.clone() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let key = prof.workspace.key;
        let layout_seed = self
            .settings
            .as_ref()
            .map(|s| s.docs.layout.clone())
            .unwrap_or_default();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择已有文档库目录（如 knowledge）".into()),
        });
        cx.spawn_in(w, async move |owner, cx| {
            let picked = rx.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| match picked {
                    Ok(Ok(Some(paths))) => {
                        let Some(path) = paths.into_iter().next() else {
                            return;
                        };
                        let display = path.display().to_string();
                        let task = cx.background_spawn(async move {
                            let vault =
                                db.bind_existing_vault(&prof.workspace, path, layout_seed)?;
                            let doc_text = db.read_documents_settings_text(key).ok();
                            let stats = vault.index_stats();
                            let req_count = vault.refresh(None, false).ok().map(|shelf| {
                                shelf
                                    .library
                                    .pages
                                    .values()
                                    .filter(|p| {
                                        p.document.kind
                                            == gitspace_domain::documents::Kind::Requirement
                                    })
                                    .count()
                            });
                            Ok::<_, io::Error>((
                                vault.root().to_path_buf(),
                                vault.layout().clone(),
                                doc_text,
                                stats,
                                req_count,
                            ))
                        });
                        cx.spawn_in(w, async move |owner, cx| {
                            let res = task.await;
                            let _ = cx.update(|w, cx| {
                                let _ = owner.update(cx, |v, cx| {
                                    if v.workspace_key() != Some(key) {
                                        return;
                                    }
                                    match res {
                                        Ok((bound_path, layout, doc_text, stats, req_count)) => {
                                            let doc_count = stats.doc_count;
                                            v.board = None;
                                            v.desk = None;
                                            let path_str = bound_path.display().to_string();
                                            if let Some(page) = &mut v.settings {
                                                page.docs = DocSettingsDraft {
                                                    schema_version: 1,
                                                    root: Some(path_str.clone()),
                                                    layout,
                                                };
                                                page.doc_index_stats = Some(stats);
                                                page.inputs.sync_docs(&page.docs, w, cx);
                                                if let Some(raw) = doc_text {
                                                    page.documents_editor.update(cx, |s, cx| {
                                                        s.set_value(raw, w, cx)
                                                    });
                                                }
                                                page.notice = Some((
                                                    format!("已绑定文档库 · {path_str}"),
                                                    false,
                                                ));
                                            }
                                            if let Some(rc) = req_count {
                                                v.runtime.publish(
                                                    runtime::DomainEvent::DocVaultUpdated {
                                                        doc_count,
                                                        req_count: rc,
                                                    },
                                                );
                                            }
                                            v.receipt = Some(format!("已绑定文档库 · {display}"));
                                        }
                                        Err(e) => {
                                            if let Some(page) = &mut v.settings {
                                                page.notice =
                                                    Some((format!("绑定文档库失败 · {e}"), true));
                                            }
                                        }
                                    }
                                    cx.notify();
                                });
                            });
                        })
                        .detach();
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        if let Some(s) = &mut v.settings {
                            s.notice = Some((format!("无法打开目录选择框 · {e}"), true));
                            cx.notify();
                        }
                    }
                    Err(_) => {}
                });
            });
        })
        .detach();
    }

    /// 弹出原生目录选择器将本地目录加入 `extra_dirs`（工作区子目录自动转为相对路径）。
    pub(super) fn pick_extra_doc_dir(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(ws_root) = self
            .session
            .profile
            .as_ref()
            .map(|p| p.workspace.root.path.clone())
        else {
            return;
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择要纳入文档库的目录".into()),
        });
        cx.spawn_in(w, async move |owner, cx| {
            let picked = rx.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| match picked {
                    Ok(Ok(Some(paths))) => {
                        let Some(path) = paths.into_iter().next() else {
                            return;
                        };
                        let rel_or_abs = path
                            .strip_prefix(&ws_root)
                            .ok()
                            .filter(|p| !p.as_os_str().is_empty())
                            .map(|p| p.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_else(|| path.display().to_string());
                        let label = path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("额外目录")
                            .to_owned();
                        if let Some(page) = &mut v.settings {
                            let mut n = page.docs.layout.extra_dirs.len() + 1;
                            let mut id = format!("extra_{n}");
                            while page.docs.layout.extra_dirs.iter().any(|e| e.id == id) {
                                n += 1;
                                id = format!("extra_{n}");
                            }
                            page.docs.layout.extra_dirs.push(ExtraDocDir {
                                id,
                                label: label.clone(),
                                path: rel_or_abs.clone(),
                                writable: false,
                                visible: true,
                                extensions: Vec::new(),
                            });
                            Self::sync_editors_from_models(page, w, cx);
                            page.notice = Some((
                                format!("已加入额外目录「{label}」（{rel_or_abs}），请点击「保存文档库设置」生效。"),
                                false,
                            ));
                        }
                        cx.notify();
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        if let Some(s) = &mut v.settings {
                            s.notice = Some((format!("无法打开目录选择框 · {e}"), true));
                            cx.notify();
                        }
                    }
                    Err(_) => {}
                });
            });
        })
        .detach();
    }

    /// 持久化第三方 AI Agent 全局配置（Unix `0600`）。
    fn save_ai_agents_cfg(&mut self, msg: &str, cx: &mut Context<Self>) {
        let db = self.workspace_db();
        let Some(page) = &mut self.settings else {
            return;
        };
        let cfg = page.ai_agents.clone();
        match db.and_then(|d| d.save_ai_agents(&cfg).map_err(|e| e.to_string())) {
            Ok(()) => {
                // 就地合并自定义档案至快照，避免 UI 线程重跑探测。
                let mut merged: Vec<_> = page
                    .cached_available_agents
                    .iter()
                    .filter(|a| !a.custom)
                    .cloned()
                    .collect();
                for custom in &cfg.agents {
                    if let Some(pos) = merged.iter().position(|a| a.id == custom.id) {
                        merged[pos] = custom.clone();
                    } else {
                        merged.push(custom.clone());
                    }
                }
                page.cached_available_agents = merged;
                page.notice = Some((msg.to_owned(), false));
            }
            Err(e) => {
                page.notice = Some((format!("保存 AI Agent 配置失败 · {e}"), true));
            }
        }
        cx.notify();
    }

    /// 通过系统文件选择器选取第三方 CLI Agent 可执行文件。
    fn pick_cli_agent(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择第三方 AI Agent 可执行程序".into()),
        });
        cx.spawn_in(w, async move |owner, cx| {
            let picked = rx.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| match picked {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next()
                            && let Some(s) = &mut v.settings
                        {
                            let mut entry = gitspace_workspace::infer_cli_agent_from_path(&path);
                            let custom_args: Vec<String> = s
                                .inputs
                                .ai_cli_args
                                .read(cx)
                                .value()
                                .split_whitespace()
                                .map(str::to_owned)
                                .collect();
                            if !custom_args.is_empty() {
                                entry.pass_via_stdin =
                                    !custom_args.iter().any(|a| a.contains("{prompt}"));
                                entry.args = custom_args;
                            }
                            let added_name = entry.name.clone();
                            if let Some(pos) =
                                s.ai_agents.agents.iter().position(|a| a.id == entry.id)
                            {
                                s.ai_agents.agents[pos] = entry;
                            } else {
                                s.ai_agents.agents.push(entry);
                            }
                            s.inputs
                                .ai_cli_args
                                .update(cx, |i, cx| i.set_value("", w, cx));
                            v.save_ai_agents_cfg(&format!("已添加 CLI Agent · {added_name}"), cx);
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        if let Some(s) = &mut v.settings {
                            s.notice = Some((format!("无法选取程序 · {e}"), true));
                            cx.notify();
                        }
                    }
                    Err(_) => {}
                });
            });
        })
        .detach();
    }

    /// 异步测试当前默认第三方 AI Agent 连通性。
    fn test_ai_agent(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &self.settings else {
            return;
        };
        let def_id = page.ai_agents.default_agent.as_deref();
        let agent = def_id
            .and_then(|id| page.cached_available_agents.iter().find(|a| a.id == id))
            .or_else(|| page.cached_available_agents.first())
            .cloned();
        let Some(agent) = agent else {
            if let Some(s) = &mut self.settings {
                s.notice = Some(("暂无可用 AI Agent，请先添加或等待探测完成。".into(), true));
                cx.notify();
            }
            return;
        };
        self.test_ai_agent_profile(agent, w, cx);
    }

    /// 异步测试指定第三方 AI Agent 档案的连通性与耗时。
    fn test_ai_agent_profile(
        &mut self,
        agent: gitspace_workspace::AiAgentProfile,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &mut self.settings else {
            return;
        };
        if page.ai_testing {
            return;
        }
        let cwd = self
            .session
            .profile
            .as_ref()
            .map(|p| p.workspace.root.path.clone())
            .unwrap_or_else(|| PathBuf::from("."));
        page.ai_testing = true;
        page.notice = Some((format!("正在测试「{}」连通性…", agent.name), false));
        cx.notify();

        let name = agent.name.clone();
        let task = cx.background_spawn(async move {
            let started = std::time::Instant::now();
            let reply = gitspace_workspace::invoke_ai_agent(&agent, "请仅回复 OK", &cwd)?;
            Ok::<_, io::Error>((name, reply, started.elapsed().as_millis()))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(s) = &mut v.settings {
                        s.ai_testing = false;
                        match res {
                            Ok((name, reply, ms)) => {
                                let preview: String = reply
                                    .lines()
                                    .next()
                                    .unwrap_or("OK")
                                    .chars()
                                    .take(40)
                                    .collect();
                                s.notice = Some((
                                    format!("「{name}」连通正常（{ms}ms）· 回复：{preview}"),
                                    false,
                                ));
                            }
                            Err(e) => {
                                s.notice = Some((format!("连通性测试失败 · {e}"), true));
                            }
                        }
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 异步只读导入本机 Codex / Claude 配置中的 API Agent 档案并安全落盘（`0600`）。
    fn import_local_ai_agents(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = &mut self.settings {
            s.notice = Some(("正在后台读取本机 Codex / Claude 配置…".into(), false));
            cx.notify();
        }
        let task = cx.background_spawn(async move {
            gitspace_workspace::import_agents_from_local_cli_configs()
        });
        cx.spawn_in(w, async move |owner, cx| {
            let imported = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if imported.is_empty() {
                        if let Some(s) = &mut v.settings {
                            s.notice = Some((
                                "未在 ~/.codex/config.toml 或 ~/.claude/settings.json 中发现可导入的 API 配置。"
                                    .into(),
                                false,
                            ));
                            cx.notify();
                        }
                        return;
                    }
                    let count = imported.len();
                    let names: Vec<String> = imported.iter().map(|a| a.name.clone()).collect();
                    if let Some(s) = &mut v.settings {
                        for entry in imported {
                            if let Some(pos) =
                                s.ai_agents.agents.iter().position(|a| a.id == entry.id)
                            {
                                s.ai_agents.agents[pos] = entry;
                            } else {
                                s.ai_agents.agents.push(entry);
                            }
                        }
                    }
                    v.save_ai_agents_cfg(
                        &format!(
                            "已导入 {count} 个本机配置（0600，未改动原文件）· {}",
                            names.join(" / ")
                        ),
                        cx,
                    );
                });
            });
        })
        .detach();
    }

    /// 第三方 AI Agent 设置面板：默认 Agent、本机自动探测与自定义 CLI / OpenAI 兼容 API、提交说明提示词。
    pub(super) fn settings_ai_agents(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        use gitspace_workspace::{AiAgentKind, AiAgentProfile};
        let available = &page.cached_available_agents;
        let def_id = page.ai_agents.default_agent.as_deref();

        // 1. 默认 Agent 卡片
        let mut agent_pills = h_flex().gap_1p5().flex_wrap().items_center();
        if available.is_empty() {
            agent_pills = agent_pills.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("尚未探测到可用 CLI，请在下方添加。"),
            );
        } else {
            for (idx, ag) in available.iter().enumerate() {
                let active = def_id == Some(ag.id.as_str()) || (def_id.is_none() && idx == 0);
                let aid = ag.id.clone();
                let aname = ag.name.clone();
                agent_pills = agent_pills.child(
                    Button::new(("ai-def", idx))
                        .xsmall()
                        .rounded(px(14.))
                        .label(aname.clone())
                        .when(active, |b| b.primary())
                        .when(!active, |b| b.outline())
                        .on_click(cx.listener(move |v, _, _w, cx| {
                            if let Some(s) = &mut v.settings {
                                s.ai_agents.default_agent = Some(aid.clone());
                            }
                            v.save_ai_agents_cfg(&format!("已设为默认 Agent · {aname}"), cx);
                        })),
                );
            }
        }
        let defaults_card = card(
            "默认第三方 AI Agent",
            Some("Git 视图「AI 生成」提交说明等能力将优先调用此处选中的 Agent。"),
            Some(
                Button::new("ai-test-conn")
                    .xsmall()
                    .outline()
                    .disabled(page.ai_testing || available.is_empty())
                    .when(!page.ai_testing, |b| {
                        b.icon(shell::icon("check").size(px(12.)))
                    })
                    .when(page.ai_testing, |b| {
                        b.child(gpui_kit::component::spinner::Spinner::new().xsmall())
                    })
                    .label(if page.ai_testing {
                        "测试中…"
                    } else {
                        "测试连通性"
                    })
                    .on_click(cx.listener(|v, _, w, cx| v.test_ai_agent(w, cx)))
                    .into_any_element(),
            ),
            cx,
        )
        .child(card_row(
            "当前默认",
            "自动探测 claude / codex / gemini / opencode / aider。",
            agent_pills,
            true,
            cx,
        ));

        // 2. 已识别与自定义 Agent 列表 + 添加入口
        let mut list_card = card(
            "已识别与自定义 Agent",
            Some(
                "CLI 模式自动继承交互式登录 Shell 与 mise 工具链环境且不经过 shell；API 支持 OpenAI Chat / Responses 与 Anthropic Messages，本机保存强制 0600 权限且绝不回显。",
            ),
            Some(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        Button::new("ai-redetect")
                            .xsmall()
                            .outline()
                            .disabled(page.probing_agents)
                            .icon(shell::icon("refresh-cw").size(px(12.)))
                            .label(if page.probing_agents {
                                "探测中…"
                            } else {
                                "重新探测"
                            })
                            .tooltip("清空探测缓存并重新扫描 PATH 与系统已安装桌面端内置 CLI")
                            .on_click(cx.listener(|v, _, w, cx| {
                                if let Some(s) = &mut v.settings {
                                    s.notice = Some(("正在重新探测本机 AI Agent CLI…".into(), false));
                                }
                                v.refresh_settings_ai_agents_cache(true, w, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ai-import-local")
                            .xsmall()
                            .outline()
                            .icon(shell::icon("download").size(px(12.)))
                            .label("导入本机配置")
                            .tooltip(
                                "只读识别 ~/.codex/config.toml 与 ~/.claude/settings.json，绝不修改原文件",
                            )
                            .on_click(cx.listener(|v, _, w, cx| v.import_local_ai_agents(w, cx))),
                    )
                    .into_any_element(),
            ),
            cx,
        );
        for (idx, ag) in available.iter().enumerate() {
            let desc = match ag.kind {
                AiAgentKind::Cli => {
                    if ag.args.is_empty() {
                        ag.command.clone()
                    } else {
                        format!("{} {}", ag.command, ag.args.join(" "))
                    }
                }
                AiAgentKind::OpenAiCompat
                | AiAgentKind::OpenAiResponses
                | AiAgentKind::AnthropicMessages => {
                    let key_info = if !ag.api_key_env.trim().is_empty() {
                        format!("环境变量 {}", ag.api_key_env.trim())
                    } else if !ag.api_key.trim().is_empty() {
                        "本机密钥已配置（0600）".into()
                    } else {
                        "免密钥 / 本地接口".into()
                    };
                    format!("{} · {} · {key_info}", ag.base_url, ag.model)
                }
            };
            let test_profile = ag.clone();
            let mut right = h_flex()
                .gap_1p5()
                .items_center()
                .child(shell::badge(
                    ag.kind.label(),
                    if ag.kind == AiAgentKind::Cli {
                        shell::Tone::Primary
                    } else {
                        shell::Tone::Warning
                    },
                    cx,
                ))
                .child(shell::badge(
                    if ag.custom { "自定义" } else { "已探测" },
                    if ag.custom {
                        shell::Tone::Success
                    } else {
                        shell::Tone::Neutral
                    },
                    cx,
                ))
                .child(
                    Button::new(("ai-test-one", idx))
                        .xsmall()
                        .ghost()
                        .disabled(page.ai_testing)
                        .label("测试")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.test_ai_agent_profile(test_profile.clone(), w, cx);
                        })),
                );
            let edit_ag = ag.clone();
            right = right.child(
                Button::new(("ai-edit", idx))
                    .xsmall()
                    .ghost()
                    .label("编辑")
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.open_ai_agent_edit_dialog(edit_ag.clone(), w, cx);
                    })),
            );
            if ag.custom {
                let del_id = ag.id.clone();
                right = right.child(
                    Button::new(("ai-del", idx))
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("trash").size(px(12.)))
                        .tooltip("移除自定义 Agent")
                        .on_click(cx.listener(move |v, _, _w, cx| {
                            if let Some(s) = &mut v.settings {
                                s.ai_agents.agents.retain(|a| a.id != del_id);
                                if s.ai_agents.default_agent.as_deref() == Some(del_id.as_str()) {
                                    s.ai_agents.default_agent = None;
                                }
                            }
                            v.save_ai_agents_cfg("已移除自定义 Agent", cx);
                        })),
                );
            }
            list_card = list_card.child(card_row(ag.name.clone(), desc, right, false, cx));
        }

        // 添加自定义 CLI
        list_card = list_card.child(
            h_flex()
                .w_full()
                .px_4()
                .py_3()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.55))
                .bg(cx.theme().muted.opacity(0.18))
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&page.inputs.ai_cli_args).small()),
                )
                .child(
                    Button::new("ai-pick-cli")
                        .small()
                        .outline()
                        .icon(shell::icon("folder-open").size(px(13.)))
                        .label("选择程序并添加 CLI Agent…")
                        .on_click(cx.listener(|v, _, w, cx| v.pick_cli_agent(w, cx))),
                ),
        );

        // 添加 HTTP API（OpenAI Chat / Responses / Anthropic Messages）
        let proto_hint = match page.ai_api_kind {
            AiAgentKind::OpenAiCompat => "OpenAI Chat · 自动拼接 /chat/completions",
            AiAgentKind::OpenAiResponses => "OpenAI Responses · 自动拼接 /responses",
            AiAgentKind::AnthropicMessages => "Anthropic Messages · 自动拼接 /v1/messages",
            AiAgentKind::Cli => "",
        };
        let mut proto_pills = h_flex().gap_1p5().items_center();
        for (pi, kind) in [
            AiAgentKind::OpenAiCompat,
            AiAgentKind::OpenAiResponses,
            AiAgentKind::AnthropicMessages,
        ]
        .into_iter()
        .enumerate()
        {
            let active = page.ai_api_kind == kind;
            proto_pills = proto_pills.child(
                Button::new(("ai-proto", pi))
                    .xsmall()
                    .rounded(px(12.))
                    .label(kind.label())
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.outline())
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(s) = &mut v.settings {
                            s.ai_api_kind = kind;
                            cx.notify();
                        }
                    })),
            );
        }
        list_card = list_card.child(
            v_flex()
                .w_full()
                .px_4()
                .py_3()
                .gap_2()
                .bg(cx.theme().muted.opacity(0.14))
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("添加 API Agent（{proto_hint}）")),
                        )
                        .child(proto_pills),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .w(px(140.))
                                .child(Input::new(&page.inputs.ai_api_name).small()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.ai_api_url).small()),
                        )
                        .child(
                            div()
                                .w(px(160.))
                                .child(Input::new(&page.inputs.ai_api_model).small()),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.ai_api_key_env).small()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.ai_api_key_raw).small()),
                        )
                        .child(
                            Button::new("ai-add-api")
                                .small()
                                .primary()
                                .icon(shell::icon("plus").size(px(12.)))
                                .label("添加 API")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    if let Some(s) = &mut v.settings {
                                        let name =
                                            s.inputs.ai_api_name.read(cx).value().trim().to_owned();
                                        let url =
                                            s.inputs.ai_api_url.read(cx).value().trim().to_owned();
                                        let model = s
                                            .inputs
                                            .ai_api_model
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_owned();
                                        let key_env = s
                                            .inputs
                                            .ai_api_key_env
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_owned();
                                        let key_raw = s
                                            .inputs
                                            .ai_api_key_raw
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_owned();
                                        if name.is_empty() || url.is_empty() || model.is_empty() {
                                            s.notice = Some((
                                                "请填写 API 名称、Base URL 与模型名。".into(),
                                                true,
                                            ));
                                            cx.notify();
                                            return;
                                        }
                                        if !(url.starts_with("http://")
                                            || url.starts_with("https://"))
                                        {
                                            s.notice = Some((
                                                "Base URL 须以 http:// 或 https:// 开头。".into(),
                                                true,
                                            ));
                                            cx.notify();
                                            return;
                                        }
                                        let profile = AiAgentProfile {
                                            id: gitspace_workspace::make_agent_id(&name),
                                            name: name.clone(),
                                            kind: s.ai_api_kind,
                                            command: String::new(),
                                            args: Vec::new(),
                                            pass_via_stdin: false,
                                            base_url: url,
                                            model,
                                            api_key_env: key_env,
                                            api_key: key_raw,
                                            extra_env: std::collections::BTreeMap::new(),
                                            timeout_secs: 90,
                                            temperature_x100: None,
                                            max_tokens: None,
                                            reasoning_effort: None,
                                            custom: true,
                                        };
                                        let id = profile.id.clone();
                                        if let Some(pos) =
                                            s.ai_agents.agents.iter().position(|a| a.id == id)
                                        {
                                            s.ai_agents.agents[pos] = profile;
                                        } else {
                                            s.ai_agents.agents.push(profile);
                                        }
                                        s.ai_agents.default_agent.get_or_insert(id);
                                        for inp in [
                                            &s.inputs.ai_api_name,
                                            &s.inputs.ai_api_url,
                                            &s.inputs.ai_api_model,
                                            &s.inputs.ai_api_key_env,
                                            &s.inputs.ai_api_key_raw,
                                        ] {
                                            inp.update(cx, |i, cx| i.set_value("", w, cx));
                                        }
                                        v.save_ai_agents_cfg(
                                            &format!("已添加 API Agent · {name}"),
                                            cx,
                                        );
                                    }
                                })),
                        ),
                ),
        );

        // 3. 提交说明默认模板与提示词卡片
        let cur_tpl = page.ai_agents.default_commit_template;
        let tpl_opts = [
            (
                gitspace_workspace::CommitTemplate::ConventionalZh,
                "约定式中文",
            ),
            (
                gitspace_workspace::CommitTemplate::ConventionalEn,
                "Conventional EN",
            ),
            (gitspace_workspace::CommitTemplate::Concise, "精简要点"),
            (gitspace_workspace::CommitTemplate::Detailed, "详细说明"),
        ];
        let tpl_sel = tpl_opts
            .iter()
            .position(|(t, _)| *t == cur_tpl)
            .unwrap_or(0);
        let tpl_labels: Vec<&str> = tpl_opts.iter().map(|(_, l)| *l).collect();
        let owner_tpl = cx.weak_entity();
        let prompt_card = card(
            "AI 生成提交说明模板与提示词",
            Some("调用时会自动附上当前分支名、变更文件清单与差异内容（上限 24 KiB）。"),
            Some(
                h_flex()
                    .gap_1p5()
                    .child(
                        Button::new("ai-prompt-reset")
                            .xsmall()
                            .ghost()
                            .label("恢复默认")
                            .on_click(cx.listener(|v, _, w, cx| {
                                let def = gitspace_workspace::default_commit_prompt();
                                if let Some(s) = &mut v.settings {
                                    s.ai_agents.commit_prompt = def.clone();
                                    s.inputs
                                        .ai_commit_prompt
                                        .update(cx, |t, cx| t.set_value(def, w, cx));
                                }
                                v.save_ai_agents_cfg("已恢复默认提交说明提示词", cx);
                            })),
                    )
                    .child(
                        Button::new("ai-prompt-save")
                            .xsmall()
                            .primary()
                            .label("保存提示词")
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(s) = &mut v.settings {
                                    let text = s
                                        .inputs
                                        .ai_commit_prompt
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .to_owned();
                                    s.ai_agents.commit_prompt = if text.is_empty() {
                                        gitspace_workspace::default_commit_prompt()
                                    } else {
                                        text
                                    };
                                }
                                v.save_ai_agents_cfg("已保存提交说明提示词", cx);
                            })),
                    )
                    .into_any_element(),
            ),
            cx,
        )
        .child(card_row(
            "默认提交说明模板",
            "持久化全局默认风格，Git 视图「AI 生成」下拉也会同步使用此默认值。",
            shell::segmented_bar("ai-def-tpl-seg", &tpl_labels, tpl_sel, move |ix, _, cx| {
                let tpl = tpl_opts[ix].0;
                let _ = owner_tpl.update(cx, |v, cx| {
                    v.commit_hub.commit_template = tpl;
                    if let Some(s) = &mut v.settings {
                        s.ai_agents.default_commit_template = tpl;
                    }
                    v.save_ai_agents_cfg("已更新默认提交说明模板", cx);
                });
            }),
            false,
            cx,
        ))
        .child(
            div().p_4().child(
                Textarea::new(&page.inputs.ai_commit_prompt)
                    .h(px(120.))
                    .w_full(),
            ),
        );

        v_flex().flex_1().min_h_0().child(scroll_column(
            "settings-ai-agents-scroll",
            vec![
                defaults_card.into_any_element(),
                list_card.into_any_element(),
                prompt_card.into_any_element(),
            ],
            cx,
        ))
    }

    /// 原地编辑自定义 AI Agent 档案（CLI 参数或 HTTP 接口与采样/推理/超时/环境变量）。
    fn open_ai_agent_edit_dialog(
        &mut self,
        agent: gitspace_workspace::AiAgentProfile,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gitspace_workspace::AiAgentKind;
        let is_cli = agent.kind == AiAgentKind::Cli;
        let name_in = cx.new(|cx| InputState::new(w, cx).default_value(agent.name.clone()));
        let cmd_in = cx.new(|cx| InputState::new(w, cx).default_value(agent.command.clone()));
        let args_in = cx.new(|cx| InputState::new(w, cx).default_value(agent.args.join(" ")));
        let url_in = cx.new(|cx| InputState::new(w, cx).default_value(agent.base_url.clone()));
        let model_in = cx.new(|cx| InputState::new(w, cx).default_value(agent.model.clone()));
        let env_name_in =
            cx.new(|cx| InputState::new(w, cx).default_value(agent.api_key_env.clone()));
        let key_in = cx.new(|cx| {
            InputState::new(w, cx)
                .masked(true)
                .placeholder("留空保留原密钥")
        });
        let timeout_in =
            cx.new(|cx| InputState::new(w, cx).default_value(agent.timeout_secs.to_string()));
        let temp_in = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("0.0–2.0，留空默认")
                .default_value(
                    agent
                        .temperature_x100
                        .map(|v| format!("{:.2}", f32::from(v) / 100.0))
                        .unwrap_or_default(),
                )
        });
        let tokens_in = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("如 1024，留空默认")
                .default_value(agent.max_tokens.map(|v| v.to_string()).unwrap_or_default())
        });
        let reasoning_in = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("如 low / medium / high")
                .default_value(agent.reasoning_effort.clone().unwrap_or_default())
        });
        let extra_env_seed = agent
            .extra_env
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\n");
        let extra_env_in = cx.new(|cx| {
            TextareaState::new(w, cx)
                .rows(3)
                .placeholder("每行一条 KEY=VALUE")
                .default_value(extra_env_seed)
        });
        let stdin_state = cx.new(|_| agent.pass_via_stdin);
        let owner = cx.weak_entity();
        let ag_id = agent.id.clone();
        w.open_dialog(cx, move |dialog, _, cx| {
            let pass_stdin = *stdin_state.read(cx);
            let stdin_cb = stdin_state.clone();
            let o_ok = owner.clone();
            let id_ok = ag_id.clone();
            let n_ok = name_in.clone();
            let c_ok = cmd_in.clone();
            let a_ok = args_in.clone();
            let u_ok = url_in.clone();
            let m_ok = model_in.clone();
            let en_ok = env_name_in.clone();
            let k_ok = key_in.clone();
            let to_ok = timeout_in.clone();
            let tp_ok = temp_in.clone();
            let tk_ok = tokens_in.clone();
            let re_ok = reasoning_in.clone();
            let ee_ok = extra_env_in.clone();
            let st_ok = stdin_state.clone();

            let mut form = v_flex().gap_2p5().child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child("显示名称"),
                    )
                    .child(Input::new(&name_in).small()),
            );
            if is_cli {
                form = form
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("可执行程序"),
                            )
                            .child(Input::new(&cmd_in).small()),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("参数（空格分隔，支持 {prompt}）"),
                            )
                            .child(Input::new(&args_in).small()),
                    )
                    .child(
                        Checkbox::new("ai-edit-stdin")
                            .small()
                            .checked(pass_stdin)
                            .label("通过标准输入 stdin 传递提示词")
                            .on_change(move |on: &bool, _, cx| {
                                stdin_cb.update(cx, |s, cx| {
                                    *s = *on;
                                    cx.notify();
                                });
                            }),
                    );
            } else {
                form = form
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("Base URL"),
                                    )
                                    .child(Input::new(&url_in).small()),
                            )
                            .child(
                                v_flex()
                                    .w(px(180.))
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("模型名"),
                                    )
                                    .child(Input::new(&model_in).small()),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("密钥环境变量名"),
                                    )
                                    .child(Input::new(&env_name_in).small()),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("更新本地 API Key（可选）"),
                                    )
                                    .child(Input::new(&key_in).small()),
                            ),
                    );
            }
            form = form
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            v_flex()
                                .flex_1()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("超时（秒）"),
                                )
                                .child(Input::new(&timeout_in).small()),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("Temperature"),
                                )
                                .child(Input::new(&temp_in).small()),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("Max Tokens"),
                                )
                                .child(Input::new(&tokens_in).small()),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("推理强度"),
                                )
                                .child(Input::new(&reasoning_in).small()),
                        ),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child("附加环境变量（KEY=VALUE）"),
                        )
                        .child(Textarea::new(&extra_env_in).h(px(72.))),
                );

            dialog
                .w(px(580.))
                .title(format!("编辑 AI Agent · {}", agent.name))
                .child(form)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("ai-edit-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("ai-edit-save")
                                .small()
                                .primary()
                                .label("保存")
                                .on_click({
                                    let base_agent = agent.clone();
                                    move |_, w, cx| {
                                    let name = n_ok.read(cx).value().trim().to_owned();
                                    if name.is_empty() {
                                        return;
                                    }
                                    let timeout_secs = to_ok
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<u64>()
                                        .unwrap_or(90)
                                        .clamp(10, 600);
                                    let temperature_x100 = tp_ok
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<f32>()
                                        .ok()
                                        .map(|f| (f * 100.0).round().clamp(0.0, 200.0) as u16);
                                    let max_tokens = tk_ok
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<u32>()
                                        .ok()
                                        .map(|n| n.clamp(128, 8192));
                                    let reasoning = {
                                        let r = re_ok.read(cx).value().trim().to_owned();
                                        (!r.is_empty()).then_some(r)
                                    };
                                    let mut extra_env = BTreeMap::new();
                                    let mut env_err = None;
                                    for line in ee_ok.read(cx).value().lines() {
                                        if let Some((k, v)) = line.split_once('=') {
                                            let kt = k.trim();
                                            let vt = v.trim();
                                            if !kt.is_empty() {
                                                if let Err(e) =
                                                    gitspace_workspace::repo_ops::validate_env_entry(
                                                        kt, vt,
                                                    )
                                                {
                                                    env_err = Some(e);
                                                    break;
                                                }
                                                extra_env.insert(kt.to_owned(), vt.to_owned());
                                            }
                                        }
                                    }
                                    if let Some(err) = env_err {
                                        let _ = o_ok.update(cx, |v, cx| {
                                            if let Some(s) = &mut v.settings {
                                                s.notice = Some((
                                                    format!("附加环境变量不合法 · {err}"),
                                                    true,
                                                ));
                                                cx.notify();
                                            }
                                        });
                                        return;
                                    }
                                    let cmd = c_ok.read(cx).value().trim().to_owned();
                                    let args: Vec<String> = a_ok
                                        .read(cx)
                                        .value()
                                        .split_whitespace()
                                        .map(str::to_owned)
                                        .collect();
                                    let url = u_ok.read(cx).value().trim().to_owned();
                                    let model = m_ok.read(cx).value().trim().to_owned();
                                    let env_name = en_ok.read(cx).value().trim().to_owned();
                                    let new_key = k_ok.read(cx).value().trim().to_owned();
                                    let stdin_flag = *st_ok.read(cx);
                                    let base_profile = base_agent.clone();
                                    w.close_dialog(cx);
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if let Some(s) = &mut v.settings {
                                            let mut item = s
                                                .ai_agents
                                                .agents
                                                .iter()
                                                .find(|a| a.id == id_ok)
                                                .cloned()
                                                .unwrap_or(base_profile);
                                            item.custom = true;
                                            item.name = name.clone();
                                            item.timeout_secs = timeout_secs;
                                            item.temperature_x100 = temperature_x100;
                                            item.max_tokens = max_tokens;
                                            item.reasoning_effort = reasoning;
                                            item.extra_env = extra_env;
                                            if is_cli {
                                                item.command = cmd;
                                                item.args = args;
                                                item.pass_via_stdin = stdin_flag;
                                            } else {
                                                item.base_url = url;
                                                item.model = model;
                                                item.api_key_env = env_name;
                                                if !new_key.is_empty() {
                                                    item.api_key = new_key;
                                                }
                                            }
                                            if let Some(pos) = s
                                                .ai_agents
                                                .agents
                                                .iter()
                                                .position(|a| a.id == id_ok)
                                            {
                                                s.ai_agents.agents[pos] = item;
                                            } else {
                                                s.ai_agents.agents.push(item);
                                            }
                                        }
                                        v.save_ai_agents_cfg(
                                            &format!("已更新 AI Agent · {name}"),
                                            cx,
                                        );
                                    });
                                }
                                }),
                        ),
                )
        });
    }
}
