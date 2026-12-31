//! 需求工作流主记录。未立项的原始文档、已确认的分工、结案证据分别建模。

use super::{Document, Kind, Layout, Property, frontmatter};
use crate::discovery::Layer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

/// 路径选择只能来自已登记仓，调查不要求创建工作树。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Workflow {
    /// 有代码交付的需求，后续执行准备、审阅与交付门禁。
    #[default]
    Development,
    /// 只读调查或说明，经人工确认结论后可直接结案。
    Investigation,
}

impl Workflow {
    /// 桌面和确认计划使用同一名称。
    pub fn label(self) -> &'static str {
        match self {
            Self::Development => "研发",
            Self::Investigation => "只读调查",
        }
    }
}

/// 一个登记仓对应一个分工，具体子项可在说明内逐条列出。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    /// 登记相对路径。绝对路径不进入需求正文。
    pub repo: String,
    /// 包括工作区、common dir 与实际 checkout 的身份摘要。
    pub checkout: String,
    /// 用户核准的业务结果与子项。
    pub item: String,
    /// 仅叠加在本需求所选仓上的配置。
    #[serde(default, skip_serializing_if = "Layer::is_empty")]
    pub overrides: Layer,
}

/// 只读工作流单独记录结案事实，不推导研发验收通过。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Closure {
    /// 确认操作的独立凭据号。
    pub operation: Uuid,
    /// 交付结论。
    pub conclusion: String,
    /// 已查证的材料或路径。
    pub evidence: String,
    /// 显式列明未核实范围，无遗漏时也应由用户填明。
    pub remaining: String,
}

impl Closure {
    /// 禁止用空行或未确认的默认答案替代用户决定。
    pub fn validate(&self) -> Result<(), String> {
        if [&self.conclusion, &self.evidence, &self.remaining]
            .iter()
            .any(|v| v.trim().is_empty())
        {
            return Err("请填写结论、证据与未验证项，无未验证项时请明确填写「无」".into());
        }
        Ok(())
    }
}

/// 立项批准来源（区分人工确认与按生效策略自动立项，严禁伪造人工签名）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectApproval {
    /// 经由用户在桌面端显式确认立项。
    Human,
    /// 在 `workflow.require_manual_project_approval=false` 下通过完整核对后自动立项。
    AutoPolicy,
}

impl ProjectApproval {
    /// 序列化与 MCP 返回使用的统一稳定键名。
    pub fn key(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::AutoPolicy => "auto_policy",
        }
    }

    /// 界面与 MCP 返回使用的统一中文标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Human => "人工确认",
            Self::AutoPolicy => "按配置自动立项",
        }
    }
}

/// 仅表示原文声明，是否有对应授权需在应用层复核独立收据。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// 立项确认操作。
    pub opened_by: Uuid,
    /// 立项时明确选择的工作流。
    pub workflow: Workflow,
    /// 逐仓分工及差量。
    pub repositories: Vec<Assignment>,
    /// 人工确认的只读结论。
    pub closure: Option<Closure>,
    /// 立项来源（历史文档缺省时保持 `None` 并省略序列化，确保旧 `scope` 摘要零变化）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ProjectApproval>,
    /// 研发流转与逐目标凭据。无流转时保留旧立项收据的序列化范围。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<crate::delivery::Flow>,
    /// 没有历史字段时保持原作用域摘要不变。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<super::Frozen>,
}

impl Project {
    /// 老版本纯文档不被视为已确认需求，残缺声明禁止直接采用。
    pub(super) fn parse(
        props: &Map<String, Value>,
        layout: &Layout,
        kind: Kind,
    ) -> Result<Option<Self>, String> {
        let get = |key| props.get(layout.field(key)).cloned().unwrap_or(Value::Null);
        if kind != Kind::Requirement || !props.contains_key(layout.field("opened_by")) {
            return Ok(None);
        }
        let mut work: Self = serde_json::from_value(json!({
            "opened_by":get("opened_by"),"workflow":get("workflow"),
            "repositories":get("repositories"),"closure":get("closure"),
            "approval":get("approval_mode")
        }))
        .map_err(|_| "立项记录或结案字段无效，请核对原文")?;
        if let Some(value) = props.get(layout.field("delivery")) {
            work.delivery = Some(
                serde_json::from_str(value.as_str().ok_or("交付记录应为已确认的序列")?)
                    .map_err(|_| "交付记录损坏")?,
            );
            if work.workflow != Workflow::Development {
                return Err("调查需求不能附带研发交付".into());
            }
        }
        if let Some(value) = props.get(layout.field("history")) {
            work.history = serde_json::from_str(value.as_str().ok_or("轮次历史不是受管序列")?)
                .map_err(|_| "轮次历史无效")?;
            if work.history.iter().enumerate().any(|(i, h)| {
                h.round != i as u64 + 1
                    || h.version.len() != 64
                    || !h.version.bytes().all(|b| b.is_ascii_hexdigit())
            }) || get("round").as_u64() != Some(work.history.len() as u64 + 1)
            {
                return Err("轮次不连续或缺失历史原文摘要".into());
            }
        }
        work.validate()?;
        Ok(Some(work))
    }

