//! 顶部信息胶囊与通知中心浮层渲染。

use super::*;

fn capsule_preset_accent(style: &shell::CapsuleStyleConfig, cx: &App) -> Option<Hsla> {
    match style.color.as_str() {
        "obsidian" => Some(rgb(0x18181b).into()),
        "ocean" => Some(rgb(0x0284c7).into()),
        "violet" => Some(rgb(0x7c3aed).into()),
        "emerald" => Some(rgb(0x059669).into()),
        "amber" => Some(rgb(0xd97706).into()),
        "rose" => Some(rgb(0xe11d48).into()),
        "custom" => shell::parse_hex_rgb(&style.custom_hex)
            .map(|c| rgb(c).into())
            .or_else(|| Some(cx.theme().primary)),
        _ => None,
    }
}

/// 将多行文本折叠为单行预览（仅用于顶部单行胶囊与折叠态卡片，绝不修改原始消息正文）。
fn single_line_preview(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn notify_accent_and_icon(level: NotifyLevel, cx: &App) -> (Hsla, &'static str) {
    let t = cx.theme();
    match level {
        NotifyLevel::Info => (t.link, "info"),
        NotifyLevel::Success => (t.success, "circle-check"),
        NotifyLevel::Warning => (t.warning, "triangle-alert"),
        NotifyLevel::Error => (t.danger, "circle-alert"),
    }
}

/// 壳层统一管理的原生右侧滑出抽屉类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawerKind {
    /// 空间活动中心（CI/CD 进度、后台会话、待审批与最近通知）。
    Activity,
    /// CI/CD 运行历史记录。
    CicdHistory,
    /// 当前环境部署服务器详情。
    CicdServer,
    /// 远端服务器快捷运维工作台。
    RemoteOps,
}

/// 顶部灵动状态胶囊使用的轻量只读状态快照。
#[derive(Clone, Debug, Default)]
pub(in crate::preview) struct IslandSnapshot {
    /// 当前工作区简称。
    pub(super) workspace: String,
    /// 空闲态显示的简洁上下文（如当前分支名或仓库数量）。
    pub(super) context: String,
    /// CI/CD 是否正在执行。
    pub(super) cicd_running: bool,
    /// 当前 CI/CD 活跃阶段标签。
    pub(super) cicd_stage: Option<String>,
    /// CI/CD 已完成目标数。
    pub(super) cicd_done: usize,
    /// CI/CD 本次总目标数。
    pub(super) cicd_total: usize,
    /// 正在执行的读写通道标签。
    pub(super) active_task: Option<String>,
    /// 后台运行中的服务或终端数量。
    pub(super) bg_running: usize,
    /// 当前工作区待审批的 MCP 请求数。
    pub(super) pending_approvals: usize,
    /// 当前是否存在未处理的错误。
    pub(super) has_error: bool,
}

/// 按工作区名与上下文估算空闲态胶囊宽度，避免无播报时出现过长空白条。
pub(super) fn capsule_idle_width(base_w: f32, workspace: &str, context: &str, unread_count: usize) -> f32 {
    let text_px = |s: &str| -> f32 {
        s.chars()
            .map(|ch| if ch.is_ascii() { 6.8 } else { 11.8 })
            .sum()
    };
    let label_px = if workspace.is_empty() {
        text_px("GitSpace · 通知")
    } else if context.is_empty() {
        text_px(workspace)
    } else {
        text_px(workspace) + 14.0 + text_px(context)
    };
    let chrome_px = 64.0 + if unread_count > 0 { 30.0 } else { 0.0 };
    let desired = label_px + chrome_px;
    let min_w = (base_w - 46.0).max(144.0);
    let max_w = (base_w + 10.0).max(min_w);
    desired.clamp(min_w, max_w)
}

/// 计算空闲态胶囊中工作区名称的最大宽度，保证长分支上下文有稳定截断空间且不会顶挤右侧徽标。
pub(super) fn capsule_workspace_max_width(capsule_w: f32, has_unread: bool) -> f32 {
    let right_reserve = if has_unread { 104.0 } else { 76.0 };
    ((capsule_w - right_reserve) * 0.45).clamp(44.0, 96.0)
}

/// 将 `solid` 材质塑造成曜石微釉双色质感（深沉曜石底仅轻染少量强调色），保留纯净强调色点亮状态球与微胶囊。
fn capsule_solid_pair(accent: Hsla, dark: bool) -> (Hsla, Hsla) {
    let obsidian: Hsla = if dark {
        rgb(0x0d1016).into()
    } else {
        rgb(0x14171d).into()
    };
    let c = accent.to_rgb();
    let is_obsidian_tint = (c.r - c.g).abs() < 0.04 && (c.g - c.b).abs() < 0.04 && c.r < 0.25;
    if is_obsidian_tint {
        let top = shell::mix_hsla(
            obsidian,
            rgb(0xffffff).into(),
            if dark { 0.07 } else { 0.09 },
        );
        (top, obsidian)
    } else {
        let top = shell::mix_hsla(obsidian, accent, 0.26);
        let bottom = shell::mix_hsla(obsidian, accent, 0.15);
        (top, bottom)
    }
}

