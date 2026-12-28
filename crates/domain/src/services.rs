//! 服务与 PTY 的配置契约。所有归属依据真实轮次和建树收据，端口不构成身份。
use crate::{
    documents::DocKey,
    policy::{Effective, Operation},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

/// 固定端口与动态端口都必须先验证本机占用。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Spec {
    /// 登记仓。
    pub repo: String,
    /// 本仓声明名。
    pub name: String,
    /// PTY 只向人工开放。
    pub terminal: bool,
    /// 程序参数，端口在预览时解析。
    pub args: Vec<String>,
    /// 空值代表由系统选择可用端口。
    pub fixed: Option<u16>,
    /// TCP 或精确的本机 HTTP 路径。
    pub probe: String,
    /// 依赖端点按配置传递，禁止注入任意环境。
    pub depends: BTreeMap<String, String>,
    /// 各层交集。
    pub permitted: bool,
    /// 生效解释。
    pub trace: Vec<String>,
}

/// 探针不接收域名、路径穿越、控制字符或附加参数。
pub fn probe(value: &str) -> bool {
    value == "tcp"
        || value.strip_prefix("http:/").is_some_and(|p| {
            p.len() < 200
                && !p.starts_with('/')
                && !p.contains("..")
                && p.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
        })
}

/// 环境入口只能是明确的地址变量。密钥、搜索路径等无法被端点声明改写。
pub fn endpoint(value: &str) -> Option<(&str, &str)> {
    let (var, name) = value.split_once('=')?;
    (var.ends_with("_URL")
        && var.len() <= 64
        && var.starts_with(|c: char| c.is_ascii_uppercase())
        && var.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
        && !name.contains('=')
        && !name.is_empty())
    .then_some((var, name))
}

/// 服务、终端共用特征装配和来源记录，空配置不猜测任何启动程序。
pub fn specs(repo: &str, e: &Effective) -> Result<Vec<Spec>, String> {
    let cmd_policy = e.command_policy();
    let extra_allowed = e.extra_allowed_executables();
    let mut items = vec![];
    for (key, f) in &e.fields {
        let terminal = key.starts_with("terminal.");
        let Some(name) = key
            .strip_prefix("service.")
            .or_else(|| key.strip_prefix("terminal."))
        else {
            continue;
        };
        if f.disabled || f.values.is_empty() {
            continue;
        }
        if f.conflict.is_some() {
            return Err(format!("{key} 指令存在冲突"));
        }
        crate::jobs::validate_command_with_policy(&f.values, cmd_policy, &extra_allowed)
            .map_err(|reason| format!("{key} · {reason}"))?;
        let get = |field: &str| -> Result<&[String], String> {
            match e.fields.get(&format!("{field}.{name}")) {
                Some(r) if r.conflict.is_some() => Err(format!("{field}.{name} · 规则冲突")),
                Some(r) if !r.disabled => Ok(&r.values),
                _ => Ok(&[]),
            }
        };
        let mut depends = BTreeMap::new();
        if !terminal {
            for dep in get("endpoint")? {
                let (var, id) = endpoint(dep).ok_or("端点格式错误")?;
                let full = if id.contains("::") {
                    id.into()
                } else {
                    format!("{repo}::{id}")
                };
                if full == format!("{repo}::{name}") || depends.insert(var.into(), full).is_some() {
                    return Err("端点重复或依赖自身".into());
                }
            }
        }
        let fixed = if terminal {
            None
        } else {
            get("port")?
                .first()
                .filter(|n| *n != "auto")
                .map(|n| n.parse::<u16>().map_err(|_| "端口无效"))
                .transpose()?
        };
        let probe = if terminal {
            "pid".into()
        } else {
            get("probe")?
                .first()
                .cloned()
                .unwrap_or_else(|| "tcp".into())
        };
        let op = if terminal {
            Operation::Terminal
        } else {
            Operation::Service
        };
        items.push(Spec {
            repo: repo.into(),
            name: name.into(),
            terminal,
            args: f.values.clone(),
            fixed,
            probe,
            depends,
            permitted: e.allowed.contains(&op),
            trace: f.trace.clone(),
        });
    }
    Ok(items)
}

