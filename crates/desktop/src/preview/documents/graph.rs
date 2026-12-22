//! 局部知识关联图谱组件（GPUI `canvas` 渲染 1-hop / 2-hop 邻接关系与平滑贝塞尔边）。
//! 左列展示反向引用节点，中列为中心文档，右列展示正向出链与虚线断链占位节点。

use super::*;
use gitspace_application::documents::{LocalGraph, LocalGraphNode};
use gpui_kit::component::tooltip::Tooltip;

/// 按来源域返回图谱节点语义色。
fn node_color(origin_key: &str, missing: bool, cx: &App) -> Hsla {
    let t = cx.theme();
    if missing {
        return t.warning;
    }
    match origin_key {
        "requirement" => t.primary,
        "session" => t.info,
        "project" => t.success,
        "extra" => t.link,
        _ => t.foreground.opacity(0.8),
    }
}

/// 裁剪短标题用于图谱画布标签。
fn short_label(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_owned();
    }
    let mut s: String = raw.chars().take(max_chars.saturating_sub(1)).collect();
    s.push('…');
    s
}

/// 在给定高度内均匀分布一组节点 Y 坐标（相对 `[0, height]`）。
fn distribute_y(count: usize, height: f32) -> Vec<f32> {
    if count == 0 {
        return Vec::new();
    }
    if count == 1 {
        return vec![height * 0.5];
    }
    let pad = 22.0f32.min(height * 0.16);
    let span = (height - pad * 2.0).max(20.0);
    (0..count)
        .map(|i| pad + span * (i as f32 / (count - 1) as f32))
        .collect()
}