/// 渲染嵌于标题栏右上角的物理弹簧变形信息与通知胶囊（支持圆形/方形、多套配色/自定义 `#RRGGBB`、
/// 玉质浅底/柔和渐变/深邃釉面材质、语义脉冲波纹、流光文字与倒计时进度条，作为全应用统一消息窗口）。
pub(in crate::preview) fn render_dynamic_island(
    snap: &IslandSnapshot,
    banner: Option<&AppNotification>,
    unread_count: usize,
    popover_open: bool,
    window: &mut Window,
    cx: &mut App,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let style = shell::capsule_style();
    let is_square = style.shape == "square";
    let base_w = shell::island_width_px();
    let target_w = if banner.is_some() {
        (base_w + 130.0).clamp(320.0, 420.0)
    } else if snap.cicd_running {
        (base_w + 80.0).clamp(270.0, 380.0)
    } else if snap.active_task.is_some() || snap.pending_approvals > 0 {
        (base_w + 56.0).clamp(248.0, 350.0)
    } else if snap.bg_running > 0 {
        (base_w + 18.0).clamp(186.0, 300.0)
    } else {
        capsule_idle_width(base_w, &snap.workspace, &snap.context, unread_count)
    };
    let w = shell::spring_f32("dynamic-island-w", target_w, 270, 0.78, 0.4, window, cx);
    let t = cx.theme();
    let dark = t.is_dark();
    let preset = capsule_preset_accent(&style, cx);
    let is_solid_surface = style.surface == "solid";
    let is_tinted_surface = style.surface == "tinted";

    let semantic_accent = banner.map(|n| notify_accent_and_icon(n.level, cx).0);
    let effective_accent = semantic_accent.or(if snap.cicd_running {
        Some(t.link)
    } else if snap.pending_approvals > 0 || snap.has_error {
        Some(t.danger)
    } else if snap.bg_running > 0 {
        Some(t.success)
    } else {
        preset
    });

    let (bg_fill, border_final, shadows, fg_primary, fg_muted, solid_mode) = if is_solid_surface {
        let base_accent = effective_accent.unwrap_or_else(|| rgb(0x18181b).into());
        let (top_stop, bottom_stop) = capsule_solid_pair(base_accent, dark);
        let border_c: Hsla = if popover_open {
            rgba(0xffffff5c).into()
        } else {
            shell::mix_hsla(rgba(0xffffff26).into(), base_accent.opacity(0.42), 0.35)
        };
        let sh = vec![
            BoxShadow::new(px(0.), px(1.), rgba(0xffffff2e).into()).inset(),
            BoxShadow::new(px(0.), px(2.), black().opacity(0.22)).blur_radius(px(8.)),
            BoxShadow::new(px(0.), px(0.), base_accent.opacity(0.18)).blur_radius(px(10.)),
        ];
        (
            linear_gradient(
                180.,
                linear_color_stop(top_stop, 0.0),
                linear_color_stop(bottom_stop, 1.0),
            ),
            border_c,
            sh,
            rgb(0xffffff).into(),
            rgba(0xffffffbf).into(),
            true,
        )
    } else if is_tinted_surface {
        let tint_accent = effective_accent.unwrap_or(t.link);
        let top_stop = shell::mix_hsla(t.popover, tint_accent, if dark { 0.24 } else { 0.11 });
        let bottom_stop = shell::mix_hsla(t.popover, tint_accent, if dark { 0.15 } else { 0.05 });
        let border_c = tint_accent.opacity(if popover_open { 0.62 } else { 0.30 });
        let sh = vec![
            BoxShadow::new(
                px(0.),
                px(1.),
                if dark {
                    rgba(0xffffff16).into()
                } else {
                    rgba(0xffffffd8).into()
                },
            )
            .inset(),
            BoxShadow::new(
                px(0.),
                px(1.),
                black().opacity(if dark { 0.26 } else { 0.04 }),
            )
            .blur_radius(px(4.)),
        ];
        let muted = if dark {
            t.muted_foreground
        } else {
            shell::mix_hsla(t.muted_foreground, tint_accent, 0.28)
        };
        (
            linear_gradient(
                135.,
                linear_color_stop(top_stop, 0.0),
                linear_color_stop(bottom_stop, 1.0),
            ),
            border_c,
            sh,
            t.foreground,
            muted,
            false,
        )
    } else {
        let top_hi = if dark {
            shell::mix_hsla(t.popover, rgb(0xffffff).into(), 0.05)
        } else {
            shell::mix_hsla(t.popover, rgb(0xffffff).into(), 0.5)
        };
        let bot_lo = if dark {
            t.sidebar
        } else {
            shell::mix_hsla(t.popover, t.sidebar, 0.42)
        };
        let border_c = if popover_open {
            effective_accent.unwrap_or(t.link).opacity(0.65)
        } else if let Some(accent) = effective_accent {
            shell::mix_hsla(t.border, accent, 0.38).opacity(0.88)
        } else {
            t.border.opacity(0.82)
        };
        let sh = vec![
            BoxShadow::new(
                px(0.),
                px(1.),
                if dark {
                    rgba(0xffffff14).into()
                } else {
                    rgba(0xffffffec).into()
                },
            )
            .inset(),
            BoxShadow::new(
                px(0.),
                px(1.),
                black().opacity(if dark { 0.28 } else { 0.05 }),
            )
            .blur_radius(px(4.)),
        ];
        (
            linear_gradient(
                180.,
                linear_color_stop(top_hi, 0.0),
                linear_color_stop(bot_lo, 1.0),
            ),
            border_c,
            sh,
            t.foreground,
            t.muted_foreground,
            false,
        )
    };

    let unread_badge = |count: usize, accent_color: Hsla| -> Div {
        let solid_lit = shell::mix_hsla(accent_color, rgb(0xffffff).into(), 0.42);
        h_flex()
            .flex_shrink_0()
            .h(px(18.))
            .px(px(6.))
            .gap(px(3.5))
            .items_center()
            .justify_center()
            .when(!is_square, |el| el.rounded_full())
            .when(is_square, |el| el.rounded(px(4.5)))
            .bg(if solid_mode {
                accent_color.opacity(0.28)
            } else {
                accent_color.opacity(if dark { 0.22 } else { 0.12 })
            })
            .border_1()
            .border_color(if solid_mode {
                accent_color.opacity(0.46)
            } else {
                accent_color.opacity(if dark { 0.34 } else { 0.22 })
            })
            .text_size(px(10.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if solid_mode { solid_lit } else { accent_color })
            .child(
                shell::icon("bell")
                    .size(px(10.5))
                    .flex_shrink_0()
                    .text_color(if solid_mode { solid_lit } else { accent_color }),
            )
            .child(if count > 99 {
                "99+".to_owned()
            } else {
                count.to_string()
            })
    };

    let right_divider = div()
        .w(px(1.))
        .h(px(11.))
        .flex_shrink_0()
        .bg(if solid_mode {
            rgba(0xffffff1c).into()
        } else {
            t.border.opacity(0.55)
        });

    let optical_orb = |orb_color: Hsla| -> Div {
        div()
            .size(px(14.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(orb_color.opacity(if solid_mode { 0.26 } else { 0.18 }))
            .child(div().size(px(6.)).rounded_full().bg(orb_color))
    };

    let hover_border: Hsla = if solid_mode {
        rgba(0xffffff44).into()
    } else {
        effective_accent.unwrap_or(t.link).opacity(0.62)
    };

    let capsule_tip = if snap.workspace.is_empty() {
        "展开通知中心与实时活动".to_owned()
    } else if snap.context.is_empty() {
        format!("{}\n点击展开通知中心与实时活动", snap.workspace)
    } else {
        format!(
            "{} · {}\n点击展开通知中心与实时活动",
            snap.workspace, snap.context
        )
    };

    let mut capsule = h_flex()
        .id("dynamic-status-island")
        .relative()
        .w(px(w))
        .h(px(26.))
        .pl(px(9.))
        .pr(px(7.))
        .gap(px(7.))
        .flex_shrink_0()
        .items_center()
        .overflow_hidden()
        .when(!is_square, |el| el.rounded_full())
        .when(is_square, |el| el.rounded(px(7.)))
        .border_1()
        .border_color(border_final)
        .bg(bg_fill)
        .shadow(shadows)
        .cursor_pointer()
        .hover(move |s| s.border_color(hover_border))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, w, cx| on_click(w, cx))
        .tooltip(move |w, cx| Tooltip::new(capsule_tip.clone()).build(w, cx));

    if let Some(notif) = banner {
        let (accent, icon_name) = notify_accent_and_icon(notif.level, cx);
        let icon_color = if solid_mode {
            rgb(0xffffff).into()
        } else {
            accent
        };
        let ring_color = if solid_mode {
            rgba(0xffffffd9).into()
        } else {
            accent
        };
        let summary = format!("{} · {}", notif.title, single_line_preview(&notif.message));
        let msg_row = EffectTransition::new(Duration::from_millis(220))
            .ease(ease_out_cubic)
            .slide_y(px(-8.), px(0.))
            .fade(0.0, 1.0)
            .apply(
                h_flex()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .gap_1p5()
                    .items_center()
                    .child(shell::pulse_ring(("island-ring", notif.id), ring_color))
                    .child(
                        shell::icon(icon_name)
                            .size(px(13.))
                            .flex_shrink_0()
                            .text_color(icon_color),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg_primary)
                            .child(ShimmerText::new(summary)),
                    ),
                ("island-msg", notif.id),
            );
        capsule = capsule.child(msg_row).child(right_divider);
        if unread_count > 1 {
            capsule = capsule.child(unread_badge(unread_count, accent));
        } else {
            capsule = capsule.child(
                shell::icon("bell")
                    .size(px(11.5))
                    .flex_shrink_0()
                    .text_color(fg_muted.opacity(0.75)),
            );
        }
        if notif.autohide_secs > 0 {
            let secs = u64::from(notif.autohide_secs);
            let bar_inset = if is_square { px(7.) } else { px(14.) };
            let track_bg: Hsla = if solid_mode {
                rgba(0xffffff22).into()
            } else {
                accent.opacity(0.14)
            };
            let bar_color = if solid_mode {
                rgba(0xffffffaa).into()
            } else {
                accent.opacity(0.85)
            };
            capsule = capsule.child(
                div()
                    .absolute()
                    .bottom(px(1.5))
                    .left(bar_inset)
                    .right(bar_inset)
                    .h(px(2.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(track_bg)
                    .child(div().h_full().rounded_full().bg(bar_color).with_animation(
                        ("island-countdown", notif.id),
                        Animation::new(Duration::from_secs(secs)),
                        |el, p| el.w(relative((1.0 - p).clamp(0.0, 1.0))),
                    )),
            );
        }
        return capsule.into_any_element();
    }

    if snap.cicd_running {
        let pct = if snap.cicd_total > 0 {
            (snap.cicd_done as f32 / snap.cicd_total as f32) * 100.0
        } else {
            0.0
        };
        let label = snap
            .cicd_stage
            .clone()
            .unwrap_or_else(|| "CI/CD 执行中".into());
        let accent = if solid_mode {
            rgb(0xffffff).into()
        } else {
            t.link
        };
        capsule = capsule
            .child(
                ProgressCircle::new("island-cicd-prog")
                    .small()
                    .color(accent)
                    .loading(snap.cicd_total == 0)
                    .value(pct),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(accent)
                    .child(ShimmerText::new(label)),
            )
            .when(snap.cicd_total > 0, |c| {
                c.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .font_family(t.mono_font_family.clone())
                        .text_color(accent)
                        .child(format!("{}/{}", snap.cicd_done, snap.cicd_total)),
                )
            });
    } else if let Some(task) = &snap.active_task {
        let accent = if solid_mode {
            rgb(0xffffff).into()
        } else {
            t.link
        };
        capsule = capsule.child(Spinner::new().xsmall()).child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.))
                .text_color(accent)
                .child(ShimmerText::new(format!("{task}…"))),
        );
    } else if snap.pending_approvals > 0 {
        let accent = if solid_mode {
            rgb(0xffffff).into()
        } else {
            t.danger
        };
        capsule = capsule
            .child(shell::pulse_ring("island-mcp-ring", accent))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(accent)
                    .child(format!("待审批 {} 项 · 点击处理", snap.pending_approvals)),
            );
    } else if snap.bg_running > 0 {
        let dot_color = if solid_mode {
            rgb(0xffffff).into()
        } else {
            t.success
        };
        capsule = capsule
            .child(shell::pulse_dot("island-bg-dot", dot_color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg_primary)
                    .child(format!("后台运行 {} 项", snap.bg_running)),
            );
    } else {
        let orb_color = if solid_mode {
            let base = effective_accent.unwrap_or(t.success);
            let c = base.to_rgb();
            let is_neutral_dark =
                (c.r - c.g).abs() < 0.04 && (c.g - c.b).abs() < 0.04 && c.r < 0.25;
            if is_neutral_dark {
                shell::mix_hsla(t.success, rgb(0xffffff).into(), 0.20)
            } else {
                shell::mix_hsla(base, rgb(0xffffff).into(), 0.35)
            }
        } else if snap.has_error {
            t.danger
        } else {
            effective_accent.unwrap_or(t.success)
        };
        let label_el = if snap.workspace.is_empty() {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg_primary)
                .child("GitSpace · 通知")
                .into_any_element()
        } else if snap.context.is_empty() {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if snap.has_error && !solid_mode {
                    t.danger
                } else {
                    fg_primary
                })
                .child(snap.workspace.clone())
                .into_any_element()
        } else {
            let ws_max_w = capsule_workspace_max_width(w, unread_count > 0);
            h_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .gap(px(5.))
                .items_center()
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w(px(ws_max_w))
                        .truncate()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if snap.has_error && !solid_mode {
                            t.danger
                        } else {
                            fg_primary
                        })
                        .child(snap.workspace.clone()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .text_color(fg_muted.opacity(0.55))
                        .child("·"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(fg_muted)
                        .child(snap.context.clone()),
                )
                .into_any_element()
        };
        capsule = capsule.child(optical_orb(orb_color)).child(label_el);
    }

    capsule = capsule.child(right_divider);
    if unread_count > 0 {
        capsule = capsule.child(unread_badge(
            unread_count,
            effective_accent.unwrap_or(t.link),
        ));
    } else {
        capsule = capsule.child(
            shell::icon("bell")
                .size(px(11.5))
                .flex_shrink_0()
                .text_color(fg_muted.opacity(0.75)),
        );
    }
    capsule.into_any_element()
}

