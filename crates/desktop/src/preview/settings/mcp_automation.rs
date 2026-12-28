//! 设置页「MCP 与运维自动化」分区视图。

use super::*;

impl WorkspacePreview {
    /// MCP 工具开关、会话参数、能力权限上限与单仓 Git 动作白名单（全部采用规整 3 列 Checkbox 网格）。
    pub(super) fn settings_mcp(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let layer = policy_layer(&page.policy, &page.scope_repo);
        let cur_tools: Option<BTreeSet<String>> = match layer.and_then(|l| l.get("mcp.tools")) {
            Some(Override::Set(list)) => Some(list.iter().cloned().collect()),
            Some(Override::Clear | Override::Disable) => Some(BTreeSet::new()),
            _ => None,
        };
        let cur_perms: Option<BTreeSet<String>> = match layer.and_then(|l| l.get("permissions")) {
            Some(Override::Set(list)) => Some(list.iter().cloned().collect()),
            Some(Override::Clear | Override::Disable) => Some(BTreeSet::new()),
            _ => None,
        };
        let cur_actions: Option<BTreeSet<String>> = match layer.and_then(|l| l.get("git.actions")) {
            Some(Override::Set(list)) => Some(list.iter().cloned().collect()),
            Some(Override::Clear | Override::Disable) => Some(BTreeSet::new()),
            _ => None,
        };

        let conn_card = card(
            "本机 MCP 连接与会话参数",
            Some("工作区权限只能逐层收窄，不可隐式放宽。"),
            Some(
                h_flex()
                    .gap_1p5()
                    .child(
                        Button::new("copy-mcp-tpl")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("copy").size(px(12.)))
                            .label("复制模板")
                            .on_click(cx.listener(|v, _, _, cx| {
                                let snippet = r#"{"mcpServers":{"gitspace":{"command":"/path/to/gitspace","args":["--mcp-stdio","<SESSION_ID>"],"env":{"GITSPACE_MCP_TOKEN":"<TOKEN>"}}}}"#;
                                cx.write_to_clipboard(ClipboardItem::new_string(snippet.into()));
                                if let Some(s) = &mut v.settings {
                                    s.notice = Some(("已复制 MCP 客户端接入模板，实际令牌请前往 MCP 视图复制。".into(), false));
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new("goto-mcp-view")
                            .xsmall()
                            .outline()
                            .label("前往 MCP")
                            .on_click(cx.listener(|v, _, w, cx| v.open_mcp(w, cx))),
                    )
                    .into_any_element(),
            ),
            cx,
        )
        .child(self.policy_field_row(page, "mcp.audit_days", "审计保留天数", "本机 MCP 调用审计日志留存周期。", false, false, cx))
        .child(self.policy_field_row(page, "mcp.timeout_minutes", "会话超时（分钟）", "范围 5–480 分钟，到期自动失效。", false, false, cx))
        .child(self.policy_field_row(page, "review.snapshot_bytes", "审阅快照上限", "单次审阅快照最大字节数。", false, false, cx))
        .child(self.policy_field_row(page, "mcp.prompt", "工作区 AI 协作提示词", "随策略留痕，不超过 2048 字节。", false, true, cx));

        let tool_checks: Vec<AnyElement> = MCP_TOOLS
            .iter()
            .map(|&(t_key, t_label)| {
                let k = t_key.to_owned();
                let on = cur_tools.as_ref().is_none_or(|s| s.contains(&k));
                Checkbox::new(SharedString::from(format!("mcpt-{t_key}")))
                    .small()
                    .checked(on)
                    .label(t_label)
                    .on_change(cx.listener(move |v, checked: &bool, w, cx| {
                        let want = *checked;
                        v.mutate_policy(w, cx, |pol, scope| {
                            let l = policy_layer_mut(pol, scope);
                            let mut set: BTreeSet<String> = match l.get("mcp.tools") {
                                Some(Override::Set(list)) => list.iter().cloned().collect(),
                                Some(Override::Clear | Override::Disable) => BTreeSet::new(),
                                _ => MCP_TOOLS.iter().map(|(x, _)| (*x).to_owned()).collect(),
                            };
                            set.remove("codegraph");
                            if want {
                                set.insert(k.clone());
                            } else {
                                set.remove(&k);
                            }
                            l.insert("mcp.tools".into(), Override::Set(set.into_iter().collect()));
                        });
                    }))
                    .into_any_element()
            })
            .collect();
        let tools_card = card(
            "允许调用的 MCP 工具",
            Some("仅勾选的工具对外暴露（mcp.tools）。"),
            Some(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("mcpt-all")
                            .xsmall()
                            .ghost()
                            .label("全选")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope).insert(
                                        "mcp.tools".into(),
                                        Override::Set(
                                            MCP_TOOLS
                                                .iter()
                                                .map(|(x, _)| (*x).to_owned())
                                                .collect(),
                                        ),
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("mcpt-none")
                            .xsmall()
                            .ghost()
                            .label("全禁")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope)
                                        .insert("mcp.tools".into(), Override::Clear);
                                });
                            })),
                    )
                    .child(
                        Button::new("mcpt-reset")
                            .xsmall()
                            .ghost()
                            .label("继承")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope).remove("mcp.tools");
                                });
                            })),
                    )
                    .into_any_element(),
            ),
            cx,
        )
        .child(checkbox_grid(tool_checks, 3));

        let mut perms_card = card(
            "能力权限上限",
            Some("控制本层及下级允许执行的操作域（permissions）。"),
            Some(
                Button::new("reset-perms")
                    .xsmall()
                    .ghost()
                    .label("恢复继承")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.mutate_policy(w, cx, |pol, scope| {
                            policy_layer_mut(pol, scope).remove("permissions");
                        });
                    }))
                    .into_any_element(),
            ),
            cx,
        );
        for (gi, (group_name, ops)) in PERMISSION_GROUPS.iter().enumerate() {
            let checks: Vec<AnyElement> = ops
                .iter()
                .map(|&(op, label)| {
                    let k = op.key().to_owned();
                    let on = cur_perms.as_ref().is_none_or(|s| s.contains(&k));
                    Checkbox::new(SharedString::from(format!("perm-{k}")))
                        .small()
                        .checked(on)
                        .label(label)
                        .on_change(cx.listener(move |v, checked: &bool, w, cx| {
                            let want = *checked;
                            v.mutate_policy(w, cx, |pol, scope| {
                                let l = policy_layer_mut(pol, scope);
                                let mut set: BTreeSet<String> = match l.get("permissions") {
                                    Some(Override::Set(list)) => list.iter().cloned().collect(),
                                    Some(Override::Clear | Override::Disable) => BTreeSet::new(),
                                    _ => PERMISSION_GROUPS
                                        .iter()
                                        .flat_map(|(_, items)| {
                                            items.iter().map(|(o, _)| o.key().to_owned())
                                        })
                                        .collect(),
                                };
                                if want {
                                    set.insert(k.clone());
                                } else {
                                    set.remove(&k);
                                }
                                l.insert(
                                    "permissions".into(),
                                    Override::Set(set.into_iter().collect()),
                                );
                            });
                        }))
                        .into_any_element()
                })
                .collect();
            perms_card = perms_card.child(
                v_flex()
                    .when(gi > 0, |e| {
                        e.border_t_1().border_color(cx.theme().border.opacity(0.5))
                    })
                    .child(
                        div()
                            .px_4()
                            .pt_2p5()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child(*group_name),
                    )
                    .child(checkbox_grid(checks, 3)),
            );
        }

        let mut git_card = card(
            "单仓 Git 动作白名单",
            Some("逐项控制主检出可发起的受控 Git 动作（git.actions）。"),
            Some(
                Button::new("reset-git-actions")
                    .xsmall()
                    .ghost()
                    .label("恢复继承")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.mutate_policy(w, cx, |pol, scope| {
                            policy_layer_mut(pol, scope).remove("git.actions");
                        });
                    }))
                    .into_any_element(),
            ),
            cx,
        );
        for (gi, (group_name, actions)) in GIT_ACTION_GROUPS.iter().enumerate() {
            let checks: Vec<AnyElement> = actions
                .iter()
                .map(|&action| {
                    let k = action.key().to_owned();
                    let on = cur_actions.as_ref().is_none_or(|s| s.contains(&k));
                    Checkbox::new(SharedString::from(format!("gact-{k}")))
                        .small()
                        .checked(on)
                        .label(action.label())
                        .on_change(cx.listener(move |v, checked: &bool, w, cx| {
                            let want = *checked;
                            v.mutate_policy(w, cx, |pol, scope| {
                                let l = policy_layer_mut(pol, scope);
                                let mut set: BTreeSet<String> = match l.get("git.actions") {
                                    Some(Override::Set(list)) => list.iter().cloned().collect(),
                                    Some(Override::Clear | Override::Disable) => BTreeSet::new(),
                                    _ => {
                                        GitAction::ALL.iter().map(|a| a.key().to_owned()).collect()
                                    }
                                };
                                if want {
                                    set.insert(k.clone());
                                } else {
                                    set.remove(&k);
                                }
                                l.insert(
                                    "git.actions".into(),
                                    Override::Set(set.into_iter().collect()),
                                );
                            });
                        }))
                        .into_any_element()
                })
                .collect();
            git_card = git_card.child(
                v_flex()
                    .when(gi > 0, |e| {
                        e.border_t_1().border_color(cx.theme().border.opacity(0.5))
                    })
                    .child(
                        div()
                            .px_4()
                            .pt_2p5()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child(*group_name),
                    )
                    .child(checkbox_grid(checks, 3)),
            );
        }

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-mcp-scroll",
                vec![
                    self.scope_bar(page, cx).into_any_element(),
                    conn_card.into_any_element(),
                    tools_card.into_any_element(),
                    perms_card.into_any_element(),
                    git_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(cx))
    }

    /// 运维任务、本地服务/终端与 CI/CD 流水线适配器配置。
    pub(super) fn settings_automation(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        use gitspace_domain::jobs::CommandPolicy;
        let (eff_cmd_pol, eff_cmd_src) = &page.effective_ops_command_policy;
        let (eff_req_act, eff_act_src) = &page.effective_ops_require_activation;
        let global_ready =
            page.loaded && page.global_policy_error.is_none() && page.global_policy_fp.is_some();
        let is_corrupt = page.global_policy_error.is_some();
        let global_cmd_ov = page.global_policy.get("ops.command_policy");
        let global_cmd_pol = match global_cmd_ov {
            Some(Override::Set(l)) => l
                .first()
                .and_then(|s| CommandPolicy::parse(s))
                .unwrap_or_default(),
            _ => CommandPolicy::Strict,
        };
        let global_cmd_idx = match global_cmd_ov {
            Some(Override::Set(l)) => match l.first().map(String::as_str) {
                Some("dev") => Some(1),
                Some("unrestricted") => Some(2),
                _ => Some(0),
            },
            _ => Some(0),
        };
        let global_act_ov = page.global_policy.get("ops.require_command_activation");
        let global_act_idx = match global_act_ov {
            Some(Override::Set(l)) if l.first().map(String::as_str) == Some("false") => Some(1),
            _ => Some(0),
        };
        let layer = policy_layer(&page.policy, &page.scope_repo);
        let scope_cmd_idx = match layer.and_then(|l| l.get("ops.command_policy")) {
            None | Some(Override::Inherit) => Some(0),
            Some(Override::Set(l)) => match l.first().map(String::as_str) {
                Some("strict") => Some(1),
                Some("dev") => Some(2),
                Some("unrestricted") => Some(3),
                _ => None,
            },
            _ => None,
        };
        let ws_act_idx = match page.policy.workspace.get("ops.require_command_activation") {
            None | Some(Override::Inherit) => Some(0),
            Some(Override::Set(l)) => match l.first().map(String::as_str) {
                Some("true") => Some(1),
                Some("false") => Some(2),
                _ => None,
            },
            _ => None,
        };
        let global_extra_execs: Vec<String> =
            match page.global_policy.get("ops.allowed_executables") {
                Some(Override::Set(list)) => list.clone(),
                _ => Vec::new(),
            };
        let scope_has_exec_override = layer
            .and_then(|l| l.get("ops.allowed_executables"))
            .is_some();
        let extra_execs: Vec<String> = match layer.and_then(|l| l.get("ops.allowed_executables")) {
            Some(Override::Set(list)) => list.clone(),
            _ => Vec::new(),
        };
        let eff_cmd_pol_val = *eff_cmd_pol;
        let owner_g_cmd = cx.weak_entity();
        let owner_s_cmd = cx.weak_entity();
        let owner_g_act = cx.weak_entity();
        let owner_w_act = cx.weak_entity();
        let mut global_exec_chips = h_flex().gap_1p5().flex_wrap();
        if global_extra_execs.is_empty() {
            global_exec_chips = global_exec_chips.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("全局暂未添加额外可执行文件。"),
            );
        } else {
            for (i, exec_name) in global_extra_execs.iter().enumerate() {
                let rm = exec_name.clone();
                let mut chip = Button::new(("rm-ops-global-exec", i))
                    .xsmall()
                    .outline()
                    .rounded(px(6.))
                    .label(exec_name.clone())
                    .icon(shell::icon("x").size(px(11.)));
                if !global_ready {
                    chip = chip.disabled(true);
                } else {
                    chip = chip.on_click(cx.listener(move |v, _, w, cx| {
                        let Some(s) = &v.settings else {
                            return;
                        };
                        let mut list = match s.global_policy.get("ops.allowed_executables") {
                            Some(Override::Set(vs)) => vs.clone(),
                            _ => Vec::new(),
                        };
                        list.retain(|x| x != &rm);
                        let next = if list.is_empty() {
                            None
                        } else {
                            Some(Override::Set(list))
                        };
                        v.save_global_policy_field(
                            "ops.allowed_executables",
                            next,
                            "全局允许可执行文件已更新",
                            w,
                            cx,
                        );
                    }));
                }
                global_exec_chips = global_exec_chips.child(chip);
            }
        }
        let mut exec_chips = h_flex().gap_1p5().flex_wrap();
        if extra_execs.is_empty() {
            exec_chips = exec_chips.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("当前作用域暂未添加额外可执行文件。"),
            );
        } else {
            for (i, exec_name) in extra_execs.iter().enumerate() {
                let rm = exec_name.clone();
                exec_chips = exec_chips.child(
                    Button::new(("rm-ops-exec", i))
                        .xsmall()
                        .outline()
                        .rounded(px(6.))
                        .label(exec_name.clone())
                        .icon(shell::icon("x").size(px(11.)))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let rm = rm.clone();
                            v.mutate_policy(w, cx, |pol, scope| {
                                let l = policy_layer_mut(pol, scope);
                                let mut list = match l.get("ops.allowed_executables") {
                                    Some(Override::Set(vs)) => vs.clone(),
                                    _ => Vec::new(),
                                };
                                list.retain(|x| x != &rm);
                                if list.is_empty() {
                                    l.remove("ops.allowed_executables");
                                } else {
                                    l.insert("ops.allowed_executables".into(), Override::Set(list));
                                }
                            });
                        })),
                );
            }
        }
        let policy_card = card(
            "运维命令执行策略与自动化",
            Some("按需放宽命令校验严格度与 MCP 新增命令免激活开关，减少自动化验证时反复切回桌面确认。"),
            None,
            cx,
        )
        .child(card_row(
            "当前工作区生效状态",
            "MCP 与运维命令执行器实时共用此已生效策略（绝不直接信任未激活草稿中的提权修改）。",
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .items_center()
                .child(shell::badge(
                    format!("校验：{}（来源：{eff_cmd_src}）", eff_cmd_pol.label()),
                    match eff_cmd_pol {
                        CommandPolicy::Strict => shell::Tone::Neutral,
                        CommandPolicy::Dev => shell::Tone::Warning,
                        CommandPolicy::Unrestricted => shell::Tone::Danger,
                    },
                    cx,
                ))
                .child(shell::badge(
                    format!(
                        "MCP 命令：{}（来源：{eff_act_src}）",
                        if *eff_req_act {
                            "须桌面激活"
                        } else {
                            "即刻可执行"
                        }
                    ),
                    if *eff_req_act {
                        shell::Tone::Neutral
                    } else {
                        shell::Tone::Warning
                    },
                    cx,
                )),
            false,
            cx,
        ))
        .child(card_row(
            "全局默认 · 命令校验严格度",
            "立即写入全局策略文件，对所有未覆盖的工作区实时生效。",
            h_flex()
                .gap_1()
                .items_center()
                .child(if global_ready {
                    shell::segmented_bar_opt(
                        "ops-global-cmd-pol-seg",
                        &["严格白名单", "开发脚本放行", "自由模式"],
                        global_cmd_idx,
                        move |ix, w, cx| {
                            let val = match ix {
                                1 => "dev",
                                2 => "unrestricted",
                                _ => "strict",
                            };
                            let _ = owner_g_cmd.update(cx, |v, cx| {
                                v.save_global_policy_field(
                                    "ops.command_policy",
                                    Some(Override::Set(vec![val.into()])),
                                    "全局命令校验策略已更新",
                                    w,
                                    cx,
                                );
                            });
                        },
                    )
                    .into_any_element()
                } else {
                    shell::badge(
                        if is_corrupt {
                            "全局策略异常（已保护）"
                        } else {
                            "加载全局策略中…"
                        },
                        if is_corrupt {
                            shell::Tone::Danger
                        } else {
                            shell::Tone::Neutral
                        },
                        cx,
                    )
                    .into_any_element()
                })
                .when(page.loaded && global_cmd_ov.is_some(), |b| {
                    b.child(
                        Button::new("ops-global-cmd-pol-reset")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("rotate-ccw").size(px(12.)))
                            .tooltip("移除全局覆盖，恢复默认（严格白名单）")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.save_global_policy_field(
                                    "ops.command_policy",
                                    None,
                                    "全局命令校验策略已恢复默认",
                                    w,
                                    cx,
                                );
                            })),
                    )
                }),
            false,
            cx,
        ))
        .child(card_row(
            "当前作用域覆盖 · 命令校验严格度",
            "写入当前工作区或单仓策略草稿（ops.command_policy），需「预览草稿 → 核对启用」后生效。",
            shell::segmented_bar_opt(
                "ops-scope-cmd-pol-seg",
                &["继承", "严格", "开发放行", "自由"],
                scope_cmd_idx,
                move |ix, w, cx| {
                    let _ = owner_s_cmd.update(cx, |v, cx| {
                        v.mutate_policy(w, cx, |pol, scope| {
                            let l = policy_layer_mut(pol, scope);
                            match ix {
                                0 => {
                                    l.remove("ops.command_policy");
                                }
                                1 => {
                                    l.insert(
                                        "ops.command_policy".into(),
                                        Override::Set(vec!["strict".into()]),
                                    );
                                }
                                2 => {
                                    l.insert(
                                        "ops.command_policy".into(),
                                        Override::Set(vec!["dev".into()]),
                                    );
                                }
                                _ => {
                                    l.insert(
                                        "ops.command_policy".into(),
                                        Override::Set(vec!["unrestricted".into()]),
                                    );
                                }
                            }
                        });
                    });
                },
            ),
            false,
            cx,
        ))
        .child(card_row(
            "全局默认 · MCP 新增命令免激活",
            "开启「即刻可执行」后，AI 通过 ops_command_upsert 登记的验证命令无需人工切回桌面激活即可直接运行。",
            h_flex()
                .gap_1()
                .items_center()
                .child(if global_ready {
                    shell::segmented_bar_opt(
                        "ops-global-act-seg",
                        &["须桌面激活（默认）", "即刻可执行"],
                        global_act_idx,
                        move |ix, w, cx| {
                            let req = ix == 0;
                            let _ = owner_g_act.update(cx, |v, cx| {
                                v.save_global_policy_field(
                                    "ops.require_command_activation",
                                    Some(Override::Set(vec![
                                        if req { "true" } else { "false" }.into(),
                                    ])),
                                    "全局 MCP 命令激活策略已更新",
                                    w,
                                    cx,
                                );
                            });
                        },
                    )
                    .into_any_element()
                } else {
                    shell::badge(
                        if is_corrupt {
                            "全局策略异常（已保护）"
                        } else {
                            "加载全局策略中…"
                        },
                        if is_corrupt {
                            shell::Tone::Danger
                        } else {
                            shell::Tone::Neutral
                        },
                        cx,
                    )
                    .into_any_element()
                })
                .when(page.loaded && global_act_ov.is_some(), |b| {
                    b.child(
                        Button::new("ops-global-act-reset")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("rotate-ccw").size(px(12.)))
                            .tooltip("移除全局覆盖，恢复默认（须桌面激活）")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.save_global_policy_field(
                                    "ops.require_command_activation",
                                    None,
                                    "全局 MCP 命令激活策略已恢复默认",
                                    w,
                                    cx,
                                );
                            })),
                    )
                }),
            false,
            cx,
        ))
        .child(card_row(
            "工作区覆盖 · MCP 新增命令免激活",
            if page.scope_repo.is_some() {
                "仅支持在「工作区」作用域覆盖（ops.require_command_activation）。"
            } else {
                "写入工作区策略草稿，确认启用后仅覆盖本工作区。"
            },
            shell::segmented_bar_opt(
                "ops-ws-act-seg",
                &["继承", "须桌面激活", "即刻可执行"],
                ws_act_idx,
                move |ix, w, cx| {
                    let _ = owner_w_act.update(cx, |v, cx| {
                        if v.settings
                            .as_ref()
                            .is_some_and(|s| s.scope_repo.is_some())
                        {
                            if let Some(s) = &mut v.settings {
                                s.notice = Some((
                                    "ops.require_command_activation 仅支持工作区或全局作用域，请先切回「工作区」。".into(),
                                    true,
                                ));
                                cx.notify();
                            }
                            return;
                        }
                        v.mutate_policy(w, cx, |pol, _| match ix {
                            0 => {
                                pol.workspace.remove("ops.require_command_activation");
                            }
                            1 => {
                                pol.workspace.insert(
                                    "ops.require_command_activation".into(),
                                    Override::Set(vec!["true".into()]),
                                );
                            }
                            _ => {
                                pol.workspace.insert(
                                    "ops.require_command_activation".into(),
                                    Override::Set(vec!["false".into()]),
                                );
                            }
                        });
                    });
                },
            ),
            false,
            cx,
        ))
        .child(
            v_flex()
                .border_t_1()
                .border_color(cx.theme().border.opacity(0.6))
                .child(
                    v_flex()
                        .px_4()
                        .pt_3()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child("全局默认 · 额外允许的可执行文件（ops.allowed_executables）"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .whitespace_normal()
                                .child("立即写入全局策略，对所有未单独覆盖的工作区生效（内置默认已包含 cargo/mvn/gradle/java/javac/npm/pnpm/go 等标准工具；切为「开发脚本放行」额外放行 node/python/sh/rtk/docker 等）。"),
                        ),
                )
                .child(div().px_4().pt_2p5().child(global_exec_chips))
                .child(
                    h_flex()
                        .px_4()
                        .py_3()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.ops_global_allow_exec).small()),
                        )
                        .child(
                            Button::new("add-ops-global-exec")
                                .small()
                                .outline()
                                .label("添加到全局")
                                .disabled(!global_ready)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let raw = {
                                        let Some(s) = &v.settings else {
                                            return;
                                        };
                                        s.inputs.ops_global_allow_exec.read(cx).value().to_string()
                                    };
                                    let tokens: Vec<String> = raw
                                        .split(|c: char| {
                                            c == ',' || c == '，' || c.is_whitespace()
                                        })
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_owned)
                                        .collect();
                                    if tokens.is_empty() {
                                        return;
                                    }
                                    for tok in &tokens {
                                        if !gitspace_domain::jobs::is_safe_executable_name_for_policy(
                                            tok,
                                            global_cmd_pol,
                                        ) {
                                            if let Some(s) = &mut v.settings {
                                                s.notice = Some((
                                                    format!(
                                                        "「{tok}」在当前全局校验模式（{}）下不允许加入白名单，请核对名称或先切换全局校验严格度。",
                                                        global_cmd_pol.label()
                                                    ),
                                                    true,
                                                ));
                                                cx.notify();
                                            }
                                            return;
                                        }
                                    }
                                    let next_list = {
                                        let Some(s) = &v.settings else {
                                            return;
                                        };
                                        s.inputs
                                            .ops_global_allow_exec
                                            .update(cx, |i, cx| i.set_value("", w, cx));
                                        let mut list =
                                            match s.global_policy.get("ops.allowed_executables") {
                                                Some(Override::Set(vs)) => vs.clone(),
                                                _ => Vec::new(),
                                            };
                                        for tok in tokens {
                                            if !list.contains(&tok) {
                                                list.push(tok);
                                            }
                                        }
                                        list
                                    };
                                    v.save_global_policy_field(
                                        "ops.allowed_executables",
                                        Some(Override::Set(next_list)),
                                        "全局允许可执行文件已更新",
                                        w,
                                        cx,
                                    );
                                })),
                        ),
                ),
        )
        .child(
            v_flex()
                .border_t_1()
                .border_color(cx.theme().border.opacity(0.6))
                .child(
                    h_flex()
                        .px_4()
                        .pt_3()
                        .gap_2()
                        .items_start()
                        .justify_between()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().foreground)
                                        .child("当前作用域覆盖 · 额外允许的可执行文件（ops.allowed_executables）"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .whitespace_normal()
                                        .child("写入当前工作区或单仓策略草稿（需预览草稿并核对启用）；留空则自动继承全局列表。"),
                                ),
                        )
                        .when(scope_has_exec_override, |row| {
                            row.child(
                                Button::new("reset-ops-scope-exec")
                                    .xsmall()
                                    .ghost()
                                    .label("恢复继承")
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.mutate_policy(w, cx, |pol, scope| {
                                            policy_layer_mut(pol, scope)
                                                .remove("ops.allowed_executables");
                                        });
                                    })),
                            )
                        }),
                )
                .child(div().px_4().pt_2p5().child(exec_chips))
                .child(
                    h_flex()
                        .px_4()
                        .py_3()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.ops_allow_exec).small()),
                        )
                        .child(
                            Button::new("add-ops-exec")
                                .small()
                                .outline()
                                .label("添加可执行文件")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let raw = {
                                        let Some(s) = &v.settings else {
                                            return;
                                        };
                                        s.inputs.ops_allow_exec.read(cx).value().to_string()
                                    };
                                    let tokens: Vec<String> = raw
                                        .split(|c: char| {
                                            c == ',' || c == '，' || c.is_whitespace()
                                        })
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_owned)
                                        .collect();
                                    if tokens.is_empty() {
                                        if let Some(s) = &mut v.settings {
                                            s.notice = Some((
                                                "请先输入至少一个可执行文件名（支持逗号或空格分隔）。"
                                                    .into(),
                                                true,
                                            ));
                                            cx.notify();
                                        }
                                        return;
                                    }
                                    for tok in &tokens {
                                        if !gitspace_domain::jobs::is_safe_executable_name_for_policy(
                                            tok,
                                            eff_cmd_pol_val,
                                        ) {
                                            if let Some(s) = &mut v.settings {
                                                s.notice = Some((
                                                    format!(
                                                        "「{tok}」在当前生效校验模式（{}）下不允许加入白名单，请核对名称或先切换校验严格度。",
                                                        eff_cmd_pol_val.label()
                                                    ),
                                                    true,
                                                ));
                                                cx.notify();
                                            }
                                            return;
                                        }
                                    }
                                    if let Some(s) = &v.settings {
                                        s.inputs
                                            .ops_allow_exec
                                            .update(cx, |i, cx| i.set_value("", w, cx));
                                    }
                                    v.mutate_policy(w, cx, |pol, scope| {
                                        let l = policy_layer_mut(pol, scope);
                                        let mut list = match l.get("ops.allowed_executables") {
                                            Some(Override::Set(vs)) => vs.clone(),
                                            _ => Vec::new(),
                                        };
                                        for tok in &tokens {
                                            if !list.contains(tok) {
                                                list.push(tok.clone());
                                            }
                                        }
                                        l.insert(
                                            "ops.allowed_executables".into(),
                                            Override::Set(list),
                                        );
                                    });
                                })),
                        ),
                ),
        );

        let mut jobs = vec![];
        let mut services = vec![];
        let mut pipelines = vec![];
        if let Some(l) = layer {
            for (k, v) in l {
                let text = match v {
                    Override::Set(list) => list.join(" "),
                    Override::Disable => "已禁用".into(),
                    Override::Clear => "已清空".into(),
                    Override::Use(u) => format!("实现:{u}"),
                    Override::Inherit => "继承".into(),
                };
                if k.starts_with("job.") {
                    jobs.push((k.clone(), text));
                } else if k.starts_with("service.") || k.starts_with("terminal.") {
                    services.push((k.clone(), text));
                } else if k.starts_with("pipeline.") {
                    pipelines.push((k.clone(), text));
                }
            }
        }
        let build_list_card = |title: &'static str,
                               desc: &'static str,
                               items: Vec<(String, String)>,
                               empty: &'static str,
                               tag: &'static str,
                               extra: Option<AnyElement>| {
            let mut c = card(title, Some(desc), extra, cx);
            if items.is_empty() {
                c = c.child(
                    div()
                        .px_4()
                        .py_3()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(empty),
                );
            } else {
                let len = items.len();
                for (i, (k, val)) in items.into_iter().enumerate() {
                    let rm_key = k.clone();
                    c = c.child(card_row(
                        k,
                        val,
                        Button::new(SharedString::from(format!("rm-{tag}-{i}")))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(13.)))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let k = rm_key.clone();
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope).remove(&k);
                                });
                            })),
                        i + 1 == len,
                        cx,
                    ));
                }
            }
            c
        };

        let jobs_card = build_list_card(
            "构建与检查任务（job.*）",
            "格式：<compile|check|test|package> <程序> <参数…>",
            jobs,
            "暂无任务配置，可从下方一键填入技术栈模板。",
            "job",
            Some(
                Button::new("goto-ops-view")
                    .xsmall()
                    .outline()
                    .label("前往运维")
                    .on_click(cx.listener(|v, _, w, cx| v.open_ops(w, cx)))
                    .into_any_element(),
            ),
        );
        let svc_card = build_list_card(
            "本地服务与终端（service.* / terminal.*）",
            "格式：<程序> <参数…>",
            services,
            "暂无本地服务或终端配置。",
            "svc",
            None,
        );
        let pipe_card = build_list_card(
            "CI/CD 远端流水线（pipeline.*）",
            "格式：<外置CLI> <项目名> <流水线名> <read|trigger>",
            pipelines,
            "暂无流水线适配器，可从下方一键填入模板。",
            "pipe",
            None,
        );

        let tpl_card = card("快速模板与新增", None, None, cx)
            .child(card_row(
                "构建任务模板",
                "按技术栈一键添加 compile / check / test 条目。",
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        Button::new("tpl-rust")
                            .xsmall()
                            .outline()
                            .label("Rust")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    let l = policy_layer_mut(pol, scope);
                                    l.insert(
                                        "job.build".into(),
                                        Override::Set(
                                            ["compile", "cargo", "check"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                    l.insert(
                                        "job.test".into(),
                                        Override::Set(
                                            ["test", "cargo", "test"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("tpl-mvn")
                            .xsmall()
                            .outline()
                            .label("Maven")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    let l = policy_layer_mut(pol, scope);
                                    l.insert(
                                        "job.compile".into(),
                                        Override::Set(
                                            ["compile", "mvn", "-DskipTests", "compile"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                    l.insert(
                                        "job.test".into(),
                                        Override::Set(
                                            ["test", "mvn", "test"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("tpl-pnpm")
                            .xsmall()
                            .outline()
                            .label("pnpm")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    let l = policy_layer_mut(pol, scope);
                                    l.insert(
                                        "job.build".into(),
                                        Override::Set(
                                            ["compile", "pnpm", "build"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                    l.insert(
                                        "job.lint".into(),
                                        Override::Set(
                                            ["check", "pnpm", "lint"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("tpl-go")
                            .xsmall()
                            .outline()
                            .label("Go")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    let l = policy_layer_mut(pol, scope);
                                    l.insert(
                                        "job.build".into(),
                                        Override::Set(
                                            ["compile", "go", "build", "./..."]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                    l.insert(
                                        "job.test".into(),
                                        Override::Set(
                                            ["test", "go", "test", "./..."]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                });
                            })),
                    ),
                false,
                cx,
            ))
            .child(card_row(
                "CI/CD 适配器模板",
                "生成外部 CLI 占位条目，保存后替换为真实命令。",
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        Button::new("ci-gh")
                            .xsmall()
                            .outline()
                            .label("GitHub")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope).insert(
                                        "pipeline.github".into(),
                                        Override::Set(
                                            ["gh-gitspace-adapter", "owner/repo", "ci.yml", "read"]
                                                .into_iter()
                                                .map(str::to_owned)
                                                .collect(),
                                        ),
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("ci-gl")
                            .xsmall()
                            .outline()
                            .label("GitLab")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope).insert(
                                        "pipeline.gitlab".into(),
                                        Override::Set(
                                            [
                                                "gl-gitspace-adapter",
                                                "group/project",
                                                "main",
                                                "read",
                                            ]
                                            .into_iter()
                                            .map(str::to_owned)
                                            .collect(),
                                        ),
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("ci-yx")
                            .xsmall()
                            .outline()
                            .label("阿里云效")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |pol, scope| {
                                    policy_layer_mut(pol, scope).insert(
                                        "pipeline.yunxiao".into(),
                                        Override::Set(
                                            [
                                                "yx-gitspace-adapter",
                                                "project-id",
                                                "pipeline-id",
                                                "read",
                                            ]
                                            .into_iter()
                                            .map(str::to_owned)
                                            .collect(),
                                        ),
                                    );
                                });
                            })),
                    ),
                false,
                cx,
            ))
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div()
                            .w(px(140.))
                            .child(Input::new(&page.inputs.auto_id).small()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .child(Input::new(&page.inputs.auto_args).small()),
                    )
                    .child(
                        Button::new("add-auto-job")
                            .small()
                            .outline()
                            .label("+ 任务")
                            .on_click(
                                cx.listener(|v, _, w, cx| v.add_automation_item("job.", w, cx)),
                            ),
                    )
                    .child(
                        Button::new("add-auto-svc")
                            .small()
                            .outline()
                            .label("+ 服务")
                            .on_click(
                                cx.listener(|v, _, w, cx| v.add_automation_item("service.", w, cx)),
                            ),
                    )
                    .child(
                        Button::new("add-auto-pipe")
                            .small()
                            .outline()
                            .label("+ 流水线")
                            .on_click(
                                cx.listener(|v, _, w, cx| {
                                    v.add_automation_item("pipeline.", w, cx)
                                }),
                            ),
                    ),
            );

        let unified_cicd_card = {
            let (
                pipe_count,
                job_count,
                env_count,
                build_jobs,
                upload_jobs,
                node_mb,
                jvm_mb,
                allow_push,
            ) = self
                .ops
                .as_ref()
                .map(|o| {
                    let v2 = &o.cicd.config_v2;
                    let jobs = v2.active_pipeline().map(|p| p.jobs.len()).unwrap_or(0);
                    (
                        v2.pipelines.len(),
                        jobs,
                        v2.environments.len(),
                        v2.runner.build_jobs.clamp(1, 8),
                        v2.runner.upload_jobs.clamp(1, 6),
                        v2.runner.node_heap_mb,
                        v2.runner.jvm_heap_mb,
                        v2.runner.allow_ci_git_push,
                    )
                })
                .unwrap_or((0, 0, 0, 1, 2, 4096, 2048, false));
            card(
                "本地 CI/CD 流水线与配置",
                Some("所有 DAG 编排、环境与多协议连接、执行器参数、推送权限、工具链与脚本均已统一收敛至 CI/CD 配置中心。"),
                Some(
                    Button::new("set-open-cicd-studio")
                        .xsmall()
                        .primary()
                        .icon(shell::icon("rocket").size(px(12.)))
                        .label("打开编排画布")
                        .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx)))
                        .into_any_element(),
                ),
                cx,
            )
            .child(card_row(
                "当前流水线快照",
                if self.ops.is_some() {
                    format!(
                        "流水线 {pipe_count} 条（当前 {job_count} 节点）· 环境 {env_count} 个 · 并发 {build_jobs}/{upload_jobs} · Node {}G / JVM {}G",
                        node_mb / 1024,
                        jvm_mb / 1024
                    )
                } else {
                    "进入一次「运维 → CI/CD」后即可查看完整实时快照。".into()
                },
                shell::badge(
                    if allow_push {
                        "CI 推送已授权"
                    } else {
                        "CI 推送受保护"
                    },
                    if allow_push {
                        shell::Tone::Warning
                    } else {
                        shell::Tone::Success
                    },
                    cx,
                ),
                false,
                cx,
            ))
            .child(card_row(
                "统一配置入口",
                "直达对应配置分区，避免在设置页与多个弹窗间重复维护。",
                h_flex()
                    .gap_1p5()
                    .flex_wrap()
                    .child(
                        Button::new("set-goto-cicd-env")
                            .xsmall()
                            .outline()
                            .label("环境与连接 →")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.open_ops_cicd_config(
                                    crate::preview::ops::cicd::CicdConfigSection::Environments,
                                    w,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("set-goto-cicd-runner")
                            .xsmall()
                            .outline()
                            .label("执行器与安全 →")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.open_ops_cicd_config(
                                    crate::preview::ops::cicd::CicdConfigSection::Runner,
                                    w,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("set-goto-cicd-tc")
                            .xsmall()
                            .outline()
                            .label("工具链与脚本 →")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.open_ops_cicd_config(
                                    crate::preview::ops::cicd::CicdConfigSection::Toolchain,
                                    w,
                                    cx,
                                );
                            })),
                    ),
                true,
                cx,
            ))
        };

        let stack_filter_card = card(
            "仓库命令技术栈过滤与快捷任务",
            Some("工作区级命令（如 pnpm / mvn / cargo / go）会按仓库实际探测到的清单文件自动过滤，避免后端仓显示前端命令。"),
            None,
            cx,
        )
        .child(card_row(
            "自动过滤规则",
            "按 pom.xml / package.json / Cargo.toml / go.mod 匹配；单仓显式覆写始终保留。",
            Button::new("set-open-repo-ops")
                .xsmall()
                .outline()
                .label("前往仓库命令")
                .on_click(cx.listener(|v, _, w, cx| v.open_ops(w, cx))),
            true,
            cx,
        ));

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-auto-scroll",
                vec![
                    self.scope_bar(page, cx).into_any_element(),
                    policy_card.into_any_element(),
                    jobs_card.into_any_element(),
                    svc_card.into_any_element(),
                    pipe_card.into_any_element(),
                    tpl_card.into_any_element(),
                    unified_cicd_card.into_any_element(),
                    stack_filter_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(cx))
    }

    /// 添加 `job.*` / `service.*` / `pipeline.*` 结构化条目并同步到 JSON 草稿。
    fn add_automation_item(
        &mut self,
        prefix: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &self.settings else { return };
        let id = page.inputs.auto_id.read(cx).value().trim().to_owned();
        let args: Vec<String> = page
            .inputs
            .auto_args
            .read(cx)
            .value()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if id.is_empty() || args.is_empty() {
            if let Some(s) = &mut self.settings {
                s.notice = Some(("请填写条目标识与至少一个命令参数。".into(), true));
                cx.notify();
            }
            return;
        }
        let key = format!("{prefix}{id}");
        self.mutate_policy(w, cx, |pol, scope| {
            policy_layer_mut(pol, scope).insert(key, Override::Set(args));
        });
        if let Some(s) = &mut self.settings {
            s.inputs.auto_id.update(cx, |i, cx| i.set_value("", w, cx));
            s.inputs
                .auto_args
                .update(cx, |i, cx| i.set_value("", w, cx));
        }
    }
}
