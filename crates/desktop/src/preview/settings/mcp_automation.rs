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
        let layer = policy_layer(&page.policy, &page.scope_repo);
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

        let cicd_res_card = {
            let (jobs, up_jobs, node_mb, jvm_mb, pull_def, fail_fast, dirty_pol) = self
                .ops
                .as_ref()
                .map(|o| {
                    let c = &o.cicd.config;
                    (
                        c.resources.build_jobs.clamp(1, 8),
                        c.resources.upload_jobs.clamp(1, 6),
                        c.resources.node_heap_mb,
                        c.resources.jvm_heap_mb,
                        c.pull_before_primary_build,
                        c.fail_fast,
                        c.dirty_branch_policy,
                    )
                })
                .unwrap_or((
                    1,
                    2,
                    4096,
                    2048,
                    false,
                    true,
                    gitspace_workspace::DirtyBranchPolicy::Fail,
                ));
            card(
                "CI/CD 资源与构建默认策略",
                Some("控制本机构建/上传并发上限、内存预算及主检出分支构建前是否自动拉取最新代码。"),
                Some(
                    Button::new("set-edit-cicd-res")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("cpu").size(px(12.)))
                        .label("调整资源预算")
                        .on_click(cx.listener(|v, _, w, cx| {
                            if v.ops.is_some() {
                                v.edit_cicd_resources(w, cx);
                            } else {
                                v.open_ops_cicd(w, cx);
                            }
                        }))
                        .into_any_element(),
                ),
                cx,
            )
            .child(card_row(
                "当前预算快照",
                format!(
                    "构建并发 {jobs} · 上传并发 {up_jobs} · Node 堆 {}G · JVM 堆 {}G",
                    node_mb / 1024,
                    jvm_mb / 1024
                ),
                shell::badge(
                    if self.ops.is_some() {
                        "已载入"
                    } else {
                        "进入运维后生效"
                    },
                    if self.ops.is_some() {
                        shell::Tone::Success
                    } else {
                        shell::Tone::Neutral
                    },
                    cx,
                ),
                false,
                cx,
            ))
            .child(card_row(
                "主检出构建前自动拉取远端",
                "仅对干净工作区或已配置「丢弃变更继续」的目标生效。",
                Switch::new("set-cicd-pull-before-build")
                    .checked(pull_def)
                    .disabled(self.ops.is_none())
                    .on_click(cx.listener(|v, checked: &bool, _, cx| {
                        if let Some(ops) = &mut v.ops {
                            ops.cicd.config.pull_before_primary_build = *checked;
                        }
                        v.persist_cicd_config("已更新主检出构建前拉取策略", cx);
                    })),
                false,
                cx,
            ))
            .child(card_row(
                "原子整体构建（失败即全停）",
                "选中目标视为一体：任一目标失败立即中止其余在途与队列目标。",
                Switch::new("set-cicd-fail-fast")
                    .checked(fail_fast)
                    .disabled(self.ops.is_none())
                    .on_click(cx.listener(|v, checked: &bool, _, cx| {
                        if let Some(ops) = &mut v.ops {
                            ops.cicd.config.fail_fast = *checked;
                        }
                        v.persist_cicd_config("已更新原子构建策略", cx);
                    })),
                false,
                cx,
            ))
            .child(card_row(
                "构建分支未提交变更处理",
                "可全局配置直接失败、丢弃变更继续或保留按磁盘构建（单仓可覆写）。",
                {
                    let mut seg = shell::segmented_wrap(cx);
                    for (pol, id, lbl) in [
                        (
                            gitspace_workspace::DirtyBranchPolicy::Fail,
                            "set-cicd-dirty-fail",
                            "直接失败",
                        ),
                        (
                            gitspace_workspace::DirtyBranchPolicy::DiscardAndContinue,
                            "set-cicd-dirty-discard",
                            "丢弃继续",
                        ),
                        (
                            gitspace_workspace::DirtyBranchPolicy::KeepAndBuild,
                            "set-cicd-dirty-keep",
                            "保留构建",
                        ),
                    ] {
                        let enabled = self.ops.is_some();
                        seg = seg.child(
                            shell::segmented_item(id, dirty_pol == pol, cx)
                                .when(!enabled, |el| el.opacity(0.5))
                                .child(lbl)
                                .when(enabled, |el| {
                                    el.on_click(cx.listener(move |v, _, _, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.config.dirty_branch_policy = pol;
                                        }
                                        v.persist_cicd_config("已更新脏分支构建策略", cx);
                                    }))
                                }),
                        );
                    }
                    seg
                },
                true,
                cx,
            ))
        };

        let env_mgr_card = {
            let mut c = card(
                "部署环境与 SSH 服务器管理",
                Some("统一管理测试/正式环境连接信息、0600 外部凭据文件校验与快捷运维台入口。"),
                Some(
                    Button::new("set-env-open-cicd")
                        .xsmall()
                        .ghost()
                        .label("前往 CI/CD →")
                        .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx)))
                        .into_any_element(),
                ),
                cx,
            );
            if let Some(ops) = &self.ops {
                let envs = &ops.cicd.config.environments;
                let total = envs.len();
                for (ei, env) in envs.iter().enumerate() {
                    let pv = ops.cicd.env_previews.get(ei).and_then(|x| x.as_ref());
                    let desc = if let Some(pv) = pv {
                        format!(
                            "{}@{}:{} · {} · {}",
                            pv.server.user.trim(),
                            pv.server.host.trim(),
                            pv.server.port,
                            pv.server.auth_mode.label(),
                            if pv.conf_is_0600 {
                                "0600"
                            } else {
                                "权限待核"
                            }
                        )
                    } else if let Some(ls) = env.deploy_script.as_deref() {
                        format!("本地脚本：{ls}")
                    } else {
                        "尚未配置服务器 SSH 或本地发布脚本".into()
                    };
                    c = c.child(card_row(
                        format!(
                            "{}{}",
                            env.name,
                            if env.production { "（正式）" } else { "" }
                        ),
                        desc,
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new(("set-env-ops", ei))
                                    .xsmall()
                                    .ghost()
                                    .label("运维台")
                                    .disabled(pv.is_none())
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.active_env = ei;
                                        }
                                        cx.emit(WorkspaceEvent::OpenRightDrawer(
                                            spatial::DrawerKind::RemoteOps,
                                        ));
                                    })),
                            )
                            .child(
                                Button::new(("set-env-edit", ei))
                                    .xsmall()
                                    .outline()
                                    .label("编辑")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.edit_cicd_env_at(ei, w, cx);
                                    })),
                            ),
                        ei + 1 == total,
                        cx,
                    ));
                }
            } else {
                c = c.child(
                    div()
                        .px_4()
                        .py_3()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("打开一次「运维 → CI/CD」后即可在此直接编辑全部环境与服务器配置。"),
                );
            }
            c
        };

        let remote_tpl_card = {
            let tpl = self
                .ops
                .as_ref()
                .and_then(|o| o.cicd.current_env())
                .and_then(|e| e.server.as_ref())
                .map(|s| s.remote_ops.clone());
            let env_label = self
                .ops
                .as_ref()
                .and_then(|o| o.cicd.current_env())
                .map(|e| e.name.clone())
                .unwrap_or_else(|| "当前环境".into());
            let mut c = card(
                "远端运维命令模板",
                Some("查看当前环境快捷运维命令覆写（留空则自动按远端部署脚本标准子命令拼接）。"),
                Some(
                    h_flex()
                        .gap_1p5()
                        .child(
                            Button::new("set-tpl-edit-cmds")
                                .xsmall()
                                .primary()
                                .label("编辑模板")
                                .disabled(self.ops.is_none())
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.open_remote_ops_templates_dialog(w, cx);
                                })),
                        )
                        .child(
                            Button::new("set-tpl-edit-env")
                                .xsmall()
                                .outline()
                                .label("编辑环境与 SSH")
                                .disabled(self.ops.is_none())
                                .on_click(cx.listener(|v, _, w, cx| v.edit_cicd_env(w, cx))),
                        )
                        .into_any_element(),
                ),
                cx,
            );
            if let Some(tpl) = tpl {
                let rows = [
                    ("状态查询 (status_cmd)", tpl.status_cmd),
                    ("备份列表 (list_backups_cmd)", tpl.list_backups_cmd),
                    ("版本回滚 (rollback_cmd)", tpl.rollback_cmd),
                    ("服务日志 (service_logs_cmd)", tpl.service_logs_cmd),
                ];
                for (ri, (label, val)) in rows.into_iter().enumerate() {
                    c = c.child(card_row(
                        label,
                        val.filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| format!("默认调用 {env_label} 部署脚本标准子命令")),
                        shell::badge("只读摘要", shell::Tone::Neutral, cx),
                        ri == 3,
                        cx,
                    ));
                }
            } else {
                c = c.child(
                    div()
                        .px_4()
                        .py_3()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(
                            "当前环境尚未配置原生 SSH 服务器模板，点击「编辑环境与模板」完成配置。",
                        ),
                );
            }
            c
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

        let toolchain_card = {
            let script_count = self
                .ops
                .as_ref()
                .map(|o| o.cicd.bash_scripts.len())
                .unwrap_or(0);
            card(
                "工具链与外部部署脚本",
                Some("检查登录 Shell / mise 运行时版本，并统一管理工作区外置 Bash 部署脚本。"),
                None,
                cx,
            )
            .child(card_row(
                "工具链与 mise 环境",
                "排查 Node / Java / Maven / Rust / Python 可执行文件与版本。",
                Button::new("set-open-toolchain")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("wrench").size(px(12.)))
                    .label("工具链检测")
                    .disabled(self.ops.is_none())
                    .on_click(cx.listener(|v, _, w, cx| v.open_toolchain_dialog(w, cx))),
                false,
                cx,
            ))
            .child(card_row(
                "外部 Bash 部署脚本",
                format!("当前已静态发现 {script_count} 个受控部署脚本。"),
                h_flex()
                    .gap_1p5()
                    .child(
                        Button::new("set-open-bash-scripts")
                            .xsmall()
                            .outline()
                            .icon(shell::icon("square-terminal").size(px(12.)))
                            .label("管理脚本")
                            .disabled(self.ops.is_none())
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.open_bash_scripts_dialog(w, cx);
                            })),
                    )
                    .child(
                        Button::new("set-open-cicd")
                            .xsmall()
                            .primary()
                            .icon(shell::icon("rocket").size(px(12.)))
                            .label("前往运维 CI/CD")
                            .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx))),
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
                    jobs_card.into_any_element(),
                    svc_card.into_any_element(),
                    pipe_card.into_any_element(),
                    tpl_card.into_any_element(),
                    cicd_res_card.into_any_element(),
                    env_mgr_card.into_any_element(),
                    remote_tpl_card.into_any_element(),
                    stack_filter_card.into_any_element(),
                    toolchain_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(cx))
    }

    /// 弹出当前环境「远端运维命令模板」快捷编辑弹窗，直接持久化至 `cicd-config.json`。
    fn open_remote_ops_templates_dialog(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((env_idx, env_name, tpl)) = self.ops.as_ref().and_then(|o| {
            let idx = o.cicd.active_env;
            let e = o.cicd.config.environments.get(idx)?;
            let tpl = e
                .server
                .as_ref()
                .map(|s| s.remote_ops.clone())
                .unwrap_or_default();
            Some((idx, e.name.clone(), tpl))
        }) else {
            return;
        };
        let has_server = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.config.environments.get(env_idx))
            .is_some_and(|e| e.server.is_some());
        if !has_server {
            self.edit_cicd_env_at(env_idx, w, cx);
            return;
        }
        let status_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(tpl.status_cmd.unwrap_or_default())
                .placeholder("留空默认调用远端脚本 status 子命令")
        });
        let backups_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(tpl.list_backups_cmd.unwrap_or_default())
                .placeholder("留空默认调用远端脚本 list-backups 子命令")
        });
        let rollback_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(tpl.rollback_cmd.unwrap_or_default())
                .placeholder("支持 {version} 占位符；留空默认调用 rollback 子命令")
        });
        let logs_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(tpl.service_logs_cmd.unwrap_or_default())
                .placeholder("留空默认调用远端脚本 service logs 子命令")
        });
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let o_save = owner.clone();
            let (s_i, b_i, r_i, l_i) = (
                status_in.clone(),
                backups_in.clone(),
                rollback_in.clone(),
                logs_in.clone(),
            );
            let field = |label: &'static str, input: &Entity<InputState>| {
                v_flex()
                    .gap_1()
                    .child(div().text_xs().child(label))
                    .child(Input::new(input).small())
            };
            dialog
                .title(format!("编辑远端运维命令模板 · {env_name}"))
                .description("留空项将自动按环境远端部署脚本的标准子命令拼接；保存后立即生效。")
                .width(px(600.))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(field("状态查询 (status_cmd)", &status_in))
                        .child(field("备份列表 (list_backups_cmd)", &backups_in))
                        .child(field("版本回滚 (rollback_cmd)", &rollback_in))
                        .child(field("服务日志 (service_logs_cmd)", &logs_in)),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("tpl-dlg-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("tpl-dlg-save")
                                .small()
                                .primary()
                                .label("保存模板")
                                .on_click(move |_, w, cx| {
                                    let opt = |raw: &Entity<InputState>, cx: &App| {
                                        let v = raw.read(cx).value().trim().to_owned();
                                        (!v.is_empty()).then_some(v)
                                    };
                                    let next_tpl = gitspace_workspace::RemoteOpsTemplates {
                                        status_cmd: opt(&s_i, cx),
                                        list_backups_cmd: opt(&b_i, cx),
                                        rollback_cmd: opt(&r_i, cx),
                                        service_logs_cmd: opt(&l_i, cx),
                                    };
                                    w.close_dialog(cx);
                                    let _ = o_save.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(env) =
                                                ops.cicd.config.environments.get_mut(env_idx)
                                            && let Some(srv) = env.server.as_mut()
                                        {
                                            srv.remote_ops = next_tpl;
                                        }
                                        v.persist_cicd_config("已保存远端运维命令模板", cx);
                                    });
                                }),
                        ),
                )
        });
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