    /// 业务规则不能放宽当前工作区的身份和授权边界。
    pub fn validate(&self) -> Result<(), String> {
        if self.workflow == Workflow::Development && self.repositories.is_empty() {
            return Err("研发需求至少勾选一个已登记仓".into());
        }
        let mut selected = BTreeSet::new();
        for item in &self.repositories {
            if item.repo.is_empty()
                || !selected.insert(&item.repo)
                || item.checkout.len() != 64
                || !item.checkout.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err("分工仓重复或身份无效".into());
            }
            if item.item.trim().is_empty() {
                return Err(format!("请填写 {} 的分工或调查范围", item.repo));
            }
        }
        if let Some(closure) = &self.closure {
            if self.workflow != Workflow::Investigation {
                return Err("研发需求不可按只读调查结案".into());
            }
            closure.validate()?;
        }
        Ok(())
    }

    /// 立项只增加本流程拥有的字段，不改原文中的标题、简称、未知字段和正文。
    pub fn initiate(&self, source: &str, layout: &Layout) -> Result<String, String> {
        self.validate()?;
        if self.closure.is_some() || self.delivery.is_some() || !self.history.is_empty() {
            return Err("立项不能附带结案".into());
        }
        let mut fields = vec![
            ("workflow", json!(self.workflow)),
            ("opened_by", json!(self.opened_by)),
            ("repositories", json!(self.repositories)),
        ];
        if let Some(approval) = self.approval {
            fields.push(("approval_mode", json!(approval)));
        }
        append_fields(source, layout, &fields)
    }

    /// 主记录的受管属性与状态同次更新，不触碰正文、未知属性或批注文档。
    pub fn deliver(
        &self,
        source: &str,
        layout: &Layout,
        state: &str,
        flow: &crate::delivery::Flow,
        passed: bool,
    ) -> Result<String, String> {
        if self.workflow != Workflow::Development || flow.operation.is_nil() {
            return Err("研发交付缺少有效操作".into());
        }
        let next = Document::replace_property(source, layout, Property::State, state)?;
        let next = frontmatter::replace(
            &next,
            layout.field("acceptance"),
            if passed { "passed" } else { "pending" },
        )?;
        let value = serde_json::to_string(flow).map_err(|_| "交付记录无法序列化")?;
        if self.delivery.is_some() {
            frontmatter::replace(&next, layout.field("delivery"), &value)
        } else {
            append_fields(&next, layout, &[("delivery", json!(value))])
        }
    }

    /// 向已立项的受管研发需求仅追加新的分工仓（不删除或改写既有分工、工作树台账与正文）。
    pub fn append_repositories(
        &self,
        source: &str,
        layout: &Layout,
        state: &str,
        added: &[Assignment],
        operation: Uuid,
        approval: ProjectApproval,
    ) -> Result<String, String> {
        if self.workflow != Workflow::Development || self.closure.is_some() {
            return Err("仅受管研发需求可追加分工仓".into());
        }
        if !matches!(state, "new" | "active" | "review") {
            return Err("已完成或状态异常的需求不可直接追加分工仓，请先重开轮次".into());
        }
        if operation.is_nil() {
            return Err("追加分工仓缺少有效操作号".into());
        }
        if added.is_empty() {
            return Err("请至少选择一个待追加的仓库".into());
        }
        let existing: BTreeSet<&str> = self.repositories.iter().map(|r| r.repo.as_str()).collect();
        let mut seen_new = BTreeSet::new();
        for item in added {
            if existing.contains(item.repo.as_str()) || !seen_new.insert(item.repo.as_str()) {
                return Err(format!("分工仓重复或已存在：{}", item.repo));
            }
        }
        let mut next_repos = self.repositories.clone();
        next_repos.extend(added.iter().cloned());
        let candidate = Project {
            // `opened_by` 是轮次内工作树绑定、审阅与交付台账的不可变锚点，追加分工仓绝不可改写。
            opened_by: self.opened_by,
            repositories: next_repos.clone(),
            approval: Some(approval),
            ..self.clone()
        };
        candidate.validate()?;
        let next =
            frontmatter::update_value(source, layout.field("repositories"), json!(next_repos))?;
        let names: Vec<&str> = added.iter().map(|r| r.repo.as_str()).collect();
        let entry = format!("追加分工仓（{}）：{}", approval.label(), names.join("、"));
        if let Some(mut flow) = self.delivery.clone() {
            flow.operation = operation;
            flow.log.push(entry);
            let value = serde_json::to_string(&flow).map_err(|_| "交付记录无法序列化")?;
            let next = frontmatter::replace(&next, layout.field("delivery"), &value)?;
            if self.approval.is_some() {
                frontmatter::replace(&next, layout.field("approval_mode"), approval.key())
            } else {
                append_fields(&next, layout, &[("approval_mode", json!(approval))])
            }
        } else {
            let flow = crate::delivery::Flow {
                operation,
                repos: std::collections::BTreeMap::new(),
                log: vec![entry],
            };
            let value = serde_json::to_string(&flow).map_err(|_| "交付记录无法序列化")?;
            if self.approval.is_some() {
                let next =
                    frontmatter::replace(&next, layout.field("approval_mode"), approval.key())?;
                append_fields(&next, layout, &[("delivery", json!(value))])
            } else {
                append_fields(
                    &next,
                    layout,
                    &[
                        ("approval_mode", json!(approval)),
                        ("delivery", json!(value)),
                    ],
                )
            }
        }
    }

    /// 决策以最后一次人工确认的独立操作号复核。
    pub fn decision(&self) -> Uuid {
        self.delivery
            .as_ref()
            .map(|d| d.operation)
            .or_else(|| self.closure.as_ref().map(|c| c.operation))
            .unwrap_or(self.opened_by)
    }

    /// 只读结案必须显式选择该流程并有完整人工结论，状态不可回退或重放。
    pub fn conclude(
        &self,
        source: &str,
        layout: &Layout,
        state: &str,
        closure: &Closure,
    ) -> Result<String, String> {
        if self.workflow != Workflow::Investigation
            || self.closure.is_some()
            || !matches!(state, "new" | "active")
        {
            return Err("当前需求不可按调查流程结案".into());
        }
        closure.validate()?;
        let next = Document::replace_property(source, layout, Property::State, "done")?;
        append_fields(&next, layout, &[("closure", json!(closure))])
    }
}

