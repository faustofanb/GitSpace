//! 需求工作台计数与交接解析单元测试。

use super::*;
use super::{compute_requirement_counts, parse_handoff_section};
use gitspace_application::review::Uuid;
use gitspace_application::work::{Action, Proposal};
use gitspace_domain::{WorkspaceKey, documents::Layout};
use std::{collections::BTreeMap, sync::Arc};

fn make_req_page(
    ws: WorkspaceKey,
    id: &str,
    state: &str,
    managed: bool,
) -> Result<Arc<gitspace_application::documents::Page>, String> {
    let layout = Layout::default();
    let (path, base_raw) = gitspace_domain::documents::Draft {
        id: id.to_owned(),
        kind: gitspace_domain::documents::Kind::Requirement,
        title: id.to_owned(),
        slug: None,
        tags: Vec::new(),
        body: format!("# {id}\n"),
    }
    .render(ws, &layout, 2026)?;
    let with_state = gitspace_domain::documents::Document::replace_property(
        &base_raw,
        &layout,
        gitspace_domain::documents::Property::State,
        state,
    )?;
    let raw: Arc<str> = if managed {
        gitspace_domain::documents::Project {
            opened_by: Uuid::new_v4(),
            workflow: gitspace_domain::documents::Workflow::Investigation,
            repositories: vec![],
            closure: None,
            approval: Some(gitspace_domain::documents::ProjectApproval::AutoPolicy),
            delivery: None,
            history: vec![],
        }
        .initiate(&with_state, &layout)?
        .into()
    } else {
        with_state.into()
    };
    let page = gitspace_application::documents::Page::parse(ws, &layout, path, raw)?;
    assert_eq!(page.document.project.is_some(), managed);
    Ok(Arc::new(page))
}

#[::core::prelude::v1::test]
fn requirement_counts_dedup_attached_adopt_and_conclude_drafts() -> Result<(), String> {
    let ws = WorkspaceKey(Uuid::new_v4());
    let mut pages = BTreeMap::new();
    for i in 1..=54 {
        let id = format!("REQ-20261201-{i:03}");
        pages.insert(id.clone(), make_req_page(ws, &id, "done", true)?);
    }
    let new_id = "REQ-20261225-001".to_owned();
    pages.insert(new_id.clone(), make_req_page(ws, &new_id, "new", false)?);

    let mut drafts = BTreeMap::new();
    let mut adopt = Proposal::new(ws);
    adopt.action = Action::Adopt;
    adopt.id = new_id.clone();
    drafts.insert(adopt.token, adopt.clone());

    let mut conclude = Proposal::new(ws);
    conclude.action = Action::Conclude;
    conclude.id = "REQ-20261201-001".into();
    drafts.insert(conclude.token, conclude);

    // 54 已完成 + 1 新建（附着 1 份 Adopt + 1 份 Conclude）：需求总数必须为 55，绝不出现 56/57。
    let before = compute_requirement_counts(&pages, &drafts, &BTreeMap::new(), &BTreeMap::new());
    assert_eq!(before.total_requirements, 55);
    assert_eq!(before.triage, 1);
    assert_eq!(before.attached_plan_drafts, 2);
    assert_eq!(before.standalone_drafts, 0);

    // 立项完成后需求总数仍为 55，状态进入 Ready（已立项）。
    pages.insert(new_id.clone(), make_req_page(ws, &new_id, "new", true)?);
    drafts.remove(&adopt.token);
    let after = compute_requirement_counts(&pages, &drafts, &BTreeMap::new(), &BTreeMap::new());
    assert_eq!(after.total_requirements, 55);
    assert_eq!(after.triage, 0);
    assert_eq!(after.ready, 1);
    assert_eq!(after.attached_plan_drafts, 1);
    Ok(())
}

#[::core::prelude::v1::test]
fn parse_handoff_section_supports_numbered_and_unnumbered_headings() {
    let doc = "\
# Handoff — REQ-20261222-011

> 更新时间：2026-12-22

## 1. 目标
修复需求工作台全部复核问题

## 2. 已完成
- 完成 P0 止血
- 完成 P1 门禁

## 3. 关键决策
- （暂无）

## 4. 阻塞与风险
- （待补充）

## 5. 下一步
- 执行全仓验证

## 证据引用
- cargo test-core
";
    assert_eq!(
        parse_handoff_section(doc, "目标"),
        "修复需求工作台全部复核问题"
    );
    assert_eq!(
        parse_handoff_section(doc, "已完成"),
        "完成 P0 止血\n完成 P1 门禁"
    );
    assert_eq!(parse_handoff_section(doc, "关键决策"), "");
    assert_eq!(parse_handoff_section(doc, "阻塞与风险"), "");
    assert_eq!(parse_handoff_section(doc, "下一步"), "执行全仓验证");
    assert_eq!(parse_handoff_section(doc, "证据引用"), "cargo test-core");
    assert_eq!(
        parse_handoff_section("## 目标\n旧格式内容\n## 下一步\n- 继续", "目标"),
        "旧格式内容"
    );
}
