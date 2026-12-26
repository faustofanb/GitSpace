//! 文档工作台目录树构建与筛选单元测试。

use super::*;
use gitspace_domain::WorkspaceKey;

fn mock_page(ws: WorkspaceKey, path: &str, raw: &str) -> Result<Arc<Page>, String> {
    let layout = gitspace_domain::documents::Layout::default();
    Page::parse(ws, &layout, PathBuf::from(path), raw.into()).map(Arc::new)
}

/// 验证目录树分组、紧凑空目录合并、单文件原生需求目录提升与搜索自动展开。
#[::core::prelude::v1::test]
fn builds_compact_doc_tree_with_hoisting_and_search_unfold() -> Result<(), String> {
    let ws = WorkspaceKey::fresh();
    let arch = mock_page(ws, "@project/docs/02-架构与交互设计.md", "# 架构\n")?;
    let req = mock_page(
        ws,
        "需求/2026/REQ-1__示例/需求.md",
        &format!(
            "---\nschema_version: 1\nid: REQ-1\nworkspace: \"{}\"\ntitle: 示例\nslug: 示例\nstate: new\nround: 1\nacceptance: pending\n---\n# 示例\n",
            ws.0
        ),
    )?;
    let note = mock_page(ws, "项目总览.md", "# 总览\n")?;
    let mut pages = BTreeMap::new();
    for p in [arch.clone(), req.clone(), note.clone()] {
        pages.insert(p.document.key.id.clone(), p);
    }
    let visible: Vec<String> = pages.keys().cloned().collect();
    let layout = Layout::default();
    let rows = build_doc_tree(
        &visible,
        &pages,
        "knowledge",
        DocTreeGrouping::Physical,
        &BTreeSet::new(),
        false,
        &layout,
        false,
    );

    assert!(matches!(
        rows.first(),
        Some(DocTreeRow::Dir { name, root_kind: Some(Kind::Knowledge), .. })
            if name.starts_with("文档库")
    ));
    assert!(rows.iter().any(|r| matches!(
        r,
        DocTreeRow::Dir { name, .. } if name == "需求/2026"
    )));
    // 默认 always_show_folder=true 时保留需求目录节点，支持放置数字前缀会话文档。
    assert!(rows.iter().any(|r| matches!(
        r,
        DocTreeRow::Dir { name, req_id: Some(req_id), .. }
            if name.contains("REQ-1__") && req_id == "REQ-1"
    )));
    assert!(rows.iter().any(|r| matches!(
        r,
        DocTreeRow::Doc { id, depth: 3 } if id == "REQ-1"
    )));

    // 关闭 always_show_folder 后，单文件原生需求目录提升至年份层。
    let mut hoisted_layout = Layout::default();
    hoisted_layout.session_docs.always_show_folder = false;
    let hoisted_rows = build_doc_tree(
        &visible,
        &pages,
        "knowledge",
        DocTreeGrouping::Physical,
        &BTreeSet::new(),
        false,
        &hoisted_layout,
        false,
    );
    assert!(!hoisted_rows.iter().any(|r| matches!(
        r,
        DocTreeRow::Dir { name, .. } if name.contains("REQ-1__")
    )));
    assert!(hoisted_rows.iter().any(|r| matches!(
        r,
        DocTreeRow::Doc { id, depth: 2 } if id == "REQ-1"
    )));

    // 折叠项目根后文档隐藏；搜索态下自动忽略折叠并显示命中项。
    let folded = BTreeSet::from(["@root:project".to_owned()]);
    let collapsed = build_doc_tree(
        &visible,
        &pages,
        "knowledge",
        DocTreeGrouping::Physical,
        &folded,
        false,
        &layout,
        false,
    );
    assert!(!collapsed.iter().any(|r| matches!(
        r,
        DocTreeRow::Doc { id, .. } if id == &arch.document.key.id
    )));
    let searched = build_doc_tree(
        &visible,
        &pages,
        "knowledge",
        DocTreeGrouping::Physical,
        &folded,
        true,
        &layout,
        false,
    );
    assert!(searched.iter().any(|r| matches!(
        r,
        DocTreeRow::Doc { id, .. } if id == &arch.document.key.id
    )));

    // 验证语义四组模式（决策 2A）：知识库 / 需求文档 / 项目与架构。
    let semantic_rows = build_doc_tree(
        &visible,
        &pages,
        "knowledge",
        DocTreeGrouping::Semantic,
        &BTreeSet::new(),
        false,
        &layout,
        false,
    );
    let group_names: Vec<&str> = semantic_rows
        .iter()
        .filter_map(|r| match r {
            DocTreeRow::Dir { name, depth: 0, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(group_names, vec!["知识库", "需求文档", "项目与架构"]);
    Ok(())
}
