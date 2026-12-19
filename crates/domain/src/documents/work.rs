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
        let work: Self = serde_json::from_value(json!({
            "opened_by":get("opened_by"),"workflow":get("workflow"),
            "repositories":get("repositories"),"closure":get("closure")
        }))
        .map_err(|_| "立项记录或结案字段无效，请核对原文")?;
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
        if self.closure.is_some() {
            return Err("立项不能附带结案".into());
        }
        append_fields(
            source,
            layout,
            &[
                ("workflow", json!(self.workflow)),
                ("opened_by", json!(self.opened_by)),
                ("repositories", json!(self.repositories)),
            ],
        )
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
fn append_fields(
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
