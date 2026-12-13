use super::*;

impl AiWorkspaceView {
    pub(super) fn render_plugins_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.context.window.theme(cx);
        let settings = self.state_entity.read(cx).settings.clone();
        let plugins_dir = default_global_plugins_dir();

        let mut container = div()
            .id("plugins_tab_scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_5()
            .flex()
            .flex_col()
            .gap_4();

        // Layer 1: Built-in modular plugins
        let mut builtin_grid = div().flex().flex_col().gap_2();
        for desc in builtin_plugins() {
            let enabled = settings.is_plugin_enabled(desc.id, desc.default_enabled);
            let pid = desc.id.to_string();
            builtin_grid = builtin_grid.child(
                design::flat_card(theme).child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(theme.ui_text(13.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.colors.foreground.emphasis)
                                                .child(desc.name_zh),
                                        )
                                        .child(design::semantic_pill(
                                            desc.id,
                                            theme.colors.status.info,
                                            theme,
                                        ))
                                        .child(design::semantic_pill(
                                            format!("v{}", desc.version),
                                            theme.colors.status.success,
                                            theme,
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(theme.ui_text(12.0))
                                        .text_color(theme.colors.foreground.secondary)
                                        .child(desc.description_zh),
                                ),
                        )
                        .child(design::compact_action(
                            format!("plug_builtin_tog_{}", desc.id),
                            Some(if enabled { "icons/check.svg" } else { "icons/minus.svg" }),
                            if enabled { "已启用" } else { "已停用" },
                            false,
                            enabled,
                            false,
                            Some("切换此内置模块插件的 UI 与 MCP 能力开关".into()),
                            theme,
                            cx,
                            move |this, _, _, cx| {
                                this.state_entity.update(cx, |s, cx| {
                                    s.settings.set_plugin_enabled(&pid, !enabled);
                                    let _ = s.save_settings();
                                    cx.notify();
                                });
                                notify_gitspace_changed(cx);
                                cx.notify();
                            },
                        )),
                ),
            );
        }

