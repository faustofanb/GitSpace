//! 基于 `motion_tokens` 与 `gpui-base` 的克制动效原语（尊重 `reduce_motion`，零过冲回弹）。

use gpui_kit::{
    base::motion::{MotionReveal, Presence, PresenceSample, Transition, TransitionId, spring},
    component::{
        ActiveTheme,
        animation::{EffectTransition, ease_out_cubic},
    },
    *,
};
use std::time::Duration;

/// 静态高对比语义圆点（用于常驻空闲态或减弱动效偏好，避免 60–120Hz 空闲重绘）。
pub fn static_dot(color: Hsla) -> AnyElement {
    div()
        .size(px(6.))
        .flex_shrink_0()
        .rounded_full()
        .bg(color)
        .into_any_element()
}

/// 克制的呼吸圆点，仅用于实时连接或待审批提醒，自动遵循系统减少动态效果设置。
pub fn pulse_dot(id: impl Into<ElementId>, color: Hsla) -> AnyElement {
    div()
        .size(px(6.))
        .flex_shrink_0()
        .rounded_full()
        .bg(color)
        .with_animation(
            id,
            Animation::new(Duration::from_millis(1600))
                .repeat()
                .with_easing(pulsating_between(0.42, 1.0)),
            |el, alpha| el.opacity(alpha),
        )
        .into_any_element()
}

/// 双层同心涟漪脉冲圆点（实心核心 + 外环平滑扩张淡出），用于通知胶囊与活跃告警。
pub fn pulse_ring(id: impl Into<ElementId>, color: Hsla) -> AnyElement {
    div()
        .relative()
        .size(px(10.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div().absolute().rounded_full().bg(color).with_animation(
                id,
                Animation::new(Duration::from_millis(1500))
                    .repeat()
                    .with_easing(ease_out_cubic),
                |el, t| {
                    let sz = 6.0 + 9.0 * t;
                    el.size(px(sz)).opacity((1.0 - t) * 0.55)
                },
            ),
        )
        .child(div().size(px(6.)).rounded_full().bg(color))
        .into_any_element()
}

/// 条件工具栏或提示条展开时的微位移淡入（读取 `motion_tokens().duration_fast`，尊重 `reduce_motion`）。
pub fn enter_slide(id: impl Into<ElementId>, element: Div, cx: &App) -> AnyElement {
    if cx.reduce_motion() {
        return element.into_any_element();
    }
    let dur = cx.theme().motion_tokens().duration_fast;
    EffectTransition::new(dur)
        .ease(ease_out_cubic)
        .slide_y(px(-4.), px(0.))
        .fade(0.0, 1.0)
        .apply(element.relative(), id)
        .into_any_element()
}

/// 临界阻尼位移/尺寸弹簧插值（读取 `motion_tokens().spring_move`，无过冲、自动尊重 `reduce_motion`）。
pub fn spring_move_f32(
    id: impl Into<TransitionId>,
    target: f32,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let policy = cx.theme().motion_tokens().spring_move;
    spring(id, target, policy, window, cx)
}

/// 中频浮层/控件的双向进退场采样（读取 `duration_fast`，退场略快于进场）。
pub fn presence_fast(
    id: impl Into<TransitionId>,
    present: bool,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    let m = cx.theme().motion_tokens();
    let dur = if present {
        m.duration_fast
    } else {
        Duration::from_millis((m.duration_fast.as_millis() as u64 * 3 / 4).max(60))
    };
    let easing = if present {
        m.easing_enter.clone()
    } else {
        m.easing_exit.clone()
    };
    Presence::new(id, present)
        .transition(Transition::new(dur).easing(easing))
        .sample(window, cx)
}

/// 低频抽屉/工作区面板的双向进退场采样（读取 `duration_normal`，退场略快于进场）。
pub fn presence_normal(
    id: impl Into<TransitionId>,
    present: bool,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    let m = cx.theme().motion_tokens();
    let dur = if present {
        m.duration_normal
    } else {
        Duration::from_millis((m.duration_normal.as_millis() as u64 * 3 / 4).max(100))
    };
    let easing = if present {
        m.easing_enter.clone()
    } else {
        m.easing_exit.clone()
    };
    Presence::new(id, present)
        .transition(Transition::new(dur).easing(easing))
        .sample(window, cx)
}

/// 按归一化进度 `0.0..=1.0` 对子元素做实测高度裁剪展开/收起。
pub fn motion_reveal(id: impl Into<ElementId>, progress: f32, child: AnyElement) -> AnyElement {
    MotionReveal::new(id, progress, child).into_any_element()
}