/// 本次会话的完整身份，用于日志、输入和停止。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    /// 需求与客户。
    pub key: DocKey,
    /// 重开轮次。
    pub round: u64,
    /// 建树收据。
    pub receipt: Uuid,
    /// 物理绑定摘要。
    pub binding: String,
    /// 逐仓 ID。
    pub repo: String,
}

/// 子进程身份。启动时间取操作系统的真实记录，避免 PID 重用。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Process {
    /// 主进程。
    pub pid: u32,
    /// 独立进程组。
    pub group: u32,
    /// 操作系统观测的启动时间。
    pub birth: String,
}

/// 每次启动只生成一个实例。重启不通过端口反向创建记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instance {
    /// 人工确认的一次性标识。
    pub id: Uuid,
    /// 归属。
    pub owner: Owner,
    /// 配置中的服务或终端。
    pub name: String,
    /// 类型。
    pub terminal: bool,
    /// 探针类型。
    pub probe: String,
    /// 动态端口租约。
    pub port: Option<u16>,
    /// 已核实的依赖实例，重启后不可误接另一组。
    pub dependencies: BTreeMap<String, (Uuid, u16)>,
    /// 启动前摘要。
    pub input: String,
    /// 启动时程序和权限摘要，不能用同名新配置接管。
    pub contract: String,
    /// 核实后的执行者。
    pub process: Option<Process>,
    /// 仅确认进程已经退出后才置位。
    pub ended: bool,
    /// 人工保留的服务不得在范围停止时终止。
    pub keep: bool,
}
impl Instance {
    /// 只有同轮、目标服务与实际端口均吻合的活跃实例可作为依赖。
    pub fn endpoint_for(&self, owner: &Owner, name: &str) -> bool {
        !self.terminal
            && !self.ended
            && self.port.is_some()
            && self.owner.key == owner.key
            && self.owner.round == owner.round
            && format!("{}::{}", self.owner.repo, self.name) == name
    }

    /// 单实例操作也必须先核实进程归属，不能仅依赖 PID。
    pub fn owned(&self, actual: Option<&Process>, child: Option<u32>) -> bool {
        !self.ended
            && self.process.as_ref().is_some_and(|p| {
                Some(p) == actual && p.pid > 1 && p.group == p.pid && child == Some(p.pid)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        discovery::{Evidence, Override},
        policy::Policy,
    };

    /// 端点只能配置地址变量，HTTP 只接受相对路径，不能重定向到自选主机。
    #[test]
    fn restrict_probes_and_injection() {
        assert!(probe("http:/ready") && probe("tcp"));
        for p in ["http://elsewhere", "http:/../x", "http:/x\r\nGet", "udp"] {
            assert!(!probe(p))
        }
        for v in ["PATH=x", "LD_PRELOAD=x", "A_URL=", "_URL=s", "A_URL=s=x"] {
            assert!(endpoint(v).is_none())
        }
    }

    /// 终端与服务的上限互不替代。仅覆写端口不会改程序。
    #[test]
    fn service_policy_and_terminal_are_independent() -> Result<(), String> {
        let mut p = Policy::default();
        for (k, v) in [
            ("service.api", "cargo"),
            ("terminal.api", "mise"),
            ("probe.api", "http:/health"),
            ("port.api", "auto"),
        ] {
            p.preset.insert(k.into(), Override::Set(vec![v.into()]));
        }
        let layer = BTreeMap::from([("port.api".into(), Override::Set(vec!["4321".into()]))]);
        let e = p.resolve(
            "backend",
            &Evidence::default(),
            Some(&layer),
            &[Operation::Service],
        )?;
        let list = specs("backend", &e)?;
        assert_eq!(list.len(), 2);
        assert!(
            list.iter()
                .any(|s| s.terminal && !s.permitted && s.fixed.is_none())
        );
        assert!(
            list.iter().any(|s| !s.terminal
                && s.args == ["cargo"]
                && s.fixed == Some(4321)
                && s.permitted)
        );
        Ok(())
    }
}
