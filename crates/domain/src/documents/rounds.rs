//! 已完成轮次的只读锚点与同区需求关系。历史详情按原文版本单独冻结。
use super::{DocKey, Document, Layout, Project, Relation, frontmatter, work::append_fields};
use crate::{
    delivery::{Flow, Ledger, Target},
    history::Oid,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

/// 旧树可能已清理，不依赖它仍然存在。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    /// 原轮初始版本。
    pub base: Oid,
    /// 清理时保留分支。
    pub branch: String,
    /// 已核实的末次提交。
    pub tip: Oid,
    /// 原轨道上可回查的测试提交。
    pub tests: Vec<Oid>,
    /// 新树从这里开始计算新增差异。
    pub next: Oid,
    /// 仍包含在新起点历史中的测试来源。
    pub carried: Vec<Oid>,
}

/// 每一轮的原始审批和完整文档由摘要及操作号寻址。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frozen {
    /// 归档轮次。
    pub round: u64,
    /// 已完成轮的决定。
    pub operation: Uuid,
    /// 含原状态、分工、验证结果和交付历史的原文字节摘要。
    pub version: String,
    /// 各仓清理证据和新起点。
    pub origins: BTreeMap<String, Origin>,
}

impl Project {
    /// 沿用必选目标的名称，绝不继承已通过的验证、来源、冲突或清理状态。
    pub fn reopen(
        &self,
        source: &str,
        layout: &Layout,
        old: Frozen,
        operation: Uuid,
    ) -> Result<String, String> {
        let (yaml, _) = frontmatter::split(source)?;
        let props = frontmatter::properties(yaml)?;
        let prior = self.delivery.as_ref().ok_or("没有可供重开的交付记录")?;
        if old.operation != self.decision()
            || old.round != self.history.len() as u64 + 1
            || props.get(layout.field("round")).and_then(Value::as_u64) != Some(old.round)
            || props.get(layout.field("state")).and_then(Value::as_str) != Some("done")
            || self.repositories.len() != old.origins.len()
            || operation == old.operation
            || operation.is_nil()
        {
            return Err("仅已完成且完整核实的研发轮次可重开".into());
        }
        let mut next = Flow {
            operation,
            ..Flow::default()
        };
        for repo in &self.repositories {
            let name = &repo.repo;
            let origin = old.origins.get(name).ok_or("缺少新轮基线")?;
            let record = prior.repos.get(name).ok_or("原仓记录缺失")?;
            let finish = record.finish.as_ref().ok_or("原仓未完成清理")?;
            if finish.head != origin.tip || finish.branch != origin.branch {
                return Err("原保留点不符".into());
            }
            next.repos.insert(
                name.clone(),
                Ledger {
                    targets: record
                        .targets
                        .keys()
                        .map(|n| (n.clone(), Target::default()))
                        .collect(),
                    ..Ledger::default()
                },
            );
        }
        let round = old.round.checked_add(1).ok_or("轮次溢出")?;
        next.log.push(format!(
            "第 {round} 轮 · 已重新核实所有任务树，原验收未沿用"
        ));
        let mut versions = self.history.clone();
        versions.push(old);
        let history = serde_json::to_string(&versions).map_err(|_| "无法记录历史")?;
        let raw = self.deliver(source, layout, "active", &next, false)?;
        let raw = frontmatter::update_value(&raw, layout.field("round"), json!(round))?;
        if self.history.is_empty() {
            append_fields(&raw, layout, &[("history", json!(history))])
        } else {
            frontmatter::replace(&raw, layout.field("history"), &history)
        }
    }
}

