//! 设置页「外观、字体与信息胶囊」分区视图。

use super::*;

impl WorkspacePreview {
    fn save_and_apply_appearance(
        &mut self,
        next: gitspace_workspace::AppearanceConfig,
        sync_inputs: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clean = next.normalized();
        if let Ok(db) = self.workspace_db()
            && let Err(e) = db.save_appearance(&clean)
        {
            self.error = Some(format!("保存字体配置失败 · {e}"));
            cx.notify();
            return;
        }
        let font_changed = self.settings.as_ref().is_none_or(|page| {
            page.appearance.ui_font_family != clean.ui_font_family
                || page.appearance.code_font_family != clean.code_font_family
                || page.appearance.ui_font_size != clean.ui_font_size
                || page.appearance.code_font_size != clean.code_font_size
        });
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
        self.receipt = Some(if font_changed {
            format!(
                "已更新字体 · 页面 {}px / 代码 {}px",
                clean.ui_font_size, clean.code_font_size
            )
        } else {
            "已更新外观与通知胶囊设置".to_owned()
        });
        Self::apply_appearance(&clean, Some(w), cx);
        cx.notify();
    }

    /// 通用与外观设置（原生 Switch + 分段控件 + 分组白底卡片 + 字体与字号定制）。
    pub(super) fn settings_appearance(&self, cx: &Context<Self>) -> Stateful<Div> {
        let cur_view = self.ui_state.default_view.clone();
        let cur_mb = self.ui_state.cache_budget_mb;
        let cur_c = self.ui_state.read_concurrency;
        let app_cfg = self
            .settings
            .as_ref()
            .map(|s| s.appearance.clone())
            .unwrap_or_default();
        let installed_fonts = self
            .settings
            .as_ref()
            .map(|s| s.installed_fonts.clone())
            .unwrap_or_default();
        let ui_font_input = self.settings.as_ref().map(|s| s.inputs.ui_font.clone());
        let code_font_input = self.settings.as_ref().map(|s| s.inputs.code_font.clone());
        let capsule_hex_input = self.settings.as_ref().map(|s| s.inputs.capsule_hex.clone());

        let active_preset_id = crate::themes::active_preset_id();
        let build_theme_group = |mode: ThemeMode, title: String, cx: &Context<Self>| -> Div {
            let mut grid = h_flex().w_full().flex_wrap().gap_2();
            for preset in crate::themes::all_presets()
                .iter()
                .filter(|p| p.mode == mode)
            {
                let selected = active_preset_id == preset.id;
                let preset_id = preset.id.to_owned();
                let c_theme = app_cfg.clone();
                let border_c = if selected {
                    cx.theme().list_active_border
                } else {
                    cx.theme().border
                };
                grid = grid.child(
                    v_flex()
                        .id(SharedString::from(format!("theme-preset-{}", preset.id)))
                        .w(px(148.))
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
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c_theme.clone();
                            next.theme_preset = preset_id.clone();
                            v.save_and_apply_appearance(next, false, w, cx);
                        }))
                        .child(
                            h_flex()
                                .w_full()
                                .h(px(28.))
                                .rounded(px(5.))
                                .overflow_hidden()
                                .border_1()
                                .border_color(rgb(preset.border))
                                .child(div().w(px(14.)).h_full().bg(rgb(preset.sidebar)))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .h_full()
                                        .px_1p5()
                                        .gap_1()
                                        .items_center()
                                        .bg(rgb(preset.bg))
                                        .child(
                                            div()
                                                .flex_1()
                                                .h(px(6.))
                                                .rounded_full()
                                                .bg(rgb(preset.muted)),
                                        )
                                        .child(
                                            div()
                                                .size(px(10.))
                                                .rounded_full()
                                                .bg(rgb(preset.accent)),
                                        ),
                                ),
                        )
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
                                        .child(preset.name),
                                )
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
                                .text_size(px(10.5))
                                .text_color(cx.theme().muted_foreground)
                                .child(preset.subtitle),
                        ),
                );
            }
            v_flex()
                .w_full()
                .gap_1p5()
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().muted_foreground)
                        .child(title),
                )
                .child(grid)
        };
        let total_themes = crate::themes::all_presets().len();
        let light_themes = crate::themes::all_presets()
            .iter()
            .filter(|p| p.mode == ThemeMode::Light)
            .count();
        let dark_themes = total_themes.saturating_sub(light_themes);
        let theme_card = card(
            "外观与主题",
            Some(&format!(
                "纯实色清晰界面（已移除毛玻璃透明效果），支持 {total_themes} 套常见浅色与深色主题，全部工作区同步生效。"
            )),
            None,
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
            "默认首页",
            "打开或恢复工作区时优先进入的一级视图。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (k, label) in [
                    ("overview", "总览"),
                    ("work", "需求"),
                    ("git", "Git"),
                    ("ops", "运维"),
                    ("documents", "文档"),
                    ("mcp", "MCP"),
                ] {
                    let key = k.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("dv-{k}")),
                            cur_view == k,
                            cx,
                        )
                        .child(label)
                        .on_click(cx.listener(
                            move |v, _, _, cx| {
                                v.ui_state.default_view = key.clone();
                                v.persist_ui_state(cx);
                                cx.notify();
                            },
                        )),
                    );
                }
                seg
            },
            true,
            cx,
        ));

        let capsule_card = card(
            "通知胶囊与动效",
            Some("全应用所有消息、回执与告警均通过右上角信息胶囊与下拉通知中心呈现，不弹出打断式弹窗。"),
            None,
            cx,
        )
        .child(card_row(
            "胶囊形状",
            "在经典圆润药丸胶囊与利落圆角方形胶囊之间切换。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (val, lbl) in [("pill", "圆形胶囊"), ("square", "方形胶囊")] {
                    let c = app_cfg.clone();
                    let v_str = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("cap-shape-{val}")),
                            app_cfg.capsule_shape == val,
                            cx,
                        )
                        .child(lbl)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c.clone();
                            next.capsule_shape = v_str.clone();
                            v.save_and_apply_appearance(next, false, w, cx);
                        })),
                    );
                }
                seg
            },
            false,
            cx,
        ))
        .child(card_row(
            "表面材质",
            "调整胶囊底色与描边的对比强度。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (val, lbl) in [
                    ("subtle", "简洁玉质"),
                    ("tinted", "柔和渐变"),
                    ("solid", "深邃釉面"),
                ] {
                    let c = app_cfg.clone();
                    let v_str = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("cap-surface-{val}")),
                            app_cfg.capsule_surface == val,
                            cx,
                        )
                        .child(lbl)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c.clone();
                            next.capsule_surface = v_str.clone();
                            v.save_and_apply_appearance(next, false, w, cx);
                        })),
                    );
                }
                seg
            },
            false,
            cx,
        ))
        .child(card_row(
            "胶囊主题色",
            "选择预设配色或填写自定义 #RRGGBB 十六进制色值。",
            {
                let mut row = h_flex().gap_1p5().flex_wrap().items_center();
                for (key, lbl, swatch_rgb) in [
                    ("auto", "自动", None),
                    ("obsidian", "曜石", Some(0x18181b)),
                    ("ocean", "海洋", Some(0x0284c7)),
                    ("violet", "紫罗兰", Some(0x7c3aed)),
                    ("emerald", "翠绿", Some(0x059669)),
                    ("amber", "琥珀", Some(0xd97706)),
                    ("rose", "玫瑰", Some(0xe11d48)),
                ] {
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
                            .when_some(swatch_rgb, |el, hex| {
                                el.child(div().size(px(10.)).rounded_full().bg(rgb(hex)))
                            })
                            .child(lbl)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let mut next = c.clone();
                                next.capsule_color = k_str.clone();
                                v.save_and_apply_appearance(next, false, w, cx);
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
                                        v.save_and_apply_appearance(next, true, w, cx);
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
            "调节顶栏右上角胶囊空闲态宽度，播报消息时自动弹簧展宽。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (val, lbl) in [
                    ("compact", "紧凑"),
                    ("standard", "标准"),
                    ("wide", "宽幅"),
                ] {
                    let c = app_cfg.clone();
                    let v_str = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("island-w-{val}")),
                            app_cfg.island_width == val,
                            cx,
                        )
                        .child(lbl)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c.clone();
                            next.island_width = v_str.clone();
                            v.save_and_apply_appearance(next, false, w, cx);
                        })),
                    );
                }
                seg
            },
            false,
            cx,
        ))
        .child(card_row(
            "播报自动收起时长",
            "高亮提示在胶囊内停留的秒数，设为「常驻」需手动展开或关闭。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (secs, lbl) in [(3u8, "3 秒"), (5, "5 秒"), (8, "8 秒"), (0, "常驻")] {
                    let c = app_cfg.clone();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("cap-dur-{secs}")),
                            app_cfg.capsule_duration_secs == secs,
                            cx,
                        )
                        .child(lbl)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c.clone();
                            next.capsule_duration_secs = secs;
                            v.save_and_apply_appearance(next, false, w, cx);
                        })),
                    );
                }
                seg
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
                let mut seg = shell::segmented_wrap(cx);
                for mb in [8usize, 12, 24, 48] {
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("cb-{mb}")),
                            cur_mb == mb,
                            cx,
                        )
                        .child(format!("{mb} MB"))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.ui_state.cache_budget_mb = mb;
                            v.git_cache.set_budget_mb(mb);
                            v.persist_ui_state(cx);
                            cx.notify();
                        })),
                    );
                }
                seg
            },
            false,
            cx,
        ))
        .child(card_row(
            "后台读取并发",
            "限制同时执行的只读 Git 与文件读取任务槽位。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for c in [2usize, 3, 4] {
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("cc-{c}")),
                            cur_c == c,
                            cx,
                        )
                        .child(format!("{c} 路"))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.ui_state.read_concurrency = c;
                            v.limiter.set_max_concurrent(c);
                            v.persist_ui_state(cx);
                            cx.notify();
                        })),
                    );
                }
                seg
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
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.save_and_apply_appearance(
                            gitspace_workspace::AppearanceConfig::default(),
                            true,
                            w,
                            cx,
                        );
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
                                };
                                v.save_and_apply_appearance(next, true, w, cx);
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
                let mut seg = shell::segmented_wrap(cx);
                for (val, lbl) in [
                    ("standard", "标准"),
                    ("crisp", "清晰锐利"),
                    ("high", "高对比"),
                ] {
                    let c = app_cfg.clone();
                    let v_str = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("clarity-{val}")),
                            cur_clarity == val,
                            cx,
                        )
                        .child(lbl)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c.clone();
                            next.text_clarity = v_str.clone();
                            v.save_and_apply_appearance(next, false, w, cx);
                        })),
                    );
                }
                seg
            },
            false,
            cx,
        ))
        .child(card_row(
            "页面字重",
            "中等加粗可提升 1080P/2K 非视网膜外接显示器上的笔画锐利度。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (val, lbl) in [("normal", "标准"), ("medium", "中等加粗")] {
                    let c = app_cfg.clone();
                    let v_str = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("ui-wt-{val}")),
                            cur_weight == val,
                            cx,
                        )
                        .child(lbl)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            let mut next = c.clone();
                            next.ui_font_weight = v_str.clone();
                            v.save_and_apply_appearance(next, false, w, cx);
                        })),
                    );
                }
                seg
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
                                v.save_and_apply_appearance(next, true, w, cx);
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
                                            v.save_and_apply_appearance(next, true, w, cx);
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
                                                    v.save_and_apply_appearance(next, true, w, cx);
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
                                                    v.save_and_apply_appearance(next, true, w, cx);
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
                                    v.save_and_apply_appearance(next, false, w, cx);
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
                                    v.save_and_apply_appearance(next, false, w, cx);
                                })),
                        ),
                )
                .child({
                    let mut seg = shell::segmented_wrap(cx);
                    for sz in [12u16, 13, 14, 15, 16] {
                        let c = app_cfg.clone();
                        seg = seg.child(
                            shell::segmented_item(
                                SharedString::from(format!("ui-sz-{sz}")),
                                ui_sz == sz,
                                cx,
                            )
                            .child(format!("{sz}"))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let mut next = c.clone();
                                next.ui_font_size = sz;
                                v.save_and_apply_appearance(next, false, w, cx);
                            })),
                        );
                    }
                    seg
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
                                    v.save_and_apply_appearance(next, true, w, cx);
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
                                                v.save_and_apply_appearance(next, true, w, cx);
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
                                                            next, true, w, cx,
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
                                                            next, true, w, cx,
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
                                    v.save_and_apply_appearance(next, false, w, cx);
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
                                    v.save_and_apply_appearance(next, false, w, cx);
                                })),
                        ),
                )
                .child({
                    let mut seg = shell::segmented_wrap(cx);
                    for sz in [11u16, 12, 13, 14, 15, 16] {
                        let c = app_cfg.clone();
                        seg = seg.child(
                            shell::segmented_item(
                                SharedString::from(format!("code-sz-{sz}")),
                                code_sz == sz,
                                cx,
                            )
                            .child(format!("{sz}"))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                let mut next = c.clone();
                                next.code_font_size = sz;
                                v.save_and_apply_appearance(next, false, w, cx);
                            })),
                        );
                    }
                    seg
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
                                .font_weight(WorkspacePreview::current_ui_font_weight())
                                .text_color(cx.theme().foreground)
                                .child("界面正文预览：变更文件清晰区分新增与修改，文字边缘锐利易读。"),
                        )
                        .child(
                            div()
                                .font_family(cx.theme().font_family.clone())
                                .text_xs()
                                .font_weight(WorkspacePreview::current_ui_font_weight())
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
                capsule_card.into_any_element(),
                font_card.into_any_element(),
                perf_card.into_any_element(),
            ],
            cx,
        )
    }
}
