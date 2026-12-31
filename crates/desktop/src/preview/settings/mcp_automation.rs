//! 设置页「MCP 与运维自动化」分区视图。

use super::*;

/// 计算某集合策略键（`mcp.tools` / `permissions` / `git.actions`）在父层已生效的允许全集（逐层收窄）。
fn parent_allowed_set(
    global: &Layer,
    policy: &Policy,
    scope: &PolicyScope,
    key: &str,
    universe: &[String],
) -> BTreeSet<String> {
    let mut allowed: BTreeSet<String> = universe.iter().cloned().collect();
    let intersect_layer = |allowed: &mut BTreeSet<String>, layer: &Layer| match layer.get(key) {
        Some(Override::Set(list)) => {
            let sub: BTreeSet<String> = list.iter().cloned().collect();
            allowed.retain(|k| sub.contains(k));
        }
        Some(Override::Clear | Override::Disable) => allowed.clear(),
        _ => {}
    };
    if matches!(scope, PolicyScope::Workspace | PolicyScope::Repo(_)) {
        intersect_layer(&mut allowed, global);
        intersect_layer(&mut allowed, &policy.preset);
    }
    if matches!(scope, PolicyScope::Repo(_)) {
        intersect_layer(&mut allowed, &policy.workspace);
    }
    allowed
}

/// 在父层允许集合内执行复选框切换，避免单仓覆写误写成 `ALL - {clicked}` 导致放宽冲突。
fn narrowed_toggle_set(
    parent_allowed: &BTreeSet<String>,
    current: Option<&Override>,
    clicked_key: &str,
    want: bool,
) -> BTreeSet<String> {
    let mut set: BTreeSet<String> = match current {
        Some(Override::Set(list)) => list
            .iter()
            .filter(|k| parent_allowed.contains(*k))
            .cloned()
            .collect(),
        Some(Override::Clear | Override::Disable) => BTreeSet::new(),
        _ => parent_allowed.clone(),
    };
    set.remove("codegraph");
    if want {
        if parent_allowed.contains(clicked_key) {
            set.insert(clicked_key.to_owned());
        }
    } else {
        set.remove(clicked_key);
    }
    set
}