/// 渲染局部知识关联图谱：底层 `canvas` 绘制贝塞尔连接线，上层叠加可点击节点胶囊。
pub(super) fn render_local_graph(
    graph: &LocalGraph,
    hops: usize,
    cx: &Context<WorkspacePreview>,
) -> Div {
    let t = cx.theme();
    let center_id = graph.center.clone();
    let incoming_ids: BTreeSet<&str> = graph
        .edges
        .iter()
        .filter(|e| e.to == center_id)
        .map(|e| e.from.as_str())
        .collect();
    let mut left_nodes: Vec<&LocalGraphNode> = Vec::new();
    let mut right_nodes: Vec<&LocalGraphNode> = Vec::new();
    let mut center_node: Option<&LocalGraphNode> = None;

    for node in &graph.nodes {
        if node.id == center_id {
            center_node = Some(node);
        } else if node.missing {
            right_nodes.push(node);
        } else if incoming_ids.contains(node.id.as_str()) {
            left_nodes.push(node);
        } else {
            right_nodes.push(node);
        }
    }
    left_nodes.truncate(6);
    right_nodes.truncate(6);

    let height =
        ((left_nodes.len().max(right_nodes.len()).max(2) as f32) * 34.0 + 24.0).clamp(124.0, 240.0);
    let left_ys = distribute_y(left_nodes.len(), height);
    let right_ys = distribute_y(right_nodes.len(), height);
    let center_y = height * 0.5;

    let left_edges_count = left_nodes.len();
    let right_edges_colors: Vec<(f32, bool, Hsla)> = right_nodes
        .iter()
        .zip(&right_ys)
        .map(|(n, y)| (*y, n.missing, node_color(n.origin_key, n.missing, cx)))
        .collect();
    let left_edges_colors: Vec<(f32, Hsla)> = left_nodes
        .iter()
        .zip(&left_ys)
        .map(|(n, y)| (*y, node_color(n.origin_key, n.missing, cx)))
        .collect();
    let edge_canvas = canvas(
        |_, _, _| (),
        move |bounds, _, w, _| {
            let x_left = bounds.origin.x + px(48.);
            let x_center = bounds.origin.x + bounds.size.width * 0.5;
            let x_right = bounds.origin.x + bounds.size.width - px(48.);
            let yc = bounds.origin.y + px(center_y);
            for (yl_raw, col) in &left_edges_colors {
                let yl = bounds.origin.y + px(*yl_raw);
                let mid = (x_left + x_center) * 0.5;
                let mut pb = PathBuilder::stroke(px(1.4));
                pb.move_to(point(x_left, yl));
                pb.cubic_bezier_to(point(x_center, yc), point(mid, yl), point(mid, yc));
                if let Ok(path) = pb.build() {
                    w.paint_path(path, col.opacity(0.6));
                }
            }
            for (yr_raw, missing, col) in &right_edges_colors {
                let yr = bounds.origin.y + px(*yr_raw);
                let mid = (x_center + x_right) * 0.5;
                let mut pb = PathBuilder::stroke(if *missing { px(1.2) } else { px(1.4) });
                pb.move_to(point(x_center, yc));
                pb.cubic_bezier_to(point(x_right, yr), point(mid, yc), point(mid, yr));
                if let Ok(path) = pb.build() {
                    w.paint_path(path, col.opacity(if *missing { 0.45 } else { 0.6 }));
                }
            }
            let _ = left_edges_count;
        },
    )
    .absolute()
    .inset_0()
    .size_full();

    let node_pill = |idx: usize,
                     node: &LocalGraphNode,
                     is_center: bool,
                     cx: &Context<WorkspacePreview>|
     -> AnyElement {
        let col = node_color(node.origin_key, node.missing, cx);
        let id = node.id.clone();
        let missing = node.missing;
        let tip = if missing {
            format!("断链占位 · 点击新建知识文档：{}", node.title)
        } else {
            format!("{} · {}（第 {} 跳）", node.title, node.id, node.hop)
        };
        let label = short_label(&node.title, if is_center { 11 } else { 9 });
        let bg = if is_center {
            t.primary.opacity(0.14)
        } else if missing {
            t.warning.opacity(0.08)
        } else {
            t.background
        };
        let border_col = if is_center {
            t.primary
        } else if missing {
            t.warning.opacity(0.7)
        } else {
            t.border
        };
        div()
            .id(("graph-node", idx))
            .max_w(px(if is_center { 96. } else { 78. }))
            .px_1p5()
            .py(px(2.))
            .rounded(px(10.))
            .border_1()
            .border_color(border_col)
            .bg(bg)
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .child(
                div()
                    .w(px(5.))
                    .h(px(5.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(col),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(10.))
                    .when(is_center, |el| el.font_weight(FontWeight::SEMIBOLD))
                    .child(label),
            )
            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
            .on_click(cx.listener(move |v, _, w, cx| {
                if missing {
                    let title = id.strip_prefix("missing:").unwrap_or(&id).to_owned();
                    v.start_new_knowledge_prefilled(title, w, cx);
                } else {
                    v.select_page(&id, w, cx);
                }
            }))
            .into_any_element()
    };

    let center_el = center_node
        .map(|n| node_pill(900, n, true, cx))
        .unwrap_or_else(|| div().into_any_element());

    let mut wrap = v_flex().w_full().gap_1p5().px_2().py_1();
    wrap = wrap.child(
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(t.muted_foreground)
                    .child(format!(
                        "局部图谱（{} 节点 · {} 边）",
                        graph.nodes.len(),
                        graph.edges.len()
                    )),
            )
            .child(
                h_flex()
                    .gap_0p5()
                    .child(
                        Button::new("graph-hop-1")
                            .xsmall()
                            .label("1 跳")
                            .when(hops == 1, |b| b.primary())
                            .when(hops != 1, |b| b.ghost())
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(d) = &mut v.desk {
                                    d.graph_hops = 1;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new("graph-hop-2")
                            .xsmall()
                            .label("2 跳")
                            .when(hops >= 2, |b| b.primary())
                            .when(hops < 2, |b| b.ghost())
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(d) = &mut v.desk {
                                    d.graph_hops = 2;
                                    cx.notify();
                                }
                            })),
                    ),
            ),
    );

    if graph.nodes.len() <= 1 {
        return wrap.child(
            div()
                .w_full()
                .py_3()
                .rounded(px(6.))
                .border_1()
                .border_color(t.border.opacity(0.6))
                .bg(t.muted.opacity(0.16))
                .text_center()
                .text_xs()
                .text_color(t.muted_foreground)
                .child("暂无入链或出链关联"),
        );
    }

    let left_col = v_flex().h_full().justify_around().items_start().children(
        left_nodes
            .iter()
            .enumerate()
            .map(|(i, n)| node_pill(i, n, false, cx)),
    );
    let right_col = v_flex().h_full().justify_around().items_end().children(
        right_nodes
            .iter()
            .enumerate()
            .map(|(i, n)| node_pill(100 + i, n, false, cx)),
    );

    let stage = div()
        .relative()
        .w_full()
        .h(px(height))
        .rounded(px(6.))
        .border_1()
        .border_color(t.border.opacity(0.75))
        .bg(t.muted.opacity(0.14))
        .overflow_hidden()
        .child(edge_canvas)
        .child(
            h_flex()
                .relative()
                .w_full()
                .h_full()
                .px_1p5()
                .items_center()
                .justify_between()
                .child(left_col)
                .child(center_el)
                .child(right_col),
        );

    wrap.child(stage)
}