impl Document {
    /// 只在当前主记录增加一条结构化关系，反链仍由本区索引推导。
    pub fn relate(
        &self,
        raw: &str,
        layout: &Layout,
        target: &DocKey,
        kind: Relation,
        wiki: &str,
    ) -> Result<String, String> {
        if target.workspace != self.key.workspace
            || target == &self.key
            || kind == Relation::Wiki
            || self.state.as_deref() == Some("done")
            || self
                .references
                .iter()
                .any(|r| r.kind == kind && r.target == target.id)
        {
            return Err("不能关联自身、跨区、重复添加或改写冻结轮次".into());
        }
        let key = layout.field("relations");
        let (yaml, _) = frontmatter::split(raw)?;
        let props = frontmatter::properties(yaml)?;
        let link = json!({"workspace":target.workspace.0,"id":target.id,"kind":kind,"link":wiki});
        if let Some(old) = props.get(key) {
            let mut links = old.as_array().ok_or("关系字段应为有序列表")?.clone();
            links.push(link);
            frontmatter::update_value(raw, key, Value::Array(links))
        } else {
            append_fields(raw, layout, &[("relations", json!([link]))])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        WorkspaceKey,
        delivery::{Evidence, Finish, ResultKind},
        discovery::Layer,
        documents::{Assignment, Draft, Kind, Workflow},
    };

    /// 原轮结论留在原件。新轮起点与测试来源可回查，但没有自动验收、优选或清理。
    #[test]
    fn next_round_inherits_names_only() -> Result<(), String> {
        let workspace = WorkspaceKey(Uuid::new_v4());
        let layout = Layout::default();
        let (path, doc) = Draft {
            id: "example".into(),
            kind: Kind::Requirement,
            title: "重开".into(),
            slug: None,
            tags: Vec::new(),
            body: "# 重开\n\n保留介绍\n".into(),
        }
        .render(workspace, &layout, 2026)?;
        let project = Project {
            opened_by: Uuid::new_v4(),
            workflow: Workflow::Development,
            closure: None,
            approval: None,
            delivery: None,
            history: vec![],
            repositories: vec![Assignment {
                repo: "svc".into(),
                checkout: "1".repeat(64),
                item: "范围".into(),
                overrides: Layer::new(),
            }],
        };
        let start = project
            .initiate(&doc, &layout)?
            .replace("round: 1\n", "round: 1  # preserve\n")
            .replace('\n', "\r\n");
        let tip = Oid::parse(&"a".repeat(40)).ok_or("tip")?;
        let base = Oid::parse(&"b".repeat(40)).ok_or("base")?;
        let l = Ledger {
            input: "input".into(),
            attempt: Some(Uuid::new_v4()),
            targets: [("stable".into(), Target::default())].into(),
            evidence: vec![Evidence {
                execution: None,
                input: "input".into(),
                attempt: Uuid::new_v4(),
                kind: ResultKind::Human,
                detail: "previous".into(),
            }],
            finish: Some(Finish {
                branch: "retained".into(),
                head: tip.clone(),
                receipt: Uuid::new_v4(),
                removed: true,
                reason: "prior".into(),
            }),
            ..Ledger::default()
        };
        let prior = Flow {
            operation: Uuid::new_v4(),
            repos: [("svc".into(), l)].into(),
            log: vec!["previous".into()],
        };
        let done = project.deliver(&start, &layout, "done", &prior, true)?;
        let completed = Document::parse(workspace, &layout, &path, &done)?
            .project
            .ok_or("立项")?;
        let old = Frozen {
            round: 1,
            operation: prior.operation,
            version: "e".repeat(64),
            origins: [(
                "svc".into(),
                Origin {
                    base,
                    tip: tip.clone(),
                    branch: "retained".into(),
                    next: tip.clone(),
                    tests: vec![tip.clone()],
                    carried: vec![tip],
                },
            )]
            .into(),
        };
        let mut bad = old.clone();
        bad.origins.clear();
        assert!(
            completed
                .reopen(&done, &layout, bad, Uuid::new_v4())
                .is_err()
        );
        assert!(
            completed
                .reopen(&done, &layout, old.clone(), prior.operation)
                .is_err()
        );
        let fresh = completed.reopen(&done, &layout, old.clone(), Uuid::new_v4())?;
        assert!(fresh.contains("round: 2  # preserve\r\n"));
        let d = Document::parse(workspace, &layout, &path, &fresh)?;
        assert_eq!(d.round, Some(2));
        assert_eq!(d.state.as_deref(), Some("active"));
        assert_eq!(d.acceptance.as_deref(), Some("pending"));
        let current = d.project.ok_or("缺少新一轮")?;
        assert_eq!(current.history, [old]);
        let data = current.delivery.ok_or("无交付")?;
        let new = &data.repos["svc"];
        assert!(new.targets.contains_key("stable"));
        assert!(
            new.finish.is_none()
                && new.attempt.is_none()
                && new.evidence.is_empty()
                && new.sources.is_empty()
        );
        assert_eq!(completed.delivery, Some(prior));
        Ok(())
    }

    /// 关系只改来源主记录。重复、自指和跨工作区在写入前拒绝。
    #[test]
    fn relation_only_changes_current_workspace() -> Result<(), String> {
        let workspace = WorkspaceKey(Uuid::new_v4());
        let layout = Layout::default();
        let (path, raw) = Draft {
            id: "first".into(),
            kind: Kind::Requirement,
            title: "关联".into(),
            slug: None,
            tags: Vec::new(),
            body: "# 关联\n".into(),
        }
        .render(workspace, &layout, 2026)?;
        let page = Document::parse(workspace, &layout, &path, &raw)?;
        let key = DocKey {
            workspace,
            id: "second".into(),
        };
        assert!(
            page.relate(&raw, &layout, &page.key, Relation::Requires, "")
                .is_err()
        );
        let other = DocKey {
            workspace: WorkspaceKey(Uuid::new_v4()),
            ..key.clone()
        };
        assert!(
            page.relate(&raw, &layout, &other, Relation::Related, "")
                .is_err()
        );
        let linked = page.relate(&raw, &layout, &key, Relation::Related, "[[second]]")?;
        let current = Document::parse(workspace, &layout, &path, &linked)?;
        assert!(
            current
                .relate(&linked, &layout, &key, Relation::Related, "[[second]]")
                .is_err()
        );
        let linked = current.relate(&linked, &layout, &key, Relation::Requires, "[[second]]")?;
        let after = Document::parse(workspace, &layout, &path, &linked)?;
        assert_eq!(after.references.len(), 2);
        assert_eq!(&linked[after.body_start..], "# 关联\n");
        assert_eq!(page.state, after.state);
        Ok(())
    }
}
