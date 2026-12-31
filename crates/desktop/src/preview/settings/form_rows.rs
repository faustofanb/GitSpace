//! 设置中心通用策略表单行（文本、列表、数字、多行）与底栏渲染。

use super::*;

impl WorkspacePreview {
    /// 通用策略文本/列表字段行：清楚呈现来源徽章、真实生效值与行内展开修改。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn policy_field_row(
        &self,
        page: &SettingsPage,
        key: &'static str,
        title: &'static str,
        desc: &'static str,
        as_list: bool,
        last: bool,
        cx: &Context<Self>,
    ) -> Div {
        self.policy_field_row_with_branches(page, key, title, desc, as_list, last, &[], cx)
    }

    /// 带本地分支快捷下拉的策略字段行：同时保留完整行内手填、`恢复继承` 与 `禁用` 操作。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn policy_field_row_with_branches(
        &self,
        page: &SettingsPage,
        key: &'static str,
        title: &'static str,
        desc: &'static str,
        as_list: bool,
        last: bool,
        branches: &[String],
        cx: &Context<Self>,
    ) -> Div {
        let layer = policy_layer_from(&page.global_policy, &page.policy, &page.scope);
        let entry = layer.and_then(|l| l.get(key));
        let is_overridden = entry.is_some_and(|v| !matches!(v, Override::Inherit));
        let effective =
            resolve_effective_raw_with_global(&page.global_policy, &page.policy, &page.scope, key);
        let effective_display = if effective.is_empty() {
            "（空）".to_owned()
        } else {
            effective.clone()
        };
        let effective_tip = effective_display.clone();
        let effective_items = if as_list {
            split_csv(&effective)
        } else {
            Vec::new()
        };
        let editing = page.inputs.active_key == key;
        let highlighted = page.highlight_key.as_deref() == Some(key);
        let badge = override_badge(layer, key, cx);
        let shadowed_repos: Vec<String> = if page.scope.is_workspace() {
            page.policy
                .repositories
                .iter()
                .filter(|(_, l)| l.contains_key(key))
                .map(|(r, _)| r.clone())
                .collect()
        } else {
            Vec::new()
        };
        let shadowed_badge = (!shadowed_repos.is_empty()).then(|| {
            let count = shadowed_repos.len();
            let tip = format!("以下仓库存在单独覆写：\n{}", shadowed_repos.join("\n"));
            div()
                .id(SharedString::from(format!("shadow-tip-{key}")))
                .flex_shrink_0()
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .child(shell::badge(
                    format!("{count} 仓单独覆写"),
                    shell::Tone::Warning,
                    cx,
                ))
        });
        let branch_btn = (!branches.is_empty()).then(|| {
            let list: Vec<String> = branches.iter().take(40).cloned().collect();
            let owner = cx.weak_entity();
            let selected = effective_items.clone();
            let cur_single = effective.clone();
            Button::new(SharedString::from(format!("br-pick-{key}")))
                .xsmall()
                .outline()
                .label("选分支 ▾")
                .dropdown_menu(move |mut menu, _, _| {
                    for br in &list {
                        let o_b = owner.clone();
                        let b_name = br.clone();
                        let is_selected = if as_list {
                            selected.iter().any(|s| s == br)
                        } else {
                            cur_single == *br
                        };
                        let label = if is_selected {
                            format!("✓ {br}")
                        } else {
                            br.clone()
                        };
                        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, w, cx| {
                            let _ = o_b.update(cx, |v, cx| {
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    if as_list {
                                        let cur_raw = resolve_effective_raw_with_global(
                                            global, pol, scope, key,
                                        );
                                        let mut next = split_csv(&cur_raw);
                                        if let Some(pos) = next.iter().position(|x| x == &b_name) {
                                            next.remove(pos);
                                        } else {
                                            next.push(b_name.clone());
                                        }
                                        let ov = if next.is_empty() {
                                            Override::Clear
                                        } else {
                                            Override::Set(next)
                                        };
                                        policy_layer_mut_from(global, pol, scope)
                                            .insert(key.into(), ov);
                                    } else {
                                        policy_layer_mut_from(global, pol, scope).insert(
                                            key.into(),
                                            Override::Set(vec![b_name.clone()]),
                                        );
                                    }
                                });
                            });
                        }));
                    }
                    menu.scrollable(true).max_h(px(360.))
                })
        });

        let mut row = v_flex()
            .when(highlighted, |r| r.bg(cx.theme().primary.opacity(0.08)))
            .when(!last, |r| {
                r.border_b_1().border_color(cx.theme().border.opacity(0.55))
            });
        row = row.child(
            h_flex()
                .w_full()
                .py_2p5()
                .px_4()
                .gap_3()
                .items_center()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .gap_1p5()
                                .flex_wrap()
                                .items_center()
                                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                                .child(badge)
                                .when_some(shadowed_badge, |r, b| r.child(b)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(desc),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("val-tip-{key}")))
                        .max_w(px(280.))
                        .px_2()
                        .py_1()
                        .rounded(px(5.))
                        .bg(cx.theme().muted.opacity(0.45))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(crate::themes::type_scale(cx).caption)
                        .text_color(if is_overridden {
                            cx.theme().foreground
                        } else {
                            cx.theme().muted_foreground
                        })
                        .truncate()
                        .tooltip(move |w, cx| Tooltip::new(effective_tip.clone()).build(w, cx))
                        .child(effective_display),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .when_some(branch_btn, |bar, btn| bar.child(btn))
                        .child(
                            Button::new(SharedString::from(format!("edit-{key}")))
                                .xsmall()
                                .outline()
                                .label(if editing { "收起" } else { "修改" })
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let already = v
                                        .settings
                                        .as_ref()
                                        .is_some_and(|s| s.inputs.active_key == key);
                                    if already {
                                        v.commit_active_policy_field(w, cx);
                                        cx.notify();
                                        return;
                                    }
                                    // 切换至新编辑行前自动提交上一行尚未点的输入，杜绝静默丢稿。
                                    v.commit_active_policy_field(w, cx);
                                    if let Some(s) = &mut v.settings {
                                        s.inputs.active_key = key.into();
                                        s.inputs.active_as_list = as_list;
                                        let seed = match policy_layer_from(
                                            &s.global_policy,
                                            &s.policy,
                                            &s.scope,
                                        )
                                        .and_then(|l| l.get(key))
                                        {
                                            Some(Override::Set(list)) => list.join(", "),
                                            Some(Override::Use(v)) => v.clone(),
                                            Some(Override::Clear | Override::Disable) => {
                                                String::new()
                                            }
                                            _ => {
                                                let eff = resolve_effective_raw_with_global(
                                                    &s.global_policy,
                                                    &s.policy,
                                                    &s.scope,
                                                    key,
                                                );
                                                if eff.starts_with('（') {
                                                    String::new()
                                                } else {
                                                    eff
                                                }
                                            }
                                        };
                                        s.inputs
                                            .field_text
                                            .update(cx, |i, cx| i.set_value(seed, w, cx));
                                        cx.notify();
                                    }
                                })),
                        )
                        .when(is_overridden, |bar| {
                            bar.child(
                                Button::new(SharedString::from(format!("inh-{key}")))
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("rotate-ccw").size(px(12.)))
                                    .tooltip("恢复继承默认值")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.mutate_policy(w, cx, |global, pol, scope| {
                                            policy_layer_mut_from(global, pol, scope).remove(key);
                                        });
                                    })),
                            )
                        })
                        .when(!is_overridden, |bar| {
                            bar.child(
                                Button::new(SharedString::from(format!("dis-{key}")))
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("ban").size(px(12.)))
                                    .tooltip("在当前层级显式禁用")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.mutate_policy(w, cx, |global, pol, scope| {
                                            policy_layer_mut_from(global, pol, scope)
                                                .insert(key.into(), Override::Disable);
                                        });
                                    })),
                            )
                        }),
                ),
        );
        if editing {
            row = row.child(
                h_flex()
                    .px_4()
                    .pb_3()
                    .gap_2()
                    .bg(cx.theme().muted.opacity(0.22))
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&page.inputs.field_text).small()),
                    )
                    .child(
                        Button::new(SharedString::from(format!("clr-{key}")))
                            .xsmall()
                            .ghost()
                            .label("清空")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope)
                                        .insert(key.into(), Override::Clear);
                                });
                                if let Some(s) = &mut v.settings {
                                    s.inputs.active_key.clear();
                                }
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("apply-{key}")))
                            .xsmall()
                            .primary()
                            .label("应用")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let raw = v
                                    .settings
                                    .as_ref()
                                    .map(|s| s.inputs.field_text.read(cx).value().to_string())
                                    .unwrap_or_default();
                                let vals = if as_list {
                                    split_csv(&raw)
                                } else {
                                    let t = raw.trim();
                                    if t.is_empty() {
                                        vec![]
                                    } else {
                                        vec![t.to_owned()]
                                    }
                                };
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    let ov = if vals.is_empty() {
                                        Override::Clear
                                    } else {
                                        Override::Set(vals)
                                    };
                                    policy_layer_mut_from(global, pol, scope)
                                        .insert(key.into(), ov);
                                });
                                if let Some(s) = &mut v.settings {
                                    s.inputs.active_key.clear();
                                }
                            })),
                    ),
            );
        }
        row
    }

    /// 通用列表策略项 Chip/Tag 编辑器：区分继承只读项与当前层可删/可增项，并支持可选分支多选。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn policy_list_row(
        &self,
        page: &SettingsPage,
        key: &'static str,
        title: &'static str,
        desc: &'static str,
        branches: &[String],
        last: bool,
        cx: &Context<Self>,
    ) -> Div {
        let layer = policy_layer_from(&page.global_policy, &page.policy, &page.scope);
        let entry = layer.and_then(|l| l.get(key));
        let is_overridden = entry.is_some_and(|v| !matches!(v, Override::Inherit));
        let highlighted = page.highlight_key.as_deref() == Some(key);
        let inherited_items =
            parent_effective_list_with_global(&page.global_policy, &page.policy, &page.scope, key);
        let current_items = match entry {
            Some(Override::Set(v)) => v.clone(),
            Some(Override::Clear | Override::Disable) => Vec::new(),
            _ => Vec::new(),
        };
        let adding = page.inputs.active_list_key == key;
        let badge = override_badge(layer, key, cx);
        let branch_btn = (!branches.is_empty()).then(|| {
            let list: Vec<String> = branches.iter().take(40).cloned().collect();
            let owner = cx.weak_entity();
            let selected = if is_overridden {
                current_items.clone()
            } else {
                inherited_items.clone()
            };
            Button::new(SharedString::from(format!("list-br-{key}")))
                .xsmall()
                .outline()
                .label("选分支 ▾")
                .dropdown_menu(move |mut menu, _, _| {
                    for br in &list {
                        let o_b = owner.clone();
                        let b_name = br.clone();
                        let label = if selected.iter().any(|s| s == br) {
                            format!("✓ {br}")
                        } else {
                            br.clone()
                        };
                        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, w, cx| {
                            let _ = o_b.update(cx, |v, cx| {
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    let mut next =
                                        resolve_effective_list_with_global(global, pol, scope, key);
                                    if let Some(pos) = next.iter().position(|x| x == &b_name) {
                                        next.remove(pos);
                                    } else {
                                        next.push(b_name.clone());
                                    }
                                    let ov = if next.is_empty() {
                                        Override::Clear
                                    } else {
                                        Override::Set(next)
                                    };
                                    policy_layer_mut_from(global, pol, scope)
                                        .insert(key.into(), ov);
                                });
                            });
                        }));
                    }
                    menu.scrollable(true).max_h(px(360.))
                })
        });

        let mut chips = h_flex().w_full().flex_wrap().gap_1p5().items_center();
        if is_overridden {
            if current_items.is_empty() {
                chips = chips.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(if matches!(entry, Some(Override::Disable)) {
                            "已在当前层禁用"
                        } else {
                            "已清空（空列表）"
                        }),
                );
            } else {
                for (i, item) in current_items.iter().enumerate() {
                    let rm_val = item.clone();
                    chips = chips.child(
                        h_flex()
                            .px_2()
                            .py(px(2.))
                            .gap_1()
                            .items_center()
                            .rounded(px(5.))
                            .border_1()
                            .border_color(cx.theme().primary.opacity(0.35))
                            .bg(cx.theme().primary.opacity(0.08))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(crate::themes::type_scale(cx).caption)
                            .child(item.clone())
                            .child(
                                div()
                                    .id(SharedString::from(format!("chip-rm-{key}-{i}")))
                                    .cursor_pointer()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("×")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        let rm = rm_val.clone();
                                        v.mutate_policy(w, cx, |global, pol, scope| {
                                            let mut next = resolve_effective_list_with_global(
                                                global, pol, scope, key,
                                            );
                                            next.retain(|x| x != &rm);
                                            let ov = if next.is_empty() {
                                                Override::Clear
                                            } else {
                                                Override::Set(next)
                                            };
                                            policy_layer_mut_from(global, pol, scope)
                                                .insert(key.into(), ov);
                                        });
                                    })),
                            ),
                    );
                }
            }
        } else if inherited_items.is_empty() {
            chips = chips.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("（继承为空，点击「+ 添加」覆写）"),
            );
        } else {
            for item in &inherited_items {
                chips = chips.child(
                    div()
                        .px_2()
                        .py(px(2.))
                        .rounded(px(5.))
                        .border_1()
                        .border_dashed()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().muted.opacity(0.28))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(crate::themes::type_scale(cx).caption)
                        .text_color(cx.theme().muted_foreground)
                        .child(item.clone()),
                );
            }
        }

        v_flex()
            .w_full()
            .px_4()
            .py_2p5()
            .gap_2()
            .when(highlighted, |r| r.bg(cx.theme().primary.opacity(0.08)))
            .when(!last, |r| {
                r.border_b_1().border_color(cx.theme().border.opacity(0.55))
            })
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .flex_wrap()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(title),
                                    )
                                    .child(badge),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(desc),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .when_some(branch_btn, |b, btn| b.child(btn))
                            .child(
                                Button::new(SharedString::from(format!("list-add-toggle-{key}")))
                                    .xsmall()
                                    .outline()
                                    .label(if adding { "收起" } else { "+ 添加" })
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        if let Some(s) = &mut v.settings {
                                            if s.inputs.active_list_key == key {
                                                s.inputs.active_list_key.clear();
                                            } else {
                                                s.inputs.active_list_key = key.into();
                                                s.inputs
                                                    .list_add_input
                                                    .update(cx, |i, cx| i.set_value("", w, cx));
                                            }
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("list-clr-{key}")))
                                    .xsmall()
                                    .ghost()
                                    .label("清空")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.mutate_policy(w, cx, |global, pol, scope| {
                                            policy_layer_mut_from(global, pol, scope)
                                                .insert(key.into(), Override::Clear);
                                        });
                                    })),
                            )
                            .when(is_overridden, |b| {
                                b.child(
                                    Button::new(SharedString::from(format!("list-inh-{key}")))
                                        .xsmall()
                                        .ghost()
                                        .icon(shell::icon("rotate-ccw").size(px(12.)))
                                        .tooltip("恢复继承默认值")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.mutate_policy(w, cx, |global, pol, scope| {
                                                policy_layer_mut_from(global, pol, scope)
                                                    .remove(key);
                                            });
                                        })),
                                )
                            }),
                    ),
            )
            .child(chips)
            .when(adding, |col| {
                col.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.list_add_input).small()),
                        )
                        .child(
                            Button::new(SharedString::from(format!("list-add-ok-{key}")))
                                .xsmall()
                                .primary()
                                .label("加入列表")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let raw = v
                                        .settings
                                        .as_ref()
                                        .map(|s| {
                                            s.inputs.list_add_input.read(cx).value().to_string()
                                        })
                                        .unwrap_or_default();
                                    let items = split_csv(&raw);
                                    if items.is_empty() {
                                        return;
                                    }
                                    if key == "git.generated_files"
                                        && let Some(bad) = items.iter().find(|p| {
                                            !gitspace_domain::policy::safe_generated_pattern(p)
                                        })
                                    {
                                        if let Some(s) = &mut v.settings {
                                            s.notice = Some((
                                                format!(
                                                    "生成文件模式不合法（禁止绝对路径或 ..）：{bad}"
                                                ),
                                                true,
                                            ));
                                            cx.notify();
                                        }
                                        return;
                                    }
                                    if key == "ops.allowed_executables" {
                                        let cmd_pol = v
                                            .settings
                                            .as_ref()
                                            .map(|s| {
                                                let eff_raw = resolve_effective_raw_with_global(
                                                    &s.global_policy,
                                                    &s.policy,
                                                    &s.scope,
                                                    "ops.command_policy",
                                                );
                                                gitspace_domain::jobs::CommandPolicy::parse(
                                                    &eff_raw,
                                                )
                                                .unwrap_or(s.effective_ops_command_policy.0)
                                            })
                                            .unwrap_or_default();
                                        if let Some(bad) = items.iter().find(|tok| {
                                            !gitspace_domain::jobs::is_safe_executable_name_for_policy(
                                                tok, cmd_pol,
                                            )
                                        }) {
                                            if let Some(s) = &mut v.settings {
                                                s.notice = Some((
                                                    format!(
                                                        "「{bad}」在当前校验模式（{}）下不允许加入白名单",
                                                        cmd_pol.label()
                                                    ),
                                                    true,
                                                ));
                                                cx.notify();
                                            }
                                            return;
                                        }
                                    }
                                    v.mutate_policy(w, cx, |global, pol, scope| {
                                        let mut next = resolve_effective_list_with_global(
                                            global, pol, scope, key,
                                        );
                                        for it in items {
                                            if !next.contains(&it) {
                                                next.push(it);
                                            }
                                        }
                                        policy_layer_mut_from(global, pol, scope)
                                            .insert(key.into(), Override::Set(next));
                                    });
                                    if let Some(s) = &mut v.settings {
                                        s.inputs
                                            .list_add_input
                                            .update(cx, |i, cx| i.set_value("", w, cx));
                                    }
                                })),
                        ),
                )
            })
    }

    /// 通用数值策略项步进器：展示范围提示、`-`/`+` 调节、快捷预设胶囊与自定义输入。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn policy_number_row(
        &self,
        page: &SettingsPage,
        key: &'static str,
        title: &'static str,
        desc: &'static str,
        unit: &'static str,
        min: i64,
        max: i64,
        step: i64,
        presets: &[(i64, &'static str)],
        last: bool,
        cx: &Context<Self>,
    ) -> Div {
        let layer = policy_layer_from(&page.global_policy, &page.policy, &page.scope);
        let entry = layer.and_then(|l| l.get(key));
        let is_overridden = entry.is_some_and(|v| !matches!(v, Override::Inherit));
        let highlighted = page.highlight_key.as_deref() == Some(key);
        let raw_eff =
            resolve_effective_raw_with_global(&page.global_policy, &page.policy, &page.scope, key);
        let cur_num = raw_eff
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(min)
            .clamp(min, max);
        let editing = page.inputs.active_key == key;
        let badge = override_badge(layer, key, cx);

        let mut preset_row = h_flex().flex_wrap().gap_1().items_center();
        for &(val, label) in presets {
            let active = cur_num == val;
            preset_row = preset_row.child(
                div()
                    .id(SharedString::from(format!("num-pre-{key}-{val}")))
                    .px_2()
                    .py(px(2.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if active {
                        cx.theme().primary.opacity(0.45)
                    } else {
                        cx.theme().border
                    })
                    .bg(if active {
                        cx.theme().primary.opacity(0.12)
                    } else {
                        cx.theme().muted.opacity(0.3)
                    })
                    .text_size(crate::themes::type_scale(cx).caption)
                    .text_color(if active {
                        cx.theme().primary
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(label)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.mutate_policy(w, cx, |global, pol, scope| {
                            policy_layer_mut_from(global, pol, scope)
                                .insert(key.into(), Override::Set(vec![val.to_string()]));
                        });
                    })),
            );
        }

        v_flex()
            .w_full()
            .px_4()
            .py_2p5()
            .gap_2()
            .when(highlighted, |r| r.bg(cx.theme().primary.opacity(0.08)))
            .when(!last, |r| {
                r.border_b_1().border_color(cx.theme().border.opacity(0.55))
            })
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .flex_wrap()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(title),
                                    )
                                    .child(badge),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("{desc}（范围 {min}–{max} {unit}）")),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .items_center()
                            .child(
                                Button::new(SharedString::from(format!("num-dec-{key}")))
                                    .xsmall()
                                    .outline()
                                    .label("−")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        let next = (cur_num - step).clamp(min, max);
                                        v.mutate_policy(w, cx, |global, pol, scope| {
                                            policy_layer_mut_from(global, pol, scope).insert(
                                                key.into(),
                                                Override::Set(vec![next.to_string()]),
                                            );
                                        });
                                    })),
                            )
                            .child(
                                div()
                                    .min_w(px(74.))
                                    .px_2()
                                    .py_1()
                                    .rounded(px(5.))
                                    .bg(cx.theme().muted.opacity(0.45))
                                    .text_center()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .child(format!("{cur_num} {unit}")),
                            )
                            .child(
                                Button::new(SharedString::from(format!("num-inc-{key}")))
                                    .xsmall()
                                    .outline()
                                    .label("+")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        let next = (cur_num + step).clamp(min, max);
                                        v.mutate_policy(w, cx, |global, pol, scope| {
                                            policy_layer_mut_from(global, pol, scope).insert(
                                                key.into(),
                                                Override::Set(vec![next.to_string()]),
                                            );
                                        });
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("num-edit-{key}")))
                                    .xsmall()
                                    .ghost()
                                    .label(if editing { "收起" } else { "自定义" })
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        if let Some(s) = &mut v.settings {
                                            if s.inputs.active_key == key {
                                                s.inputs.active_key.clear();
                                            } else {
                                                s.inputs.active_key = key.into();
                                                s.inputs.active_as_list = false;
                                                s.inputs.field_text.update(cx, |i, cx| {
                                                    i.set_value(cur_num.to_string(), w, cx)
                                                });
                                            }
                                            cx.notify();
                                        }
                                    })),
                            )
                            .when(is_overridden, |b| {
                                b.child(
                                    Button::new(SharedString::from(format!("num-inh-{key}")))
                                        .xsmall()
                                        .ghost()
                                        .icon(shell::icon("rotate-ccw").size(px(12.)))
                                        .tooltip("恢复继承默认值")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.mutate_policy(w, cx, |global, pol, scope| {
                                                policy_layer_mut_from(global, pol, scope)
                                                    .remove(key);
                                            });
                                        })),
                                )
                            }),
                    ),
            )
            .when(!presets.is_empty(), |col| col.child(preset_row))
            .when(editing, |col| {
                col.child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .w(px(160.))
                                .child(Input::new(&page.inputs.field_text).small()),
                        )
                        .child(
                            Button::new(SharedString::from(format!("num-apply-{key}")))
                                .xsmall()
                                .primary()
                                .label("应用")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let raw = v
                                        .settings
                                        .as_ref()
                                        .map(|s| s.inputs.field_text.read(cx).value().to_string())
                                        .unwrap_or_default();
                                    let Ok(parsed) = raw.trim().parse::<i64>() else {
                                        if let Some(s) = &mut v.settings {
                                            s.notice = Some((
                                                format!("请输入 {min}–{max} 之间的整数"),
                                                true,
                                            ));
                                            cx.notify();
                                        }
                                        return;
                                    };
                                    let clamped = parsed.clamp(min, max);
                                    v.mutate_policy(w, cx, |global, pol, scope| {
                                        policy_layer_mut_from(global, pol, scope).insert(
                                            key.into(),
                                            Override::Set(vec![clamped.to_string()]),
                                        );
                                    });
                                    if let Some(s) = &mut v.settings {
                                        s.inputs.active_key.clear();
                                    }
                                })),
                        ),
                )
            })
    }

    /// 多行策略文本编辑行（带实时 UTF-8 字节计数与 2048 字节上限提示）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn policy_multiline_row(
        &self,
        page: &SettingsPage,
        key: &'static str,
        title: &'static str,
        desc: &'static str,
        max_bytes: usize,
        last: bool,
        cx: &Context<Self>,
    ) -> Div {
        let layer = policy_layer_from(&page.global_policy, &page.policy, &page.scope);
        let entry = layer.and_then(|l| l.get(key));
        let is_overridden = entry.is_some_and(|v| !matches!(v, Override::Inherit));
        let highlighted = page.highlight_key.as_deref() == Some(key);
        let draft = page.inputs.mcp_prompt_area.read(cx).value().to_string();
        let bytes = draft.len();
        let over_limit = bytes > max_bytes;
        let badge = override_badge(layer, key, cx);

        v_flex()
            .w_full()
            .px_4()
            .py_3()
            .gap_2()
            .when(highlighted, |r| r.bg(cx.theme().primary.opacity(0.08)))
            .when(!last, |r| {
                r.border_b_1().border_color(cx.theme().border.opacity(0.55))
            })
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(title),
                                    )
                                    .child(badge),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(desc),
                            ),
                    )
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(crate::themes::type_scale(cx).caption)
                            .text_color(if over_limit {
                                cx.theme().danger
                            } else {
                                cx.theme().muted_foreground
                            })
                            .child(format!("{bytes} / {max_bytes} 字节")),
                    ),
            )
            .child(Textarea::new(&page.inputs.mcp_prompt_area).h(px(96.)))
            .child(
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .justify_end()
                    .when(is_overridden, |r| {
                        r.child(
                            Button::new(SharedString::from(format!("ml-inh-{key}")))
                                .xsmall()
                                .ghost()
                                .label("恢复继承")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.mutate_policy(w, cx, |global, pol, scope| {
                                        policy_layer_mut_from(global, pol, scope).remove(key);
                                    });
                                    if let Some(s) = &mut v.settings {
                                        Self::sync_mcp_prompt_area(s, w, cx);
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(format!("ml-clr-{key}")))
                            .xsmall()
                            .outline()
                            .label("清空")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope)
                                        .insert(key.into(), Override::Clear);
                                });
                                if let Some(s) = &mut v.settings {
                                    s.inputs
                                        .mcp_prompt_area
                                        .update(cx, |a, cx| a.set_value("", w, cx));
                                }
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("ml-apply-{key}")))
                            .xsmall()
                            .primary()
                            .disabled(over_limit)
                            .label("应用")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let text = v
                                    .settings
                                    .as_ref()
                                    .map(|s| s.inputs.mcp_prompt_area.read(cx).value().to_string())
                                    .unwrap_or_default();
                                let trimmed = text.trim();
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    let ov = if trimmed.is_empty() {
                                        Override::Clear
                                    } else {
                                        Override::Set(vec![trimmed.to_owned()])
                                    };
                                    policy_layer_mut_from(global, pol, scope)
                                        .insert(key.into(), ov);
                                });
                            })),
                    ),
            )
    }

    /// 策略底栏（按 `Global` 与 `Workspace`/`Repo` 展示对应操作与未保存计数）。
    pub(super) fn policy_footer(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        if page.scope.is_global() {
            let dirty = global_dirty_count(page);
            let hint = if dirty > 0 {
                format!("全局默认层有 {dirty} 项未保存修改，保存后即时广播全部工作区。")
            } else {
                "当前正在编辑全局默认层（global-policy.json），对全部工作区生效。".into()
            };
            return shell::footer_bar(cx)
                .px_4()
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(hint),
                )
                .child(
                    Button::new("set-global-restore")
                        .small()
                        .ghost()
                        .disabled(dirty == 0)
                        .label("撤销未保存")
                        .on_click(cx.listener(|v, _, w, cx| {
                            if let Some(s) = &mut v.settings {
                                s.global_policy = s.global_policy_baseline.clone();
                                Self::sync_mcp_prompt_area(s, w, cx);
                                s.notice = Some(("已恢复全局默认层为上次磁盘内容。".into(), false));
                                cx.notify();
                            }
                        })),
                )
                .child(
                    Button::new("set-global-save")
                        .small()
                        .primary()
                        .label(if dirty > 0 {
                            format!("保存全局默认 ({dirty})")
                        } else {
                            "保存全局默认".into()
                        })
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if dirty == 0 {
                                v.save_global_policy_layer_all(w, cx);
                                return;
                            }
                            let owner = cx.weak_entity();
                            w.open_alert_dialog(cx, move |dialog, _, _| {
                                let o_ok = owner.clone();
                                dialog
                                    .title("确认保存全局默认策略")
                                    .description(format!(
                                        "即将写入 {dirty} 项全局默认策略变更，保存后会即时广播到全部已登记工作区。"
                                    ))
                                    .footer(
                                        DialogFooter::new()
                                            .child(
                                                Button::new("global-save-cancel")
                                                    .small()
                                                    .label("取消")
                                                    .on_click(|_, w, cx| w.close_dialog(cx)),
                                            )
                                            .child(
                                                Button::new("global-save-confirm")
                                                    .small()
                                                    .primary()
                                                    .label("确认保存并广播")
                                                    .on_click(move |_, w, cx| {
                                                        w.close_dialog(cx);
                                                        let _ = o_ok.update(cx, |v, cx| {
                                                            v.save_global_policy_layer_all(w, cx);
                                                        });
                                                    }),
                                            ),
                                    )
                            });
                        })),
                );
        }
        let dirty = policy_dirty_count(page);
        let hint = if dirty > 0 {
            format!("当前有 {dirty} 项未保存修改，预览并本人确认后生效。")
        } else {
            "修改先写入本区草稿，预览并本人确认后生效。".into()
        };
        shell::footer_bar(cx)
            .px_4()
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint),
            )
            .child(
                Button::new("set-policy-restore")
                    .small()
                    .ghost()
                    .disabled(dirty == 0)
                    .label("撤销未保存")
                    .on_click(cx.listener(|v, _, w, cx| {
                        if let Some(s) = &mut v.settings
                            && let Some(base) = s.policy_baseline.clone()
                        {
                            s.policy = base;
                            Self::sync_editors_from_models(s, w, cx);
                            Self::sync_mcp_prompt_area(s, w, cx);
                            s.notice = Some(("已恢复为上次磁盘加载的策略草稿。".into(), false));
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new("set-policy-save")
                    .small()
                    .outline()
                    .label("保存草稿")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.save_config_file("policy", false, w, cx);
                    })),
            )
            .child(
                Button::new("set-policy-preview")
                    .small()
                    .primary()
                    .label(if dirty > 0 {
                        format!("保存并生效 ({dirty})")
                    } else {
                        "保存并生效".into()
                    })
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.save_and_confirm_policy_dialog(w, cx);
                    })),
            )
    }
}
