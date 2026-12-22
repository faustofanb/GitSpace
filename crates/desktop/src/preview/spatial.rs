//! 空间工作台核心部件：顶部灵动状态胶囊、侧滑活动中心抽屉、Raycast 风格悬浮命令中心与多仓 Bento 总览卡片墙。
//! 所有展示数据均来自当前工作区会话与既有异步缓存，不在渲染路径发起任何同步 Git 子进程。

use super::*;
use gitspace_workspace::{TargetStage, format_bytes};
use gpui_kit::component::{
    animation::{EffectTransition, ease_out_cubic},
    clipboard::Clipboard,
    input::{Input, InputEvent, InputState},
    progress::ProgressCircle,
    shimmer::ShimmerText,
};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

/// 应用级统一通知级别（用于右上角信息胶囊与通知中心）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotifyLevel {
    /// 普通提示。
    Info,
    /// 操作成功回执。
    Success,
    /// 风险警告或已中止提醒。
    Warning,
    /// 执行失败或异常阻断。
    Error,
}

/// 通知卡片附带的快捷动作。
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum NotifyAction {
    /// 无附加跳转动作。
    None,
    /// 跳转到当前工作区 CI/CD 流水线。
    OpenCicd,
    /// 跳转到当前工作区 MCP 审批。
    OpenMcp,
    /// 复制指定文本到剪贴板。
    CopyText(String),
}

/// 单条应用级通知记录（驻留于 `AppShell::notifications` 环形队列）。
#[derive(Clone, Debug)]
pub(crate) struct AppNotification {
    /// 递增唯一编号。
    pub(crate) id: u64,
    /// 通知严重级别。
    pub(crate) level: NotifyLevel,
    /// 简洁标题。
    pub(crate) title: String,
    /// 完整正文（胶囊内单行截断，下拉中心支持原地展开与复制）。
    pub(crate) message: String,
    /// 生成时刻（UTC `HH:MM:SS`）。
    pub(crate) timestamp: String,
    /// 可选跳转/复制动作。
    pub(crate) action: NotifyAction,
    /// 是否已读。
    pub(crate) read: bool,
    /// 本次播报在胶囊内自动收起秒数（`0` 表示常驻）。
    pub(crate) autohide_secs: u8,
    /// 来源工作区键（跨工作区页签点击跳转时先切换回原工作区）。
    pub(crate) workspace: Option<gitspace_domain::WorkspaceKey>,
}

/// 通知中心浮层当前激活的页签。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotificationTab {
    /// 消息通知历史。
    Messages,
    /// 实时活动（CI/CD、后台任务、MCP 审批）。
    Live,
}

/// 壳层统一维护的通知中心状态（环形缓冲上限 60 条，零弹窗）。
pub(crate) struct NotificationHub {
    /// 通知列表（新通知排在队首）。
    pub(crate) items: VecDeque<AppNotification>,
    /// 下一条通知编号。
    next_id: u64,
    /// 当前在顶部胶囊内高亮播报的通知 ID。
    pub(crate) active_banner_id: Option<u64>,
    /// 播报代际号，用于丢弃过期的自动收起定时器。
    pub(crate) banner_generation: u64,
    /// 浮层内当前展开全文的通知 ID。
    pub(crate) expanded_item_id: Option<u64>,
    /// 右上角下拉通知中心是否展开。
    pub(crate) popover_open: bool,
    /// 浮层当前页签。
    pub(crate) active_tab: NotificationTab,
}

impl Default for NotificationHub {
    fn default() -> Self {
        Self {
            items: VecDeque::new(),
            next_id: 1,
            active_banner_id: None,
            banner_generation: 0,
            expanded_item_id: None,
            popover_open: false,
            active_tab: NotificationTab::Messages,
        }
    }
}

impl NotificationHub {
    const MAX_ITEMS: usize = 60;

    /// 推入一条新通知并激活顶部胶囊高亮播报，返回 `(id, generation, autohide_secs)`。
    pub(crate) fn push(
        &mut self,
        level: NotifyLevel,
        title: String,
        message: String,
        action: NotifyAction,
        autohide_secs: u8,
        workspace: Option<gitspace_domain::WorkspaceKey>,
    ) -> (u64, u64, u8) {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.banner_generation = self.banner_generation.saturating_add(1);
        let generation = self.banner_generation;
        let secs = if autohide_secs == 0 {
            0
        } else {
            autohide_secs.clamp(3, 15)
        };
        let timestamp = format_utc_hms();
        self.items.push_front(AppNotification {
            id,
            level,
            title,
            message,
            timestamp,
            action,
            read: false,
            autohide_secs: secs,
            workspace,
        });
        while self.items.len() > Self::MAX_ITEMS {
            if let Some(removed) = self.items.pop_back()
                && self.expanded_item_id == Some(removed.id)
            {
                self.expanded_item_id = None;
            }
        }
        self.active_banner_id = Some(id);
        (id, generation, secs)
    }

    /// 返回当前未读通知数。
    pub(crate) fn unread_count(&self) -> usize {
        self.items.iter().filter(|n| !n.read).count()
    }

    /// 返回当前正在顶部胶囊内播报的通知（若有）。
    pub(crate) fn active_banner(&self) -> Option<&AppNotification> {
        let id = self.active_banner_id?;
        self.items.iter().find(|n| n.id == id)
    }

    /// 若代际号仍匹配则收起当前胶囊高亮播报。
    pub(crate) fn clear_banner_if_gen(&mut self, generation: u64) -> bool {
        if self.banner_generation == generation && self.active_banner_id.is_some() {
            self.active_banner_id = None;
            true
        } else {
            false
        }
    }

    /// 将全部通知标记为已读。
    pub(crate) fn mark_all_read(&mut self) {
        for item in &mut self.items {
            item.read = true;
        }
    }

    /// 切换单条通知全文展开状态并自动标记为已读。
    pub(crate) fn toggle_expand(&mut self, id: u64) {
        if let Some(item) = self.items.iter_mut().find(|n| n.id == id) {
            item.read = true;
        }
        if self.expanded_item_id == Some(id) {
            self.expanded_item_id = None;
        } else {
            self.expanded_item_id = Some(id);
        }
    }

    /// 移除指定通知记录。
    pub(crate) fn dismiss(&mut self, id: u64) {
        self.items.retain(|n| n.id != id);
        if self.active_banner_id == Some(id) {
            self.active_banner_id = None;
        }
        if self.expanded_item_id == Some(id) {
            self.expanded_item_id = None;
        }
    }

    /// 清空全部通知记录并收起高亮播报。
    pub(crate) fn clear_all(&mut self) {
        self.items.clear();
        self.active_banner_id = None;
        self.expanded_item_id = None;
    }
}

fn format_utc_hms() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let day = secs % 86_400;
    format!("{:02}:{:02}:{:02}", day / 3600, (day % 3600) / 60, day % 60)
}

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

fn notify_accent_and_icon(level: NotifyLevel, cx: &App) -> (Hsla, &'static str) {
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
pub(super) struct IslandSnapshot {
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
fn capsule_idle_width(base_w: f32, workspace: &str, context: &str, unread_count: usize) -> f32 {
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
fn capsule_workspace_max_width(capsule_w: f32, has_unread: bool) -> f32 {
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
pub(super) fn render_dynamic_island(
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
        let summary = format!("{} · {}", notif.title, notif.message.replace('\n', " "));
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
pub(super) fn render_notification_popover(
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
                                                        .child(item.message.replace('\n', " ")),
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
                        let detail = v_flex()
                            .w_full()
                            .px_2p5()
                            .pb_2p5()
                            .pt_1p5()
                            .gap_2()
                            .border_t_1()
                            .border_color(accent.opacity(0.22))
                            .child(
                                div()
                                    .w_full()
                                    .text_xs()
                                    .line_height(px(17.))
                                    .whitespace_normal()
                                    .when(is_err, |el| el.font_family(t.mono_font_family.clone()))
                                    .text_color(t.foreground)
                                    .child(item.message.clone()),
                            )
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
                .w(px(400.))
                .max_h(px(540.))
                .overflow_hidden()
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
                        .max_h(px(450.))
                        .overflow_y_scroll()
                        .child(content),
                ),
        )
        .into_any_element()
}

/// 悬浮命令中心可执行动作类型。
#[derive(Clone, Debug)]
pub(super) enum CommandAction {
    /// 切换或加载已登记工作区。
    SwitchWorkspace(WorkspaceKey),
    /// 弹出选择目录以登记新工作区。
    ChooseWorkspaceDir,
    /// 重新扫描全局工作区登记表。
    ReloadCatalog,
    /// 切换当前工作区一级视图。
    OpenView(PrimaryView),
    /// 直达 CI/CD 流水线（可选指定环境下标）。
    OpenCicd(Option<usize>),
    /// 在 Git 视图打开指定仓库。
    OpenRepoGit(gitspace_domain::CheckoutIdentity),
    /// 在运维「仓库命令」打开指定仓库。
    OpenRepoOps { rel: String, cwd: PathBuf },
    /// 触发当前 Git 快速拉取或获取。
    TriggerGitAction(bool),
    /// 打开 Git 原生命令面板或文件定位面板。
    OpenGitPalette(bool),
    /// 切换深浅外观主题。
    ToggleTheme,
    /// 切换窗口毛玻璃半透明外框材质。
    OpenAppearanceSettings,
    /// 收起或展开当前视图主侧栏。
    ToggleSidebar,
    /// 打开右侧空间活动中心抽屉。
    OpenActivitySheet,
}

/// 命令中心单条检索条目。
#[derive(Clone, Debug)]
pub(super) struct CommandEntry {
    /// 分组标题。
    pub(super) group: &'static str,
    /// 主标题。
    pub(super) label: String,
    /// 辅助路径或说明。
    pub(super) subtitle: String,
    /// 1.5px 线性 SVG 图标名。
    pub(super) icon: &'static str,
    /// 快捷键提示文本。
    pub(super) shortcut: &'static str,
    /// 用于模糊匹配的小写检索关键字。
    pub(super) keywords: String,
    /// 确认后执行的动作。
    pub(super) action: CommandAction,
}

/// 驻留在窗口壳层 `AppShell` 上的 Raycast 风格悬浮命令中心状态。
pub(super) struct CommandCenter {
    /// 顶部搜索框输入状态。
    pub(super) input: Entity<InputState>,
    /// 当前高亮候选下标。
    pub(super) selected: usize,
    /// 是否以「工作区切换」优先排序（`⌘T` 模式）。
    pub(super) workspace_first: bool,
    /// 监听输入变更以自动将高亮重置到首项。
    _sub: Subscription,
}

impl CommandCenter {
    /// 创建命令中心状态并立即订阅输入变更。
    pub(super) fn new(
        workspace_first: bool,
        window: &mut Window,
        cx: &mut Context<AppShell>,
    ) -> Self {
        let placeholder = if workspace_first {
            "搜索工作区、仓库、视图或命令…"
        } else {
            "输入命令、仓库、分支、CI/CD 环境或工作区…"
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let _sub = cx.subscribe(&input, |shell, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                shell.reset_command_center_selection(cx);
            }
        });
        Self {
            input,
            selected: 0,
            workspace_first,
            _sub,
        }
    }

    /// 聚焦命令中心搜索输入框。
    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.read(cx).focus_handle(cx).focus(window, cx);
    }
}

/// 根据当前查询文本过滤并截断命令条目，保持高亮与键盘直达流畅。
pub(super) fn filter_commands(entries: Vec<CommandEntry>, query: &str) -> Vec<CommandEntry> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return entries.into_iter().take(48).collect();
    }
    let tokens: Vec<&str> = q.split_whitespace().collect();
    entries
        .into_iter()
        .filter(|e| {
            let hay = format!("{} {} {} {}", e.group, e.label, e.subtitle, e.keywords)
                .to_ascii_lowercase();
            tokens.iter().all(|tok| hay.contains(tok))
        })
        .take(48)
        .collect()
}