/// JSON 行内值属于 YAML 支持的流式语法。仅新增，不覆盖同名键或注释。
pub(super) fn append_fields(
    source: &str,
    layout: &Layout,
    fields: &[(&str, Value)],
) -> Result<String, String> {
    let (yaml, _) = frontmatter::split(source)?;
    let props = frontmatter::properties(yaml)?;
    let end = source.find('\n').ok_or("缺少属性头")? + 1 + yaml.len();
    let eol = if yaml.contains("\r\n") { "\r\n" } else { "\n" };
    let mut text = String::new();
    for (key, value) in fields {
        let key = layout.field(key);
        if props.contains_key(key) {
            return Err(format!("属性 {key} 已存在，请先在原文核对"));
        }
        text.push_str(&format!("{key}: {value}{eol}"));
    }
    let mut next = source.to_owned();
    next.insert_str(end, &text);
    Ok(next)
}

#[cfg(test)]
mod delivery_tests {
    use super::*;
    use crate::{
        WorkspaceKey,
        delivery::{Flow, Ledger},
        documents::Draft,
    };

    /// 交付受管字段可反复无损更新，JSON 内的多行内容、引号和井号不破坏 YAML 或正文。
    #[test]
    fn delivery_round_trip_preserves_markdown_and_unknown_properties() -> Result<(), String> {
        let key = WorkspaceKey(Uuid::new_v4());
        let layout = Layout::default();
        let (path, original) = Draft {
            id: "sample".into(),
            kind: Kind::Requirement,
            title: "交付".into(),
            slug: None,
            tags: Vec::new(),
            body: "# 交付\n\n正文\n".into(),
        }
        .render(key, &layout, 2026)?;
        let p = Project {
            opened_by: Uuid::new_v4(),
            workflow: Workflow::Development,
            repositories: vec![Assignment {
                repo: "service".into(),
                checkout: "a".repeat(64),
                item: "交付".into(),
                overrides: Layer::default(),
            }],
            closure: None,
            approval: None,
            delivery: None,
            history: vec![],
        };
        let mut raw = p.initiate(
            &original.replacen("---\n", "---\ncustom: value # keep\n", 1),
            &layout,
        )?;
        let mut flow = Flow::default();
        flow.repos.insert("service".into(), Ledger::default());
        for state in ["active", "review", "active", "review", "done"] {
            let project = Document::parse(key, &layout, &path, &raw)?
                .project
                .ok_or("缺少立项")?;
            flow.operation = Uuid::new_v4();
            flow.log.push("范围 # 信号\n\"记录\"".into());
            raw = project.deliver(&raw, &layout, state, &flow, state == "done")?;
            let d = Document::parse(key, &layout, &path, &raw)?;
            assert_eq!(d.state.as_deref(), Some(state));
            assert_eq!(d.project.and_then(|p| p.delivery).as_ref(), Some(&flow));
            assert!(raw.contains("custom: value # keep\n"));
            assert_eq!(&raw[d.body_start..], "# 交付\n\n正文\n");
        }
        Ok(())
    }

