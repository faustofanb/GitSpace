//! 任务图只描述依赖、授权上限和状态。命令字段由现有四层策略提供。
use crate::policy::{Effective, Operation};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// 安装器只有一个来源，不能再声明第二套安装动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// 沿用任务树安装步骤和成功收据。
    Install,
    /// 验收期间仅此类可申请执行。
    Compile,
    /// 静态检查。
    Check,
    /// 测试成功还需统计实际执行数量。
    Test,
    /// 打包不等同部署。
    Package,
}
impl Kind {
    /// 明确区分最小编译与其他任务，未知名称不能推断。
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "compile" => Self::Compile,
            "check" => Self::Check,
            "test" => Self::Test,
            "package" => Self::Package,
            _ => return None,
        })
    }

    /// 权限上限和配置共用枚举。
    pub fn permission(self) -> Operation {
        match self {
            Self::Install => Operation::Install,
            Self::Compile => Operation::Compile,
            Self::Check => Operation::Check,
            Self::Test => Operation::Test,
            Self::Package => Operation::Package,
        }
    }
}

/// 显式任务参数，不允许用 shell 文本代替参数列表。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Job {
    /// 已登记仓的相对路径。
    pub repo: String,
    /// 对应权限类别。
    pub kind: Kind,
    /// 程序与参数。
    pub args: Vec<String>,
    /// 已扩展到完整仓名的依赖。
    pub needs: BTreeSet<String>,
    /// 当前策略是否允许进入逐次授权。
    pub permitted: bool,
    /// 生效来源和退让。
    pub trace: Vec<String>,
}
/// 逐行展示最终调度状态，未核实不算成功。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    /// 可单独选择。
    Planned,
    /// 本轮安装已核实，直接复用。
    Reused,
    /// 策略上限或当前授权未覆盖。
    Denied,
    /// 依赖未成功或输入不全。
    Blocked(String),
    /// 用户保留人工现场。
    Protected,
    /// 已开始且尚无结束记录。
    Running,
    /// 正常退出和复核通过。
    Passed,
    /// 工具退出失败。
    Failed(String),
    /// 用户中止。
    Cancelled,
    /// 启动或退出后证据不足。
    Unknown(String),
}
impl State {
    /// 重用收据和已复核退出均能满足任务依赖。
    pub fn passed(&self) -> bool {
        matches!(self, Self::Passed | Self::Reused)
    }

    /// 进程退出码只代表命令执行层。
    pub fn label(&self) -> String {
        match self {
            Self::Planned => "待授权".into(),
            Self::Reused => "已复用成功收据".into(),
            Self::Denied => "未获授权".into(),
            Self::Blocked(s) => format!("依赖阻塞 · {s}"),
            Self::Protected => "人工验收保护".into(),
            Self::Running => "已启动 · 结果待核".into(),
            Self::Passed => "命令通过".into(),
            Self::Failed(s) => format!("失败 · {s}"),
            Self::Cancelled => "已中止".into(),
            Self::Unknown(s) => format!("待核 · {s}"),
        }
    }
}

/// 强制禁止通过仓库任务/MCP 命令调用的壳、解释器与高危系统工具（即使配置扩展白名单也不可放行）。
const HARD_FORBIDDEN_EXECUTABLES: &[&str] = &[
    "sh",
    "zsh",
    "bash",
    "fish",
    "csh",
    "dash",
    "cmd",
    "powershell",
    "pwsh",
    "env",
    "sudo",
    "su",
    "doas",
    "git",
    "ssh",
    "scp",
    "sftp",
    "rsync",
    "xargs",
    "osascript",
    "nohup",
    "open",
    "curl",
    "wget",
    "nc",
    "netcat",
    "socat",
    "rm",
    "rmdir",
    "chmod",
    "chown",
    "kill",
    "killall",
    "pkill",
    "dd",
    "mkfs",
    "mount",
    "umount",
    "python",
    "python3",
    "node",
    "deno",
    "perl",
    "ruby",
    "php",
    "awk",
    "sed",
    "eval",
    "exec",
    "source",
    "sqlite3",
];

/// 默认允许的非交互构建、检查、测试与打包工具白名单（其余可执行文件须通过已激活策略 `ops.allowed_executables` 显式扩展）。
pub const DEFAULT_ALLOWED_EXECUTABLES: &[&str] = &[
    "cargo",
    "rustc",
    "rustfmt",
    "clippy-driver",
    "mvn",
    "mvnw",
    "gradle",
    "gradlew",
    "ant",
    "sbt",
    "npm",
    "npx",
    "pnpm",
    "yarn",
    "bun",
    "tsc",
    "vue-tsc",
    "eslint",
    "prettier",
    "biome",
    "oxlint",
    "vitest",
    "jest",
    "next",
    "vite",
    "nuxt",
    "webpack",
    "rollup",
    "esbuild",
    "turbo",
    "nx",
    "go",
    "flutter",
    "dart",
    "make",
    "cmake",
    "ninja",
    "bazel",
    "just",
    "mise",
    "dotnet",
    "swift",
    "xcodebuild",
    "pytest",
    "uv",
    "poetry",
    "phpunit",
    "composer",
    "bundle",
    "rspec",
    "mix",
    "rebar3",
];