/// 渲染悬浮在窗口顶部的磨砂 Raycast 风格命令中心（配合 `Presence` 双向动画）。
pub(super) fn render_command_center_overlay(
    center: &CommandCenter,
    entries: Vec<CommandEntry>,
    progress: f32,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) -> AnyElement {
    let _ = window;
    let query = center.input.read(cx).value().to_string();
    let filtered = filter_commands(entries, &query);
    let selected = center.selected.min(filtered.len().saturating_sub(1));
    let t = cx.theme();
    let dark = t.is_dark();
    let actions_for_key: Rc<Vec<CommandAction>> =
        Rc::new(filtered.iter().map(|e| e.action.clone()).collect());
    let total_rows = filtered.len();

    let mut list = v_flex()
        .id("cmd-center-list")
        .flex_1()
        .min_h_0()
        .max_h(px(360.))
        .overflow_y_scroll()
        .p_1p5()
        .gap(px(2.));

    if filtered.is_empty() {
        list = list.child(
            v_flex()
                .w_full()
                .py_8()
                .items_center()
                .gap_1p5()
                .child(
                    shell::icon("search")
                        .size(px(20.))
                        .text_color(t.muted_foreground.opacity(0.6)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(t.muted_foreground)
                        .child("未找到匹配的工作区、仓库或命令"),
                ),
        );
    } else {
        let mut last_group = "";
        for (i, entry) in filtered.into_iter().enumerate() {
            if entry.group != last_group {
                last_group = entry.group;
                list = list.child(
                    div()
                        .px_2p5()
                        .pt(if i == 0 { px(4.) } else { px(8.) })
                        .pb(px(2.))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.muted_foreground.opacity(0.85))
                        .child(entry.group),
                );
            }
            let is_sel = i == selected;
            let action = entry.action;
            list = list.child(
                h_flex()
                    .id(("cmd-entry", i))
                    .w_full()
                    .h(px(34.))
                    .px_2p5()
                    .gap_2()
                    .items_center()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(is_sel, |el| {
                        el.bg(t.primary.opacity(if dark { 0.24 } else { 0.12 }))
                            .text_color(t.foreground)
                    })
                    .when(!is_sel, |el| el.hover(|s| s.bg(t.list_hover)))
                    .on_mouse_move(cx.listener(move |shell, _, _, cx| {
                        shell.hover_command_center_index(i, cx);
                    }))
                    .on_click(cx.listener(move |shell, _, w, cx| {
                        shell.execute_command_action(action.clone(), w, cx);
                    }))
                    .child(
                        shell::icon(entry.icon)
                            .size(px(15.))
                            .flex_shrink_0()
                            .text_color(if is_sel {
                                t.primary
                            } else {
                                t.muted_foreground
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .items_baseline()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_sm()
                                    .font_weight(if is_sel {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .child(entry.label),
                            )
                            .when(!entry.subtitle.is_empty(), |row| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(t.muted_foreground)
                                        .child(entry.subtitle),
                                )
                            }),
                    )
                    .when(!entry.shortcut.is_empty(), |row| {
                        row.child(shell::kbd_hint(entry.shortcut, "", cx))
                    }),
            );
        }
    }

    let card = v_flex()
        .id("cmd-center-card")
        .w(px(640.))
        .max_h(px(476.))
        .mt(px(72. - 12. * (1.0 - progress)))
        .overflow_hidden()
        .rounded(px(14.))
        .border_1()
        .border_color(if dark {
            rgba(0xffffff24).into()
        } else {
            t.border.opacity(0.95)
        })
        .bg(shell::surface_bg(cx))
        .shadow_lg()
        .opacity(progress)
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .capture_key_down(cx.listener(move |shell, ev: &KeyDownEvent, w, cx| {
            match ev.keystroke.key.as_str() {
                "escape" => {
                    cx.stop_propagation();
                    shell.close_command_center(w, cx);
                }
                "up" => {
                    cx.stop_propagation();
                    if total_rows > 0 {
                        shell.step_command_center(-1, total_rows, cx);
                    }
                }
                "down" => {
                    cx.stop_propagation();
                    if total_rows > 0 {
                        shell.step_command_center(1, total_rows, cx);
                    }
                }
                "enter" => {
                    if let Some(action) = actions_for_key.get(selected).cloned() {
                        cx.stop_propagation();
                        shell.execute_command_action(action, w, cx);
                    }
                }
                _ => {}
            }
        }))
        .child(
            h_flex()
                .w_full()
                .px_3()
                .py_2p5()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(t.border.opacity(0.75))
                .child(
                    shell::icon("search")
                        .size(px(16.))
                        .flex_shrink_0()
                        .text_color(t.muted_foreground),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&center.input).appearance(false).small()),
                )
                .child(shell::kbd_hint("Esc", "关闭", cx)),
        )
        .child(list)
        .child(
            h_flex()
                .w_full()
                .h(px(30.))
                .px_3()
                .gap_3()
                .items_center()
                .border_t_1()
                .border_color(t.border.opacity(0.6))
                .bg(t.muted.opacity(0.24))
                .text_size(px(11.))
                .text_color(t.muted_foreground)
                .child(shell::kbd_hint("↑↓", "选择", cx))
                .child(shell::kbd_hint("↵", "执行", cx))
                .child(div().flex_1())
                .child(div().child(format!("{total_rows} 条匹配"))),
        );

    div()
        .id("cmd-center-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .items_start()
        .bg(black().opacity(0.26 * progress))
        .on_click(cx.listener(|shell, _, w, cx| {
            shell.close_command_center(w, cx);
        }))
        .child(card)
        .into_any_element()
}

/// 按总仓库数与视口最大列数均分 Bento 行数，避免 `4 + 1` 孤卡错位并呈现自然大小节奏变化。
fn bento_row_counts(count: usize, max_cols: usize) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    if max_cols <= 1 || count <= max_cols {
        return vec![count];
    }
    let rows = count.div_ceil(max_cols);
    let base = count / rows;
    let rem = count % rows;
    (0..rows)
        .map(|r| if r < rem { base + 1 } else { base })
        .collect()
}

/// 将文档/需求原始状态映射为清晰的中文标签与语义色调，未知值保留原文。
fn doc_state_meta(raw: &str) -> (&str, shell::Tone) {
    match raw {
        "done" => ("已完成", shell::Tone::Success),
        "review" => ("验收中", shell::Tone::Warning),
        "active" | "in_progress" => ("进行中", shell::Tone::Primary),
        "new" => ("新建", shell::Tone::Neutral),
        "知识" => ("知识", shell::Tone::Primary),
        "项目" => ("项目", shell::Tone::Neutral),
        other => (other, shell::Tone::Neutral),
    }
}

/// 解析概览页仓库卡片的分支标签，跳过空串与纯空白后再回退。
fn resolve_overview_branch_label(
    active: Option<&str>,
    primary_choice: Option<&str>,
    cicd_branch: Option<&str>,
) -> String {
    [active, primary_choice, cicd_branch]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "点击进入 Git".into())
}

/// 概览页统一高质感 Bento 卡片容器（主题自适应抬升实底、柔和描边与多层物理阴影）。
fn overview_card(cx: &App) -> Div {
    let t = cx.theme();
    let dark = t.is_dark();
    v_flex()
        .overflow_hidden()
        .rounded(px(14.))
        .border_1()
        .border_color(if dark {
            rgba(0xffffff16).into()
        } else {
            t.border.opacity(0.68)
        })
        .bg(shell::card_bg(cx))
        .shadow(shell::card_shadow(dark))
}

/// 柔和渐变微底与细描边的图标徽章，用于卡片头部、工作区主标与仓库标识。
fn icon_badge(
    glyph: &'static str,
    accent: Hsla,
    size_px: f32,
    icon_px: f32,
    radius_px: f32,
    dark: bool,
    popover: Hsla,
) -> Div {
    let top = shell::mix_hsla(popover, accent, if dark { 0.24 } else { 0.14 });
    let bottom = shell::mix_hsla(popover, accent, if dark { 0.12 } else { 0.06 });
    div()
        .size(px(size_px))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius_px))
        .border_1()
        .border_color(accent.opacity(if dark { 0.34 } else { 0.22 }))
        .bg(linear_gradient(
            135.,
            linear_color_stop(top, 0.0),
            linear_color_stop(bottom, 1.0),
        ))
        .child(shell::icon(glyph).size(px(icon_px)).text_color(accent))
}

