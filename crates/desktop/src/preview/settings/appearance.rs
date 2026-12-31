//! 设置页「外观、字体与信息胶囊」分区视图。

use super::*;

/// 区分全局外观配置的保存操作类别，确保回执与错误提示准确对应真实触发项。
#[derive(Clone, Debug, PartialEq, Eq)]
enum AppearanceSaveKind {
    /// 切换主题预设（附主题显示名）。
    Theme(String),
    /// 调整底图浓度、诗词印章或通知胶囊外观。
    Appearance,
    /// 调整页面/代码字体、字号、清晰度或字重。
    Font,
}

/// 按操作类别返回准确的失败前缀，避免主题切换失败误报为字体配置失败。
fn appearance_error_prefix(kind: &AppearanceSaveKind) -> &'static str {
    match kind {
        AppearanceSaveKind::Theme(_) => "保存主题配置失败",
        AppearanceSaveKind::Appearance => "保存外观与通知胶囊配置失败",
        AppearanceSaveKind::Font => "保存字体配置失败",
    }
}

/// 按操作类别生成成功回执文案。
fn appearance_success_receipt(
    kind: &AppearanceSaveKind,
    clean: &gitspace_workspace::AppearanceConfig,
) -> String {
    match kind {
        AppearanceSaveKind::Theme(name) => format!("已切换主题 · {name}"),
        AppearanceSaveKind::Appearance => "已更新外观与通知胶囊设置".to_owned(),
        AppearanceSaveKind::Font => format!(
            "已更新字体 · 页面 {}px / 代码 {}px",
            clean.ui_font_size, clean.code_font_size
        ),
    }
}

/// 通过非受限全局登记句柄持久化外观配置（严禁走受限工作区句柄）。
fn persist_global_appearance(
    registry: &Result<LocalRegistry, String>,
    next: &gitspace_workspace::AppearanceConfig,
    kind: &AppearanceSaveKind,
) -> Result<gitspace_workspace::AppearanceConfig, String> {
    let prefix = appearance_error_prefix(kind);
    let clean = next.normalized();
    let db = registry.as_ref().map_err(|e| format!("{prefix} · {e}"))?;
    db.save_appearance(&clean)
        .map_err(|e| format!("{prefix} · {e}"))?;
    Ok(clean)
}

impl WorkspacePreview {
    fn save_and_apply_appearance(
        &mut self,
        next: gitspace_workspace::AppearanceConfig,
        kind: AppearanceSaveKind,
        sync_inputs: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clean = match persist_global_appearance(&self.registry, &next, &kind) {
            Ok(cfg) => cfg,
            Err(msg) => {
                self.error = Some(msg);
                cx.notify();
                return;
            }
        };
        if let Some(page) = &mut self.settings {
            page.appearance = clean.clone();
            if sync_inputs {
                let ui = clean.ui_font_family.clone();
                let code = clean.code_font_family.clone();
                let hex = clean.capsule_custom_hex.clone();
                page.inputs
                    .ui_font
                    .update(cx, |s, cx| s.set_value(ui, w, cx));
                page.inputs
                    .code_font
                    .update(cx, |s, cx| s.set_value(code, w, cx));
                page.inputs
                    .capsule_hex
                    .update(cx, |s, cx| s.set_value(hex, w, cx));
            }
        }
        self.error = None;
        self.receipt = Some(appearance_success_receipt(&kind, &clean));
        Self::apply_appearance(&clean, Some(w), cx);
        cx.emit(WorkspaceEvent::AppearanceChanged);
        cx.notify();
    }

    /// 收到其他工作区标签页广播后从磁盘刷新本标签内存中的全局外观与字体设置。
    pub(in crate::preview) fn sync_appearance_from_disk(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(db) = self.global_db() else {
            return;
        };
        let Ok(clean) = db.load_appearance().map(|cfg| cfg.normalized()) else {
            return;
        };
        if let Some(page) = &mut self.settings {
            page.appearance = clean.clone();
            let ui = clean.ui_font_family;
            let code = clean.code_font_family;
            let hex = clean.capsule_custom_hex;
            page.inputs
                .ui_font
                .update(cx, |s, cx| s.set_value(ui, w, cx));
            page.inputs
                .code_font
                .update(cx, |s, cx| s.set_value(code, w, cx));
            page.inputs
                .capsule_hex
                .update(cx, |s, cx| s.set_value(hex, w, cx));
        }
        cx.notify();
    }

    /// 通用与外观设置（原生 Switch + 分段控件 + 分组卡片 + 对称三列画卷主题廊）。
    pub(super) fn settings_appearance(&self, cx: &Context<Self>) -> Div {
        let cur_view = self.app_prefs.shell.default_view.clone();
        let cur_mb = self.ui_state.cache_budget_mb;
        let cur_c = self.ui_state.read_concurrency;
        let active_preset_id = crate::themes::active_preset_id(cx).to_owned();
        let mut app_cfg = self
            .settings
            .as_ref()
            .map(|s| s.appearance.clone())
            .unwrap_or_default();
        app_cfg.theme_preset = active_preset_id.clone();
        let installed_fonts = self
            .settings
            .as_ref()
            .map(|s| s.installed_fonts.clone())
            .unwrap_or_default();
        let ui_font_input = self.settings.as_ref().map(|s| s.inputs.ui_font.clone());
        let code_font_input = self.settings.as_ref().map(|s| s.inputs.code_font.clone());
        let capsule_hex_input = self.settings.as_ref().map(|s| s.inputs.capsule_hex.clone());
        let all_presets = crate::themes::all_presets(cx).to_vec();
        let diagnostics = crate::themes::theme_diagnostics(cx).to_vec();
        let custom_count = all_presets.iter().filter(|p| p.source.is_user()).count();
        let themes_dir_display = crate::themes::themes_dir(cx)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "themes/".to_owned());

