//! 远端适配器的单行 JSON 契约。任务、产物、部署、健康分别记录，缺失统一为未知。
use crate::{
    history::Oid,
    policy::{Effective, Operation},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// 标识只接受非敏感的短名称，不传地址、令牌或命令文本。
fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-./".contains(&b))
        && !s.contains("..")
        && !s.starts_with(['-', '/', '.'])
}

/// 配置顺序为 CLI、项目、流水线、能力上限。
pub fn valid(values: &[String]) -> bool {
    matches!(values,[_,project,flow,mode] if crate::jobs::command(&values[..1])&&identifier(project)&&identifier(flow)&&matches!(mode.as_str(),"read"|"trigger"))
}

/// 只有显式配置才能形成候选，查询权限是触发的必要条件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Adapter {
    /// 本仓规则 ID。
    pub id: String,
    /// 外置适配器程序。
    pub program: String,
    /// 供应商内的非敏感项目名。
    pub project: String,
    /// 流水线别名。
    pub flow: String,
    /// 可查询。
    pub readable: bool,
    /// 可申请触发。
    pub trigger: bool,
    /// 已启用策略的来源。
    pub trace: Vec<String>,
}
impl Adapter {
    /// 允许按仓装配不同的协议桥，不读取仓内脚本或凭据。
    pub fn list(policy: &Effective) -> Result<Vec<Self>, String> {
        let mut list = vec![];
        for (key, r) in &policy.fields {
            let Some(id) = key.strip_prefix("pipeline.") else {
                continue;
            };
            if r.disabled || r.values.is_empty() {
                continue;
            }
            if r.conflict.is_some() || !valid(&r.values) {
                return Err(format!("远端配置冲突 · {key}"));
            }
            let readable = policy.allowed.contains(&Operation::Pipeline);
            list.push(Self {
                id: id.into(),
                program: r.values[0].clone(),
                project: r.values[1].clone(),
                flow: r.values[2].clone(),
                readable,
                trigger: readable
                    && policy.allowed.contains(&Operation::Trigger)
                    && r.values[3] == "trigger",
                trace: r.trace.clone(),
            });
        }
        Ok(list)
    }
}

/// 触发永远独立于查询和对账。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// 只读查询当前版本或对账上一次请求。
    Status,
    /// 按一次性请求号触发。
    Trigger,
}

/// CLI 的唯一请求，不含客户目录、账号、环境和审批文本。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// 固定协议版本。
    pub version: u8,
    /// 查询与触发的能力隔离。
    pub action: Action,
    /// 可跨超时对账的原始请求 ID。
    pub request: Uuid,
    /// 项目别名。
    pub project: String,
    /// 流水线。
    pub flow: String,
    /// 已复核分支。
    pub branch: String,
    /// 完整提交号。
    pub commit: Oid,
    /// 查询已知执行时必须指定。
    pub run: Option<String>,
}

/// 任一层都不能由其他层成功推断。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// 暂无可验证结果。
    #[default]
    Unknown,
    /// 等待执行。
    Queued,
    /// 已在运行。
    Running,
    /// 仅该层通过。
    Passed,
    /// 仅该层失败。
    Failed,
    /// 被取消。
    Cancelled,
}
impl Stage {
    /// 结果分层展示。
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "未知",
            Self::Queued => "排队",
            Self::Running => "运行中",
            Self::Passed => "通过",
            Self::Failed => "失败",
            Self::Cancelled => "已取消",
        }
    }
    /// 未到终态不得建议再次触发。
    pub fn terminal(self) -> bool {
        matches!(self, Self::Passed | Self::Failed | Self::Cancelled)
    }
}

/// 供应商只可回传指定字段，不接收原始日志、自由描述和含凭据链接。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultSet {
    /// 协议版本。
    pub version: u8,
    /// 本次对账的请求号。
    pub request: Uuid,
    /// 实际项目。
    pub project: String,
    /// 实际流水线。
    pub flow: String,
    /// 目标分支。
    pub branch: String,
    /// 实际运行的版本。
    pub commit: Oid,
    /// 供应商运行号不可缺失。
    pub run: String,
    /// 构建或流水线结果。
    pub pipeline: Stage,
    /// 产物生成结果。
    #[serde(default)]
    pub artifact: Stage,
    /// 部署动作结果。
    #[serde(default)]
    pub deployment: Stage,
    /// 部署环境标识，不记录原始地址。
    #[serde(default)]
    pub environment: Option<String>,
    /// 探针健康。
    #[serde(default)]
    pub health: Stage,
}
impl ResultSet {
    /// 对照每个提供方字段，旧执行或不同提交不能被接纳。
    pub fn matches(&self, input: &Request) -> bool {
        self.version == 1
            && input.version == 1
            && self.request == input.request
            && self.project == input.project
            && self.flow == input.flow
            && self.branch == input.branch
            && self.commit == input.commit
            && identifier(&self.run)
            && input.run.as_ref().is_none_or(|r| *r == self.run)
            && self.environment.as_deref().is_none_or(identifier)
            && (self.environment.is_some()
                || self.deployment == Stage::Unknown && self.health == Stage::Unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        discovery::{Evidence, Override},
        policy::Policy,
    };

    /// 不可通过配置写路径、内联 URL 或未支持的协议能力。
    #[test]
    fn refuse_url_and_inline_command() {
        for tool in ["sh", "../program", "agent --with-flags", "/opt/tool"] {
            assert!(!valid(&[
                tool.into(),
                "team".into(),
                "flow".into(),
                "trigger".into()
            ]));
        }
        assert!(!valid(&[
            "tool".into(),
            "https://invalid.example".into(),
            "flow".into(),
            "read".into()
        ]));
    }

    /// 只读和触发分权，需求禁用使原提供方退让。
    #[test]
    fn trigger_cannot_elevate_a_read_only_layer() -> Result<(), String> {
        let mut p = Policy::default();
        p.workspace.insert(
            "pipeline.ci".into(),
            Override::Set(
                ["mise", "org/project", "build", "trigger"]
                    .map(String::from)
                    .into(),
            ),
        );
        let cfg = p.resolve("a", &Evidence::default(), None, &[Operation::Pipeline])?;
        let list = Adapter::list(&cfg)?;
        assert_eq!(list.len(), 1);
        assert!(list[0].readable && !list[0].trigger);
        let overrides = [("pipeline.ci".into(), Override::Disable)].into();
        let cfg = p.resolve(
            "a",
            &Evidence::default(),
            Some(&overrides),
            &[Operation::Pipeline, Operation::Trigger],
        )?;
        assert!(Adapter::list(&cfg)?.is_empty());
        Ok(())
    }
}