impl WorkspacePreview {
    /// 构建顶部灵动状态胶囊使用的轻量只读状态快照。
    pub(super) fn island_snapshot(&self, cx: &App) -> IslandSnapshot {
        let workspace = self
            .workspace_root_path()
            .map(short_name)
            .unwrap_or_default();
        let context = if let Some(p) = &self.git {
            crate::repositories::head(&p.snapshot.head)
        } else if let Some(prof) = &self.session.profile {
            format!("{} 仓", prof.repositories.len())
        } else {
            String::new()
        };
        let (cicd_running, cicd_stage, cicd_done, cicd_total) = self
            .ops
            .as_ref()
            .map(|o| {
                let c = &o.cicd;
                if !c.running {
                    return (false, None, 0, 0);
                }
                let total = c.live_targets.len();
                let done = c
                    .live_targets
                    .iter()
                    .filter(|r| {
                        matches!(
                            r.stage,
                            TargetStage::Passed | TargetStage::Failed | TargetStage::Skipped
                        )
                    })
                    .count();
                let stage = c
                    .live_targets
                    .iter()
                    .find(|r| {
                        matches!(
                            r.stage,
                            TargetStage::Preflight
                                | TargetStage::Building
                                | TargetStage::Verifying
                                | TargetStage::Uploading
                                | TargetStage::Deploying
                        )
                    })
                    .map(|r| format!("{} · {}", r.stage.label(), r.label));
                (true, stage, done, total)
            })
            .unwrap_or((false, None, 0, 0));
        let active_task = self
            .tasks
            .write_label()
            .map(ToOwned::to_owned)
            .or_else(|| self.running_ai_commit_label())
            .or_else(|| {
                self.tasks
                    .loading_label_for(&[
                        Lane::GitRepo,
                        Lane::GitPageMore,
                        Lane::GitCommit,
                        Lane::GitDiff,
                        Lane::GitBlame,
                        Lane::GitSearch,
                        Lane::GitTree,
                        Lane::GitFile,
                        Lane::Work,
                        Lane::Documents,
                        Lane::Ops,
                        Lane::Mcp,
                        Lane::Policy,
                        Lane::Scan,
                    ])
                    .map(ToOwned::to_owned)
            });
        let _ = cx;
        IslandSnapshot {
            workspace,
            context,
            cicd_running,
            cicd_stage,
            cicd_done,
            cicd_total,
            active_task,
            bg_running: self.running_bg_count(),
            pending_approvals: self.pending_approvals_count(),
            has_error: self.error.is_some(),
        }
    }

    /// 供全局命令中心读取当前工作区的仓库列表、CI/CD 环境与 Git 快捷状态。
    pub(super) fn append_workspace_commands(&self, out: &mut Vec<CommandEntry>) {
        if let Some(prof) = &self.session.profile {
            for co in &prof.repositories {
                let name = self.repo_display_name(&co.relative_path);
                let rel = co.relative_path.display().to_string();
                let cwd = prof.workspace.root.path.join(&co.relative_path);
                out.push(CommandEntry {
                    group: "当前工作区仓库",
                    label: format!("Git · {name}"),
                    subtitle: rel.clone(),
                    icon: "folder-git-2",
                    shortcut: "",
                    keywords: format!("repo git {name} {rel}"),
                    action: CommandAction::OpenRepoGit(co.clone()),
                });
                out.push(CommandEntry {
                    group: "当前工作区仓库",
                    label: format!("命令 · {name}"),
                    subtitle: rel.clone(),
                    icon: "terminal",
                    shortcut: "",
                    keywords: format!("ops cmd command {name} {rel}"),
                    action: CommandAction::OpenRepoOps { rel, cwd },
                });
            }
        }
        if let Some(ops) = &self.ops {
            for (idx, env) in ops.cicd.config.environments.iter().enumerate() {
                out.push(CommandEntry {
                    group: "CI/CD 环境",
                    label: format!("CI/CD · {}", env.name),
                    subtitle: if env.production {
                        "正式环境".into()
                    } else {
                        "测试 / 预发环境".into()
                    },
                    icon: "rocket",
                    shortcut: "",
                    keywords: format!("cicd deploy pipeline {}", env.name),
                    action: CommandAction::OpenCicd(Some(idx)),
                });
            }
        }
    }

    /// 切换全局命令中心直达 CI/CD 指定环境。
    pub(super) fn open_cicd_env(
        &mut self,
        env_idx: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ops_cicd(window, cx);
        if let (Some(idx), Some(ops)) = (env_idx, &mut self.ops)
            && idx < ops.cicd.config.environments.len()
        {
            ops.cicd.active_env = idx;
            cx.notify();
        }
    }

    /// 弹出右侧「空间活动中心」原生抽屉（通过壳层事件避免 `Sheet` 裁切）。
    pub(super) fn open_activity_sheet(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(WorkspaceEvent::OpenRightDrawer(DrawerKind::Activity));
    }

    /// 构建右侧「空间活动中心」抽屉内容。
    pub(super) fn build_activity_drawer_body(
        &self,
        owner: WeakEntity<Self>,
        cx: &App,
    ) -> (String, f32, AnyElement) {
        let snap = self.island_snapshot(cx);
        let latest_run = self.ops.as_ref().and_then(|o| o.cicd.runs.first().cloned());
        let open_shells = self.open_shell_count();
        let bg_items: Vec<(u64, String, String, bool, bool)> = self
            .bg_runs
            .iter()
            .map(|r| {
                (
                    r.id,
                    r.checkout_label.clone(),
                    r.title.clone(),
                    r.is_running(),
                    r.is_shell,
                )
            })
            .collect();
        let last_err = self.error.clone();
        let last_ok = self.receipt.clone();
        let owner = Some(owner);
        let t = cx.theme();
        let mut body = v_flex().w_full().gap_3();

        let o_cicd = owner.clone();
        let o_mcp = owner.clone();
        let o_err = owner.clone();
        let o_ok = owner.clone();

        let mut cicd_card =
            v_flex()
                .w_full()
                .p_3()
                .gap_2()
                .rounded(px(10.))
                .border_1()
                .border_color(t.border)
                .bg(t.muted.opacity(0.18))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(shell::icon("rocket").size(px(14.)).text_color(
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
                        .when_some(o_cicd, |row, o| {
                            row.child(
                                Button::new("drawer-open-cicd")
                                    .xsmall()
                                    .ghost()
                                    .label("打开")
                                    .on_click(move |_, w, cx| {
                                        let _ = o.update(cx, |v, cx| v.open_ops_cicd(w, cx));
                                    }),
                            )
                        }),
                );
        if snap.cicd_running {
            cicd_card = cicd_card.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        ProgressCircle::new("drawer-cicd-prog")
                            .small()
                            .loading(true),
                    )
                    .child(div().text_xs().text_color(t.primary).child(format!(
                        "{} ({}/{})",
                        snap.cicd_stage.as_deref().unwrap_or("执行中"),
                        snap.cicd_done,
                        snap.cicd_total
                    ))),
            );
        } else if let Some(run) = &latest_run {
            cicd_card = cicd_card.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(shell::badge(
                        if run.passed {
                            "通过"
                        } else if run.cancelled {
                            "中止"
                        } else {
                            "失败"
                        },
                        if run.passed {
                            shell::Tone::Success
                        } else if run.cancelled {
                            shell::Tone::Warning
                        } else {
                            shell::Tone::Danger
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(t.muted_foreground)
                            .child(format!(
                                "{} · {} · {}",
                                run.started_at,
                                run.env_name,
                                run.mode.label()
                            )),
                    ),
            );
        } else {
            cicd_card = cicd_card.child(
                div()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("暂无执行记录"),
            );
        }
        body = body.child(cicd_card);

        if snap.pending_approvals > 0 {
            body = body.child(
                h_flex()
                    .w_full()
                    .p_3()
                    .gap_2()
                    .items_center()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.danger.opacity(0.35))
                    .bg(t.danger.opacity(0.06))
                    .child(shell::pulse_dot("drawer-mcp-dot", t.danger))
                    .child(div().flex_1().text_xs().text_color(t.danger).child(format!(
                        "有 {} 项 MCP 操作等待人工审批",
                        snap.pending_approvals
                    )))
                    .when_some(o_mcp, |row, o| {
                        row.child(
                            Button::new("drawer-open-mcp")
                                .xsmall()
                                .outline()
                                .label("去审批")
                                .on_click(move |_, w, cx| {
                                    let _ = o.update(cx, |v, cx| v.open_mcp_view(w, cx));
                                }),
                        )
                    }),
            );
        }