        let build_theme_group = |mode: ThemeMode, title: String, cx: &Context<Self>| -> Div {
            let items: Vec<_> = all_presets
                .iter()
                .filter(|p| crate::themes::preset_mode(p) == mode)
                .collect();
            let mut rows_el = v_flex().w_full().gap_2p5();
            for chunk in items.chunks(3) {
                let mut row_el = h_flex().w_full().gap_2p5().items_stretch();
                for preset in chunk {
                    let selected = active_preset_id == preset.id;
                    let preset_id = preset.id.clone();
                    let preset_name = preset.name.clone();
                    let border_c = if selected {
                        cx.theme().list_active_border
                    } else {
                        cx.theme().border
                    };
                    let tip_text = {
                        let mut parts = Vec::new();
                        if !preset.poem.is_empty() {
                            parts.push(format!("意象出处：{}", preset.poem));
                        }
                        if !preset.quote.is_empty() {
                            parts.push(format!("「{}」", preset.quote));
                        }
                        parts.push(format!(
                            "控件风格：{} · {}",
                            preset.style.surface.label(),
                            preset.style.indicator.label()
                        ));
                        if !preset.subtitle.is_empty() {
                            parts.push(preset.subtitle.clone());
                        }
                        if let Some(p) = preset.source.path() {
                            parts.push(format!("配置文件：{}", p.display()));
                        }
                        parts.join("\n")
                    };
                    let source_tag = if preset.overrides_builtin {
                        Some(("已覆写", shell::Tone::Warning))
                    } else if preset.source.is_user() {
                        Some(("自定义", shell::Tone::Primary))
                    } else {
                        None
                    };
                    // 仅当前选中主题卡片加载全分辨率 WebP 底图，其余 11 张使用纯色色板预览以控制 GPU 纹理占用。
                    let art_source = if selected {
                        shell::preset_backdrop_source(preset)
                    } else {
                        None
                    };
                    let p_dark = preset.mode.is_dark();
                    let p_indicator = preset.style.indicator;
                    let p_seal = preset.seal.clone();
                    let p_surface_label = preset.style.surface.label();
                    row_el = row_el.child(
                        v_flex()
                            .id(SharedString::from(format!("theme-preset-{}", preset.id)))
                            .flex_1()
                            .min_w_0()
                            .p_2()
                            .gap_1p5()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(border_c)
                            .bg(if selected {
                                cx.theme().list_active
                            } else {
                                cx.theme().background
                            })
                            .cursor_pointer()
                            .hover(|s| s.border_color(cx.theme().list_active_border.opacity(0.75)))
                            .when(!tip_text.is_empty(), |el| {
                                el.tooltip(move |w, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(tip_text.clone())
                                        .build(w, cx)
                                })
                            })
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let mut next = v
                                    .settings
                                    .as_ref()
                                    .map(|s| s.appearance.clone())
                                    .or_else(|| {
                                        v.global_db().ok().and_then(|d| d.load_appearance().ok())
                                    })
                                    .unwrap_or_default();
                                next.theme_preset = preset_id.clone();
                                v.save_and_apply_appearance(
                                    next,
                                    AppearanceSaveKind::Theme(preset_name.clone()),
                                    false,
                                    w,
                                    cx,
                                );
                            }))
                            .child({
                                let (p_border, p_sidebar, p_bg, p_muted, p_accent) =
                                    crate::themes::preset_preview_colors(preset);
                                h_flex()
                                    .relative()
                                    .w_full()
                                    .h(px(54.))
                                    .rounded(px(6.))
                                    .overflow_hidden()
                                    .border_1()
                                    .border_color(p_border)
                                    .child(
                                        v_flex()
                                            .w(px(20.))
                                            .h_full()
                                            .flex_shrink_0()
                                            .items_center()
                                            .justify_center()
                                            .gap(px(4.))
                                            .bg(p_sidebar)
                                            .border_r_1()
                                            .border_color(p_border.opacity(0.7))
                                            .child(match p_indicator {
                                                crate::themes::ThemeIndicatorStyle::Bar => div()
                                                    .w(px(3.))
                                                    .h(px(14.))
                                                    .rounded_full()
                                                    .bg(p_accent),
                                                crate::themes::ThemeIndicatorStyle::Seal => div()
                                                    .size(px(11.))
                                                    .rounded(px(2.))
                                                    .border_1()
                                                    .border_color(p_accent)
                                                    .bg(p_accent.opacity(0.24)),
                                                crate::themes::ThemeIndicatorStyle::Glow => div()
                                                    .size(px(10.))
                                                    .rounded_full()
                                                    .bg(p_accent)
                                                    .shadow(vec![
                                                        BoxShadow::new(
                                                            px(0.),
                                                            px(0.),
                                                            p_accent.opacity(0.55),
                                                        )
                                                        .blur_radius(px(5.)),
                                                    ]),
                                                crate::themes::ThemeIndicatorStyle::Underline => {
                                                    div()
                                                        .w(px(11.))
                                                        .h(px(2.5))
                                                        .rounded_full()
                                                        .bg(p_accent)
                                                }
                                            })
                                            .child(
                                                div()
                                                    .w(px(9.))
                                                    .h(px(3.))
                                                    .rounded_full()
                                                    .bg(p_muted),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .relative()
                                            .flex_1()
                                            .h_full()
                                            .overflow_hidden()
                                            .bg(p_bg)
                                            .when_some(art_source, |area, src| {
                                                area.child(
                                                    img(src)
                                                        .absolute()
                                                        .inset_0()
                                                        .size_full()
                                                        .object_fit(ObjectFit::Cover),
                                                )
                                            })
                                            .child(div().absolute().inset_0().bg(linear_gradient(
                                                90.,
                                                linear_color_stop(p_bg.opacity(0.32), 0.0),
                                                linear_color_stop(p_bg.opacity(0.0), 1.0),
                                            )))
                                            .child(
                                                h_flex()
                                                    .relative()
                                                    .size_full()
                                                    .p(px(6.))
                                                    .items_end()
                                                    .justify_between()
                                                    .child(
                                                        v_flex()
                                                            .gap(px(3.))
                                                            .child(
                                                                div()
                                                                    .w(px(46.))
                                                                    .h(px(4.))
                                                                    .rounded_full()
                                                                    .bg(p_muted.opacity(0.92)),
                                                            )
                                                            .child(
                                                                div()
                                                                    .w(px(30.))
                                                                    .h(px(3.))
                                                                    .rounded_full()
                                                                    .bg(p_accent.opacity(0.65)),
                                                            ),
                                                    )
                                                    .when(!p_seal.is_empty(), |r| {
                                                        r.child(shell::seal_stamp(
                                                            &p_seal, p_accent, p_dark, true, cx,
                                                        ))
                                                    }),
                                            ),
                                    )
                            })
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_1()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().foreground)
                                            .child(preset.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1()
                                            .rounded(px(3.))
                                            .bg(cx.theme().muted.opacity(0.8))
                                            .text_size(crate::themes::type_scale(cx).micro)
                                            .text_color(cx.theme().muted_foreground)
                                            .child(p_surface_label),
                                    )
                                    .when_some(source_tag, |r, (lbl, tone)| {
                                        r.child(shell::badge(lbl, tone, cx))
                                    })
                                    .when(selected, |r| {
                                        r.child(
                                            shell::icon("check")
                                                .size(px(12.))
                                                .flex_shrink_0()
                                                .text_color(cx.theme().list_active_border),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .text_color(cx.theme().muted_foreground)
                                    .child(if !preset.subtitle.is_empty() {
                                        preset.subtitle.clone()
                                    } else {
                                        preset.poem.clone()
                                    }),
                            ),
                    );
                }
                for _ in chunk.len()..3 {
                    row_el = row_el.child(div().flex_1().min_w_0());
                }
                rows_el = rows_el.child(row_el);
            }
            v_flex()
                .w_full()
                .gap_1p5()
                .child(
                    div()
                        .text_size(crate::themes::type_scale(cx).caption)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().muted_foreground)
                        .child(title),
                )
                .child(rows_el)
        };
        let total_themes = all_presets.len();
        let light_themes = all_presets
            .iter()
            .filter(|p| crate::themes::preset_mode(p) == ThemeMode::Light)
            .count();
        let dark_themes = total_themes.saturating_sub(light_themes);
        let theme_actions = h_flex()
            .gap_1()
            .items_center()
            .when(custom_count > 0, |row| {
                row.child(shell::badge(
                    format!("+{custom_count} 自定义"),
                    shell::Tone::Primary,
                    cx,
                ))
            })
            .child(
                Button::new("theme-reload-cfg")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("refresh-cw").size(px(12.)))
                    .label("重载配置")
                    .tooltip("重新扫描 themes/*.json 并立即应用当前主题")
                    .on_click(cx.listener(|v, _, w, cx| {
                        let (total, custom, errs) = crate::themes::reload_theme_catalog(cx);
                        Self::reapply_persisted_appearance(Some(w), cx);
                        if errs > 0 {
                            v.receipt = Some(format!(
                                "已重载 {total} 套主题（自定义 {custom} 套，{errs} 处配置错误）"
                            ));
                        } else {
                            v.receipt =
                                Some(format!("已重载 {total} 套主题（含 {custom} 套自定义）"));
                        }
                        v.error = None;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("theme-export-tpl")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("file-plus").size(px(12.)))
                    .label("导出模板")
                    .tooltip("以当前主题为蓝本导出 JSON 模板，保存即自动热重载")
                    .on_click(cx.listener(|v, _, _, cx| {
                        let current = crate::themes::active_preset(cx).clone();
                        let res = v
                            .global_db()
                            .map_err(io::Error::other)
                            .and_then(|db| db.ensure_themes_dir())
                            .and_then(|dir| crate::themes::export_theme_to_dir(&dir, &current));
                        match res {
                            Ok(path) => {
                                crate::themes::reload_theme_catalog(cx);
                                match gitspace_workspace::open_file_in_text_editor(&path) {
                                    Ok(()) => {
                                        v.receipt = Some(format!(
                                            "已导出主题模板（保存即热重载）：{}",
                                            path.display()
                                        ));
                                        v.error = None;
                                    }
                                    Err(e) => {
                                        v.receipt = Some(format!(
                                            "已导出主题模板（保存即热重载）：{}",
                                            path.display()
                                        ));
                                        v.error = Some(format!("自动打开编辑器失败 · {e}"));
                                    }
                                }
                            }
                            Err(e) => {
                                v.error = Some(format!("导出主题模板失败 · {e}"));
                            }
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new("theme-open-dir")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("folder-open").size(px(12.)))
                    .label("打开主题目录")
                    .tooltip(format!("在访达中打开 {themes_dir_display}"))
                    .on_click(cx.listener(|v, _, _, cx| {
                        let res = v
                            .global_db()
                            .map_err(io::Error::other)
                            .and_then(|db| db.ensure_themes_dir());
                        match res {
                            Ok(dir) => {
                                if let Err(e) = gitspace_workspace::reveal_in_file_manager(&dir) {
                                    v.error = Some(format!("打开主题目录失败 · {e}"));
                                } else {
                                    v.error = None;
                                }
                            }
                            Err(e) => {
                                v.error = Some(format!("创建主题目录失败 · {e}"));
                            }
                        }
                        cx.notify();
                    })),
            );
        let theme_desc = "九分金石水墨作骨，一分诗词丹青点睛。";
        let diag_notice = if diagnostics.is_empty() {
            None
        } else {
            let mut lines: Vec<String> = diagnostics
                .iter()
                .take(3)
                .map(|d| format!("{}：{}", d.file_name, d.message))
                .collect();
            if diagnostics.len() > 3 {
                lines.push(format!("另有 {} 项错误未展开", diagnostics.len() - 3));
            }
            Some(shell::dialog_notice(
                "triangle-alert",
                format!("部分外部主题配置未加载（已跳过）：{}", lines.join("；")),
                shell::Tone::Warning,
                cx,
            ))
        };
        let theme_card = card(
            "外观与毛泽东诗词主题",
            Some(theme_desc),
            Some(theme_actions.into_any_element()),
            cx,
        )
        .child(
            v_flex()
                .w_full()
                .px_4()
                .py_3()
                .gap_3()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.65))
                .when_some(diag_notice, |col, notice| col.child(notice))
                .child(build_theme_group(
                    ThemeMode::Light,
                    format!("浅色主题 ({light_themes})"),
                    cx,
                ))
                .child(build_theme_group(
                    ThemeMode::Dark,
                    format!("深色主题 ({dark_themes})"),
                    cx,
                )),
        )
        .child(card_row(
            "艺术底图浓度",
            "调节水墨/青绿山水底图在窗口壳层与总览画布的显现浓淡（工作区正文始终保持高不透明清晰遮罩）。",
            {
                let vals = ["off", "subtle", "standard", "vivid"];
                let labels = ["关闭", "轻雅", "标准", "浓郁"];
                let sel = vals
                    .iter()
                    .position(|v| *v == app_cfg.backdrop_intensity)
                    .unwrap_or(2);
                let c = app_cfg.clone();
                let view = cx.weak_entity();
                shell::segmented_bar("backdrop-intensity-seg", &labels, sel, move |ix, w, cx| {
                    if let Some(val) = vals.get(ix) {
                        let mut next = c.clone();
                        next.backdrop_intensity = (*val).to_owned();
                        let _ = view.update(cx, |v, cx| {
                            v.save_and_apply_appearance(
                                next,
                                AppearanceSaveKind::Appearance,
                                false,
                                w,
                                cx,
                            );
                        });
                    }
                })
            },
            false,
            cx,
        ))
        .child(card_row(
            "诗词印章与装饰",
            "控制朱文/白文双框方印、名句题款、丹青装裱顶部光丝与金石微角饰显隐。",
            {
                let c = app_cfg.clone();
                Switch::new("sw-theme-ornaments")
                    .checked(app_cfg.show_theme_ornaments)
                    .on_change(cx.listener(move |v, on: &bool, w, cx| {
                        let mut next = c.clone();
                        next.show_theme_ornaments = *on;
                        v.save_and_apply_appearance(
                            next,
                            AppearanceSaveKind::Appearance,
                            false,
                            w,
                            cx,
                        );
                    }))
            },
            true,
            cx,
        ));

        let shell_prefs = self.app_prefs.shell.clone();
        let startup_card = card(
            "启动、退出与通知",
            Some("控制应用启动落点、退出时活跃终端/服务的默认处置方式，以及通知中心显示策略。"),
            None,
            cx,
        )
        .child(card_row(
            "启动视图模式",
            "选择打开工作区时恢复上次停留视图，还是始终进入下方指定的默认首页。",
            {
                let vals = ["restore_last", "default_view"];
                let sel = usize::from(shell_prefs.startup_view_mode == "default_view");
                let owner = cx.weak_entity();
                shell::segmented_bar(
                    "startup-mode-seg",
                    &["恢复上次视图", "始终打开默认首页"],
                    sel,
                    move |ix, _, cx| {
                        if let Some(val) = vals.get(ix) {
                            let mode = (*val).to_owned();
                            let _ = owner.update(cx, |v, cx| {
                                let mut next = v.app_prefs.clone();
                                next.shell.startup_view_mode = mode;
                                v.save_app_prefs(next, cx);
                                cx.notify();
                            });
                        }
                    },
                )
            },
            false,
            cx,
        ))
        .child(card_row(
            "默认首页",
            "新建工作区或「始终打开默认首页」时优先进入的一级视图。",
            {
                let keys = ["overview", "work", "git", "ops", "documents", "mcp"];
                let labels = ["总览", "需求", "Git", "运维", "文档", "MCP"];
                let sel = keys.iter().position(|k| *k == cur_view).unwrap_or(0);
                let view = cx.weak_entity();
                shell::segmented_bar("default-view-seg", &labels, sel, move |ix, _, cx| {
                    if let Some(k) = keys.get(ix) {
                        let key = (*k).to_owned();
                        let _ = view.update(cx, |v, cx| {
                            let mut next = v.app_prefs.clone();
                            next.shell.default_view = key;
                            v.save_app_prefs(next, cx);
                            cx.notify();
                        });
                    }
                })
            },
            false,
            cx,
        ))
        .child(card_row(
            "退出时运行中服务处置",
            "存在活跃终端或常驻服务时，关闭窗口的默认行为。",
            {
                let vals = ["ask", "save_and_stop", "stop_only"];
                let labels = ["每次询问", "保存快照并停止", "直接停止"];
                let sel = vals
                    .iter()
                    .position(|v| *v == shell_prefs.quit_with_active_sessions)
                    .unwrap_or(0);
                let owner = cx.weak_entity();
                shell::segmented_bar("quit-session-seg", &labels, sel, move |ix, _, cx| {
                    if let Some(val) = vals.get(ix) {
                        let mode = (*val).to_owned();
                        let _ = owner.update(cx, |v, cx| {
                            let mut next = v.app_prefs.clone();
                            next.shell.quit_with_active_sessions = mode;
                            v.save_app_prefs(next, cx);
                            cx.notify();
                        });
                    }
                })
            },
            false,
            cx,
        ))
        .child(card_row(
            "启动自动恢复会话",
            "打开工作区时自动按上次退出保存的快照恢复后台终端与服务。",
            Switch::new("sw-auto-restore-bg")
                .checked(shell_prefs.auto_restore_bg_sessions)
                .on_change(cx.listener(|v, on: &bool, _, cx| {
                    let mut next = v.app_prefs.clone();
                    next.shell.auto_restore_bg_sessions = *on;
                    v.save_app_prefs(next, cx);
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "通知时间使用本机时区",
            "开启后按系统本地时区展示通知时间戳，关闭则统一显示 UTC。",
            Switch::new("sw-notify-local-tz")
                .checked(shell_prefs.notify_use_local_time)
                .on_change(cx.listener(|v, on: &bool, _, cx| {
                    let mut next = v.app_prefs.clone();
                    next.shell.notify_use_local_time = *on;
                    v.save_app_prefs(next, cx);
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "通知历史保留条数",
            "限制右上角通知中心保留的历史消息上限，避免长时间运行占用过多内存。",
            {
                let vals = [20usize, 60, 100, 200];
                let sel = vals.iter().position(|&n| n == shell_prefs.notify_max_items);
                let owner = cx.weak_entity();
                shell::segmented_bar_opt(
                    "notify-max-seg",
                    &["20 条", "60 条", "100 条", "200 条"],
                    sel,
                    move |ix, _, cx| {
                        let max_items = vals[ix];
                        let _ = owner.update(cx, |v, cx| {
                            let mut next = v.app_prefs.clone();
                            next.shell.notify_max_items = max_items;
                            v.save_app_prefs(next, cx);
                            cx.notify();
                        });
                    },
                )
            },
            true,
            cx,
        ));

        let capsule_card = card(
            "通知胶囊与动效",
            Some("右上角胶囊与通知中心承载全部回执与告警，零打断式弹窗。"),
            None,
            cx,
        )
        .child(card_row(
            "胶囊形状",
            "在经典圆润药丸胶囊与利落圆角方形胶囊之间切换。",
            {
                let vals = ["pill", "square"];
                let labels = ["圆形胶囊", "方形胶囊"];
                let sel = usize::from(app_cfg.capsule_shape == "square");
                let c = app_cfg.clone();
                let view = cx.weak_entity();
                shell::segmented_bar("cap-shape-seg", &labels, sel, move |ix, w, cx| {
                    if let Some(val) = vals.get(ix) {
                        let mut next = c.clone();
                        next.capsule_shape = (*val).to_owned();
                        let _ = view.update(cx, |v, cx| {
                            v.save_and_apply_appearance(
                                next,
                                AppearanceSaveKind::Appearance,
                                false,
                                w,
                                cx,
                            );
                        });
                    }
                })
            },
            false,
            cx,
        ))
        .child(card_row(
            "表面材质",
            "调整胶囊底色与描边的对比强度。",
            {
                let vals = ["subtle", "tinted", "solid"];
                let labels = ["简洁玉质", "柔和渐变", "深邃釉面"];
                let sel = vals
                    .iter()
                    .position(|v| *v == app_cfg.capsule_surface)
                    .unwrap_or(0);
                let c = app_cfg.clone();
                let view = cx.weak_entity();
                shell::segmented_bar("cap-surface-seg", &labels, sel, move |ix, w, cx| {
                    if let Some(val) = vals.get(ix) {
                        let mut next = c.clone();
                        next.capsule_surface = (*val).to_owned();
                        let _ = view.update(cx, |v, cx| {
                            v.save_and_apply_appearance(
                                next,
                                AppearanceSaveKind::Appearance,
                                false,
                                w,
                                cx,
                            );
                        });
                    }
                })
            },
            false,
            cx,
        ))
        .child(card_row(
            "胶囊主题色",
            "选择诗词语义配色或填写自定义 #RRGGBB 十六进制色值。",
            {
                let mut row = h_flex().gap_1p5().flex_wrap().items_center();
                for (key, lbl, swatch_color) in crate::themes::capsule_swatch_entries(cx) {
                    let active = app_cfg.capsule_color == key;
                    let c = app_cfg.clone();
                    let k_str = key.to_owned();
                    row = row.child(
                        h_flex()
                            .id(SharedString::from(format!("cap-color-{key}")))
                            .h(px(24.))
                            .px_2()
                            .gap_1()
                            .items_center()
                            .rounded_full()
                            .border_1()
                            .border_color(if active {
                                cx.theme().primary
                            } else {
                                cx.theme().border.opacity(0.8)
                            })
                            .bg(if active {
                                cx.theme().primary.opacity(0.12)
                            } else {
                                shell::elevated_bg(cx)
                            })
                            .text_xs()
                            .cursor_pointer()
                            .when_some(swatch_color, |el, color| {
                                el.child(div().size(px(10.)).rounded_full().bg(color))
                            })
                            .child(lbl)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let mut next = c.clone();
                                next.capsule_color = k_str.clone();
                                v.save_and_apply_appearance(
                                    next,
                                    AppearanceSaveKind::Appearance,
                                    false,
                                    w,
                                    cx,
                                );
                            })),
                    );
                }
                if let Some(hex_in) = &capsule_hex_input {
                    let c_hex = app_cfg.clone();
                    let hi = hex_in.clone();
                    row = row
                        .child(div().w(px(92.)).child(Input::new(hex_in).xsmall()))
                        .child(
                            Button::new("cap-color-apply-hex")
                                .xsmall()
                                .outline()
                                .label("应用")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let val = hi.read(cx).value().trim().to_owned();
                                    let mut next = c_hex.clone();
                                    if shell::parse_hex_rgb(&val).is_some() {
                                        next.capsule_color = "custom".into();
                                        next.capsule_custom_hex = if val.starts_with('#') {
                                            val
                                        } else {
                                            format!("#{val}")
                                        };
                                        v.save_and_apply_appearance(
                                            next,
                                            AppearanceSaveKind::Appearance,
                                            true,
                                            w,
                                            cx,
                                        );
                                    } else {
                                        cx.emit(WorkspaceEvent::Notify {
                                            level: spatial::NotifyLevel::Warning,
                                            title: "色值格式无效".into(),
                                            message: "请输入 6 位十六进制颜色，例如 #6366f1。"
                                                .into(),
                                            action: spatial::NotifyAction::None,
                                        });
                                    }
                                })),
                        );
                }
                row
            },
            false,
            cx,
        ))
        .child(card_row(
            "默认宽度",
            "调节顶栏右上角胶囊空闲态宽度，播报消息时临界阻尼展宽。",
            {
                let vals = ["compact", "standard", "wide"];
                let labels = ["紧凑", "标准", "宽幅"];
                let sel = vals
                    .iter()
                    .position(|v| *v == app_cfg.island_width)
                    .unwrap_or(1);
                let c = app_cfg.clone();
                let view = cx.weak_entity();
                shell::segmented_bar("island-w-seg", &labels, sel, move |ix, w, cx| {
                    if let Some(val) = vals.get(ix) {
                        let mut next = c.clone();
                        next.island_width = (*val).to_owned();
                        let _ = view.update(cx, |v, cx| {
                            v.save_and_apply_appearance(
                                next,
                                AppearanceSaveKind::Appearance,
                                false,
                                w,
                                cx,
                            );
                        });
                    }
                })
            },
            false,
            cx,
        ))
        .child(card_row(
            "播报自动收起时长",
            "高亮提示在胶囊内停留的秒数，设为「常驻」需手动展开或关闭。",
            {
                let vals = [3u8, 5, 8, 0];
                let labels = ["3 秒", "5 秒", "8 秒", "常驻"];
                let sel = vals
                    .iter()
                    .position(|s| *s == app_cfg.capsule_duration_secs);
                let c = app_cfg.clone();
                let view = cx.weak_entity();
                shell::segmented_bar_opt("cap-dur-seg", &labels, sel, move |ix, w, cx| {
                    if let Some(secs) = vals.get(ix) {
                        let mut next = c.clone();
                        next.capsule_duration_secs = *secs;
                        let _ = view.update(cx, |v, cx| {
                            v.save_and_apply_appearance(
                                next,
                                AppearanceSaveKind::Appearance,
                                false,
                                w,
                                cx,
                            );
                        });
                    }
                })
            },
            false,
            cx,
        ))
        .child(card_row(
            "动效预览",
            "立即在右上角信息胶囊触发不同语义级别的播报动画。",
            h_flex()
                .gap_1p5()
                .items_center()
                .child(
                    Button::new("cap-test-ok")
                        .xsmall()
                        .outline()
                        .label("测试成功")
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(WorkspaceEvent::Notify {
                                level: spatial::NotifyLevel::Success,
                                title: "测试成功".into(),
                                message: "右上角信息胶囊已切换为当前配置的外观与弹簧动画。".into(),
                                action: spatial::NotifyAction::None,
                            });
                        })),
                )
                .child(
                    Button::new("cap-test-warn")
                        .xsmall()
                        .outline()
                        .label("测试警告")
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(WorkspaceEvent::Notify {
                                level: spatial::NotifyLevel::Warning,
                                title: "测试警告".into(),
                                message: "点击胶囊可展开完整详情、复制全文或查看实时活动。".into(),
                                action: spatial::NotifyAction::None,
                            });
                        })),
                )
                .child(
                    Button::new("cap-test-err")
                        .xsmall()
                        .outline()
                        .label("测试错误")
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(WorkspaceEvent::Notify {
                                level: spatial::NotifyLevel::Error,
                                title: "测试错误".into(),
                                message: "示例异常消息：非阻塞提示不会再弹出打断操作的消息窗口。"
                                    .into(),
                                action: spatial::NotifyAction::OpenCicd,
                            });
                        })),
                ),
            true,
            cx,
        ));

        let perf_card = card(
            "本机性能预算",
            Some("适配当前机器内存与磁盘 I/O，立即生效。"),
            None,
            cx,
        )
        .child(card_row(
            "补丁缓存上限",
            "单个工作区只读差异内存缓存额度，超出自动 LRU 淘汰。",
            {
                let cur_idx = [8usize, 12, 24, 48].iter().position(|&m| m == cur_mb);
                let owner = cx.weak_entity();
                shell::segmented_bar_opt(
                    "cb-seg",
                    &["8 MB", "12 MB", "24 MB", "48 MB"],
                    cur_idx,
                    move |ix, _, cx| {
                        let mb = [8usize, 12, 24, 48][ix];
                        let _ = owner.update(cx, |v, cx| {
                            v.ui_state.cache_budget_mb = mb;
                            v.git_cache.set_budget_mb(mb);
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
            "后台读取并发",
            "限制同时执行的只读 Git 与文件读取任务槽位。",
            {
                let cur_idx = [2usize, 3, 4].iter().position(|&c| c == cur_c);
                let owner = cx.weak_entity();
                shell::segmented_bar_opt(
                    "cc-seg",
                    &["2 路", "3 路", "4 路"],
                    cur_idx,
                    move |ix, _, cx| {
                        let c = [2usize, 3, 4][ix];
                        let _ = owner.update(cx, |v, cx| {
                            v.ui_state.read_concurrency = c;
                            v.ws_limiter.set_max_concurrent(c);
                            v.persist_ui_state(cx);
                            cx.notify();
                        });
                    },
                )
            },
            true,
            cx,
        ));

        let ui_default_label = if cfg!(target_os = "macos") {
            "系统默认 (PingFang SC)"
        } else {
            "系统默认"
        };
        let ui_font_cur = if app_cfg.ui_font_family.is_empty() {
            ui_default_label.to_owned()
        } else {
            app_cfg.ui_font_family.clone()
        };
        let code_font_cur = if app_cfg.code_font_family.is_empty() {
            "Menlo（默认）".to_owned()
        } else {
            app_cfg.code_font_family.clone()
        };
        let ui_presets: Vec<&'static str> = [
            "PingFang SC",
            "Hiragino Sans GB",
            "SF Pro",
            "Helvetica Neue",
            "Noto Sans SC",
        ]
        .into_iter()
        .filter(|name| installed_fonts.iter().any(|f| f.eq_ignore_ascii_case(name)))
        .collect();
        let code_presets: Vec<&'static str> = [
            "JetBrains Mono",
            "Fira Code",
            "Cascadia Code",
            "SF Mono",
            "Menlo",
            "Monaco",
            "Hack",
            "Source Code Pro",
            "Maple Mono",
            "Sarasa Mono SC",
            "MesloLGS NF",
        ]
        .into_iter()
        .filter(|name| installed_fonts.iter().any(|f| f.eq_ignore_ascii_case(name)))
        .collect();
        let best_mono = ["JetBrains Mono", "SF Mono", "Fira Code", "Menlo"]
            .into_iter()
            .find(|name| installed_fonts.iter().any(|f| f.eq_ignore_ascii_case(name)))
            .unwrap_or("Menlo")
            .to_owned();
        let best_ui = if cfg!(target_os = "macos") {
            "PingFang SC"
        } else {
            ""
        };
        let display_presets: Vec<(&str, &str, u16, u16, &str, &str)> = vec![
            (
                "clarity-balanced",
                "清晰平衡（推荐）",
                14,
                13,
                "crisp",
                "normal",
            ),
            ("clarity-external", "外接屏抗发虚", 14, 13, "high", "medium"),
            ("clarity-compact", "紧凑高密度", 13, 12, "crisp", "normal"),
            ("clarity-large", "大字护眼", 15, 14, "high", "normal"),
        ];
        let owner_font = cx.weak_entity();
        let cfg_ui_menu = app_cfg.clone();
        let cfg_code_menu = app_cfg.clone();
        let fonts_ui = installed_fonts.clone();
        let fonts_code = installed_fonts;
        let cfg_ui_apply = app_cfg.clone();
        let cfg_code_apply = app_cfg.clone();
        let ui_in_apply = ui_font_input.clone();
        let code_in_apply = code_font_input.clone();
        let ui_sz = app_cfg.ui_font_size;
        let code_sz = app_cfg.code_font_size;
        let cur_clarity = app_cfg.text_clarity.clone();
        let cur_weight = app_cfg.ui_font_weight.clone();
        let cur_theme_preset = app_cfg.theme_preset.clone();
        let cur_island_width = app_cfg.island_width.clone();
        let cur_cap_shape = app_cfg.capsule_shape.clone();
        let cur_cap_color = app_cfg.capsule_color.clone();
        let cur_cap_hex = app_cfg.capsule_custom_hex.clone();
        let cur_cap_surface = app_cfg.capsule_surface.clone();
        let cur_cap_dur = app_cfg.capsule_duration_secs;
        let cur_backdrop_intensity = app_cfg.backdrop_intensity.clone();
        let cur_show_ornaments = app_cfg.show_theme_ornaments;
        let cfg_ui_dec = app_cfg.clone();
        let cfg_ui_inc = app_cfg.clone();
        let cfg_code_dec = app_cfg.clone();
        let cfg_code_inc = app_cfg.clone();

        let font_card = card(
            "字体与字号",
            Some("全局应用于全部工作区：支持清晰显示预设、对比度与字重增强，代码字体同步作用于差异、预览、文档与终端。"),
            Some(
                Button::new("font-reset-default")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("rotate-ccw").size(px(12.)))
                    .label("恢复默认")
                    .tooltip("仅重置字体、字号、清晰度与字重，保留当前主题与胶囊设置")
                    .on_click(cx.listener(|v, _, w, cx| {
                        let def = gitspace_workspace::AppearanceConfig::default();
                        let mut next = v
                            .settings
                            .as_ref()
                            .map(|s| s.appearance.clone())
                            .unwrap_or_default();
                        next.ui_font_family = def.ui_font_family;
                        next.ui_font_size = def.ui_font_size;
                        next.code_font_family = def.code_font_family;
                        next.code_font_size = def.code_font_size;
                        next.text_clarity = def.text_clarity;
                        next.ui_font_weight = def.ui_font_weight;
                        v.save_and_apply_appearance(next, AppearanceSaveKind::Font, true, w, cx);
                    }))
                    .into_any_element(),
            ),
            cx,
        )
        .child(card_row(
            "清晰显示预设",
            "一键切换字号、字体、文字对比度与字重组合（外接 1080P/2K 屏推荐「外接屏抗发虚」）。",
            {
                let mut row = h_flex().gap_1p5().flex_wrap().items_center();
                for (pid, label, u_sz, c_sz, clarity, weight) in display_presets {
                    let is_active = app_cfg.ui_font_size == u_sz
                        && app_cfg.code_font_size == c_sz
                        && app_cfg.text_clarity == clarity
                        && app_cfg.ui_font_weight == weight;
                    let ui_fam = best_ui.to_owned();
                    let code_fam = best_mono.clone();
                    let cl = clarity.to_owned();
                    let wt = weight.to_owned();
                    let tp = cur_theme_preset.clone();
                    let iw = cur_island_width.clone();
                    let cs = cur_cap_shape.clone();
                    let cc = cur_cap_color.clone();
                    let ch = cur_cap_hex.clone();
                    let csf = cur_cap_surface.clone();
                    let bi = cur_backdrop_intensity.clone();
                    row = row.child(
                        Button::new(pid)
                            .xsmall()
                            .when(is_active, |b| b.primary())
                            .when(!is_active, |b| b.outline())
                            .label(label)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let next = gitspace_workspace::AppearanceConfig {
                                    schema_version: 1,
                                    ui_font_family: ui_fam.clone(),
                                    ui_font_size: u_sz,
                                    code_font_family: code_fam.clone(),
                                    code_font_size: c_sz,
                                    text_clarity: cl.clone(),
                                    ui_font_weight: wt.clone(),
                                    theme_preset: tp.clone(),
                                    island_width: iw.clone(),
                                    capsule_shape: cs.clone(),
                                    capsule_color: cc.clone(),
                                    capsule_custom_hex: ch.clone(),
                                    capsule_surface: csf.clone(),
                                    capsule_duration_secs: cur_cap_dur,
                                    backdrop_intensity: bi.clone(),
                                    show_theme_ornaments: cur_show_ornaments,
                                };
                                v.save_and_apply_appearance(
                                    next,
                                    AppearanceSaveKind::Font,
                                    true,
                                    w,
                                    cx,
                                );
                            })),
                    );
                }
                row
            },
            false,
            cx,
        ))
        .child(card_row(
            "文字清晰度",
            "加深正文、次要说明与分割线对比度，改善浅灰字发虚或看不清的问题。",
            {
                let vals = ["standard", "crisp", "high"];
                let cur_idx = vals.iter().position(|&v| v == cur_clarity).unwrap_or(1);
                let c = app_cfg.clone();
                let owner = cx.weak_entity();
                shell::segmented_bar(
                    "clarity-seg",
                    &["标准", "清晰锐利", "高对比"],
                    cur_idx,
                    move |ix, w, cx| {
                        let mut next = c.clone();
                        next.text_clarity = vals[ix].to_owned();
                        let _ = owner.update(cx, |v, cx| {
                            v.save_and_apply_appearance(
                                next,
                                AppearanceSaveKind::Font,
                                false,
                                w,
                                cx,
                            );
                        });
                    },
                )
            },
            false,
            cx,
        ))
        .child(card_row(
            "页面字重",
            "中等加粗可提升 1080P/2K 非视网膜外接显示器上的笔画锐利度。",
            {
                let vals = ["normal", "medium"];
                let cur_idx = vals.iter().position(|&v| v == cur_weight).unwrap_or(0);
                let c = app_cfg.clone();
                let owner = cx.weak_entity();
                shell::segmented_bar(
                    "ui-wt-seg",
                    &["标准", "中等加粗"],
                    cur_idx,
                    move |ix, w, cx| {
                        let mut next = c.clone();
                        next.ui_font_weight = vals[ix].to_owned();
                        let _ = owner.update(cx, |v, cx| {
                            v.save_and_apply_appearance(
                                next,
                                AppearanceSaveKind::Font,
                                false,
                                w,
                                cx,
                            );
                        });
                    },
                )
            },
            false,
            cx,
        ))
        .child(card_row(
            "页面字体",
            "支持下拉选择本机已安装字体，或在右侧输入自定义字体族名后点击应用。",
            h_flex()
                .gap_1p5()
                .items_center()
                .when_some(ui_font_input.clone(), |row, input| {
                    row.child(div().w(px(180.)).child(Input::new(&input).xsmall()))
                })
                .child(
                    Button::new("ui-font-apply")
                        .xsmall()
                        .outline()
                        .label("应用")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if let Some(inp) = &ui_in_apply {
                                let mut next = cfg_ui_apply.clone();
                                next.ui_font_family = inp.read(cx).value().trim().to_owned();
                                v.save_and_apply_appearance(
                                    next,
                                    AppearanceSaveKind::Font,
                                    true,
                                    w,
                                    cx,
                                );
                            }
                        })),
                )
                .child(
                    Button::new("ui-font-pick")
                        .xsmall()
                        .outline()
                        .label(ui_font_cur)
                        .child(shell::icon("chevron-down").size(px(12.)))
                        .dropdown_menu(move |mut menu, _, _| {
                            let o_def = owner_font.clone();
                            let c_def = cfg_ui_menu.clone();
                            menu = menu.item(
                                PopupMenuItem::new(ui_default_label)
                                    .checked(c_def.ui_font_family.is_empty())
                                    .on_click(move |_, w, cx| {
                                        let mut next = c_def.clone();
                                        next.ui_font_family.clear();
                                        let _ = o_def.update(cx, |v, cx| {
                                            v.save_and_apply_appearance(
                                                next,
                                                AppearanceSaveKind::Font,
                                                true,
                                                w,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                            if !ui_presets.is_empty() {
                                menu = menu.separator();
                                for name in &ui_presets {
                                    let o = owner_font.clone();
                                    let c = cfg_ui_menu.clone();
                                    let nm = (*name).to_owned();
                                    let is_cur = c.ui_font_family.eq_ignore_ascii_case(&nm);
                                    menu = menu.item(
                                        PopupMenuItem::new(nm.clone())
                                            .checked(is_cur)
                                            .on_click(move |_, w, cx| {
                                                let mut next = c.clone();
                                                next.ui_font_family = nm.clone();
                                                let _ = o.update(cx, |v, cx| {
                                                    v.save_and_apply_appearance(
                                                        next,
                                                        AppearanceSaveKind::Font,
                                                        true,
                                                        w,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    );
                                }
                            }
                            if !fonts_ui.is_empty() {
                                menu = menu.separator();
                                for name in fonts_ui.iter() {
                                    let o = owner_font.clone();
                                    let c = cfg_ui_menu.clone();
                                    let nm = name.clone();
                                    let is_cur = c.ui_font_family.eq_ignore_ascii_case(&nm);
                                    menu = menu.item(
                                        PopupMenuItem::new(nm.clone())
                                            .checked(is_cur)
                                            .on_click(move |_, w, cx| {
                                                let mut next = c.clone();
                                                next.ui_font_family = nm.clone();
                                                let _ = o.update(cx, |v, cx| {
                                                    v.save_and_apply_appearance(
                                                        next,
                                                        AppearanceSaveKind::Font,
                                                        true,
                                                        w,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    );
                                }
                            }
                            menu.scrollable(true).max_h(px(340.))
                        }),
                ),
            false,
            cx,
        ))
        .child(card_row(
            "页面字号",
            "范围 11–18 px，调整后实时同步窗口文字与根 rem 比例。",
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            Button::new("ui-size-dec")
                                .xsmall()
                                .outline()
                                .icon(shell::icon("minus").size(px(12.)))
                                .disabled(ui_sz <= 11)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let mut next = cfg_ui_dec.clone();
                                    next.ui_font_size = next.ui_font_size.saturating_sub(1).clamp(11, 18);
                                    v.save_and_apply_appearance(
                                        next,
                                        AppearanceSaveKind::Font,
                                        false,
                                        w,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            div()
                                .min_w(px(46.))
                                .text_center()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .child(format!("{ui_sz} px")),
                        )
                        .child(
                            Button::new("ui-size-inc")
                                .xsmall()
                                .outline()
                                .icon(shell::icon("plus").size(px(12.)))
                                .disabled(ui_sz >= 18)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let mut next = cfg_ui_inc.clone();
                                    next.ui_font_size = next.ui_font_size.saturating_add(1).clamp(11, 18);
                                    v.save_and_apply_appearance(
                                        next,
                                        AppearanceSaveKind::Font,
                                        false,
                                        w,
                                        cx,
                                    );
                                })),
                        ),
                )
                .child({
                    let sizes = [12u16, 13, 14, 15, 16];
                    let cur_idx = sizes.iter().position(|&s| s == ui_sz);
                    let c = app_cfg.clone();
                    let owner = cx.weak_entity();
                    shell::segmented_bar_opt(
                        "ui-sz-seg",
                        &["12", "13", "14", "15", "16"],
                        cur_idx,
                        move |ix, w, cx| {
                            let mut next = c.clone();
                            next.ui_font_size = sizes[ix];
                            let _ = owner.update(cx, |v, cx| {
                                v.save_and_apply_appearance(
                                    next,
                                    AppearanceSaveKind::Font,
                                    false,
                                    w,
                                    cx,
                                );
                            });
                        },
                    )
                }),
            false,
            cx,
        ))
        .child(card_row(
            "代码字体",
            "推荐编程等宽字体（如 JetBrains Mono、Fira Code、Menlo、SF Mono）。",
            {
                let owner_cf = cx.weak_entity();
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .when_some(code_font_input.clone(), |row, input| {
                        row.child(div().w(px(180.)).child(Input::new(&input).xsmall()))
                    })
                    .child(
                        Button::new("code-font-apply")
                            .xsmall()
                            .outline()
                            .label("应用")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if let Some(inp) = &code_in_apply {
                                    let mut next = cfg_code_apply.clone();
                                    next.code_font_family = inp.read(cx).value().trim().to_owned();
                                    v.save_and_apply_appearance(
                                        next,
                                        AppearanceSaveKind::Font,
                                        true,
                                        w,
                                        cx,
                                    );
                                }
                            })),
                    )
                    .child(
                        Button::new("code-font-pick")
                            .xsmall()
                            .outline()
                            .label(code_font_cur)
                            .child(shell::icon("chevron-down").size(px(12.)))
                            .dropdown_menu(move |mut menu, _, _| {
                                let o_def = owner_cf.clone();
                                let c_def = cfg_code_menu.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("系统默认 (Menlo)")
                                        .checked(c_def.code_font_family.is_empty())
                                        .on_click(move |_, w, cx| {
                                            let mut next = c_def.clone();
                                            next.code_font_family.clear();
                                            let _ = o_def.update(cx, |v, cx| {
                                                v.save_and_apply_appearance(
                                                    next,
                                                    AppearanceSaveKind::Font,
                                                    true,
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                                if !code_presets.is_empty() {
                                    menu = menu.separator();
                                    for name in &code_presets {
                                        let o = owner_cf.clone();
                                        let c = cfg_code_menu.clone();
                                        let nm = (*name).to_owned();
                                        let is_cur = c.code_font_family.eq_ignore_ascii_case(&nm);
                                        menu = menu.item(
                                            PopupMenuItem::new(nm.clone())
                                                .checked(is_cur)
                                                .on_click(move |_, w, cx| {
                                                    let mut next = c.clone();
                                                    next.code_font_family = nm.clone();
                                                    let _ = o.update(cx, |v, cx| {
                                                        v.save_and_apply_appearance(
                                                            next,
                                                            AppearanceSaveKind::Font,
                                                            true,
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        );
                                    }
                                }
                                if !fonts_code.is_empty() {
                                    menu = menu.separator();
                                    for name in fonts_code.iter() {
                                        let o = owner_cf.clone();
                                        let c = cfg_code_menu.clone();
                                        let nm = name.clone();
                                        let is_cur = c.code_font_family.eq_ignore_ascii_case(&nm);
                                        menu = menu.item(
                                            PopupMenuItem::new(nm.clone())
                                                .checked(is_cur)
                                                .on_click(move |_, w, cx| {
                                                    let mut next = c.clone();
                                                    next.code_font_family = nm.clone();
                                                    let _ = o.update(cx, |v, cx| {
                                                        v.save_and_apply_appearance(
                                                            next,
                                                            AppearanceSaveKind::Font,
                                                            true,
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        );
                                    }
                                }
                                menu.scrollable(true).max_h(px(340.))
                            }),
                    )
            },
            false,
            cx,
        ))
        .child(card_row(
            "代码字号",
            "范围 10–20 px，实时作用于差异视图、文件预览、文档代码与内置终端。",
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            Button::new("code-size-dec")
                                .xsmall()
                                .outline()
                                .icon(shell::icon("minus").size(px(12.)))
                                .disabled(code_sz <= 10)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let mut next = cfg_code_dec.clone();
                                    next.code_font_size = next.code_font_size.saturating_sub(1).clamp(10, 20);
                                    v.save_and_apply_appearance(
                                        next,
                                        AppearanceSaveKind::Font,
                                        false,
                                        w,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            div()
                                .min_w(px(46.))
                                .text_center()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .child(format!("{code_sz} px")),
                        )
                        .child(
                            Button::new("code-size-inc")
                                .xsmall()
                                .outline()
                                .icon(shell::icon("plus").size(px(12.)))
                                .disabled(code_sz >= 20)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let mut next = cfg_code_inc.clone();
                                    next.code_font_size = next.code_font_size.saturating_add(1).clamp(10, 20);
                                    v.save_and_apply_appearance(
                                        next,
                                        AppearanceSaveKind::Font,
                                        false,
                                        w,
                                        cx,
                                    );
                                })),
                        ),
                )
                .child({
                    let sizes = [11u16, 12, 13, 14, 15, 16];
                    let cur_idx = sizes.iter().position(|&s| s == code_sz);
                    let c = app_cfg.clone();
                    let owner = cx.weak_entity();
                    shell::segmented_bar_opt(
                        "code-sz-seg",
                        &["11", "12", "13", "14", "15", "16"],
                        cur_idx,
                        move |ix, w, cx| {
                            let mut next = c.clone();
                            next.code_font_size = sizes[ix];
                            let _ = owner.update(cx, |v, cx| {
                                v.save_and_apply_appearance(
                                    next,
                                    AppearanceSaveKind::Font,
                                    false,
                                    w,
                                    cx,
                                );
                            });
                        },
                    )
                }),
            false,
            cx,
        ))
        .child(
            v_flex()
                .px_4()
                .py_3()
                .gap_2()
                .bg(cx.theme().muted.opacity(0.32))
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .font_family(cx.theme().font_family.clone())
                                .text_size(cx.theme().font_size)
                                .font_weight(WorkspacePreview::current_ui_font_weight(cx))
                                .text_color(cx.theme().foreground)
                                .child("界面正文预览：变更文件清晰区分新增与修改，文字边缘锐利易读。"),
                        )
                        .child(
                            div()
                                .font_family(cx.theme().font_family.clone())
                                .text_xs()
                                .font_weight(WorkspacePreview::current_ui_font_weight(cx))
                                .text_color(cx.theme().muted_foreground)
                                .child("次要说明预览：当前文字清晰度与对比度会同步作用于分支名、路径、状态栏与卡片元信息。"),
                        ),
                )
                .child(
                    v_flex()
                        .px_3()
                        .py_2()
                        .gap(px(2.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(shell::elevated_bg(cx))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(cx.theme().mono_font_size)
                        .child(
                            h_flex()
                                .gap_3()
                                .child(
                                    div()
                                        .w(px(20.))
                                        .text_right()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("1"),
                                )
                                .child("pub fn copy_selection(text: &str) -> usize {"),
                        )
                        .child(
                            h_flex()
                                .gap_3()
                                .bg(cx.theme().success.opacity(0.12))
                                .child(
                                    div()
                                        .w(px(20.))
                                        .text_right()
                                        .text_color(cx.theme().success)
                                        .child("+"),
                                )
                                .child("    let chars = text.chars().count(); // 0123456789 Il1 O0"),
                        )
                        .child(
                            h_flex()
                                .gap_3()
                                .child(
                                    div()
                                        .w(px(20.))
                                        .text_right()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("3"),
                                )
                                .child("    chars"),
                        ),
                ),
        );

        scroll_column(
            "settings-appearance",
            vec![
                theme_card.into_any_element(),
                startup_card.into_any_element(),
                capsule_card.into_any_element(),
                font_card.into_any_element(),
                perf_card.into_any_element(),
            ],
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AppearanceSaveKind, appearance_error_prefix, appearance_success_receipt,
        persist_global_appearance,
    };
    use gitspace_application::{Catalog, Registration, Registry, WorkspaceRef, review::Uuid};
    use gitspace_domain::{CheckoutIdentity, DirectoryIdentity, RepoKey, WorkspaceKey};
    use gitspace_workspace::{AppearanceConfig, LocalRegistry};
    use std::{fs, io, path::PathBuf};

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn dir_identity(path: &std::path::Path) -> io::Result<DirectoryIdentity> {
        let canon = path.canonicalize()?;
        let meta = canon.symlink_metadata()?;
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            meta.ino()
        };
        #[cfg(not(unix))]
        let inode = 0;
        Ok(DirectoryIdentity {
            path: canon,
            inode,
            created: meta.created().ok(),
        })
    }

    /// 回归测试：切换主题/外观/字体均须通过非受限全局句柄持久化，且错误与回执文案精准对应触发项。
    #[::core::prelude::v1::test]
    fn persist_global_appearance_succeeds_under_scoped_workspace_and_matches_error_labels()
    -> io::Result<()> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let temp = TempDir(std::env::temp_dir().join(format!(
            "gitspace-appearance-test-{}-{stamp}",
            std::process::id()
        )));
        let ws_dir = temp.0.join("Volumes/ext-disk/workspace");
        let git_dir = ws_dir.join("app/.git");
        fs::create_dir_all(&git_dir)?;
        let ws_canon = ws_dir.canonicalize()?;
        let git_canon = git_dir.canonicalize()?;
        let db = LocalRegistry::at(temp.0.join("registry"));
        let key = WorkspaceKey::fresh();
        let entry = WorkspaceRef {
            key,
            root: dir_identity(&ws_canon)?,
            version: Uuid::new_v4(),
        };
        let profile = Registration {
            workspace: entry.clone(),
            repositories: vec![CheckoutIdentity {
                repo: RepoKey {
                    workspace: key,
                    common: dir_identity(&git_canon)?,
                },
                git_dir: git_canon,
                relative_path: PathBuf::from("app"),
            }],
        };
        let mut catalog = Catalog::default();
        catalog.workspaces.push(entry.clone());
        catalog.active = Some(key);
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;

        let scoped = db.scoped(entry);
        let cfg = AppearanceConfig {
            theme_preset: "loushan-ink".into(),
            ui_font_size: 14,
            code_font_size: 13,
            ..AppearanceConfig::default()
        };

        // registry 初始化失败时应明确报错且前缀精准，不得静默吞错或误报字体配置失败。
        let reg_err: Result<LocalRegistry, String> = Err("数据目录不可用".into());
        let theme_err =
            persist_global_appearance(&reg_err, &cfg, &AppearanceSaveKind::Theme("娄山关".into()));
        assert_eq!(
            theme_err.err().as_deref(),
            Some("保存主题配置失败 · 数据目录不可用")
        );

        // 若误传受限句柄，各类别错误前缀均与触发项一致。
        let scoped_res = Ok(scoped);
        for (kind, prefix) in [
            (
                AppearanceSaveKind::Theme("娄山关".into()),
                "保存主题配置失败",
            ),
            (AppearanceSaveKind::Appearance, "保存外观与通知胶囊配置失败"),
            (AppearanceSaveKind::Font, "保存字体配置失败"),
        ] {
            let err = persist_global_appearance(&scoped_res, &cfg, &kind)
                .err()
                .ok_or_else(|| io::Error::other("expected scoped handle error"))?;
            assert!(err.starts_with(prefix), "unexpected prefix: {err}");
            assert!(err.contains("受限工作区"), "unexpected error: {err}");
        }

        // 通过非受限全局句柄保存主题与字体均成功持久化，且回执文案准确。
        let global_res = Ok(db.clone());
        let theme_kind = AppearanceSaveKind::Theme("娄山关".into());
        let saved_theme =
            persist_global_appearance(&global_res, &cfg, &theme_kind).map_err(io::Error::other)?;
        assert_eq!(saved_theme.theme_preset, "loushan-ink");
        assert_eq!(db.load_appearance()?.theme_preset, "loushan-ink");
        assert_eq!(
            appearance_success_receipt(&theme_kind, &saved_theme),
            "已切换主题 · 娄山关"
        );
        assert_eq!(
            appearance_error_prefix(&AppearanceSaveKind::Appearance),
            "保存外观与通知胶囊配置失败"
        );
        assert_eq!(
            appearance_success_receipt(&AppearanceSaveKind::Appearance, &saved_theme),
            "已更新外观与通知胶囊设置"
        );
        let mut font_cfg = saved_theme;
        font_cfg.ui_font_size = 15;
        font_cfg.code_font_size = 14;
        let saved_font =
            persist_global_appearance(&global_res, &font_cfg, &AppearanceSaveKind::Font)
                .map_err(io::Error::other)?;
        assert_eq!(saved_font.theme_preset, "loushan-ink");
        assert_eq!(saved_font.ui_font_size, 15);
        assert_eq!(
            appearance_success_receipt(&AppearanceSaveKind::Font, &saved_font),
            "已更新字体 · 页面 15px / 代码 14px"
        );
        Ok(())
    }
}