        container = container.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(theme.ui_text(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.colors.foreground.emphasis)
                        .child("内置核心模块插件（Layer 1）"),
                )
                .child(builtin_grid),
        );

        // Layer 2: External third-party plugins
        let dir_for_scaffold = plugins_dir.clone();
        let dir_for_finder = plugins_dir.clone();
        let mut ext_section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(theme.ui_text(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.colors.foreground.emphasis)
                                    .child(format!(
                                        "第三方进程隔离插件（Layer 2 · 已发现 {} 个）",
                                        self.external_plugins.len()
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(theme.ui_text(11.5))
                                    .text_color(theme.colors.foreground.secondary)
                                    .child(format!(
                                        "扫描目录：{} 及当前工作区 .gitspace/plugins/（支持 mcp-stdio 工具代理与 hook-cli 钩子）",
                                        plugins_dir.display()
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(design::compact_action(
                                "plug_ext_rescan",
                                Some("icons/refresh.svg"),
                                "刷新扫描",
                                false,
                                false,
                                false,
                                None,
                                theme,
                                cx,
                                |this, _, _, cx| {
                                    this.reload_plugins(cx);
                                    this.notice = Some((true, "已重新扫描第三方插件目录".into()));
                                    cx.notify();
                                },
                            ))
                            .child(design::compact_action(
                                "plug_ext_scaffold",
                                Some("icons/plus.svg"),
                                "生成示例插件",
                                true,
                                false,
                                false,
                                Some("在 ~/.gitspace/plugins/example-hello 生成可运行的 Python MCP 示例插件".into()),
                                theme,
                                cx,
                                move |this, _, _, cx| {
                                    match scaffold_example_plugin(&dir_for_scaffold) {
                                        Ok(path) => {
                                            this.reload_plugins(cx);
                                            this.notice = Some((
                                                true,
                                                format!("已生成示例插件：{}", path.display()).into(),
                                            ));
                                        }
                                        Err(e) => {
                                            this.notice = Some((false, format!("生成失败：{e}").into()));
                                        }
                                    }
                                    cx.notify();
                                },
                            ))
                            .child(design::compact_action(
                                "plug_ext_open_dir",
                                Some("icons/folder.svg"),
                                "打开插件目录",
                                false,
                                false,
                                false,
                                None,
                                theme,
                                cx,
                                move |_, _, _, _| {
                                    let _ = std::fs::create_dir_all(&dir_for_finder);
                                    let _ = open_in_external_app("Finder", &dir_for_finder);
                                },
                            )),
                    ),
            );

        if self.external_plugins.is_empty() {
            ext_section = ext_section.child(
                design::flat_card(theme).child(
                    div()
                        .text_size(theme.ui_text(12.0))
                        .text_color(theme.colors.foreground.secondary)
                        .child("尚未安装第三方插件。点击右上角「生成示例插件」可一键创建 `example-hello` MCP Stdio 插件并立即探测它的 `plugin.example.hello.ping` 工具。"),
                ),
            );
        } else {
            for (idx, plugin) in self.external_plugins.iter().enumerate() {
                let pid = plugin.manifest.id.clone();
                let enabled = plugin.enabled;
                let plugin_for_probe = plugin.clone();
                let probed = self.probed_tools.get(&pid).cloned();

                let mut card = design::flat_card(theme).child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .flex_wrap()
                                        .child(
                                            div()
                                                .text_size(theme.ui_text(13.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.colors.foreground.emphasis)
                                                .child(plugin.manifest.name.clone()),
                                        )
                                        .child(design::semantic_pill(
                                            plugin.scope.label_zh(),
                                            theme.colors.status.info,
                                            theme,
                                        ))
                                        .child(design::semantic_pill(
                                            plugin.manifest.runtime.protocol.label_zh(),
                                            theme.colors.status.warning,
                                            theme,
                                        ))
                                        .when_some(
                                            active_mcp_session_pid(&plugin.manifest.id),
                                            |d, pid| {
                                                d.child(design::semantic_pill(
                                                    format!("常驻 PID {pid}"),
                                                    theme.colors.status.success,
                                                    theme,
                                                ))
                                            },
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(theme.ui_text(12.0))
                                        .text_color(theme.colors.foreground.secondary)
                                        .child(plugin.manifest.description.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(theme.ui_text(11.0))
                                        .text_color(theme.colors.foreground.secondary)
                                        .child(format!(
                                            "ID: {} · 命令: {} {} · 目录: {}",
                                            plugin.manifest.id,
                                            plugin.manifest.runtime.command,
                                            plugin.manifest.runtime.args.join(" "),
                                            plugin.plugin_dir.display()
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .when(
                                    plugin.manifest.runtime.protocol
                                        == ExternalPluginProtocol::McpStdio
                                        && plugin.manifest.capabilities.mcp_tools,
                                    |d| {
                                        d.child(design::compact_action(
                                            format!("plug_probe_{idx}"),
                                            Some("icons/lightning.svg"),
                                            "探测 MCP 工具",
                                            false,
                                            false,
                                            false,
                                            None,
                                            theme,
                                            cx,
                                            move |this, _, _, cx| {
                                                this.probe_external_plugin_async(
                                                    plugin_for_probe.clone(),
                                                    cx,
                                                );
                                            },
                                        ))
                                    },
                                )
                                .child(design::compact_action(
                                    format!("plug_ext_tog_{idx}"),
                                    Some(if enabled { "icons/check.svg" } else { "icons/minus.svg" }),
                                    if enabled { "已启用" } else { "已停用" },
                                    false,
                                    enabled,
                                    false,
                                    None,
                                    theme,
                                    cx,
                                    move |this, _, _, cx| {
                                        if enabled {
                                            shutdown_mcp_plugin_session(&pid);
                                        }
                                        this.state_entity.update(cx, |s, cx| {
                                            s.settings.set_plugin_enabled(&pid, !enabled);
                                            let _ = s.save_settings();
                                            cx.notify();
                                        });
                                        this.reload_plugins(cx);
                                    },
                                )),
                        ),
                );

                if let Some(specs) = probed {
                    let mut tools_box = div()
                        .pt_2()
                        .border_t_1()
                        .border_color(theme.colors.stroke.subtle)
                        .flex()
                        .flex_col()
                        .gap(px(3.0));
                    for sp in specs {
                        tools_box = tools_box.child(
                            div()
                                .text_size(theme.ui_text(11.5))
                                .text_color(theme.colors.accent.foreground)
                                .child(format!("• {} — {}", sp.namespaced_name, sp.description)),
                        );
                    }
                    card = card.child(tools_box);
                }
                ext_section = ext_section.child(card);
            }
        }

        container = container.child(ext_section);
        container.into_any_element()
    }
}