        let mut bg_card = v_flex()
            .w_full()
            .p_3()
            .gap_2()
            .rounded(px(10.))
            .border_1()
            .border_color(t.border)
            .bg(t.muted.opacity(0.18))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        shell::icon("terminal")
                            .size(px(14.))
                            .text_color(t.muted_foreground),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!(
                                "后台任务 ({}) · 交互终端 ({open_shells})",
                                snap.bg_running
                            )),
                    ),
            );
        if bg_items.is_empty() {
            bg_card = bg_card.child(
                div()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("当前没有后台运行的命令或终端会话。"),
            );
        } else {
            for (id, co_label, title, running, is_shell) in &bg_items {
                let bid = *id;
                let o_focus = owner.clone();
                let o_stop = owner.clone();
                let active_cmd = *running && !*is_shell;
                bg_card = bg_card.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .child(if active_cmd {
                            shell::pulse_dot(("drawer-bg-dot", bid as usize), t.success)
                        } else if *is_shell && *running {
                            div()
                                .size(px(6.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(t.primary.opacity(0.65))
                                .into_any_element()
                        } else {
                            div()
                                .size(px(6.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(t.muted_foreground.opacity(0.4))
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
                        .child(shell::badge(
                            if active_cmd {
                                "运行中"
                            } else if *is_shell && *running {
                                "就绪"
                            } else {
                                "已结束"
                            },
                            if active_cmd {
                                shell::Tone::Success
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        ))
                        .when_some(o_focus, |row, o| {
                            row.child(
                                Button::new(("drawer-bg-open", bid as usize))
                                    .xsmall()
                                    .ghost()
                                    .label("查看")
                                    .on_click(move |_, w, cx| {
                                        let _ = o.update(cx, |v, cx| v.focus_bg_run(bid, w, cx));
                                    }),
                            )
                        })
                        .when(active_cmd, |row| {
                            row.when_some(o_stop, |r, o| {
                                r.child(
                                    Button::new(("drawer-bg-stop", bid as usize))
                                        .xsmall()
                                        .ghost()
                                        .label("停止")
                                        .on_click(move |_, _, cx| {
                                            let _ = o
                                                .update(cx, |v, cx| v.stop_background_run(bid, cx));
                                        }),
                                )
                            })
                        }),
                );
            }
        }
        body = body.child(bg_card);

        if let Some(err) = &last_err {
            let err_detail = err.clone();
            body = body.child(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1p5()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.danger.opacity(0.35))
                    .bg(t.danger.opacity(0.06))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.danger)
                            .child("最近错误"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .line_height(px(18.))
                            .whitespace_normal()
                            .text_color(t.foreground)
                            .child(err.clone()),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .pt_1()
                            .child(
                                Button::new("drawer-err-copy")
                                    .xsmall()
                                    .outline()
                                    .icon(shell::icon("copy").size(px(11.)))
                                    .label("复制详情")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            err_detail.clone(),
                                        ));
                                    }),
                            )
                            .when_some(o_err, |r, o| {
                                r.child(
                                    Button::new("drawer-err-clear")
                                        .xsmall()
                                        .ghost()
                                        .label("清除")
                                        .on_click(move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                v.error = None;
                                                cx.notify();
                                            });
                                        }),
                                )
                            }),
                    ),
            );
        } else if let Some(ok) = &last_ok {
            body = body.child(
                h_flex()
                    .w_full()
                    .p_3()
                    .gap_2()
                    .items_center()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.success.opacity(0.3))
                    .bg(t.success.opacity(0.06))
                    .child(
                        shell::icon("circle-check")
                            .size(px(14.))
                            .text_color(t.success),
                    )
                    .child(div().flex_1().min_w_0().text_xs().child(ok.clone()))
                    .when_some(o_ok, |r, o| {
                        r.child(
                            Button::new("drawer-ok-clear")
                                .xsmall()
                                .ghost()
                                .label("清除")
                                .on_click(move |_, _, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        v.receipt = None;
                                        cx.notify();
                                    });
                                }),
                        )
                    }),
            );
        }

        ("空间活动中心".into(), 420.0, body.into_any_element())
    }

    /// 渲染「多仓空间总览」Bento 卡片墙视图（上半区动态洞察与放大排版，下半区仓库矩阵自适应均分对齐，零同步 Git 开销）。
    pub(super) fn bento_overview_body(
        &self,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let t = cx.theme();
        let dark = t.is_dark();
        let link_color = t.link;
        let card_bg = shell::card_bg(cx);
        let Some(profile) = &self.session.profile else {
            return shell::panel(cx)
                .flex_1()
                .child(shell::toolbar(cx).child(shell::title("多仓空间总览")))
                .child(shell::empty(
                    "layout-grid",
                    "尚未选择工作区",
                    "请选择客户目录并完成仓库登记后，在此总览全部仓库状态。",
                    cx,
                ))
                .into_any_element();
        };

        let ws_name = short_name(&profile.workspace.root.path);
        let ws_path = profile.workspace.root.path.display().to_string();
        let repo_count = profile.repositories.len();
        let bg_running = self.running_bg_count();
        let approvals = self.pending_approvals_count();
        let recent_runs: Vec<_> = self
            .ops
            .as_ref()
            .map(|o| o.cicd.runs.iter().take(6).cloned().collect())
            .unwrap_or_default();
        let latest_run_tone = recent_runs.first().map(|r| {
            if r.passed {
                ("最近通过", shell::Tone::Success)
            } else if r.cancelled {
                ("最近中止", shell::Tone::Warning)
            } else {
                ("最近失败", shell::Tone::Danger)
            }
        });

        // 先行聚合仓库快照元数据，供主头栏汇总、上半区模板快启与下半区矩阵共用。
        struct RepoCardData {
            idx: usize,
            co: gitspace_domain::CheckoutIdentity,
            name: String,
            rel: String,
            cwd: PathBuf,
            branch_label: String,
            dirty_count: usize,
            repo_checkouts: Vec<(String, PathBuf, String, bool)>,
            repo_tpl_path: Option<PathBuf>,
            wt_count: usize,
            extra_wt_branches: Vec<String>,
            cmd_count: usize,
            cicd_live: Option<gitspace_workspace::TargetRunRecord>,
            latest_commit: Option<(String, String)>,
            cicd_error: Option<String>,
            bg_live: bool,
        }

        let mut repo_items: Vec<RepoCardData> = Vec::with_capacity(repo_count);
        let mut all_templates: Vec<(String, String, PathBuf, gitspace_domain::CheckoutIdentity)> =
            Vec::new();
        let mut total_wts = 0usize;
        let mut total_cmds = 0usize;

        for (idx, co) in profile.repositories.iter().enumerate() {
            let name = self.repo_display_name(&co.relative_path);
            let rel = co.relative_path.display().to_string();
            let cwd = profile.workspace.root.path.join(&co.relative_path);
            let proj_repo = self.runtime.projection().repos.get(&rel);
            let active_git = self
                .git
                .as_ref()
                .filter(|g| g.snapshot.checkout == *co)
                .map(|g| {
                    (
                        crate::repositories::head(&g.snapshot.head),
                        g.snapshot.status.changes.len(),
                    )
                })
                .or_else(|| proj_repo.map(|p| (p.branch.clone(), p.dirty_count)));
            let cicd_live = self.ops.as_ref().and_then(|o| {
                o.cicd
                    .live_targets
                    .iter()
                    .find(|r| r.repo_rel == rel)
                    .cloned()
            });
            let primary_choice_branch = self.ops.as_ref().and_then(|o| {
                o.cicd
                    .choices
                    .get(&rel)
                    .and_then(|c| c.checkouts.iter().find(|x| x.is_primary))
                    .map(|x| x.branch.as_str())
            });
            let branch_label = resolve_overview_branch_label(
                active_git.as_ref().map(|(br, _)| br.as_str()),
                primary_choice_branch,
                cicd_live.as_ref().map(|c| c.branch.as_str()),
            );
            let dirty_count = active_git.map(|(_, n)| n).unwrap_or(0);
            let mut repo_checkouts: Vec<(String, PathBuf, String, bool)> = self
                .ops
                .as_ref()
                .and_then(|o| o.cicd.choices.get(&rel))
                .map(|c| {
                    c.checkouts
                        .iter()
                        .map(|x| {
                            (
                                x.label.clone(),
                                x.path.clone(),
                                x.branch.clone(),
                                x.is_primary,
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .filter(|v| !v.is_empty())
                .or_else(|| {
                    self.ops
                        .as_ref()
                        .and_then(|o| o.repo_ops.repos.iter().find(|r| r.rel == rel))
                        .map(|r| {
                            r.checkouts
                                .iter()
                                .enumerate()
                                .map(|(ci, (lbl, path))| {
                                    let br =
                                        lbl.split(" · ").nth(1).unwrap_or(lbl.as_str()).to_owned();
                                    (lbl.clone(), path.clone(), br, ci == 0)
                                })
                                .collect::<Vec<_>>()
                        })
                })
                .unwrap_or_default();
            if let Some(board) = &self.board {
                for tpl in board.template_worktrees() {
                    if tpl.repo == rel && !repo_checkouts.iter().any(|(_, p, _, _)| p == &tpl.path)
                    {
                        repo_checkouts.push((
                            format!("模板工作树 · {}", tpl.branch),
                            tpl.path.clone(),
                            tpl.branch.clone(),
                            false,
                        ));
                    }
                }
            }
            for (_, path, branch, _) in &repo_checkouts {
                if super::git::commands::is_template_worktree_path(path)
                    && !all_templates.iter().any(|(_, _, p, _)| p == path)
                {
                    all_templates.push((name.clone(), branch.clone(), path.clone(), co.clone()));
                }
            }
            let repo_tpl_path = repo_checkouts
                .iter()
                .find(|(_, path, _, _)| super::git::commands::is_template_worktree_path(path))
                .map(|(_, path, _, _)| path.clone());
            let wt_count = repo_checkouts.len().max(1);
            total_wts += wt_count;
            let extra_wt_branches: Vec<String> = repo_checkouts
                .iter()
                .filter(|(_, _, _, is_primary)| !*is_primary)
                .map(|(_, _, branch, _)| branch.clone())
                .collect();
            let cmd_count = self
                .ops
                .as_ref()
                .and_then(|o| o.repo_ops.repos.iter().find(|r| r.rel == rel))
                .map(|r| r.commands.len())
                .unwrap_or(0);
            total_cmds += cmd_count;
            let latest_commit: Option<(String, String)> = self
                .git
                .as_ref()
                .filter(|g| g.snapshot.checkout == *co)
                .and_then(|g| {
                    g.snapshot.commits.first().map(|c| {
                        let oid = c.oid.short().to_owned();
                        (oid, c.subject.clone())
                    })
                })
                .or_else(|| {
                    cicd_live
                        .as_ref()
                        .filter(|c| !c.commit_oid.is_empty())
                        .map(|c| {
                            let short = if c.commit_oid.len() >= 8 {
                                c.commit_oid[..8].to_owned()
                            } else {
                                c.commit_oid.clone()
                            };
                            (short, c.branch.clone())
                        })
                });
            let cicd_error = cicd_live
                .as_ref()
                .filter(|c| c.stage == gitspace_workspace::TargetStage::Failed)
                .and_then(|c| c.error.clone());
            let bg_live = self.running_bg_for_checkout(co).is_some();

            repo_items.push(RepoCardData {
                idx,
                co: co.clone(),
                name,
                rel,
                cwd,
                branch_label,
                dirty_count,
                repo_checkouts,
                repo_tpl_path,
                wt_count,
                extra_wt_branches,
                cmd_count,
                cicd_live,
                latest_commit,
                cicd_error,
                bg_live,
            });
        }

        let has_hdr_status = bg_running > 0 || approvals > 0 || latest_run_tone.is_some();
        let header = h_flex()
            .w_full()
            .h(px(56.))
            .flex_shrink_0()
            .px_5()
            .gap_3()
            .items_center()
            .rounded_t(px(11.))
            .border_b_1()
            .border_color(t.border.opacity(0.5))
            .bg(linear_gradient(
                90.,
                linear_color_stop(
                    shell::mix_hsla(card_bg, link_color, if dark { 0.08 } else { 0.035 }),
                    0.0,
                ),
                linear_color_stop(card_bg, 1.0),
            ))
            .child(icon_badge(
                "layout-grid",
                link_color,
                32.0,
                16.0,
                10.0,
                dark,
                card_bg,
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .text_size(px(16.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.foreground)
                            .child(ws_name),
                    )
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(t.muted_foreground)
                            .child(format!(
                                "空间总览 · {repo_count} 仓 · {total_wts} 工作树 · {total_cmds} 命令"
                            )),
                    ),
            )
            .when(bg_running > 0, |bar| {
                bar.child(shell::status_pill(
                    format!("运行中 {bg_running}"),
                    shell::Tone::Success,
                    true,
                    cx,
                ))
            })
            .when(approvals > 0, |bar| {
                bar.child(shell::status_pill(
                    format!("待审批 {approvals}"),
                    shell::Tone::Danger,
                    true,
                    cx,
                ))
            })
            .when_some(latest_run_tone, |bar, (lbl, tone)| {
                bar.child(
                    div()
                        .id("bento-hdr-run-pill")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx)))
                        .child(shell::status_pill(lbl, tone, true, cx)),
                )
            })
            .when(has_hdr_status, |bar| {
                bar.child(
                    div()
                        .w(px(1.))
                        .h(px(16.))
                        .flex_shrink_0()
                        .bg(t.border.opacity(0.55)),
                )
            })
            .child(
                Button::new("bento-goto-cicd")
                    .small()
                    .outline()
                    .icon(shell::icon("rocket").size(px(12.)))
                    .label("CI/CD 流水线")
                    .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx))),
            )
            .child(
                Button::new("bento-refresh")
                    .small()
                    .ghost()
                    .icon(shell::icon("refresh-cw").size(px(13.)))
                    .tooltip("重新扫描工作区仓库   ⌘R")
                    .on_click(cx.listener(|v, _, w, cx| v.refresh(w, cx))),
            );

        // 上半区卡片 1：文档与需求动态（主阅读卡，放大标题与行字号）。
        let desk_counts = self.desk.as_ref().map(super::documents::Desk::doc_counts);
        let work_count = desk_counts
            .map(|(_, req, _)| req)
            .or_else(|| {
                self.board.as_ref().map(|b| {
                    b.pages()
                        .filter(|pg| {
                            pg.document.kind == gitspace_domain::documents::Kind::Requirement
                        })
                        .count()
                })
            })
            .unwrap_or_else(|| self.runtime.projection().docs.req_count);
        let recent_docs: Vec<(String, String, String, Vec<String>)> = self
            .desk
            .as_ref()
            .map(super::documents::Desk::recent_pages)
            .filter(|v| !v.is_empty())
            .or_else(|| {
                self.board.as_ref().map(|b| {
                    let mut list: Vec<_> = b
                        .pages()
                        .filter(|pg| {
                            pg.document.kind == gitspace_domain::documents::Kind::Requirement
                        })
                        .map(|pg| {
                            let st = pg.document.state.clone().unwrap_or_else(|| "doc".into());
                            (
                                pg.document.key.id.clone(),
                                pg.document.title.clone(),
                                st,
                                pg.document.tags.clone(),
                            )
                        })
                        .collect();
                    list.sort_by(|a, b| b.0.cmp(&a.0));
                    list.truncate(8);
                    list
                })
            })
            .unwrap_or_default();
        let active_req_count = desk_counts
            .map(|(_, _, active)| active)
            .or_else(|| {
                self.board.as_ref().map(|b| {
                    b.pages()
                        .filter(|pg| {
                            pg.document.kind == gitspace_domain::documents::Kind::Requirement
                                && matches!(
                                    pg.document.state.as_deref(),
                                    Some("active" | "review" | "in_progress")
                                )
                        })
                        .count()
                })
            })
            .unwrap_or(0);

        let mut docs_body = v_flex().w_full().flex_1().p_2().gap_0();
        if recent_docs.is_empty() {
            docs_body = docs_body.child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_5()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .text_color(t.muted_foreground)
                            .child("尚未加载本区文档与需求动态。"),
                    )
                    .child(
                        Button::new("bento-load-docs")
                            .small()
                            .outline()
                            .label("载入文档")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.read_work(false, w, cx);
                                v.open_documents(w, cx);
                            })),
                    ),
            );
        } else {
            for (didx, (did, title, state, tags)) in recent_docs.iter().enumerate() {
                let doc_id = did.clone();
                let tip_text = format!("{did} · {title}");
                let (state_label, state_tone) = doc_state_meta(state.as_str());
                let state_color = match state_tone {
                    shell::Tone::Success => t.success,
                    shell::Tone::Warning => t.warning,
                    shell::Tone::Danger => t.danger,
                    shell::Tone::Primary => link_color,
                    shell::Tone::Neutral => t.muted_foreground,
                };
                docs_body = docs_body.child(
                    h_flex()
                        .id(("bento-doc", didx))
                        .w_full()
                        .min_h(px(38.))
                        .px_3()
                        .py(px(7.))
                        .gap_2p5()
                        .items_center()
                        .rounded(px(8.))
                        .when(didx > 0, |el| {
                            el.border_t_1().border_color(t.border.opacity(0.28))
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(t.list_hover))
                        .tooltip(move |w, cx| Tooltip::new(tip_text.clone()).build(w, cx))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.pending_doc_id = Some(doc_id.clone());
                            v.navigate_view(PrimaryView::Documents.index(), w, cx);
                        }))
                        .child(
                            h_flex()
                                .w(px(58.))
                                .flex_shrink_0()
                                .gap(px(6.))
                                .items_center()
                                .child(
                                    div()
                                        .size(px(7.))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(state_color),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(state_color)
                                        .child(state_label.to_owned()),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(14.))
                                .line_height(px(21.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.foreground)
                                .child(title.clone()),
                        )
                        .children(tags.iter().take(2).map(|tag| {
                            div()
                                .flex_shrink_0()
                                .h(px(21.))
                                .max_w(px(76.))
                                .px_2()
                                .flex()
                                .items_center()
                                .truncate()
                                .rounded(px(6.))
                                .bg(link_color.opacity(if dark { 0.16 } else { 0.085 }))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(link_color)
                                .child(tag.clone())
                        })),
                );
            }
        }
        let docs_summary = overview_card(cx)
            .flex_grow(1.4)
            .flex_basis(px(370.))
            .min_w(px(300.))
            .min_h(px(280.))
            .child(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(t.border.opacity(0.45))
                    .child(icon_badge(
                        "book-open",
                        link_color,
                        28.0,
                        14.0,
                        8.0,
                        dark,
                        card_bg,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(14.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child("文档与需求动态"),
                    )
                    .when(active_req_count > 0, |r| {
                        r.child(shell::status_pill(
                            format!("进行中 {active_req_count}"),
                            shell::Tone::Primary,
                            true,
                            cx,
                        ))
                    })
                    .child(
                        Button::new("bento-new-work")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("plus").size(px(12.)))
                            .label("新建")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.navigate_view(PrimaryView::Work.index(), w, cx);
                                v.read_work(true, w, cx);
                            })),
                    )
                    .child(
                        Button::new("bento-goto-docs")
                            .xsmall()
                            .ghost()
                            .label("文档库")
                            .child(shell::icon("arrow-up-right").size(px(12.)))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.navigate_view(PrimaryView::Documents.index(), w, cx)
                            })),
                    ),
            )
            .child(docs_body);

        // 上半区卡片 2：近期 CI/CD 流水线（部署时间线 + 非零统计与迷你比例条）。
        let mut cicd_body = v_flex().w_full().flex_1().p_2().gap_0();
        if recent_runs.is_empty() {
            cicd_body = cicd_body.child(
                div()
                    .px_3()
                    .py_5()
                    .text_size(px(13.))
                    .text_color(t.muted_foreground)
                    .child("尚未运行过本地 CI/CD 流水线，点击右上角即可打开。"),
            );
        } else {
            for (ridx, rec) in recent_runs.iter().enumerate() {
                let ok_n = rec
                    .targets
                    .iter()
                    .filter(|x| x.stage == gitspace_workspace::TargetStage::Passed)
                    .count();
                let fail_n = rec
                    .targets
                    .iter()
                    .filter(|x| x.stage == gitspace_workspace::TargetStage::Failed)
                    .count();
                let abort_n = rec
                    .targets
                    .iter()
                    .filter(|x| x.stage == gitspace_workspace::TargetStage::Cancelled)
                    .count();
                let (st_lbl, st_color) = if rec.passed {
                    ("通过", t.success)
                } else if rec.cancelled {
                    ("中止", t.warning)
                } else {
                    ("失败", t.danger)
                };
                let has_counts = ok_n > 0 || fail_n > 0 || abort_n > 0;
                cicd_body = cicd_body.child(
                    h_flex()
                        .id(("bento-run", ridx))
                        .w_full()
                        .px_3()
                        .py_2p5()
                        .gap_3()
                        .items_center()
                        .rounded(px(8.))
                        .when(ridx > 0, |el| {
                            el.border_t_1().border_color(t.border.opacity(0.28))
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(t.list_hover))
                        .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx)))
                        .child(
                            div()
                                .w(px(3.))
                                .h(px(28.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(st_color),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .text_size(px(14.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.foreground)
                                        .child(format!("{} · {}", rec.env_name, rec.mode.label())),
                                )
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .text_size(px(12.))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(st_color)
                                                .child(st_lbl),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(t.muted_foreground.opacity(0.55))
                                                .child("·"),
                                        )
                                        .child(
                                            shell::icon("clock")
                                                .size(px(11.))
                                                .flex_shrink_0()
                                                .text_color(t.muted_foreground),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .font_family(t.mono_font_family.clone())
                                                .text_color(t.muted_foreground)
                                                .child(rec.started_at.clone()),
                                        ),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_shrink_0()
                                .items_end()
                                .gap(px(5.))
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .font_family(t.mono_font_family.clone())
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .when(!has_counts, |r| {
                                            r.child(
                                                div()
                                                    .text_color(t.muted_foreground)
                                                    .child("0 目标"),
                                            )
                                        })
                                        .when(ok_n > 0, |r| {
                                            r.child(
                                                div()
                                                    .text_color(t.success)
                                                    .child(format!("通过 {ok_n}")),
                                            )
                                        })
                                        .when(fail_n > 0, |r| {
                                            r.child(
                                                div()
                                                    .text_color(t.danger)
                                                    .child(format!("失败 {fail_n}")),
                                            )
                                        })
                                        .when(abort_n > 0, |r| {
                                            r.child(
                                                div()
                                                    .text_color(t.warning)
                                                    .child(format!("中止 {abort_n}")),
                                            )
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .w(px(52.))
                                        .h(px(4.))
                                        .rounded_full()
                                        .overflow_hidden()
                                        .bg(t.muted)
                                        .when(ok_n > 0, |bar| {
                                            bar.child(
                                                div().h_full().flex_grow(ok_n as f32).bg(t.success),
                                            )
                                        })
                                        .when(fail_n > 0, |bar| {
                                            bar.child(
                                                div()
                                                    .h_full()
                                                    .flex_grow(fail_n as f32)
                                                    .bg(t.danger),
                                            )
                                        })
                                        .when(abort_n > 0, |bar| {
                                            bar.child(
                                                div()
                                                    .h_full()
                                                    .flex_grow(abort_n as f32)
                                                    .bg(t.warning),
                                            )
                                        }),
                                ),
                        ),
                );
            }
        }
        let cicd_summary = overview_card(cx)
            .flex_grow(1.15)
            .flex_basis(px(320.))
            .min_w(px(280.))
            .min_h(px(280.))
            .child(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(t.border.opacity(0.45))
                    .child(icon_badge(
                        "rocket", link_color, 28.0, 14.0, 8.0, dark, card_bg,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(14.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child("近期 CI/CD 流水线"),
                    )
                    .when(!recent_runs.is_empty(), |r| {
                        r.child(shell::count_badge(recent_runs.len(), cx))
                    })
                    .child(
                        Button::new("bento-cicd-all")
                            .xsmall()
                            .ghost()
                            .label("前往")
                            .child(shell::icon("arrow-up-right").size(px(12.)))
                            .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx))),
                    ),
            )
            .child(cicd_body);

        // 上半区卡片 3：工作区实时动态（一体式指标带 + 极简模板环境行 + 可复制路径脚条）。
        let kpi_cell = |id: &'static str,
                        label: &'static str,
                        value: usize,
                        accent: Hsla,
                        highlight: bool,
                        pulse: bool|
         -> Stateful<Div> {
            v_flex()
                .id(id)
                .flex_1()
                .min_w_0()
                .px_3()
                .py_2p5()
                .gap(px(2.))
                .cursor_pointer()
                .hover(|s| s.bg(t.list_hover.opacity(0.75)))
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .when(pulse, |r| r.child(shell::pulse_dot((id, 1usize), accent)))
                        .child(
                            div()
                                .text_size(px(22.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if highlight { accent } else { t.foreground })
                                .child(value.to_string()),
                        ),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(t.muted_foreground)
                        .child(label),
                )
        };

        let mut activity_mid = v_flex().w_full().px_3().py_2p5().gap_2();
        if !all_templates.is_empty() {
            let mut tpl_box = v_flex().w_full().gap_1().child(
                h_flex()
                    .px_1()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.muted_foreground)
                            .child("本地模板开发环境"),
                    )
                    .child(shell::count_badge(all_templates.len(), cx)),
            );
            for (tidx, (rname, br, path, co)) in all_templates.into_iter().take(6).enumerate() {
                let rel_ops = co.relative_path.display().to_string();
                let path_ops = path.clone();
                let path_term = path.clone();
                let path_git = path;
                let co_term = co.clone();
                let co_git = co;
                tpl_box = tpl_box.child(
                    h_flex()
                        .w_full()
                        .min_h(px(32.))
                        .px_2()
                        .py(px(3.))
                        .gap_2()
                        .items_center()
                        .rounded(px(7.))
                        .hover(|s| s.bg(t.list_hover))
                        .child(
                            shell::icon("cpu")
                                .size(px(13.))
                                .flex_shrink_0()
                                .text_color(link_color.opacity(0.85)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.foreground)
                                .child(rname),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(72.))
                                .truncate()
                                .font_family(t.mono_font_family.clone())
                                .text_size(px(11.5))
                                .text_color(t.muted_foreground)
                                .child(br),
                        )
                        .child(
                            Button::new(("bento-tpl-ops", tidx))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("play").size(px(11.)))
                                .label("启动")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_ops_for_checkout(
                                        rel_ops.clone(),
                                        path_ops.clone(),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(("bento-tpl-term", tidx))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("terminal").size(px(11.)))
                                .tooltip("在内置终端打开该模板工作树")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let id = v.start_terminal_session(
                                        co_term.clone(),
                                        path_term.clone(),
                                        w,
                                        cx,
                                    );
                                    v.focus_bg_run(id, w, cx);
                                })),
                        )
                        .child(
                            Button::new(("bento-tpl-git", tidx))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("git-branch").size(px(11.)))
                                .tooltip("在 Git 视图打开该模板工作树")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_repo_worktree(co_git.clone(), path_git.clone(), w, cx);
                                })),
                        ),
                );
            }
            activity_mid = activity_mid.child(tpl_box);
        }
        let live_runs: Vec<(u64, String, String)> = self
            .bg_runs
            .iter()
            .filter(|r| r.is_running())
            .take(4)
            .map(|r| (r.id, r.checkout_label.clone(), r.title.clone()))
            .collect();
        if !live_runs.is_empty() {
            let mut bg_box = v_flex()
                .w_full()
                .gap_1()
                .pt_2()
                .border_t_1()
                .border_color(t.border.opacity(0.45))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.muted_foreground)
                        .child("运行中的后台会话"),
                );
            for (bidx, (rid, label, title)) in live_runs.into_iter().enumerate() {
                bg_box = bg_box.child(
                    h_flex()
                        .id(("bento-bg-live", bidx))
                        .w_full()
                        .px_2()
                        .py(px(4.))
                        .gap_2()
                        .items_center()
                        .rounded(px(7.))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.list_hover))
                        .on_click(cx.listener(move |v, _, w, cx| v.focus_bg_run(rid, w, cx)))
                        .child(shell::pulse_dot(("bento-live-dot", bidx), t.success))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .text_color(t.foreground)
                                .child(format!("{label} · {title}")),
                        ),
                );
            }
            activity_mid = activity_mid.child(bg_box);
        }

        let ws_path_tip = ws_path.clone();
        let activity_summary = overview_card(cx)
            .flex_grow(1.0)
            .flex_basis(px(290.))
            .min_w(px(260.))
            .min_h(px(280.))
            .child(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(t.border.opacity(0.45))
                    .child(icon_badge(
                        "activity",
                        if bg_running > 0 {
                            t.success
                        } else {
                            link_color
                        },
                        28.0,
                        14.0,
                        8.0,
                        dark,
                        card_bg,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(14.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child("工作区实时动态"),
                    )
                    .child(
                        Button::new("bento-open-sheet")
                            .xsmall()
                            .ghost()
                            .label("活动中心")
                            .child(shell::icon("arrow-up-right").size(px(12.)))
                            .on_click(cx.listener(|v, _, w, cx| v.open_activity_sheet(w, cx))),
                    ),
            )
            .child(
                div().w_full().px_3().pt_3().child(
                    h_flex()
                        .w_full()
                        .overflow_hidden()
                        .rounded(px(11.))
                        .border_1()
                        .border_color(t.border.opacity(0.45))
                        .bg(shell::mix_hsla(card_bg, t.muted, 0.5))
                        .child(
                            kpi_cell(
                                "bento-kpi-work",
                                "需求总数",
                                work_count,
                                link_color,
                                false,
                                false,
                            )
                            .rounded_l(px(10.))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.navigate_view(PrimaryView::Work.index(), w, cx)
                            })),
                        )
                        .child(
                            div()
                                .w(px(1.))
                                .h(px(34.))
                                .flex_shrink_0()
                                .bg(t.border.opacity(0.45)),
                        )
                        .child(
                            kpi_cell(
                                "bento-kpi-bg",
                                "后台会话",
                                self.bg_runs.len(),
                                t.success,
                                bg_running > 0,
                                bg_running > 0,
                            )
                            .on_click(cx.listener(|v, _, w, cx| v.open_activity_sheet(w, cx))),
                        )
                        .child(
                            div()
                                .w(px(1.))
                                .h(px(34.))
                                .flex_shrink_0()
                                .bg(t.border.opacity(0.45)),
                        )
                        .child(
                            kpi_cell(
                                "bento-kpi-mcp",
                                "MCP 待审批",
                                approvals,
                                t.danger,
                                approvals > 0,
                                approvals > 0,
                            )
                            .rounded_r(px(10.))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.navigate_view(PrimaryView::Mcp.index(), w, cx)
                            })),
                        ),
                ),
            )
            .child(activity_mid)
            .child(div().flex_1())
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded_b(px(13.))
                    .border_t_1()
                    .border_color(t.border.opacity(0.45))
                    .bg(shell::mix_hsla(card_bg, t.muted, 0.3))
                    .child(
                        shell::icon("folder")
                            .size(px(12.5))
                            .flex_shrink_0()
                            .text_color(t.muted_foreground),
                    )
                    .child(
                        div()
                            .id("bento-ws-path")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font_family.clone())
                            .text_size(px(11.5))
                            .text_color(t.muted_foreground)
                            .tooltip(move |w, cx| Tooltip::new(ws_path_tip.clone()).build(w, cx))
                            .child(ws_path.clone()),
                    )
                    .child(
                        Clipboard::new("bento-copy-ws-path")
                            .value(ws_path)
                            .tooltip("复制工作区根目录路径"),
                    ),
            );

        // 下半区：已登记仓库 Bento 卡片矩阵（按可用宽度智能均分行，例如 5 仓呈 3 + 2 齐平排布）。
        let avail_w = (f32::from(window.viewport_size().width) - 60.0 - 56.0).max(320.0);
        let max_cols = if avail_w >= 1220.0 {
            4
        } else if avail_w >= 880.0 {
            3
        } else if avail_w >= 580.0 {
            2
        } else {
            1
        };
        let row_counts = bento_row_counts(repo_items.len(), max_cols);
        let mut repo_iter = repo_items.into_iter();
        let mut repo_rows_el = v_flex().w_full().gap_3p5();

        for row_cols in row_counts {
            let mut row_el = h_flex().w_full().gap_3p5().items_stretch();
            for _ in 0..row_cols {
                let Some(item) = repo_iter.next() else { break };
                let idx = item.idx;
                let co = item.co;
                let rel = item.rel;
                let is_failed = item
                    .cicd_live
                    .as_ref()
                    .is_some_and(|c| c.stage == gitspace_workspace::TargetStage::Failed);
                let has_semantic_state = is_failed || item.bg_live || item.dirty_count > 0;
                let state_accent = if is_failed {
                    t.danger
                } else if item.bg_live {
                    t.success
                } else if item.dirty_count > 0 {
                    t.warning
                } else {
                    link_color
                };
                let hover_shadow = shell::card_hover_shadow(dark, state_accent);
                let max_wt_chips = if row_cols <= 2 { 3 } else { 2 };
                let chip_max_w = if row_cols <= 2 { px(210.) } else { px(156.) };
                let telemetry_text = match (item.wt_count > 1, item.cmd_count > 0) {
                    (true, true) => Some(format!("{} 树 · {} 命令", item.wt_count, item.cmd_count)),
                    (true, false) => Some(format!("{} 树", item.wt_count)),
                    (false, true) => Some(format!("{} 命令", item.cmd_count)),
                    (false, false) => None,
                };

                let co_open = co.clone();
                let co_git = co.clone();
                let co_term = co.clone();
                let rel_ops = rel.clone();
                let cwd_ops = item.cwd.clone();
                let cwd_term = item.cwd;
                let rel_tip = rel.clone();

                let repo_icon_el = if has_semantic_state {
                    icon_badge("folder-git-2", state_accent, 32.0, 15.5, 9.0, dark, card_bg)
                } else {
                    div()
                        .size(px(32.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(9.))
                        .border_1()
                        .border_color(t.border.opacity(0.5))
                        .bg(shell::mix_hsla(card_bg, t.muted, 0.65))
                        .child(
                            shell::icon("folder-git-2")
                                .size(px(15.5))
                                .text_color(link_color),
                        )
                };

                let card_inner = overview_card(cx)
                    .id(("bento-card", idx))
                    .w_full()
                    .h_full()
                    .cursor_pointer()
                    .hover(move |s| {
                        s.border_color(state_accent.opacity(0.48))
                            .shadow(hover_shadow.clone())
                    })
                    .on_click(cx.listener(move |v, _, w, cx| {
                        let q = v.query_for_checkout(co_open.clone());
                        v.open_git(q, w, cx);
                    }))
                    .when(has_semantic_state, |card| {
                        card.child(
                            div()
                                .mx(px(14.))
                                .h(px(2.5))
                                .flex_shrink_0()
                                .rounded_b_full()
                                .bg(linear_gradient(
                                    90.,
                                    linear_color_stop(state_accent.opacity(0.72), 0.0),
                                    linear_color_stop(state_accent.opacity(0.14), 1.0),
                                )),
                        )
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .w_full()
                            .p_3p5()
                            .gap_2p5()
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2p5()
                                    .items_center()
                                    .child(repo_icon_el)
                                    .child(
                                        div()
                                            .id(("bento-name", idx))
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(14.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.foreground)
                                            .tooltip(move |w, cx| {
                                                Tooltip::new(rel_tip.clone()).build(w, cx)
                                            })
                                            .child(item.name),
                                    )
                                    .when_some(telemetry_text, |row, txt| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(12.))
                                                .text_color(t.muted_foreground)
                                                .child(txt),
                                        )
                                    })
                                    .when(item.bg_live, |row| {
                                        row.child(shell::pulse_dot(("bento-bg-dot", idx), t.success))
                                    })
                                    .when(item.dirty_count > 0, |row| {
                                        row.child(shell::status_pill(
                                            format!("{} 变更", item.dirty_count),
                                            shell::Tone::Warning,
                                            true,
                                            cx,
                                        ))
                                    })
                                    .when_some(item.cicd_live.as_ref(), |row, rec| {
                                        row.child(shell::status_pill(
                                            rec.stage.label(),
                                            super::ops::cicd::stage_tone(rec.stage),
                                            true,
                                            cx,
                                        ))
                                    }),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .flex_wrap()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        h_flex()
                                            .h(px(24.))
                                            .max_w(relative(0.82))
                                            .px_2()
                                            .gap_1p5()
                                            .items_center()
                                            .rounded(px(6.))
                                            .bg(shell::mix_hsla(card_bg, t.muted, 0.72))
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.foreground)
                                            .child(
                                                shell::icon("git-branch")
                                                    .size(px(12.))
                                                    .flex_shrink_0()
                                                    .text_color(if has_semantic_state {
                                                        state_accent
                                                    } else {
                                                        link_color
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(t.mono_font_family.clone())
                                                    .child(item.branch_label),
                                            ),
                                    )
                                    .when_some(
                                        item.cicd_live.as_ref().and_then(|c| c.artifact_bytes),
                                        |r, sz| {
                                            r.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .font_family(t.mono_font_family.clone())
                                                    .text_size(px(11.5))
                                                    .text_color(t.muted_foreground)
                                                    .child(format_bytes(sz)),
                                            )
                                        },
                                    ),
                            )
                            .when(!item.extra_wt_branches.is_empty(), |card| {
                                let overflow =
                                    item.extra_wt_branches.len().saturating_sub(max_wt_chips);
                                card.child(
                                    h_flex()
                                        .w_full()
                                        .gap_1p5()
                                        .flex_wrap()
                                        .items_center()
                                        .children(
                                            item.extra_wt_branches
                                                .into_iter()
                                                .take(max_wt_chips)
                                                .map(|br| {
                                                    div()
                                                        .max_w(chip_max_w)
                                                        .truncate()
                                                        .px_2()
                                                        .py(px(2.))
                                                        .rounded(px(5.))
                                                        .bg(t.muted.opacity(0.48))
                                                        .text_size(px(11.))
                                                        .font_family(t.mono_font_family.clone())
                                                        .text_color(t.muted_foreground)
                                                        .child(br)
                                                }),
                                        )
                                        .when(overflow > 0, |r| {
                                            r.child(
                                                div()
                                                    .px_1p5()
                                                    .py(px(2.))
                                                    .rounded(px(5.))
                                                    .bg(t.muted.opacity(0.45))
                                                    .text_size(px(11.))
                                                    .text_color(t.muted_foreground)
                                                    .child(format!("+{overflow}")),
                                            )
                                        }),
                                )
                            })
                            .when_some(item.latest_commit, |card, (sha, subj)| {
                                card.child(
                                    h_flex()
                                        .w_full()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(link_color.opacity(if dark {
                                                    0.18
                                                } else {
                                                    0.10
                                                }))
                                                .font_family(t.mono_font_family.clone())
                                                .text_size(px(11.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(link_color)
                                                .child(sha),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(12.))
                                                .text_color(t.muted_foreground)
                                                .child(subj),
                                        ),
                                )
                            })
                            .when_some(item.cicd_error, |card, err| {
                                card.child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .px_2()
                                        .py_1()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(t.danger.opacity(0.28))
                                        .bg(t.danger.opacity(0.08))
                                        .text_size(px(11.5))
                                        .text_color(t.danger)
                                        .child(err),
                                )
                            })
                            .child(div().flex_1()),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .px_3p5()
                            .py_2()
                            .gap_1()
                            .items_center()
                            .rounded_b(px(13.))
                            .border_t_1()
                            .border_color(t.border.opacity(0.42))
                            .bg(shell::mix_hsla(card_bg, t.muted, 0.30))
                                    .child(
                                        Button::new(("bento-git", idx))
                                            .xsmall()
                                            .ghost()
                                            .icon(shell::icon("git-branch").size(px(11.)))
                                            .label("Git")
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                cx.stop_propagation();
                                                let q = v.query_for_checkout(co_git.clone());
                                                v.open_git(q, w, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(("bento-ops", idx))
                                            .xsmall()
                                            .ghost()
                                            .icon(shell::icon("play").size(px(11.)))
                                            .label("命令")
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                cx.stop_propagation();
                                                v.open_ops_for_checkout(
                                                    rel_ops.clone(),
                                                    cwd_ops.clone(),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new(("bento-term", idx))
                                            .xsmall()
                                            .ghost()
                                            .icon(shell::icon("terminal").size(px(11.)))
                                            .label("终端")
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                cx.stop_propagation();
                                                let id = v.start_terminal_session(
                                                    co_term.clone(),
                                                    cwd_term.clone(),
                                                    w,
                                                    cx,
                                                );
                                                v.focus_bg_run(id, w, cx);
                                            })),
                                    )
                                    .child(div().flex_1())
                                    .when(item.repo_checkouts.len() > 1, |bar| {
                                        let wt_list = item.repo_checkouts.clone();
                                        let co_primary = co.clone();
                                        let rel_menu = rel.clone();
                                        let owner_menu = cx.weak_entity();
                                        bar.child(
                                            div()
                                                .id(("bento-wt-wrap", idx))
                                                .flex_shrink_0()
                                                .on_click(|_, _, cx| cx.stop_propagation())
                                                .child(
                                                    Button::new(("bento-wt-menu", idx))
                                                        .xsmall()
                                                        .ghost()
                                                        .icon(
                                                            shell::icon("folder-open")
                                                                .size(px(11.)),
                                                        )
                                                        .label(format!("工作树 {}", wt_list.len()))
                                                        .child(
                                                            shell::icon("chevron-down")
                                                                .size(px(10.)),
                                                        )
                                                        .tooltip(
                                                            "快速打开主检出、模板工作树或需求工作树",
                                                        )
                                                        .dropdown_menu(move |mut menu, _, _| {
                                                            let primary_co: Vec<_> = wt_list
                                                                .iter()
                                                                .filter(|(_, _, _, p)| *p)
                                                                .collect();
                                                            let templates: Vec<_> = wt_list
                                                                .iter()
                                                                .filter(|(_, path, _, p)| {
                                                                    !*p && super::git::commands::is_template_worktree_path(path)
                                                                })
                                                                .collect();
                                                            let reqs: Vec<_> = wt_list
                                                                .iter()
                                                                .filter(|(_, path, br, p)| {
                                                                    !*p && !super::git::commands::is_template_worktree_path(path)
                                                                        && super::work::extract_req_from_worktree(br, path).is_some()
                                                                })
                                                                .collect();
                                                            let others: Vec<_> = wt_list
                                                                .iter()
                                                                .filter(|(_, path, br, p)| {
                                                                    !*p && !super::git::commands::is_template_worktree_path(path)
                                                                        && super::work::extract_req_from_worktree(br, path).is_none()
                                                                })
                                                                .collect();
                                                            if !primary_co.is_empty() {
                                                                menu = menu.label("主检出");
                                                                for (lbl, path, _, _) in primary_co
                                                                {
                                                                    let o = owner_menu.clone();
                                                                    let cp = co_primary.clone();
                                                                    let wp = path.clone();
                                                                    menu = menu.item(
                                                                        PopupMenuItem::new(
                                                                            lbl.clone(),
                                                                        )
                                                                        .icon(shell::menu_icon(
                                                                            "folder-git-2",
                                                                        ))
                                                                        .on_click(
                                                                            move |_, w, cx| {
                                                                                let _ = o.update(
                                                                                    cx,
                                                                                    |v, cx| {
                                                                                        v.open_repo_worktree(
                                                                                            cp.clone(),
                                                                                            wp.clone(),
                                                                                            w,
                                                                                            cx,
                                                                                        );
                                                                                    },
                                                                                );
                                                                            },
                                                                        ),
                                                                    );
                                                                }
                                                            }
                                                            if !templates.is_empty() {
                                                                menu = menu.separator().label(
                                                                    "模板工作树（本地开发）",
                                                                );
                                                                for (_, path, br, _) in templates {
                                                                    let o_g = owner_menu.clone();
                                                                    let o_o = owner_menu.clone();
                                                                    let cp = co_primary.clone();
                                                                    let wp_g = path.clone();
                                                                    let wp_o = path.clone();
                                                                    let rm = rel_menu.clone();
                                                                    menu = menu
                                                                        .item(
                                                                            PopupMenuItem::new(
                                                                                format!(
                                                                                    "模板环境 · {br}"
                                                                                ),
                                                                            )
                                                                            .icon(shell::menu_icon(
                                                                                "git-branch",
                                                                            ))
                                                                            .on_click(
                                                                                move |_, w, cx| {
                                                                                    let _ = o_g
                                                                                        .update(
                                                                                            cx,
                                                                                            |v, cx| {
                                                                                                v.open_repo_worktree(
                                                                                                    cp.clone(),
                                                                                                    wp_g.clone(),
                                                                                                    w,
                                                                                                    cx,
                                                                                                );
                                                                                            },
                                                                                        );
                                                                                },
                                                                            ),
                                                                        )
                                                                        .item(
                                                                            PopupMenuItem::new(
                                                                                "   ↳ 在运维中启动 / 执行命令",
                                                                            )
                                                                            .icon(shell::menu_icon(
                                                                                "play",
                                                                            ))
                                                                            .on_click(
                                                                                move |_, w, cx| {
                                                                                    let _ = o_o
                                                                                        .update(
                                                                                            cx,
                                                                                            |v, cx| {
                                                                                                v.open_ops_for_checkout(
                                                                                                    rm.clone(),
                                                                                                    wp_o.clone(),
                                                                                                    w,
                                                                                                    cx,
                                                                                                );
                                                                                            },
                                                                                        );
                                                                                },
                                                                            ),
                                                                        );
                                                                }
                                                            }
                                                            if !reqs.is_empty() {
                                                                menu = menu
                                                                    .separator()
                                                                    .label("需求关联工作树");
                                                                for (_, path, br, _) in reqs {
                                                                    let tag = super::work::extract_req_from_worktree(br, path)
                                                                        .map(|(id, title)| format!("{id} · {title}"))
                                                                        .unwrap_or_else(|| br.clone());
                                                                    let o = owner_menu.clone();
                                                                    let cp = co_primary.clone();
                                                                    let wp = path.clone();
                                                                    menu = menu.item(
                                                                        PopupMenuItem::new(format!(
                                                                            "{tag} ({br})"
                                                                        ))
                                                                        .icon(shell::menu_icon(
                                                                            "link",
                                                                        ))
                                                                        .on_click(
                                                                            move |_, w, cx| {
                                                                                let _ = o.update(
                                                                                    cx,
                                                                                    |v, cx| {
                                                                                        v.open_repo_worktree(
                                                                                            cp.clone(),
                                                                                            wp.clone(),
                                                                                            w,
                                                                                            cx,
                                                                                        );
                                                                                    },
                                                                                );
                                                                            },
                                                                        ),
                                                                    );
                                                                }
                                                            }
                                                            if !others.is_empty() {
                                                                menu = menu
                                                                    .separator()
                                                                    .label("其他工作树");
                                                                for (lbl, path, _, _) in others {
                                                                    let o = owner_menu.clone();
                                                                    let cp = co_primary.clone();
                                                                    let wp = path.clone();
                                                                    menu = menu.item(
                                                                        PopupMenuItem::new(
                                                                            lbl.clone(),
                                                                        )
                                                                        .icon(shell::menu_icon(
                                                                            "folder-open",
                                                                        ))
                                                                        .on_click(
                                                                            move |_, w, cx| {
                                                                                let _ = o.update(
                                                                                    cx,
                                                                                    |v, cx| {
                                                                                        v.open_repo_worktree(
                                                                                            cp.clone(),
                                                                                            wp.clone(),
                                                                                            w,
                                                                                            cx,
                                                                                        );
                                                                                    },
                                                                                );
                                                                            },
                                                                        ),
                                                                    );
                                                                }
                                                            }
                                                            menu
                                                        }),
                                                ),
                                        )
                                    })
                                    .when_some(item.repo_tpl_path, |bar, tpl_path| {
                                        let rel_tpl = rel.clone();
                                        bar.child(
                                            Button::new(("bento-tpl", idx))
                                                .xsmall()
                                                .ghost()
                                                .icon(shell::icon("cpu").size(px(11.)))
                                                .label("模板")
                                                .tooltip(
                                                    "在运维中打开本地模板开发环境（.templates）",
                                                )
                                                .on_click(cx.listener(move |v, _, w, cx| {
                                                    cx.stop_propagation();
                                                    v.open_ops_for_checkout(
                                                        rel_tpl.clone(),
                                                        tpl_path.clone(),
                                                        w,
                                                        cx,
                                                    );
                                                })),
                                        )
                                    }),
                    );
                row_el = row_el.child(shell::stagger_enter(
                    ("bento-repo-stagger", idx),
                    idx,
                    repo_count,
                    v_flex().flex_1().min_w_0().child(card_inner),
                ));
            }
            repo_rows_el = repo_rows_el.child(row_el);
        }

        let repos_section = v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        shell::icon("folder-git-2")
                            .size(px(15.))
                            .text_color(link_color),
                    )
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child("已登记仓库"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.muted_foreground)
                            .child("点击卡片直达 Git"),
                    ),
            )
            .child(repo_rows_el);

        let canvas_bg = if dark {
            linear_gradient(
                180.,
                linear_color_stop(t.background, 0.0),
                linear_color_stop(shell::mix_hsla(t.background, t.sidebar, 0.7), 1.0),
            )
        } else {
            linear_gradient(
                180.,
                linear_color_stop(shell::mix_hsla(t.background, t.sidebar, 0.72), 0.0),
                linear_color_stop(shell::mix_hsla(t.sidebar, t.muted, 0.35), 1.0),
            )
        };

        shell::panel(cx)
            .flex_1()
            .child(header)
            .child(
                v_flex()
                    .id("bento-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .rounded_b(px(11.))
                    .bg(canvas_bg)
                    .px_5()
                    .py_4()
                    .gap_5()
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap_4()
                            .items_stretch()
                            .child(docs_summary)
                            .child(cicd_summary)
                            .child(activity_summary),
                    )
                    .child(repos_section),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bento_row_counts, capsule_idle_width, doc_state_meta, resolve_overview_branch_label, shell,
    };

    #[test]
    fn bento_row_counts_balances_rows_without_orphan_card() {
        assert_eq!(bento_row_counts(0, 4), Vec::<usize>::new());
        assert_eq!(bento_row_counts(1, 4), vec![1]);
        assert_eq!(bento_row_counts(4, 4), vec![4]);
        assert_eq!(bento_row_counts(5, 4), vec![3, 2]);
        assert_eq!(bento_row_counts(5, 3), vec![3, 2]);
        assert_eq!(bento_row_counts(6, 4), vec![3, 3]);
        assert_eq!(bento_row_counts(7, 4), vec![4, 3]);
        assert_eq!(bento_row_counts(8, 4), vec![4, 4]);
        assert_eq!(bento_row_counts(9, 4), vec![3, 3, 3]);
        assert_eq!(bento_row_counts(5, 1), vec![5]);
        for n in 1..=12 {
            for max_c in 1..=5 {
                let rows = bento_row_counts(n, max_c);
                assert_eq!(rows.iter().sum::<usize>(), n);
                assert!(rows.iter().all(|&c| c > 0));
            }
        }
    }

    #[test]
    fn capsule_idle_width_stays_compact_and_respects_bounds() {
        let base = 212.0;
        let short_no_unread = capsule_idle_width(base, "haomei", "5 仓", 0);
        let short_unread = capsule_idle_width(base, "haomei", "5 仓", 4);
        assert!((166.0..=222.0).contains(&short_no_unread));
        assert!((166.0..=222.0).contains(&short_unread));
        assert!(short_unread > short_no_unread);
        let long_label = capsule_idle_width(
            base,
            "very-long-workspace-name-example",
            "feature/very-long-branch",
            12,
        );
        assert_eq!(long_label, base + 10.0);
    }

    #[test]
    fn doc_state_meta_maps_known_and_preserves_unknown() {
        assert_eq!(doc_state_meta("done"), ("已完成", shell::Tone::Success));
        assert_eq!(doc_state_meta("review"), ("验收中", shell::Tone::Warning));
        assert_eq!(doc_state_meta("active"), ("进行中", shell::Tone::Primary));
        assert_eq!(doc_state_meta("custom"), ("custom", shell::Tone::Neutral));
    }

    #[test]
    fn resolve_overview_branch_label_skips_blank_values() {
        assert_eq!(
            resolve_overview_branch_label(Some(""), Some("  "), Some("develop")),
            "develop"
        );
        assert_eq!(
            resolve_overview_branch_label(Some("   "), Some("main"), Some("develop")),
            "main"
        );
        assert_eq!(
            resolve_overview_branch_label(Some("feat/demo"), Some("main"), Some("develop")),
            "feat/demo"
        );
        assert_eq!(
            resolve_overview_branch_label(Some(""), None, Some("  ")),
            "点击进入 Git"
        );
    }

    #[test]
    fn capsule_width_helpers_keep_bounded_layout() {
        let idle = super::capsule_idle_width(220.0, "workspace", "feature/REQ-20261222-006", 8);
        assert!((174.0..=230.0).contains(&idle));
        let ws_w = super::capsule_workspace_max_width(idle, true);
        assert!((44.0..=96.0).contains(&ws_w));
        assert_eq!(super::capsule_workspace_max_width(120.0, true), 44.0);
        assert_eq!(super::capsule_workspace_max_width(420.0, false), 96.0);
    }
}