    /// `approval == None` 省略序列化保持旧 `scope` 摘要兼容；`AutoPolicy` 往返且受管字段禁止手改。
    #[test]
    fn project_approval_provenance_round_trips_and_is_managed() -> Result<(), String> {
        let key = WorkspaceKey(Uuid::new_v4());
        let layout = Layout::default();
        let (path, original) = Draft {
            id: "REQ-20261225-001".into(),
            kind: Kind::Requirement,
            title: "自动立项".into(),
            slug: None,
            tags: Vec::new(),
            body: "# 自动立项\n".into(),
        }
        .render(key, &layout, 2026)?;
        let legacy = Project {
            opened_by: Uuid::new_v4(),
            workflow: Workflow::Development,
            repositories: vec![Assignment {
                repo: ".".into(),
                checkout: "b".repeat(64),
                item: "实现".into(),
                overrides: Layer::default(),
            }],
            closure: None,
            approval: None,
            delivery: None,
            history: vec![],
        };
        let legacy_json = serde_json::to_string(&legacy).map_err(|e| e.to_string())?;
        assert!(!legacy_json.contains("approval"));
        let legacy_raw = legacy.initiate(&original, &layout)?;
        assert!(!legacy_raw.contains("approval_mode"));

        let auto = Project {
            approval: Some(ProjectApproval::AutoPolicy),
            ..legacy
        };
        let auto_raw = auto.initiate(&original, &layout)?;
        assert!(auto_raw.contains("approval_mode"));
        let parsed = Document::parse(key, &layout, &path, &auto_raw)?;
        assert_eq!(
            parsed.project.as_ref().and_then(|p| p.approval),
            Some(ProjectApproval::AutoPolicy)
        );
        assert!(Document::MANAGED_FIELDS.contains(&"approval_mode"));
        let tampered = auto_raw.replace("\"auto_policy\"", "\"human\"");
        assert!(Document::check_edit(&auto_raw, &tampered, &layout).is_err());
        Ok(())
    }