/// 判断单个可执行文件名是否为合法的纯文件名且不在强制禁令内。
pub fn is_safe_executable_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 80
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        && !HARD_FORBIDDEN_EXECUTABLES.contains(&name.to_ascii_lowercase().as_str())
}

/// 校验非交互命令：使用默认构建工具白名单，拒绝路径、壳、解释器与系统工具。
pub fn command(args: &[String]) -> bool {
    command_with_allowlist(args, &[])
}

/// 校验非交互命令，允许传入经已激活策略声明的额外可执行文件名（仍受强制禁令约束）。
pub fn command_with_allowlist(args: &[String], extra_allowed: &[String]) -> bool {
    let Some(name) = args.first() else {
        return false;
    };
    if args.len() > 96
        || !args
            .iter()
            .all(|s| !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control))
        || !is_safe_executable_name(name)
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    DEFAULT_ALLOWED_EXECUTABLES.contains(&lower.as_str())
        || extra_allowed
            .iter()
            .any(|item| item.trim().eq_ignore_ascii_case(&lower))
}

/// 按仓装配，只有已有的安装提供方可以生成安装节点。跨仓边写作「仓::任务」。
pub fn assemble(repo: &str, policy: &Effective) -> Result<BTreeMap<String, Job>, String> {
    if repo.contains("::") {
        return Err("仓路径与任务分隔符冲突".into());
    }
    let extra_allowed = policy.extra_allowed_executables();
    let mut jobs = BTreeMap::new();
    for (key, field) in &policy.fields {
        if field.disabled || field.values.is_empty() {
            continue;
        }
        let (name, kind, args) = if key == "installer" {
            ("install", Kind::Install, &field.values[..])
        } else if let Some(id) = key.strip_prefix("job.") {
            let kind = Kind::parse(&field.values[0]).ok_or("任务类别无效")?;
            if id == "install" {
                return Err("安装须使用原有 installer 字段".into());
            }
            (id, kind, &field.values[1..])
        } else {
            continue;
        };
        if field.conflict.is_some() || !command_with_allowlist(args, &extra_allowed) {
            return Err(format!("{key} 的工具或参数不可执行"));
        }
        let mut needs = BTreeSet::new();
        let mut trace = field.trace.clone();
        if let Some(deps) = policy
            .fields
            .get(&format!("needs.{name}"))
            .filter(|f| !f.disabled)
        {
            if deps.conflict.is_some() {
                return Err(format!("依赖冲突 · {name}"));
            }
            trace.extend(deps.trace.clone());
            for n in &deps.values {
                needs.insert(if n.contains("::") {
                    n.clone()
                } else {
                    format!("{repo}::{n}")
                });
            }
        }
        // 建树协议先完成显式安装，其他命令只复用该收据。
        if kind != Kind::Install && policy.installer.is_some() {
            needs.insert(format!("{repo}::install"));
        }
        jobs.insert(
            format!("{repo}::{name}"),
            Job {
                repo: repo.into(),
                kind,
                args: args.to_vec(),
                needs,
                permitted: policy.allowed.contains(&kind.permission()),
                trace,
            },
        );
    }
    Ok(jobs)
}

/// 对用户选择的目标求依赖闭包。返回完整环路径，未知依赖留给对应节点显示。
pub fn order(
    graph: &BTreeMap<String, Job>,
    targets: &BTreeSet<String>,
) -> Result<Vec<String>, String> {
    if graph.len() > 256 {
        return Err("单次任务图最多 256 项".into());
    }
    /// 同一前置只入队一次，访问栈仅用于当前路径。
    fn visit(
        id: &str,
        graph: &BTreeMap<String, Job>,
        stack: &mut Vec<String>,
        out: &mut Vec<String>,
    ) -> Result<(), String> {
        if let Some(i) = stack.iter().position(|v| v == id) {
            return Err(format!("依赖环 · {} → {id}", stack[i..].join(" → ")));
        }
        if out.iter().any(|s| s == id) {
            return Ok(());
        }
        if let Some(job) = graph.get(id) {
            stack.push(id.into());
            for dep in &job.needs {
                visit(dep, graph, stack, out)?
            }
            stack.pop();
            out.push(id.into())
        }
        Ok(())
    }
    let mut out = vec![];
    for id in targets {
        if !graph.contains_key(id) {
            return Err(format!("任务不存在 · {id}"));
        }
        visit(id, graph, &mut vec![], &mut out)?;
    }
    Ok(out)
}