/// 渲染右上角锚定的平滑下拉通知中心浮层（包含「消息通知」与「实时活动」双页签，零弹窗展开全文）。
#[allow(clippy::too_many_arguments)]
pub(in crate::preview) fn render_notification_popover(
    hub: &NotificationHub,
    snap: &IslandSnapshot,
    bg_items: &[(u64, String, String, bool, bool)],
    latest_run: Option<&gitspace_workspace::CicdRunRecord>,
    progress: f32,
    owner: Option<WeakEntity<WorkspacePreview>>,
    shell_weak: WeakEntity<AppShell>,
    cx: &App,
) -> AnyElement {
    let t = cx.theme();
    let dark = t.is_dark();
    let style = shell::capsule_style();
    let is_square = style.shape == "square";
    let p = progress.clamp(0.0, 1.0);
    let unread = hub.unread_count();
    let msg_count = hub.items.len();
    let radius = if is_square { px(10.) } else { px(14.) };

    let sw_backdrop = shell_weak.clone();
    let sw_close = shell_weak.clone();
    let sw_read = shell_weak.clone();
    let sw_clear = shell_weak.clone();
    let sw_drawer = shell_weak.clone();
    let sw_tab_msg = shell_weak.clone();
    let sw_tab_live = shell_weak.clone();

    let header = h_flex()
        .w_full()
        .h(px(40.))
        .px_3()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(t.border.opacity(0.75))
        .child(
            shell::icon("bell")
                .size(px(14.))
                .flex_shrink_0()
                .text_color(t.primary),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.foreground)
                .child("通知中心"),
        )
        .when(unread > 0, |r| {
            r.child(shell::badge(
                format!("{unread} 未读"),
                shell::Tone::Primary,
                cx,
            ))
        })
        .when(unread > 0, |r| {
            r.child(
                Button::new("notify-mark-all-read")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("check-check").size(px(12.)))
                    .tooltip("全部标记为已读")
                    .on_click(move |_, _, cx| {
                        let _ = sw_read.update(cx, |this, cx| {
                            this.notifications.mark_all_read();
                            cx.notify();
                        });
                    }),
            )
        })
        .when(msg_count > 0, |r| {
            r.child(
                Button::new("notify-clear-all")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("eraser").size(px(12.)))
                    .tooltip("清空全部通知")
                    .on_click(move |_, _, cx| {
                        let _ = sw_clear.update(cx, |this, cx| {
                            this.notifications.clear_all();
                            cx.notify();
                        });
                    }),
            )
        })
        .when(owner.is_some(), |r| {
            r.child(
                Button::new("notify-open-drawer")
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("panel-right").size(px(12.)))
                    .tooltip("打开右侧空间活动中心抽屉")
                    .on_click(move |_, _, cx| {
                        let _ = sw_drawer.update(cx, |this, cx| {
                            this.notifications.popover_open = false;
                            this.right_drawer = Some(DrawerKind::Activity);
                            this.right_drawer_open = true;
                            cx.notify();
                        });
                    }),
            )
        })
        .child(
            Button::new("notify-close")
                .xsmall()
                .ghost()
                .icon(shell::icon("x").size(px(12.)))
                .tooltip("关闭   Esc")
                .on_click(move |_, _, cx| {
                    let _ = sw_close.update(cx, |this, cx| {
                        this.notifications.popover_open = false;
                        cx.notify();
                    });
                }),
        );

    let tabs = h_flex()
        .w_full()
        .px_3()
        .py_1p5()
        .gap_1()
        .border_b_1()
        .border_color(t.border.opacity(0.6))
        .child(
            h_flex()
                .p(px(2.))
                .gap(px(2.))
                .rounded(px(7.))
                .bg(t.muted.opacity(0.55))
                .child(
                    shell::segmented_item(
                        "notify-tab-msg",
                        hub.active_tab == NotificationTab::Messages,
                        cx,
                    )
                    .child(format!("消息通知 ({msg_count})"))
                    .on_click(move |_, _, cx| {
                        let _ = sw_tab_msg.update(cx, |this, cx| {
                            this.notifications.active_tab = NotificationTab::Messages;
                            cx.notify();
                        });
                    }),
                )
                .child(
                    shell::segmented_item(
                        "notify-tab-live",
                        hub.active_tab == NotificationTab::Live,
                        cx,
                    )
                    .child("实时活动")
                    .on_click(move |_, _, cx| {
                        let _ = sw_tab_live.update(cx, |this, cx| {
                            this.notifications.active_tab = NotificationTab::Live;
                            cx.notify();
                        });
                    }),
                ),
        );

    let mut content = v_flex().w_full().p_2p5().gap_2();
    match hub.active_tab {
        NotificationTab::Messages => {
            if hub.items.is_empty() {
                content = content.child(
                    v_flex()
                        .w_full()
                        .py_8()
                        .gap_1p5()
                        .items_center()
                        .justify_center()
                        .child(
                            shell::icon("bell-off")
                                .size(px(22.))
                                .text_color(t.muted_foreground.opacity(0.65)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .child("暂无消息通知"),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(t.muted_foreground.opacity(0.8))
                                .child("所有操作回执、构建结果与告警都会在此聚合"),
                        ),
                );
            } else {
                let total = hub.items.len();
                for (idx, item) in hub.items.iter().enumerate() {
                    let (accent, icon_name) = notify_accent_and_icon(item.level, cx);
                    let expanded = hub.expanded_item_id == Some(item.id);
                    let id_toggle = item.id;
                    let id_dismiss = item.id;
                    let sw_toggle = shell_weak.clone();
                    let sw_dismiss = shell_weak.clone();
                    let sw_action = shell_weak.clone();
                    let copy_text = format!("{}：{}\n{}", item.title, item.message, item.timestamp);
                    let copy_action_text = match &item.action {
                        NotifyAction::CopyText(s) => Some(s.clone()),
                        _ => None,
                    };
                    let owner_jump = owner.clone();
                    let action_kind = item.action.clone();
                    let is_err = item.level == NotifyLevel::Error;

                    let mut card =
                        v_flex()
                            .w_full()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(if expanded {
                                accent.opacity(0.55)
                            } else if !item.read {
                                accent.opacity(0.32)
                            } else {
                                t.border.opacity(0.75)
                            })
                            .bg(if expanded {
                                accent.opacity(if dark { 0.14 } else { 0.06 })
                            } else {
                                shell::elevated_bg(cx)
                            })
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .id(("notify-card-hdr", item.id))
                                    .w_full()
                                    .px_2p5()
                                    .py_2()
                                    .gap_2()
                                    .items_start()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.list_hover))
                                    .on_click(move |_, _, cx| {
                                        let _ = sw_toggle.update(cx, |this, cx| {
                                            this.notifications.toggle_expand(id_toggle);
                                            cx.notify();
                                        });
                                    })
                                    .child(div().pt(px(1.)).flex_shrink_0().child(
                                        shell::icon(icon_name).size(px(14.)).text_color(accent),
                                    ))
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.))
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .when(!item.read, |r| {
                                                        r.child(
                                                            div()
                                                                .size(px(6.))
                                                                .flex_shrink_0()
                                                                .rounded_full()
                                                                .bg(accent),
                                                        )
                                                    })
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(t.foreground)
                                                            .child(item.title.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .text_size(px(10.))
                                                            .font_family(t.mono_font_family.clone())
                                                            .text_color(t.muted_foreground)
                                                            .child(item.timestamp.clone()),
                                                    ),
                                            )
                                            .when(!expanded, |col| {
                                                col.child(
                                                    div()
                                                        .w_full()
                                                        .truncate()
                                                        .text_size(px(11.))
                                                        .text_color(t.muted_foreground)
                                                        .child(single_line_preview(&item.message)),
                                                )
                                            }),
                                    )
                                    .child(
                                        Button::new(("notify-dismiss", item.id))
                                            .xsmall()
                                            .ghost()
                                            .icon(shell::icon("x").size(px(11.)))
                                            .tooltip("移除此条通知")
                                            .on_click(move |_, _, cx| {
                                                cx.stop_propagation();
                                                let _ = sw_dismiss.update(cx, |this, cx| {
                                                    this.notifications.dismiss(id_dismiss);
                                                    cx.notify();
                                                });
                                            }),
                                    ),
                            );

                    if expanded {
                        let use_diag_box = is_err || item.message.contains('\n');
                        let message_el: AnyElement = if use_diag_box {
                            let mut box_el = v_flex()
                                .id(("notify-detail-scroll", item.id))
                                .w_full()
                                .min_w_0()
                                .max_h(px(340.))
                                .overflow_y_scroll()
                                .p_2()
                                .gap(px(2.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(accent.opacity(0.24))
                                .bg(t.muted.opacity(if dark { 0.35 } else { 0.45 }))
                                .font_family(t.mono_font_family.clone())
                                .text_xs()
                                .line_height(px(17.))
                                .text_color(t.foreground);
                            for line in item.message.split('\n') {
                                box_el = box_el.child(
                                    div().w_full().min_w_0().whitespace_normal().child(
                                        if line.is_empty() {
                                            " ".to_owned()
                                        } else {
                                            line.to_owned()
                                        },
                                    ),
                                );
                            }
                            box_el.into_any_element()
                        } else {
                            div()
                                .w_full()
                                .text_xs()
                                .line_height(px(17.))
                                .whitespace_normal()
                                .text_color(t.foreground)
                                .child(item.message.clone())
                                .into_any_element()
                        };
                        let detail = v_flex()
                            .w_full()
                            .px_2p5()
                            .pb_2p5()
                            .pt_1p5()
                            .gap_2()
                            .border_t_1()
                            .border_color(accent.opacity(0.22))
                            .child(message_el)
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        Button::new(("notify-copy", item.id))
                                            .xsmall()
                                            .outline()
                                            .icon(shell::icon("copy").size(px(11.)))
                                            .label("复制全文")
                                            .on_click(move |_, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    copy_text.clone(),
                                                ));
                                            }),
                                    )
                                    .when_some(copy_action_text, |row, val| {
                                        row.child(
                                            Button::new(("notify-copy-val", item.id))
                                                .xsmall()
                                                .outline()
                                                .label("复制内容")
                                                .on_click(move |_, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(val.clone()),
                                                    );
                                                }),
                                        )
                                    })
                                    .when(
                                        matches!(
                                            action_kind,
                                            NotifyAction::OpenCicd | NotifyAction::OpenMcp
                                        ) && owner_jump.is_some(),
                                        |row| {
                                            let lbl = match action_kind {
                                                NotifyAction::OpenCicd => "打开流水线",
                                                NotifyAction::OpenMcp => "去审批",
                                                _ => "查看",
                                            };
                                            let o_j = owner_jump.clone();
                                            let sw_j = sw_action.clone();
                                            let ak = action_kind.clone();
                                            let item_ws = item.workspace;
                                            row.child(
                                                Button::new(("notify-jump", item.id))
                                                    .xsmall()
                                                    .primary()
                                                    .label(lbl)
                                                    .on_click(move |_, w, cx| {
                                                        let target_entity = sw_j
                                                            .update(cx, |this, cx| {
                                                                this.notifications.popover_open =
                                                                    false;
                                                                let resolved =
                                                                    item_ws.and_then(|key| {
                                                                        this.activate_workspace_tab(
                                                                            key, w, cx,
                                                                        )
                                                                    });
                                                                cx.notify();
                                                                resolved
                                                            })
                                                            .ok()
                                                            .flatten()
                                                            .map(|e| e.downgrade())
                                                            .or_else(|| o_j.clone());
                                                        if let Some(o) = target_entity {
                                                            let _ =
                                                                o.update(cx, |v, cx| match ak {
                                                                    NotifyAction::OpenCicd => {
                                                                        v.open_ops_cicd(w, cx)
                                                                    }
                                                                    NotifyAction::OpenMcp => {
                                                                        v.open_mcp_view(w, cx)
                                                                    }
                                                                    _ => {}
                                                                });
                                                        }
                                                    }),
                                            )
                                        },
                                    ),
                            );
                        card = card.child(shell::enter_slide(("notify-expand", item.id), detail));
                    }

                    content = content.child(shell::stagger_enter(
                        ("notify-stagger", item.id),
                        idx,
                        total,
                        card,
                    ));
                }
            }
        }
        NotificationTab::Live => {
            // CI/CD 实时卡片
            let mut cicd_card = v_flex()
                .w_full()
                .p_2p5()
                .gap_2()
                .rounded(px(8.))
                .border_1()
                .border_color(if snap.cicd_running {
                    t.primary.opacity(0.42)
                } else {
                    t.border.opacity(0.75)
                })
                .bg(shell::elevated_bg(cx))
                .child(
                    h_flex()
                        .w_full()
                        .gap_1p5()
                        .items_center()
                        .child(shell::icon("rocket").size(px(13.)).text_color(
                            if snap.cicd_running {
                                t.primary
                            } else {
                                t.muted_foreground
                            },
                        ))
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("CI/CD 流水线"),
                        )
                        .when(snap.cicd_running, |r| {
                            let o_stop = owner.clone();
                            r.child(
                                Button::new("notify-live-cicd-stop")
                                    .xsmall()
                                    .danger()
                                    .icon(shell::icon("square").size(px(10.)))
                                    .label("立即中止")
                                    .on_click(move |_, _, cx| {
                                        if let Some(o) = &o_stop {
                                            let _ = o.update(cx, |v, cx| v.abort_cicd_run(cx));
                                        }
                                    }),
                            )
                        })
                        .when_some(owner.clone(), |r, o| {
                            let sw_c = shell_weak.clone();
                            r.child(
                                Button::new("notify-live-cicd-open")
                                    .xsmall()
                                    .outline()
                                    .label("打开")
                                    .on_click(move |_, w, cx| {
                                        let _ = sw_c.update(cx, |this, cx| {
                                            this.notifications.popover_open = false;
                                            cx.notify();
                                        });
                                        let _ = o.update(cx, |v, cx| v.open_ops_cicd(w, cx));
                                    }),
                            )
                        }),
                );
            if snap.cicd_running {
                cicd_card = cicd_card.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .child(shell::pulse_ring("notify-live-cicd-ring", t.primary))
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(t.primary)
                                .child(format!(
                                    "{} · {}/{}",
                                    snap.cicd_stage.as_deref().unwrap_or("执行中"),
                                    snap.cicd_done,
                                    snap.cicd_total
                                )),
                        ),
                );
            } else if let Some(run) = latest_run {
                let (lbl, tone) = if run.passed {
                    ("已通过", shell::Tone::Success)
                } else if run.cancelled {
                    ("已中止", shell::Tone::Warning)
                } else {
                    ("失败", shell::Tone::Danger)
                };
                cicd_card = cicd_card.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .child(shell::badge(lbl, tone, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .child(format!("{} · {} 个目标", run.env_name, run.targets.len())),
                        ),
                );
            } else {
                cicd_card = cicd_card.child(
                    div()
                        .text_xs()
                        .text_color(t.muted_foreground)
                        .child("当前无活跃或历史流水线状态。"),
                );
            }
            content = content.child(cicd_card);

            // 待审批 MCP 卡片
            if snap.pending_approvals > 0 {
                let o_mcp = owner.clone();
                let sw_m = shell_weak.clone();
                content = content.child(
                    h_flex()
                        .w_full()
                        .p_2p5()
                        .gap_2()
                        .items_center()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(t.danger.opacity(0.4))
                        .bg(t.danger.opacity(0.08))
                        .child(shell::pulse_ring("notify-live-mcp-ring", t.danger))
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.danger)
                                .child(format!("{} 项 MCP 请求等待审批", snap.pending_approvals)),
                        )
                        .when_some(o_mcp, |r, o| {
                            r.child(
                                Button::new("notify-live-mcp-open")
                                    .xsmall()
                                    .danger()
                                    .label("去审批")
                                    .on_click(move |_, w, cx| {
                                        let _ = sw_m.update(cx, |this, cx| {
                                            this.notifications.popover_open = false;
                                            cx.notify();
                                        });
                                        let _ = o.update(cx, |v, cx| v.open_mcp_view(w, cx));
                                    }),
                            )
                        }),
                );
            }

            // 后台命令 / 终端列表
            let mut bg_card = v_flex()
                .w_full()
                .p_2p5()
                .gap_1p5()
                .rounded(px(8.))
                .border_1()
                .border_color(t.border.opacity(0.75))
                .bg(shell::elevated_bg(cx))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("后台任务 ({})", snap.bg_running)),
                );
            if bg_items.is_empty() {
                bg_card = bg_card.child(
                    div()
                        .text_xs()
                        .text_color(t.muted_foreground)
                        .child("当前没有后台运行的命令或终端会话。"),
                );
            } else {
                for (id, co_label, title, running, is_shell) in bg_items {
                    let bid = *id;
                    let active_cmd = *running && !*is_shell;
                    let o_view = owner.clone();
                    let o_stop = owner.clone();
                    let sw_v = shell_weak.clone();
                    bg_card = bg_card.child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .items_center()
                            .child(if active_cmd {
                                shell::pulse_dot(("notify-bg-dot", bid as usize), t.success)
                            } else {
                                div()
                                    .size(px(6.))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(if *running {
                                        t.primary.opacity(0.65)
                                    } else {
                                        t.muted_foreground.opacity(0.4)
                                    })
                                    .into_any_element()
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .child(format!("{co_label} · {title}")),
                            )
                            .when_some(o_view, |r, o| {
                                r.child(
                                    Button::new(("notify-bg-open", bid as usize))
                                        .xsmall()
                                        .ghost()
                                        .label("查看")
                                        .on_click(move |_, w, cx| {
                                            let _ = sw_v.update(cx, |this, cx| {
                                                this.notifications.popover_open = false;
                                                cx.notify();
                                            });
                                            let _ =
                                                o.update(cx, |v, cx| v.focus_bg_run(bid, w, cx));
                                        }),
                                )
                            })
                            .when(active_cmd, |r| {
                                r.when_some(o_stop, |rr, o| {
                                    rr.child(
                                        Button::new(("notify-bg-stop", bid as usize))
                                            .xsmall()
                                            .ghost()
                                            .label("停止")
                                            .on_click(move |_, _, cx| {
                                                let _ = o.update(cx, |v, cx| {
                                                    v.stop_background_run(bid, cx)
                                                });
                                            }),
                                    )
                                })
                            }),
                    );
                }
            }
            content = content.child(bg_card);
        }
    }

    let has_expanded_wide = hub.active_tab == NotificationTab::Messages
        && hub
            .expanded_item_id
            .and_then(|id| hub.items.iter().find(|n| n.id == id))
            .is_some_and(|n| n.level == NotifyLevel::Error || n.message.contains('\n'));
    let popover_w = if has_expanded_wide {
        px(540.)
    } else {
        px(420.)
    };

    div()
        .id("notify-popover-layer")
        .absolute()
        .top(px(38.))
        .left_0()
        .right_0()
        .bottom_0()
        .child(
            div()
                .id("notify-popover-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let _ = sw_backdrop.update(cx, |this, cx| {
                        this.notifications.popover_open = false;
                        cx.notify();
                    });
                }),
        )
        .child(
            v_flex()
                .id("notify-popover-card")
                .absolute()
                .top(px(2. + 6. * p))
                .right(px(12.))
                .w(popover_w)
                .max_h(px(620.))
                .overflow_hidden()
                .occlude()
                .rounded(radius)
                .border_1()
                .border_color(if dark {
                    rgba(0xffffff24).into()
                } else {
                    t.border.opacity(0.95)
                })
                .bg(shell::surface_bg(cx))
                .shadow(vec![
                    BoxShadow::new(
                        px(0.),
                        px(1.),
                        if dark {
                            rgba(0xffffff1a).into()
                        } else {
                            rgba(0xffffffe8).into()
                        },
                    )
                    .inset(),
                    BoxShadow::new(
                        px(0.),
                        px(10.),
                        black().opacity(if dark { 0.45 } else { 0.12 }),
                    )
                    .blur_radius(px(28.))
                    .spread_radius(px(-4.)),
                ])
                .opacity(p)
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(header)
                .child(tabs)
                .child(
                    div()
                        .id("notify-popover-scroll")
                        .flex_1()
                        .min_h_0()
                        .max_h(px(530.))
                        .overflow_y_scroll()
                        .child(content),
                ),
        )
        .into_any_element()
}