    /// 验证 `Project::append_repositories` 覆盖未进交付流（含无 `approval_mode` 旧文档）、
    /// 已进交付流保留既有台账与正文、以及拒绝重复仓/非研发/已完成状态。
    #[test]
    fn append_repositories_preserves_state_ledger_and_rejects_invalid_cases() -> Result<(), String>
    {
        let key = WorkspaceKey(Uuid::new_v4());
        let layout = Layout::default();
        let (path, original) = Draft {
            id: "REQ-20261230-099".into(),
            kind: Kind::Requirement,
            title: "追加分工仓".into(),
            slug: None,
            tags: Vec::new(),
            body: "# 追加分工仓\n\n原始正文\n".into(),
        }
        .render(key, &layout, 2026)?;
        let base_source = original.replacen("---\n", "---\ncustom: keep # note\n", 1);
        let init_project = Project {
            opened_by: Uuid::new_v4(),
            workflow: Workflow::Development,
            repositories: vec![Assignment {
                repo: "api".into(),
                checkout: "a".repeat(64),
                item: "后端".into(),
                overrides: Layer::default(),
            }],
            closure: None,
            approval: None,
            delivery: None,
            history: vec![],
        };
        let extra = Assignment {
            repo: "pad".into(),
            checkout: "b".repeat(64),
            item: "工位终端".into(),
            overrides: Layer::default(),
        };

        // 1. `delivery == None` 且旧文档无 `approval_mode`：追加后补齐 `approval_mode` 与 `delivery`，且 `opened_by` 保持不可变。
        let legacy_raw = init_project.initiate(&base_source, &layout)?;
        let op1 = Uuid::new_v4();
        let appended_new = init_project.append_repositories(
            &legacy_raw,
            &layout,
            "new",
            std::slice::from_ref(&extra),
            op1,
            ProjectApproval::AutoPolicy,
        )?;
        let doc1 = Document::parse(key, &layout, &path, &appended_new)?;
        let p1 = doc1.project.ok_or("缺少 project")?;
        assert_eq!(p1.repositories.len(), 2);
        assert_eq!(p1.opened_by, init_project.opened_by);
        assert_eq!(p1.decision(), op1);
        assert_eq!(p1.approval, Some(ProjectApproval::AutoPolicy));
        assert!(p1.delivery.is_some());
        assert!(appended_new.contains("custom: keep # note\n"));
        assert_eq!(
            &appended_new[doc1.body_start..],
            "# 追加分工仓\n\n原始正文\n"
        );

        // 2. 已有 `approval_mode` 再次追加（Human）替换 `approval_mode`、更新 `flow.operation` 并保持 `opened_by` 与正文不变。
        let extra_web = Assignment {
            repo: "web".into(),
            checkout: "c".repeat(64),
            item: "网页端".into(),
            overrides: Layer::default(),
        };
        let op2 = Uuid::new_v4();
        let appended_human = p1.append_repositories(
            &appended_new,
            &layout,
            "new",
            std::slice::from_ref(&extra_web),
            op2,
            ProjectApproval::Human,
        )?;
        let doc2 = Document::parse(key, &layout, &path, &appended_human)?;
        let p2 = doc2.project.ok_or("缺少 project")?;
        assert_eq!(p2.repositories.len(), 3);
        assert_eq!(p2.opened_by, init_project.opened_by);
        assert_eq!(p2.decision(), op2);
        assert_eq!(p2.approval, Some(ProjectApproval::Human));

        // 3. `delivery == Some(...)`（active）：保留既有 `flow.repos` 与 `state`，更新 `flow.operation` 并追加日志。
        let mut flow = crate::delivery::Flow {
            operation: Uuid::new_v4(),
            ..Default::default()
        };
        flow.repos
            .insert("api".into(), crate::delivery::Ledger::default());
        let active_raw = p2.deliver(&appended_human, &layout, "active", &flow, false)?;
        let active_doc = Document::parse(key, &layout, &path, &active_raw)?;
        let active_proj = active_doc.project.ok_or("缺少 active project")?;
        let op3 = Uuid::new_v4();
        let extra_cli = Assignment {
            repo: "cli".into(),
            checkout: "d".repeat(64),
            item: "命令行".into(),
            overrides: Layer::default(),
        };
        let appended_active = active_proj.append_repositories(
            &active_raw,
            &layout,
            "active",
            std::slice::from_ref(&extra_cli),
            op3,
            ProjectApproval::AutoPolicy,
        )?;
        let doc3 = Document::parse(key, &layout, &path, &appended_active)?;
        let p3 = doc3.project.ok_or("缺少 project")?;
        assert_eq!(doc3.state.as_deref(), Some("active"));
        assert_eq!(p3.repositories.len(), 4);
        assert_eq!(p3.decision(), op3);
        let flow3 = p3.delivery.as_ref().ok_or("缺少 delivery")?;
        assert!(flow3.repos.contains_key("api"));
        assert!(
            flow3
                .log
                .iter()
                .any(|l| l.contains("追加分工仓") && l.contains("cli"))
        );
        assert_eq!(
            &appended_active[doc3.body_start..],
            "# 追加分工仓\n\n原始正文\n"
        );

        // 4. 拒绝重复仓、done 状态与只读调查。
        assert!(
            p3.append_repositories(
                &appended_active,
                &layout,
                "active",
                std::slice::from_ref(&extra_cli),
                Uuid::new_v4(),
                ProjectApproval::Human,
            )
            .is_err()
        );
        assert!(
            p3.append_repositories(
                &appended_active,
                &layout,
                "done",
                &[Assignment {
                    repo: "docs".into(),
                    checkout: "e".repeat(64),
                    item: "文档".into(),
                    overrides: Layer::default(),
                }],
                Uuid::new_v4(),
                ProjectApproval::Human,
            )
            .is_err()
        );
        let inv = Project {
            workflow: Workflow::Investigation,
            repositories: vec![],
            delivery: None,
            ..init_project
        };
        let inv_raw = inv.initiate(&base_source, &layout)?;
        assert!(
            inv.append_repositories(
                &inv_raw,
                &layout,
                "new",
                std::slice::from_ref(&extra),
                Uuid::new_v4(),
                ProjectApproval::Human,
            )
            .is_err()
        );
        Ok(())
    }
}