impl WorkspacePreview {
    /// MCP 工具开关、会话参数、能力权限上限与单仓 Git 动作白名单（严格逐层收窄）。
    pub(super) fn settings_mcp(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let layer = policy_layer_from(&page.global_policy, &page.policy, &page.scope);
        let tools_universe: Vec<String> = MCP_TOOLS.iter().map(|(k, _)| (*k).to_owned()).collect();
        let perms_universe: Vec<String> = PERMISSION_GROUPS
            .iter()
            .flat_map(|(_, items)| items.iter().map(|(o, _)| o.key().to_owned()))
            .collect();
        let actions_universe: Vec<String> =
            GitAction::ALL.iter().map(|a| a.key().to_owned()).collect();

        let parent_tools = parent_allowed_set(
            &page.global_policy,
            &page.policy,
            &page.scope,
            "mcp.tools",
            &tools_universe,
        );
        let parent_perms = parent_allowed_set(
            &page.global_policy,
            &page.policy,
            &page.scope,
            "permissions",
            &perms_universe,
        );
        let parent_actions = parent_allowed_set(
            &page.global_policy,
            &page.policy,
            &page.scope,
            "git.actions",
            &actions_universe,
        );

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

        let export_mode = self.app_prefs.mcp.export_scope_mode.clone();
        let export_card = card(
            "MCP 客户端配置导出模式",
            Some("控制从「MCP」视图生成/同步客户端配置时的默认作用域参数（写入 app-prefs.json）。"),
            None,
            cx,
        )
        .child(card_row(
            "导出默认作用域模式",
            "固定当前区（--workspace-key）适合单项目独立配置；自动隔离（全局）适合每次会话独立拉起进程的客户端（按 cwd → MCP roots → 首次 workspace 参数自动锁区 → tabs.json 活动页签隔离）；多工作区（--allow-multi-workspace）适合跨工作区/跨对话复用同一常驻 MCP 进程的宿主客户端，切换后需重新同步配置并重启 MCP 服务。",
            {
                let vals = ["pinned", "auto_cwd", "multi_workspace"];
                let sel = vals
                    .iter()
                    .position(|v| *v == export_mode.as_str())
                    .unwrap_or(0);
                let owner = cx.weak_entity();
                shell::segmented_bar(
                    "mcp-export-mode-seg",
                    &["固定当前区", "自动隔离（全局）", "多工作区"],
                    sel,
                    move |ix, _, cx| {
                        let mode = vals[ix].to_owned();
                        let _ = owner.update(cx, |v, cx| {
                            let mut next = v.app_prefs.clone();
                            next.mcp.export_scope_mode = mode;
                            v.save_app_prefs(next, cx);
                            cx.notify();
                        });
                    },
                )
            },
            true,
            cx,
        ));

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
                                    s.notice = Some((
                                        "已复制 MCP 客户端接入模板，实际令牌请前往 MCP 视图复制。"
                                            .into(),
                                        false,
                                    ));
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
        .child(self.policy_number_row(
            page,
            "mcp.audit_days",
            "审计保留天数",
            "本机 MCP 调用审计日志留存周期。",
            "天",
            1,
            365,
            1,
            &[(7, "7 天"), (30, "30 天"), (90, "90 天"), (180, "180 天")],
            false,
            cx,
        ))
        .child(self.policy_number_row(
            page,
            "mcp.timeout_minutes",
            "会话超时（分钟）",
            "到期自动失效。",
            "分钟",
            5,
            480,
            5,
            &[(30, "30m"), (60, "60m"), (120, "120m"), (240, "240m")],
            false,
            cx,
        ))
        .child(self.policy_number_row(
            page,
            "review.snapshot_bytes",
            "审阅快照上限",
            "单次审阅快照最大字节数（设为 0 表示关闭快照）。",
            "字节",
            0,
            1_048_576,
            16_384,
            &[
                (0, "关闭"),
                (65_536, "64 KiB"),
                (262_144, "256 KiB"),
                (524_288, "512 KiB"),
                (1_048_576, "1 MiB"),
            ],
            false,
            cx,
        ))
        .child(self.policy_multiline_row(
            page,
            "mcp.prompt",
            "工作区 AI 协作提示词",
            "随策略留痕，注入 workspace_overview。",
            2048,
            true,
            cx,
        ));

        let tool_checks: Vec<AnyElement> = MCP_TOOLS
            .iter()
            .map(|&(t_key, t_label)| {
                let k = t_key.to_owned();
                let allowed_by_parent = parent_tools.contains(&k);
                let on = allowed_by_parent && cur_tools.as_ref().is_none_or(|s| s.contains(&k));
                let tools_u = tools_universe.clone();
                Checkbox::new(SharedString::from(format!("mcpt-{t_key}")))
                    .small()
                    .checked(on)
                    .disabled(!allowed_by_parent)
                    .label(if allowed_by_parent {
                        t_label.to_owned()
                    } else {
                        format!("{t_label}（上层已禁用）")
                    })
                    .on_change(cx.listener(move |v, checked: &bool, w, cx| {
                        let want = *checked;
                        let u = tools_u.clone();
                        v.mutate_policy(w, cx, |global, pol, scope| {
                            let parent = parent_allowed_set(global, pol, scope, "mcp.tools", &u);
                            let cur = policy_layer_from(global, pol, scope)
                                .and_then(|l| l.get("mcp.tools"))
                                .cloned();
                            let next = narrowed_toggle_set(&parent, cur.as_ref(), &k, want);
                            let ov = if next.is_empty() {
                                Override::Disable
                            } else {
                                Override::Set(next.into_iter().collect())
                            };
                            policy_layer_mut_from(global, pol, scope)
                                .insert("mcp.tools".into(), ov);
                        });
                    }))
                    .into_any_element()
            })
            .collect();
        let tools_u_all = tools_universe.clone();
        let tools_card = card(
            "允许调用的 MCP 工具",
            Some("仅勾选的工具对外暴露（mcp.tools）；上层禁用的工具在当前层不可重新放开。"),
            Some(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("mcpt-all")
                            .xsmall()
                            .ghost()
                            .label("全选")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let u = tools_u_all.clone();
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    let parent =
                                        parent_allowed_set(global, pol, scope, "mcp.tools", &u);
                                    policy_layer_mut_from(global, pol, scope).insert(
                                        "mcp.tools".into(),
                                        Override::Set(parent.into_iter().collect()),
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
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope)
                                        .insert("mcp.tools".into(), Override::Disable);
                                });
                            })),
                    )
                    .child(
                        Button::new("mcpt-reset")
                            .xsmall()
                            .ghost()
                            .label("继承")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope).remove("mcp.tools");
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
            Some("控制本层及下级允许执行的操作域（permissions），仅能在上层允许范围内收窄。"),
            Some(
                Button::new("reset-perms")
                    .xsmall()
                    .ghost()
                    .label("恢复继承")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.mutate_policy(w, cx, |global, pol, scope| {
                            policy_layer_mut_from(global, pol, scope).remove("permissions");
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
                    let allowed_by_parent = parent_perms.contains(&k);
                    let on = allowed_by_parent && cur_perms.as_ref().is_none_or(|s| s.contains(&k));
                    let u = perms_universe.clone();
                    Checkbox::new(SharedString::from(format!("perm-{k}")))
                        .small()
                        .checked(on)
                        .disabled(!allowed_by_parent)
                        .label(if allowed_by_parent {
                            label.to_owned()
                        } else {
                            format!("{label}（上层禁）")
                        })
                        .on_change(cx.listener(move |v, checked: &bool, w, cx| {
                            let want = *checked;
                            let u = u.clone();
                            v.mutate_policy(w, cx, |global, pol, scope| {
                                let parent =
                                    parent_allowed_set(global, pol, scope, "permissions", &u);
                                let cur = policy_layer_from(global, pol, scope)
                                    .and_then(|l| l.get("permissions"))
                                    .cloned();
                                let next = narrowed_toggle_set(&parent, cur.as_ref(), &k, want);
                                let ov = if next.is_empty() {
                                    Override::Disable
                                } else {
                                    Override::Set(next.into_iter().collect())
                                };
                                policy_layer_mut_from(global, pol, scope)
                                    .insert("permissions".into(), ov);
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
            Some("逐项控制主检出可发起的受控 Git 动作（git.actions），不可放宽上层限制。"),
            Some(
                Button::new("reset-git-actions")
                    .xsmall()
                    .ghost()
                    .label("恢复继承")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.mutate_policy(w, cx, |global, pol, scope| {
                            policy_layer_mut_from(global, pol, scope).remove("git.actions");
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
                    let allowed_by_parent = parent_actions.contains(&k);
                    let on =
                        allowed_by_parent && cur_actions.as_ref().is_none_or(|s| s.contains(&k));
                    let u = actions_universe.clone();
                    Checkbox::new(SharedString::from(format!("gact-{k}")))
                        .small()
                        .checked(on)
                        .disabled(!allowed_by_parent)
                        .label(if allowed_by_parent {
                            action.label().to_owned()
                        } else {
                            format!("{}（上层禁）", action.label())
                        })
                        .on_change(cx.listener(move |v, checked: &bool, w, cx| {
                            let want = *checked;
                            let u = u.clone();
                            v.mutate_policy(w, cx, |global, pol, scope| {
                                let parent =
                                    parent_allowed_set(global, pol, scope, "git.actions", &u);
                                let cur = policy_layer_from(global, pol, scope)
                                    .and_then(|l| l.get("git.actions"))
                                    .cloned();
                                let next = narrowed_toggle_set(&parent, cur.as_ref(), &k, want);
                                let ov = if next.is_empty() {
                                    Override::Disable
                                } else {
                                    Override::Set(next.into_iter().collect())
                                };
                                policy_layer_mut_from(global, pol, scope)
                                    .insert("git.actions".into(), ov);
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
                    export_card.into_any_element(),
                    conn_card.into_any_element(),
                    tools_card.into_any_element(),
                    perms_card.into_any_element(),
                    git_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(page, cx))
    }

    /// 运维任务、本地服务/终端、探针、资源偏好与 CI/CD 流水线配置。
    pub(super) fn settings_automation(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        use gitspace_domain::jobs::CommandPolicy;
        let (eff_cmd_pol, eff_cmd_src) = &page.effective_ops_command_policy;
        let (eff_req_act, eff_act_src) = &page.effective_ops_require_activation;
        let layer = policy_layer_from(&page.global_policy, &page.policy, &page.scope);

        let scope_cmd_ov = layer.and_then(|l| l.get("ops.command_policy"));
        let scope_cmd_idx = match scope_cmd_ov {
            None | Some(Override::Inherit) => Some(0),
            Some(Override::Set(l)) => match l.first().map(String::as_str) {
                Some("strict") => Some(1),
                Some("dev") => Some(2),
                Some("unrestricted") => Some(3),
                _ => None,
            },
            _ => None,
        };
        let scope_act_ov = layer.and_then(|l| l.get("ops.require_command_activation"));
        let scope_act_idx = match scope_act_ov {
            None | Some(Override::Inherit) => Some(0),
            Some(Override::Set(l)) => match l.first().map(String::as_str) {
                Some("true") => Some(1),
                Some("false") => Some(2),
                _ => None,
            },
            _ => None,
        };
        let owner_s_cmd = cx.weak_entity();
        let owner_s_act = cx.weak_entity();

        let policy_card = card(
            "运维命令执行策略与自动化",
            Some(match &page.scope {
                PolicyScope::Global => "当前正在编辑全局默认层，点击底部「保存全局默认」后对全部工作区生效。",
                PolicyScope::Workspace => "当前正在编辑工作区默认层，点击底部「保存并生效」激活。",
                PolicyScope::Repo(_) => "当前正在编辑单仓覆写层，权限只能收窄；点击底部「保存并生效」激活。",
            }),
            None,
            cx,
        )
        .child(status_row(
            "当前工作区生效状态",
            "MCP 与运维命令执行器实时共用此已生效策略（绝不直接信任未激活草稿中的提权修改）。",
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_1p5()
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
            "命令校验严格度（ops.command_policy）",
            "作用于上方选中的全局/工作区/单仓层级；内置默认含 cargo/mvn/gradle/java/javac/npm/pnpm/go。",
            shell::segmented_bar_opt(
                "ops-scope-cmd-pol-seg",
                &["继承", "严格", "开发放行", "自由"],
                scope_cmd_idx,
                move |ix, w, cx| {
                    let _ = owner_s_cmd.update(cx, |v, cx| {
                        v.mutate_policy(w, cx, |global, pol, scope| {
                            let l = policy_layer_mut_from(global, pol, scope);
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
            "MCP 新增命令免激活（ops.require_command_activation）",
            if page.scope.repo().is_some() {
                "此项仅支持全局默认或工作区级设置，不支持单仓级覆写。"
            } else {
                "选择「即刻可执行」后，AI 通过 ops_command_upsert 登记的验证命令无需切回桌面激活即可直接运行。"
            },
            if page.scope.repo().is_some() {
                Button::new("ops-act-goto-ws")
                    .xsmall()
                    .outline()
                    .label("切到工作区层修改")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.switch_policy_scope(PolicyScope::Workspace, w, cx);
                    }))
                    .into_any_element()
            } else {
                shell::segmented_bar_opt(
                    "ops-ws-act-seg",
                    &["继承", "须桌面激活", "即刻可执行"],
                    scope_act_idx,
                    move |ix, w, cx| {
                        let _ = owner_s_act.update(cx, |v, cx| {
                            v.mutate_policy(w, cx, |global, pol, scope| {
                                let l = policy_layer_mut_from(global, pol, scope);
                                match ix {
                                    0 => {
                                        l.remove("ops.require_command_activation");
                                    }
                                    1 => {
                                        l.insert(
                                            "ops.require_command_activation".into(),
                                            Override::Set(vec!["true".into()]),
                                        );
                                    }
                                    _ => {
                                        l.insert(
                                            "ops.require_command_activation".into(),
                                            Override::Set(vec!["false".into()]),
                                        );
                                    }
                                }
                            });
                        });
                    },
                )
                .into_any_element()
            },
            false,
            cx,
        ))
        .child(self.policy_list_row(
            page,
            "ops.allowed_executables",
            "额外允许的可执行文件",
            "按当前层级配置额外放行的可执行文件名（如 rtk, jq, docker）。",
            &[],
            true,
            cx,
        ));

        let ops_prefs = self.app_prefs.ops.clone();
        let resource_card = card(
            "运维运行资源与超时偏好",
            Some("全局默认值（app-prefs.json），立即作用于后续运维命令、MCP 触发与受管初始化子进程。"),
            None,
            cx,
        )
        .child(card_row(
            "命令默认超时",
            "非交互命令及 MCP `ops_command_run` 默认超时上限。",
            {
                let vals = [60u64, 180, 300, 600, 1200];
                let sel = vals
                    .iter()
                    .position(|&s| s == ops_prefs.default_timeout_secs);
                let owner = cx.weak_entity();
                shell::segmented_bar_opt(
                    "ops-timeout-seg",
                    &["60s", "3m", "5m", "10m", "20m"],
                    sel,
                    move |ix, _, cx| {
                        let secs = vals[ix];
                        let _ = owner.update(cx, |v, cx| {
                            let mut next = v.app_prefs.clone();
                            next.ops.default_timeout_secs = secs;
                            v.save_app_prefs(next, cx);
                            cx.notify();
                        });
                    },
                )
            },
            false,
            cx,
        ))
        .child(card_row(
            "Node 堆内存上限",
            "受管初始化/构建子进程的 NODE_OPTIONS --max-old-space-size。",
            {
                let vals = [1024u32, 2048, 4096, 8192];
                let sel = vals.iter().position(|&m| m == ops_prefs.node_heap_mb);
                let owner = cx.weak_entity();
                shell::segmented_bar_opt(
                    "ops-node-heap-seg",
                    &["1 GB", "2 GB", "4 GB", "8 GB"],
                    sel,
                    move |ix, _, cx| {
                        let mb = vals[ix];
                        let _ = owner.update(cx, |v, cx| {
                            let mut next = v.app_prefs.clone();
                            next.ops.node_heap_mb = mb;
                            v.save_app_prefs(next, cx);
                            cx.notify();
                        });
                    },
                )
            },
            false,
            cx,
        ))
        .child(card_row(
            "JVM 堆内存上限",
            "受管初始化/构建子进程的 MAVEN_OPTS/JAVA_TOOL_OPTIONS -Xmx。",
            {
                let vals = [1024u32, 2048, 4096, 8192];
                let sel = vals.iter().position(|&m| m == ops_prefs.jvm_heap_mb);
                let owner = cx.weak_entity();
                shell::segmented_bar_opt(
                    "ops-jvm-heap-seg",
                    &["1 GB", "2 GB", "4 GB", "8 GB"],
                    sel,
                    move |ix, _, cx| {
                        let mb = vals[ix];
                        let _ = owner.update(cx, |v, cx| {
                            let mut next = v.app_prefs.clone();
                            next.ops.jvm_heap_mb = mb;
                            v.save_app_prefs(next, cx);
                            cx.notify();
                        });
                    },
                )
            },
            false,
            cx,
        ))
        .child(card_row(
            "macOS 内存压力保护",
            "系统内存压力升高时自动暂停启动新的重型受管步骤。",
            Switch::new("sw-ops-vm-guard")
                .checked(ops_prefs.vm_pressure_guard)
                .on_change(cx.listener(|v, on: &bool, _, cx| {
                    let mut next = v.app_prefs.clone();
                    next.ops.vm_pressure_guard = *on;
                    v.save_app_prefs(next, cx);
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "日志缓冲最大行数",
            "限制单次命令运行保存在内存中的输出行数上限。",
            {
                let vals = [500usize, 800, 2000, 5000];
                let sel = vals.iter().position(|&n| n == ops_prefs.max_log_lines);
                let owner = cx.weak_entity();
                shell::segmented_bar_opt(
                    "ops-log-lines-seg",
                    &["500 行", "800 行", "2000 行", "5000 行"],
                    sel,
                    move |ix, _, cx| {
                        let lines = vals[ix];
                        let _ = owner.update(cx, |v, cx| {
                            let mut next = v.app_prefs.clone();
                            next.ops.max_log_lines = lines;
                            v.save_app_prefs(next, cx);
                            cx.notify();
                        });
                    },
                )
            },
            true,
            cx,
        ));

        let mut jobs = vec![];
        let mut services = vec![];
        let mut pipelines = vec![];
        let mut extras = vec![];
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
                } else if k.starts_with("needs.")
                    || k.starts_with("port.")
                    || k.starts_with("probe.")
                    || k.starts_with("endpoint.")
                {
                    extras.push((k.clone(), text));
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
                    let edit_key = k.clone();
                    let edit_val = val.clone();
                    let rm_key = k.clone();
                    c = c.child(card_row(
                        k,
                        val,
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(SharedString::from(format!("edit-{tag}-{i}")))
                                    .xsmall()
                                    .ghost()
                                    .label("编辑")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_automation_entry_edit_dialog(
                                            edit_key.clone(),
                                            edit_val.clone(),
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("rm-{tag}-{i}")))
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("trash").size(px(13.)))
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        let k = rm_key.clone();
                                        v.mutate_policy(w, cx, |global, pol, scope| {
                                            policy_layer_mut_from(global, pol, scope).remove(&k);
                                        });
                                    })),
                            ),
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

        let mut extra_card = build_list_card(
            "依赖、端口与探针（needs.* / port.* / probe.* / endpoint.*）",
            "声明命令前置依赖、服务监听端口、健康探针与访问地址。",
            extras,
            "暂无附加依赖、端口或探针规则。",
            "extra",
            None,
        );
        extra_card = extra_card.child(
            h_flex()
                .px_4()
                .py_3()
                .gap_2()
                .border_t_1()
                .border_color(cx.theme().border.opacity(0.45))
                .child(
                    div()
                        .w(px(220.))
                        .child(Input::new(&page.inputs.auto_extra_key).small()),
                )
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&page.inputs.auto_extra_val).small()),
                )
                .child(
                    Button::new("add-auto-extra")
                        .small()
                        .outline()
                        .label("+ 添加")
                        .on_click(cx.listener(|v, _, w, cx| {
                            let Some(s) = &v.settings else { return };
                            let key = s.inputs.auto_extra_key.read(cx).value().trim().to_owned();
                            let vals: Vec<String> = s
                                .inputs
                                .auto_extra_val
                                .read(cx)
                                .value()
                                .split(|c: char| c == ',' || c == '，' || c.is_whitespace())
                                .map(str::trim)
                                .filter(|x| !x.is_empty())
                                .map(str::to_owned)
                                .collect();
                            let ok_prefix = key.starts_with("needs.")
                                || key.starts_with("port.")
                                || key.starts_with("probe.")
                                || key.starts_with("endpoint.");
                            if !ok_prefix || vals.is_empty() {
                                if let Some(s) = &mut v.settings {
                                    s.notice = Some((
                                        "键名须以 needs. / port. / probe. / endpoint. 开头且取值非空。"
                                            .into(),
                                        true,
                                    ));
                                    cx.notify();
                                }
                                return;
                            }
                            v.mutate_policy(w, cx, |global, pol, scope| {
                                policy_layer_mut_from(global, pol, scope)
                                    .insert(key, Override::Set(vals));
                            });
                            if let Some(s) = &mut v.settings {
                                s.inputs
                                    .auto_extra_key
                                    .update(cx, |i, cx| i.set_value("", w, cx));
                                s.inputs
                                    .auto_extra_val
                                    .update(cx, |i, cx| i.set_value("", w, cx));
                            }
                        })),
                ),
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
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    let l = policy_layer_mut_from(global, pol, scope);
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
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    let l = policy_layer_mut_from(global, pol, scope);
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
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    let l = policy_layer_mut_from(global, pol, scope);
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
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    let l = policy_layer_mut_from(global, pol, scope);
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
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope).insert(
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
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope).insert(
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
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope).insert(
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
                            .min_w(px(180.))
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
                        Button::new("add-auto-term")
                            .small()
                            .outline()
                            .label("+ 终端")
                            .on_click(
                                cx.listener(|v, _, w, cx| {
                                    v.add_automation_item("terminal.", w, cx)
                                }),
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

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-auto-scroll",
                vec![
                    self.scope_bar(page, cx).into_any_element(),
                    policy_card.into_any_element(),
                    resource_card.into_any_element(),
                    jobs_card.into_any_element(),
                    svc_card.into_any_element(),
                    pipe_card.into_any_element(),
                    extra_card.into_any_element(),
                    tpl_card.into_any_element(),
                    unified_cicd_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(page, cx))
    }

    /// 原地编辑 `job.*` / `service.*` / `terminal.*` / `pipeline.*` / 探针等条目参数。
    fn open_automation_entry_edit_dialog(
        &mut self,
        key: String,
        current_args: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let seed = if matches!(current_args.as_str(), "已禁用" | "已清空" | "继承") {
            String::new()
        } else {
            current_args
        };
        let args_in = cx.new(|cx| InputState::new(w, cx).default_value(seed));
        let owner = cx.weak_entity();
        let k_title = key.clone();
        w.open_dialog(cx, move |dialog, _, cx| {
            let a_ok = args_in.clone();
            let o_ok = owner.clone();
            let k_ok = key.clone();
            dialog
                .w(px(520.))
                .title(format!("编辑运维条目 · {k_title}"))
                .child(
                    v_flex()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("空格分隔参数列表（点击保存后写入当前层草稿）。"),
                        )
                        .child(Input::new(&args_in).small()),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("auto-edit-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("auto-edit-save")
                                .small()
                                .primary()
                                .label("保存")
                                .on_click(move |_, w, cx| {
                                    let args: Vec<String> = a_ok
                                        .read(cx)
                                        .value()
                                        .split_whitespace()
                                        .map(str::to_owned)
                                        .collect();
                                    if args.is_empty() {
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let k = k_ok.clone();
                                    let _ = o_ok.update(cx, |v, cx| {
                                        v.mutate_policy(w, cx, |global, pol, scope| {
                                            policy_layer_mut_from(global, pol, scope)
                                                .insert(k, Override::Set(args));
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// 添加 `job.*` / `service.*` / `terminal.*` / `pipeline.*` 结构化条目并同步到草稿。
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
        self.mutate_policy(w, cx, |global, pol, scope| {
            policy_layer_mut_from(global, pol, scope).insert(key, Override::Set(args));
        });
        if let Some(s) = &mut self.settings {
            s.inputs.auto_id.update(cx, |i, cx| i.set_value("", w, cx));
            s.inputs
                .auto_args
                .update(cx, |i, cx| i.set_value("", w, cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PolicyScope, narrowed_toggle_set, parent_allowed_set};
    use gitspace_domain::{
        discovery::{Layer, Override},
        policy::Policy,
    };
    use std::collections::BTreeSet;

    #[test]
    fn mcp_narrowing_never_widens_past_parent_layer() {
        let universe: BTreeSet<String> = ["request", "policy", "review", "diff", "propose"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let parent: BTreeSet<String> = ["request", "review"]
            .into_iter()
            .map(str::to_owned)
            .collect();

        // 未设置本层覆写时取消勾选 review，仅保留 parent 中的 request，绝不包含上层已禁的 diff/propose。
        let res = narrowed_toggle_set(&parent, None, "review", false);
        assert_eq!(res, BTreeSet::from(["request".to_owned()]));

        // 即使强行传入 want=true 针对上层已禁项，也不得重新放开。
        let widened = narrowed_toggle_set(&parent, None, "propose", true);
        assert_eq!(widened, parent);

        // 本层原有陈旧宽列表也必须在下次切换时被收敛至 parent 子集。
        let stale = Override::Set(universe.into_iter().collect());
        let cleaned = narrowed_toggle_set(&parent, Some(&stale), "review", false);
        assert_eq!(cleaned, BTreeSet::from(["request".to_owned()]));
    }

    #[test]
    fn parent_allowed_set_intersects_global_preset_and_workspace() {
        let mut global = Layer::new();
        global.insert(
            "mcp.tools".into(),
            Override::Set(vec!["request".into(), "review".into(), "diff".into()]),
        );
        let mut policy = Policy::default();
        policy.workspace.insert(
            "mcp.tools".into(),
            Override::Set(vec!["request".into(), "diff".into(), "propose".into()]),
        );
        let universe = vec![
            "request".into(),
            "review".into(),
            "diff".into(),
            "propose".into(),
        ];
        let allowed = parent_allowed_set(
            &global,
            &policy,
            &PolicyScope::Repo("app".into()),
            "mcp.tools",
            &universe,
        );
        assert_eq!(
            allowed,
            BTreeSet::from(["request".to_owned(), "diff".to_owned()])
        );
    }
}
