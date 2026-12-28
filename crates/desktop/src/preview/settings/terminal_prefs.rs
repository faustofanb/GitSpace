//! 设置页「内置终端」分类视图（PTY Shell、环境变量、回滚缓冲、独立字体行高、不换行与按键交互）。

use super::*;

impl WorkspacePreview {
    /// 渲染独立的「内置终端」设置页（所有修改写入全局 `app-prefs.json` 并即时生效于新终端）。
    pub(super) fn settings_terminal_prefs(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let prefs = self.app_prefs.terminal.clone();
        let line_heights: &[(u16, &str)] =
            &[(125, "1.25"), (140, "1.40"), (148, "1.48"), (160, "1.60")];
        let scrollbacks: &[(usize, &str)] = &[
            (1_000, "1000"),
            (2_000, "2000"),
            (5_000, "5000"),
            (10_000, "1万"),
            (20_000, "2万"),
        ];
        let nowrap_widths: &[(u16, &str)] = &[(256, "256 列"), (512, "512 列"), (800, "800 列")];
        let term_sizes: &[(u16, &str)] = &[
            (0, "继承"),
            (11, "11"),
            (12, "12"),
            (13, "13"),
            (14, "14"),
            (16, "16"),
        ];

        // 卡片 1：Shell 与环境
        let mut env_rows = v_flex().w_full().gap_1();
        if prefs.extra_env.is_empty() {
            env_rows = env_rows.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("暂无自定义环境变量（可在此添加代理、工具目录或自定义标志）。"),
            );
        } else {
            for (k, val) in &prefs.extra_env {
                let k_del = k.clone();
                env_rows = env_rows.child(
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .rounded(px(6.))
                        .bg(cx.theme().muted.opacity(0.32))
                        .child(
                            div()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(k.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("="),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(val.clone()),
                        )
                        .child(
                            Button::new(SharedString::from(format!("term-env-del-{k}")))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("trash-2").size(px(12.)))
                                .tooltip("移除该环境变量")
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    let mut next = v.app_prefs.clone();
                                    next.terminal.extra_env.remove(&k_del);
                                    v.save_app_prefs(next, cx);
                                })),
                        ),
                );
            }
        }

        let shell_card = card(
            "Shell 与环境变量",
            Some("仅作用于新打开的内置终端会话，修改即时保存到 app-prefs.json。"),
            Some(
                Button::new("term-prefs-reset")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("rotate-ccw").size(px(12.)))
                    .label("恢复终端默认")
                    .on_click(cx.listener(|v, _, w, cx| {
                        let mut next = v.app_prefs.clone();
                        next.terminal = gitspace_workspace::TerminalPrefs::default();
                        let def_lang = next.terminal.lang.clone();
                        v.save_app_prefs(next, cx);
                        if let Some(s) = &mut v.settings {
                            s.inputs
                                .term_shell
                                .update(cx, |i, cx| i.set_value("", w, cx));
                            s.inputs
                                .term_lang
                                .update(cx, |i, cx| i.set_value(def_lang, w, cx));
                            s.inputs
                                .term_font
                                .update(cx, |i, cx| i.set_value("", w, cx));
                            s.notice = Some(("已恢复内置终端全部默认配置。".into(), false));
                            cx.notify();
                        }
                    }))
                    .into_any_element(),
            ),
            cx,
        )
        .child(
            h_flex()
                .w_full()
                .py_2p5()
                .px_4()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.55))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("默认 Shell 路径"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("留空则自动使用 $SHELL 或系统默认 Shell。"),
                        ),
                )
                .child(
                    div()
                        .w(px(210.))
                        .child(Input::new(&page.inputs.term_shell).small()),
                )
                .child(
                    Button::new("term-shell-apply")
                        .xsmall()
                        .outline()
                        .label("应用")
                        .on_click(cx.listener(|v, _, _, cx| {
                            let val = v
                                .settings
                                .as_ref()
                                .map(|s| s.inputs.term_shell.read(cx).value().trim().to_owned())
                                .unwrap_or_default();
                            let valid_shell = val.is_empty() || {
                                let p = Path::new(&val);
                                p.is_absolute() && p.is_file() && {
                                    #[cfg(unix)]
                                    {
                                        use std::os::unix::fs::PermissionsExt;
                                        std::fs::metadata(p)
                                            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
                                    }
                                    #[cfg(not(unix))]
                                    {
                                        true
                                    }
                                }
                            };
                            if !valid_shell {
                                if let Some(s) = &mut v.settings {
                                    s.notice = Some((
                                        format!(
                                            "指定的 Shell 须为存在的绝对可执行文件路径：{val}"
                                        ),
                                        true,
                                    ));
                                    cx.notify();
                                }
                                return;
                            }
                            let mut next = v.app_prefs.clone();
                            next.terminal.shell_path = val;
                            v.save_app_prefs(next, cx);
                        })),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .py_2p5()
                .px_4()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.55))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("登录 Shell 模式"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("启动时追加 -l 参数加载登录配置文件（如 .zprofile / .bash_profile）。"),
                        ),
                )
                .child(
                    Switch::new("term-login-shell")
                        .checked(prefs.login_shell)
                        .on_change(cx.listener(|v, checked: &bool, _, cx| {
                            let mut next = v.app_prefs.clone();
                            next.terminal.login_shell = *checked;
                            v.save_app_prefs(next, cx);
                        })),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .py_2p5()
                .px_4()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.55))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("语言环境（LANG）"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("常用 zh_CN.UTF-8 或 en_US.UTF-8，留空默认 zh_CN.UTF-8。"),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            Button::new("term-lang-zh")
                                .xsmall()
                                .ghost()
                                .label("中文")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    let mut next = v.app_prefs.clone();
                                    next.terminal.lang = "zh_CN.UTF-8".into();
                                    v.save_app_prefs(next, cx);
                                    if let Some(s) = &mut v.settings {
                                        s.inputs
                                            .term_lang
                                            .update(cx, |i, cx| i.set_value("zh_CN.UTF-8", w, cx));
                                    }
                                })),
                        )
                        .child(
                            Button::new("term-lang-en")
                                .xsmall()
                                .ghost()
                                .label("英文")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    let mut next = v.app_prefs.clone();
                                    next.terminal.lang = "en_US.UTF-8".into();
                                    v.save_app_prefs(next, cx);
                                    if let Some(s) = &mut v.settings {
                                        s.inputs
                                            .term_lang
                                            .update(cx, |i, cx| i.set_value("en_US.UTF-8", w, cx));
                                    }
                                })),
                        )
                        .child(
                            div()
                                .w(px(138.))
                                .child(Input::new(&page.inputs.term_lang).small()),
                        )
                        .child(
                            Button::new("term-lang-apply")
                                .xsmall()
                                .outline()
                                .label("应用")
                                .on_click(cx.listener(|v, _, _, cx| {
                                    let val = v
                                        .settings
                                        .as_ref()
                                        .map(|s| s.inputs.term_lang.read(cx).value().trim().to_owned())
                                        .unwrap_or_default();
                                    let mut next = v.app_prefs.clone();
                                    next.terminal.lang = val;
                                    v.save_app_prefs(next, cx);
                                })),
                        ),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .py_2p5()
                .px_4()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.55))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("清理 CI / CLAUDECODE 变量"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("开启后避免宿主自动化标记影响交互式终端与嵌套工具行为。"),
                        ),
                )
                .child(
                    Switch::new("term-strip-ci")
                        .checked(prefs.strip_ci_env)
                        .on_change(cx.listener(|v, checked: &bool, _, cx| {
                            let mut next = v.app_prefs.clone();
                            next.terminal.strip_ci_env = *checked;
                            v.save_app_prefs(next, cx);
                        })),
                ),
        )
        .child(
            v_flex()
                .p_4()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().muted_foreground)
                        .child("自定义附加环境变量"),
                )
                .child(env_rows)
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            div()
                                .w(px(170.))
                                .child(Input::new(&page.inputs.term_env_key).small()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.term_env_val).small()),
                        )
                        .child(
                            Button::new("term-env-add")
                                .xsmall()
                                .primary()
                                .label("添加")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    let Some((k, val)) = v.settings.as_ref().map(|s| {
                                        (
                                            s.inputs.term_env_key.read(cx).value().trim().to_owned(),
                                            s.inputs.term_env_val.read(cx).value().to_string(),
                                        )
                                    }) else {
                                        return;
                                    };
                                    if k.is_empty()
                                        || gitspace_workspace::repo_ops::validate_env_entry(&k, &val)
                                            .is_err()
                                    {
                                        if let Some(s) = &mut v.settings {
                                            s.notice = Some((
                                                "环境变量名或取值未通过安全校验（禁止含控制字符或受限键）。"
                                                    .into(),
                                                true,
                                            ));
                                            cx.notify();
                                        }
                                        return;
                                    }
                                    let mut next = v.app_prefs.clone();
                                    next.terminal.extra_env.insert(k, val);
                                    v.save_app_prefs(next, cx);
                                    if let Some(s) = &mut v.settings {
                                        s.inputs
                                            .term_env_key
                                            .update(cx, |i, cx| i.set_value("", w, cx));
                                        s.inputs
                                            .term_env_val
                                            .update(cx, |i, cx| i.set_value("", w, cx));
                                    }
                                })),
                        ),
                ),
        );

        // 卡片 2：显示与缓冲
        let mut sb_seg = shell::segmented_wrap(cx);
        for &(val, label) in scrollbacks {
            sb_seg = sb_seg.child(
                shell::segmented_item(
                    SharedString::from(format!("term-sb-{val}")),
                    prefs.scrollback_lines == val,
                    cx,
                )
                .child(label)
                .on_click(cx.listener(move |v, _, _, cx| {
                    let mut next = v.app_prefs.clone();
                    next.terminal.scrollback_lines = val;
                    v.save_app_prefs(next, cx);
                })),
            );
        }
        let mut lh_seg = shell::segmented_wrap(cx);
        for &(val, label) in line_heights {
            lh_seg = lh_seg.child(
                shell::segmented_item(
                    SharedString::from(format!("term-lh-{val}")),
                    prefs.line_height_x100 == val,
                    cx,
                )
                .child(label)
                .on_click(cx.listener(move |v, _, _, cx| {
                    let mut next = v.app_prefs.clone();
                    next.terminal.line_height_x100 = val;
                    v.save_app_prefs(next, cx);
                })),
            );
        }
        let mut sz_seg = shell::segmented_wrap(cx);
        for &(val, label) in term_sizes {
            sz_seg = sz_seg.child(
                shell::segmented_item(
                    SharedString::from(format!("term-sz-{val}")),
                    prefs.font_size == val,
                    cx,
                )
                .child(label)
                .on_click(cx.listener(move |v, _, _, cx| {
                    let mut next = v.app_prefs.clone();
                    next.terminal.font_size = val;
                    v.save_app_prefs(next, cx);
                })),
            );
        }
        let mut nw_seg = shell::segmented_wrap(cx);
        for &(val, label) in nowrap_widths {
            nw_seg = nw_seg.child(
                shell::segmented_item(
                    SharedString::from(format!("term-nw-{val}")),
                    prefs.nowrap_cols == val,
                    cx,
                )
                .child(label)
                .on_click(cx.listener(move |v, _, _, cx| {
                    let mut next = v.app_prefs.clone();
                    next.terminal.nowrap_cols = val;
                    v.save_app_prefs(next, cx);
                })),
            );
        }

        let display_card = card(
            "显示与缓冲",
            Some("回滚行数与独立字体/字号/行高仅在新建终端时应用。"),
            None,
            cx,
        )
        .child(
            h_flex()
                .w_full()
                .py_2p5()
                .px_4()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.55))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("历史回滚行数"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("默认 2000 行，高并发多终端建议控制在 5000 以内。"),
                        ),
                )
                .child(sb_seg),
        )
        .child(
            h_flex()
                .w_full()
                .py_2p5()
                .px_4()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.55))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("独立终端字体"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("留空自动继承「通用与外观」中的代码等宽字体。"),
                        ),
                )
                .child(
                    div()
                        .w(px(190.))
                        .child(Input::new(&page.inputs.term_font).small()),
                )
                .child(
                    Button::new("term-font-apply")
                        .xsmall()
                        .outline()
                        .label("应用")
                        .on_click(cx.listener(|v, _, _, cx| {
                            let val = v
                                .settings
                                .as_ref()
                                .map(|s| s.inputs.term_font.read(cx).value().trim().to_owned())
                                .unwrap_or_default();
                            let mut next = v.app_prefs.clone();
                            next.terminal.font_family = val;
                            v.save_app_prefs(next, cx);
                        })),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .py_2p5()
                .px_4()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.55))
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child("独立终端字号（px）"),
                )
                .child(sz_seg),
        )
        .child(
            h_flex()
                .w_full()
                .py_2p5()
                .px_4()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.55))
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child("终端行高倍率"),
                )
                .child(lh_seg),
        )
        .child(
            h_flex()
                .w_full()
                .py_2p5()
                .px_4()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.55))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("默认不换行水平滚动"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("新建工作区默认继承此选项，终端工具栏内仍可临时切换。"),
                        ),
                )
                .child(
                    Switch::new("term-default-nowrap")
                        .checked(prefs.default_nowrap)
                        .on_change(cx.listener(|v, checked: &bool, _, cx| {
                            let mut next = v.app_prefs.clone();
                            next.terminal.default_nowrap = *checked;
                            v.save_app_prefs(next, cx);
                        })),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .py_2p5()
                .px_4()
                .gap_3()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child("不换行模式虚拟列宽"),
                )
                .child(nw_seg),
        );

        // 卡片 3：按键与交互
        let interact_card = card("按键与交互", None, None, cx)
            .child(
                h_flex()
                    .w_full()
                    .py_2p5()
                    .px_4()
                    .gap_3()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.55))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Option / Alt 键作为 Meta 键"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("开启后 Alt+ASCII 发送 ESC 前缀（支持 readline 单词跳转）。"),
                            ),
                    )
                    .child(
                        Switch::new("term-option-meta")
                            .checked(prefs.option_as_meta)
                            .on_change(cx.listener(|v, checked: &bool, _, cx| {
                                let mut next = v.app_prefs.clone();
                                next.terminal.option_as_meta = *checked;
                                v.save_app_prefs(next, cx);
                            })),
                    ),
            )
            .child(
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
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("拖选文本自动复制"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("鼠标拖选松开时自动将选中内容写入系统剪贴板。"),
                            ),
                    )
                    .child(
                        Switch::new("term-copy-select")
                            .checked(prefs.copy_on_select)
                            .on_change(cx.listener(|v, checked: &bool, _, cx| {
                                let mut next = v.app_prefs.clone();
                                next.terminal.copy_on_select = *checked;
                                v.save_app_prefs(next, cx);
                            })),
                    ),
            );

        scroll_column(
            "settings-terminal-scroll",
            vec![
                shell_card.into_any_element(),
                display_card.into_any_element(),
                interact_card.into_any_element(),
            ],
            cx,
        )
    }
}