/// 失败只传播给明确的后继。人工保护适用于全部仓。
pub fn gate(job: &Job, states: &BTreeMap<String, State>, manual: bool) -> State {
    if !job.permitted {
        return State::Denied;
    }
    if manual && job.kind != Kind::Compile {
        return State::Protected;
    }
    if let Some(n) = job
        .needs
        .iter()
        .find(|n| !states.get(*n).is_some_and(State::passed))
    {
        return State::Blocked(n.clone());
    }
    State::Planned
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        discovery::{Evidence, Override},
        policy::Policy,
    };
    /// 仅构造依赖，不执行示例命令。
    fn node(deps: &[&str]) -> Job {
        Job {
            repo: "a".into(),
            kind: Kind::Compile,
            args: vec!["tool".into()],
            needs: deps.iter().map(|s| s.to_string()).collect(),
            permitted: true,
            trace: vec![],
        }
    }
    /// 闭包不重复公共前置，跨仓环返回原路径，未选中的环不影响独立目标。
    #[test]
    fn cycle_path_and_diamond() {
        let mut g = BTreeMap::from([
            ("a".into(), node(&["b", "c"])),
            ("b".into(), node(&["d"])),
            ("c".into(), node(&["d"])),
            ("d".into(), node(&[])),
        ]);
        let top = BTreeSet::from(["a".into()]);
        assert_eq!(
            order(&g, &top),
            Ok(vec!["d".into(), "b".into(), "c".into(), "a".into()])
        );
        g.insert("b".into(), node(&["a"]));
        assert_eq!(order(&g, &top), Err("依赖环 · a → b → a".into()));
        assert_eq!(
            order(&g, &BTreeSet::from(["d".into()])),
            Ok(vec!["d".into()])
        );
    }
    /// 被拒、缺失和失败不提供依赖证据。人工验收中仅可执行最小编译。
    #[test]
    fn only_dependents_stop() {
        let mut j = node(&["dep"]);
        for s in [
            State::Cancelled,
            State::Running,
            State::Denied,
            State::Failed("x".into()),
        ] {
            let states = BTreeMap::from([("dep".into(), s)]);
            assert_eq!(gate(&j, &states, false), State::Blocked("dep".into()));
            assert_eq!(gate(&node(&[]), &states, false), State::Planned);
        }
        let s = BTreeMap::from([("dep".into(), State::Reused)]);
        assert_eq!(gate(&j, &s, true), State::Planned);
        j.kind = Kind::Test;
        assert_eq!(gate(&j, &s, true), State::Protected);
        j.permitted = false;
        assert_eq!(gate(&j, &s, false), State::Denied);
    }
    /// 任务参数按仓替换。禁用、清空和恢复继承不影响其他任务，上层权限不能复活。
    #[test]
    fn graph_uses_existing_layers() -> Result<(), String> {
        let mut p = Policy::default();
        p.workspace.insert(
            "job.small".into(),
            Override::Set(vec!["compile".into(), "cargo".into()]),
        );
        p.workspace.insert(
            "job.verify".into(),
            Override::Set(vec!["test".into(), "mvn".into()]),
        );
        p.workspace.insert(
            "needs.verify".into(),
            Override::Set(vec!["small".into(), "b::check".into()]),
        );
        p.repositories.insert(
            "a".into(),
            BTreeMap::from([(
                "job.small".into(),
                Override::Set(vec!["compile".into(), "pnpm".into()]),
            )]),
        );
        let resolve = |patch| -> Result<_, String> {
            let layer = BTreeMap::from([("job.small".into(), patch)]);
            let cfg = p.resolve(
                "a",
                &Evidence::default(),
                Some(&layer),
                &[Operation::Compile],
            )?;
            assemble("a", &cfg)
        };
        let graph = resolve(Override::Inherit)?;
        assert_eq!(graph["a::small"].args, ["pnpm"]);
        assert!(!graph["a::verify"].permitted);
        assert!(graph["a::verify"].needs.contains("b::check"));
        assert_eq!(graph["a::verify"].needs.len(), 2);
        assert_eq!(resolve(Override::Disable)?.len(), 1);
        assert_eq!(resolve(Override::Clear)?.len(), 1);
        Ok(())
    }
    /// 不接受仓内路径、shell 包装、通用解释器与系统工具；额外白名单也不可放行强制禁令。
    #[test]
    fn deny_ambiguous_programs() {
        for s in [
            "sh",
            "bash",
            "zsh",
            "GIT",
            "./tool",
            "a/b",
            "env",
            "python3",
            "node",
            "perl",
            "ruby",
            "curl",
            "rm",
            "ssh",
            "tool\nother",
            "-cmd",
        ] {
            assert!(!command(&[s.into()]), "should reject {s}");
        }
        assert!(command(&[
            "cargo".into(),
            "test".into(),
            "module one".into()
        ]));
        assert!(command_with_allowlist(
            &["custom-builder".into(), "build".into()],
            &["custom-builder".into()]
        ));
        assert!(!command_with_allowlist(
            &["python3".into(), "-c".into(), "print(1)".into()],
            &["python3".into()]
        ));
        assert!(!command_with_allowlist(
            &["bash".into(), "-c".into(), "echo hi".into()],
            &["bash".into()]
        ));
    }
}
