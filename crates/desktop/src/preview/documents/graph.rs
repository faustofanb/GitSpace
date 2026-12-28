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

/// 过滤空列并为剩余非空列计算均匀居中的归一化横坐标 `(i + 0.5) / n`。
fn compact_columns<T>(columns: Vec<Vec<T>>) -> Vec<(f32, Vec<T>)> {
    let non_empty: Vec<Vec<T>> = columns.into_iter().filter(|c| !c.is_empty()).collect();
    let total = non_empty.len().max(1) as f32;
    non_empty
        .into_iter()
        .enumerate()
        .map(|(idx, nodes)| ((idx as f32 + 0.5) / total, nodes))
        .collect()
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
    let incoming_1: BTreeSet<&str> = graph
        .edges
        .iter()
        .filter(|e| e.to == center_id)
        .map(|e| e.from.as_str())
        .collect();
    let outgoing_1: BTreeSet<&str> = graph
        .edges
        .iter()
        .filter(|e| e.from == center_id)
        .map(|e| e.to.as_str())
        .collect();
    let incoming_2: BTreeSet<&str> = graph
        .edges
        .iter()
        .filter(|e| incoming_1.contains(e.to.as_str()) && e.from != center_id)
        .map(|e| e.from.as_str())
        .collect();
    let outgoing_2: BTreeSet<&str> = graph
        .edges
        .iter()
        .filter(|e| outgoing_1.contains(e.from.as_str()) && e.to != center_id)
        .map(|e| e.to.as_str())
        .collect();

    let mut in2_nodes: Vec<&LocalGraphNode> = Vec::new();
    let mut in1_nodes: Vec<&LocalGraphNode> = Vec::new();
    let mut bridge2_nodes: Vec<&LocalGraphNode> = Vec::new();
    let mut out1_nodes: Vec<&LocalGraphNode> = Vec::new();
    let mut out2_nodes: Vec<&LocalGraphNode> = Vec::new();
    let mut center_node: Option<&LocalGraphNode> = None;

    for node in &graph.nodes {
        let id = node.id.as_str();
        if id == center_id {
            center_node = Some(node);
        } else if node.hop <= 1 {
            if node.missing || (outgoing_1.contains(id) && !incoming_1.contains(id)) {
                out1_nodes.push(node);
            } else {
                in1_nodes.push(node);
            }
        } else if incoming_2.contains(id) && outgoing_2.contains(id) {
            bridge2_nodes.push(node);
        } else if incoming_2.contains(id) {
            in2_nodes.push(node);
        } else {
            out2_nodes.push(node);
        }
    }

    let cap = if hops >= 2 { 5 } else { 6 };
    let hidden_count = in2_nodes.len().saturating_sub(cap)
        + in1_nodes.len().saturating_sub(cap)
        + bridge2_nodes.len().saturating_sub(cap)
        + out1_nodes.len().saturating_sub(cap)
        + out2_nodes.len().saturating_sub(cap);
    in2_nodes.truncate(cap);
    in1_nodes.truncate(cap);
    bridge2_nodes.truncate(cap);
    out1_nodes.truncate(cap);
    out2_nodes.truncate(cap);

    let max_rows = in2_nodes
        .len()
        .max(in1_nodes.len())
        .max(bridge2_nodes.len())
        .max(out1_nodes.len())
        .max(out2_nodes.len())
        .max(2);
    let height = ((max_rows as f32) * 34.0 + 24.0).clamp(124.0, 240.0);
    let two_hop_active =
        hops >= 2 && (!in2_nodes.is_empty() || !bridge2_nodes.is_empty() || !out2_nodes.is_empty());

    // 折叠空列并重算均匀居中横坐标（与下方 DOM 列 `flex_1` 严格对齐），避免无入链时整体偏右留白。
    let raw_cols: Vec<Vec<&LocalGraphNode>> = if two_hop_active && !bridge2_nodes.is_empty() {
        vec![
            in2_nodes.clone(),
            in1_nodes.clone(),
            center_node.into_iter().collect(),
            bridge2_nodes.clone(),
            out1_nodes.clone(),
            out2_nodes.clone(),
        ]
    } else if two_hop_active {
        vec![
            in2_nodes.clone(),
            in1_nodes.clone(),
            center_node.into_iter().collect(),
            out1_nodes.clone(),
            out2_nodes.clone(),
        ]
    } else {
        vec![
            in1_nodes.clone(),
            center_node.into_iter().collect(),
            out1_nodes.clone(),
        ]
    };
    let col_specs = compact_columns(raw_cols);
    let col_count = col_specs.len();

    let mut pos_map: BTreeMap<&str, (f32, f32, bool, Hsla)> = BTreeMap::new();
    for (x_frac, col_nodes) in &col_specs {
        let ys = distribute_y(col_nodes.len(), height);
        for (n, y) in col_nodes.iter().zip(ys) {
            pos_map.insert(
                n.id.as_str(),
                (
                    *x_frac,
                    y,
                    n.missing,
                    node_color(n.origin_key, n.missing, cx),
                ),
            );
        }
    }

    let edge_segments: Vec<(f32, f32, f32, f32, bool, Hsla)> = graph
        .edges
        .iter()
        .filter_map(|e| {
            let &(x1, y1, _, c1) = pos_map.get(e.from.as_str())?;
            let &(x2, y2, m2, c2) = pos_map.get(e.to.as_str())?;
            Some((x1, y1, x2, y2, m2, if m2 { c2 } else { c1 }))
        })
        .collect();

    let edge_canvas = canvas(
        |_, _, _| (),
        move |bounds, _, w, _| {
            for &(x1f, y1_raw, x2f, y2_raw, missing, col) in &edge_segments {
                let x1 = bounds.origin.x + bounds.size.width * x1f;
                let x2 = bounds.origin.x + bounds.size.width * x2f;
                let y1 = bounds.origin.y + px(y1_raw);
                let y2 = bounds.origin.y + px(y2_raw);
                let mid = (x1 + x2) * 0.5;
                let mut pb = PathBuilder::stroke(if missing { px(1.2) } else { px(1.4) });
                pb.move_to(point(x1, y1));
                pb.cubic_bezier_to(point(x2, y2), point(mid, y1), point(mid, y2));
                if let Ok(path) = pb.build() {
                    w.paint_path(path, col.opacity(if missing { 0.45 } else { 0.58 }));
                }
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full();

    let node_pill = |idx: usize,
                     node: &LocalGraphNode,
                     is_center: bool,
                     col_count: usize,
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
        let label = node.title.clone();
        // 使用不透明调和底色完全遮挡底层贝塞尔连接线，避免穿字形成“删除线”。
        let bg = if is_center {
            crate::ui::tokens::mix_hsla(
                t.background,
                t.primary,
                if t.is_dark() { 0.22 } else { 0.14 },
            )
            .opacity(1.0)
        } else if missing {
            crate::ui::tokens::mix_hsla(
                t.background,
                t.warning,
                if t.is_dark() { 0.18 } else { 0.10 },
            )
            .opacity(1.0)
        } else {
            t.background.opacity(1.0)
        };
        let border_col = if is_center {
            t.primary
        } else if missing {
            t.warning.opacity(0.7)
        } else {
            t.border
        };
        let max_pill_w = match col_count {
            0..=2 => px(152.),
            3 => px(112.),
            4 => px(86.),
            _ => px(68.),
        };
        div()
            .id(("graph-node", idx))
            .max_w(max_pill_w)
            .min_w_0()
            .overflow_hidden()
            .px_1p5()
            .py(px(2.5))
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
                    .whitespace_nowrap()
                    .text_size(px(10.5))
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

    let mut wrap = v_flex().w_full().gap_1p5().px_2().py_1();
    let count_label = if hidden_count > 0 {
        format!(
            "局部图谱（{} 节点 · {} 边 · +{hidden_count} 未展开）",
            graph.nodes.len(),
            graph.edges.len()
        )
    } else {
        format!(
            "局部图谱（{} 节点 · {} 边）",
            graph.nodes.len(),
            graph.edges.len()
        )
    };
    wrap = wrap.child(
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(10.5))
                    .text_color(t.muted_foreground)
                    .child(count_label),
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

    let mut row = h_flex().relative().w_full().h_full().items_stretch();
    let mut pill_seq = 0usize;
    let col_px = px(if col_count <= 2 {
        10.
    } else if col_count == 3 {
        6.
    } else {
        4.
    });
    for (_, col_nodes) in &col_specs {
        let ys = distribute_y(col_nodes.len(), height);
        let mut col = div().relative().flex_1().min_w_0().h_full();
        for (n, y) in col_nodes.iter().zip(ys) {
            let is_center = n.id == center_id;
            let el = node_pill(pill_seq, n, is_center, col_count, cx);
            pill_seq += 1;
            col = col.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .min_w_0()
                    .px(col_px)
                    .top(px((y - 11.0).max(2.0)))
                    .flex()
                    .justify_center()
                    .child(el),
            );
        }
        row = row.child(col);
    }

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
        .child(row);

    wrap.child(stage)
}

#[cfg(test)]
mod tests {
    use super::compact_columns;

    fn assert_frac(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-4,
            "expected x fraction {expected}, got {actual}"
        );
    }

    /// 验证 `compact_columns` 过滤空列后为 1/2/3/5 列均匀居中计算横坐标。
    #[::core::prelude::v1::test]
    fn compact_columns_centers_non_empty_columns() {
        let one = compact_columns(vec![vec![], vec!["center"], vec![]]);
        assert_eq!(one.len(), 1);
        assert_frac(one[0].0, 0.5);
        assert_eq!(one[0].1, vec!["center"]);

        let two = compact_columns(vec![vec![], vec!["center"], vec!["out"]]);
        assert_eq!(two.len(), 2);
        assert_frac(two[0].0, 0.25);
        assert_frac(two[1].0, 0.75);

        let three = compact_columns(vec![vec!["in"], vec!["center"], vec!["out"]]);
        assert_eq!(three.len(), 3);
        assert_frac(three[0].0, 1.0 / 6.0);
        assert_frac(three[1].0, 0.5);
        assert_frac(three[2].0, 5.0 / 6.0);

        let five = compact_columns(vec![
            vec!["in2"],
            vec!["in1"],
            vec!["center"],
            vec![],
            vec!["out1"],
            vec!["out2"],
        ]);
        assert_eq!(five.len(), 5);
        assert_frac(five[0].0, 0.1);
        assert_frac(five[1].0, 0.3);
        assert_frac(five[2].0, 0.5);
        assert_frac(five[3].0, 0.7);
        assert_frac(five[4].0, 0.9);
    }
}
