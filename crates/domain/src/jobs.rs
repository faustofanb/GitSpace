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

/// 运维与仓库命令的可执行文件校验策略。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandPolicy {
    /// 严格白名单：仅允许标准构建工具及显式 `ops.allowed_executables`，硬禁 Shell、解释器与系统高危工具。
    #[default]
    Strict,
    /// 开发脚本放行：在默认白名单基础上放行常用开发脚本运行时与辅助工具（如 `node`/`python3`/`rtk`），但硬禁 Shell（`sh`/`bash`/`zsh`）、包装逃逸（`env`/`xargs`/`docker`）、提权、删除、网络外传与 Git 等高危工具。
    Dev,
    /// 自由模式（显式用户自选）：不限可执行文件名，允许纯文件名或安全相对/工具路径（仍拒绝空值与控制字符；MCP 人工验收保护期仍硬禁 Shell/系统高危工具）。
    Unrestricted,
}

impl CommandPolicy {
    /// 返回策略宽松度等级（数值越小越严格，用于单调收紧校验）。
    pub const fn rank(self) -> u8 {
        match self {
            Self::Strict => 0,
            Self::Dev => 1,
            Self::Unrestricted => 2,
        }
    }

    /// 解析策略键名（未知值返回 `None`，不做隐式降级）。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "strict" => Some(Self::Strict),
            "dev" => Some(Self::Dev),
            "unrestricted" => Some(Self::Unrestricted),
            _ => None,
        }
    }

    /// 配置文件与序列化使用的稳定键名。
    pub const fn key(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Dev => "dev",
            Self::Unrestricted => "unrestricted",
        }
    }

    /// 面向界面的简短中文名称。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Strict => "严格白名单",
            Self::Dev => "开发脚本放行",
            Self::Unrestricted => "自由模式",
        }
    }
}

/// 严格模式下强制禁止通过仓库任务/MCP 命令调用的壳、解释器与高危系统工具。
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

/// 开发脚本放行模式下默认额外允许的开发脚本运行时与辅助工具（不包含原始 Shell 与逃逸包装器）。
const DEV_ALLOWED_EXECUTABLES: &[&str] = &[
    "node", "deno", "python", "python3", "rtk", "ruby", "perl", "php", "awk", "sed", "sqlite3",
];

/// 开发脚本放行模式下仍然拦截的原始 Shell、逃逸包装器、提权、破坏性文件操作、网络外传与 Git 等高危工具。
const DEV_FORBIDDEN_EXECUTABLES: &[&str] = &[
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
    "xargs",
    "docker",
    "docker-compose",
    "sudo",
    "su",
    "doas",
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
    "git",
    "ssh",
    "scp",
    "sftp",
    "rsync",
    "nc",
    "netcat",
    "socat",
    "curl",
    "wget",
    "osascript",
    "open",
    "nohup",
    "eval",
    "exec",
    "source",
];

/// 判断可执行文件（剥离路径前缀、空白与 Windows 常见扩展名并转小写）是否属于原始 Shell 或系统高危逃逸工具。
pub fn is_hard_forbidden_shell_or_system(exe: &str) -> bool {
    let trimmed = exe.trim();
    let base = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let stem = [".exe", ".cmd", ".bat", ".com"]
        .iter()
        .find_map(|ext| base.strip_suffix(ext))
        .unwrap_or(&base);
    DEV_FORBIDDEN_EXECUTABLES.contains(&stem)
}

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
    "java",
    "javac",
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

/// 判断单个可执行文件名在指定校验策略下是否合法（不包含路径穿越、控制字符或策略禁令）。
pub fn is_safe_executable_name_for_policy(name: &str, policy: CommandPolicy) -> bool {
    if name.is_empty() || name.chars().any(char::is_control) {
        return false;
    }
    if policy == CommandPolicy::Unrestricted {
        return name.len() <= 240 && !name.starts_with('-') && !name.contains("..");
    }
    let valid_chars = name.len() <= 80
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c));
    if !valid_chars {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    match policy {
        CommandPolicy::Strict => !HARD_FORBIDDEN_EXECUTABLES.contains(&lower.as_str()),
        CommandPolicy::Dev => !DEV_FORBIDDEN_EXECUTABLES.contains(&lower.as_str()),
        CommandPolicy::Unrestricted => true,
    }
}

/// 判断单个可执行文件名是否为合法的纯文件名且不在严格模式强制禁令内。
pub fn is_safe_executable_name(name: &str) -> bool {
    is_safe_executable_name_for_policy(name, CommandPolicy::Strict)
}

/// 按指定策略校验非交互命令，并返回可读中文阻因（`Ok(())` 表示允许）。
pub fn validate_command_with_policy(
    args: &[String],
    policy: CommandPolicy,
    extra_allowed: &[String],
) -> Result<(), String> {
    let Some(name) = args.first() else {
        return Err("缺少可执行命令".into());
    };
    let (max_args, max_arg_bytes) = match policy {
        CommandPolicy::Strict => (96usize, 1024usize),
        CommandPolicy::Dev => (256usize, 8192usize),
        CommandPolicy::Unrestricted => (256usize, 16384usize),
    };
    if args.len() > max_args {
        return Err(format!("命令参数个数超过上限（{max_args}）"));
    }
    if !args
        .iter()
        .all(|s| !s.is_empty() && s.len() <= max_arg_bytes && !s.chars().any(char::is_control))
    {
        return Err(format!(
            "命令参数不能为空、包含控制字符或超过 {max_arg_bytes} 字节"
        ));
    }
    if policy == CommandPolicy::Unrestricted {
        return if is_safe_executable_name_for_policy(name, policy) {
            Ok(())
        } else {
            Err(format!(
                "可执行文件「{name}」包含非法字符、路径穿越或以 '-' 开头"
            ))
        };
    }
    let lower = name.to_ascii_lowercase();
    let valid_chars = name.len() <= 80
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c));
    if !valid_chars {
        return Err(format!(
            "可执行文件「{name}」须为纯文件名，不能包含路径或非法字符"
        ));
    }
    if policy == CommandPolicy::Strict && HARD_FORBIDDEN_EXECUTABLES.contains(&lower.as_str()) {
        return Err(format!(
            "可执行文件「{name}」属于严格模式安全禁令（禁止直接调用 Shell/解释器或高危系统工具），请改用标准构建工具或将 ops.command_policy 设为 dev / unrestricted"
        ));
    }
    if policy == CommandPolicy::Dev && DEV_FORBIDDEN_EXECUTABLES.contains(&lower.as_str()) {
        return Err(format!(
            "可执行文件「{name}」属于高危系统工具，开发脚本放行模式仍拦截；若确需放行可将 ops.command_policy 设为 unrestricted"
        ));
    }
    let in_default = DEFAULT_ALLOWED_EXECUTABLES.contains(&lower.as_str());
    let in_dev = policy == CommandPolicy::Dev && DEV_ALLOWED_EXECUTABLES.contains(&lower.as_str());
    let in_extra = extra_allowed
        .iter()
        .any(|item| item.trim().eq_ignore_ascii_case(&lower));
    if in_default || in_dev || in_extra {
        Ok(())
    } else {
        Err(format!(
            "可执行文件「{name}」不在当前白名单中，可加入 ops.allowed_executables 或将 ops.command_policy 切换为 dev / unrestricted"
        ))
    }
}

/// 按指定策略校验非交互命令，返回布尔结果。
pub fn command_with_policy(
    args: &[String],
    policy: CommandPolicy,
    extra_allowed: &[String],
) -> bool {
    validate_command_with_policy(args, policy, extra_allowed).is_ok()
}

/// 校验非交互命令：使用默认构建工具白名单，拒绝路径、壳、解释器与系统工具。
pub fn command(args: &[String]) -> bool {
    command_with_allowlist(args, &[])
}

/// 校验非交互命令，允许传入经已激活策略声明的额外可执行文件名（仍受严格模式强制禁令约束）。
pub fn command_with_allowlist(args: &[String], extra_allowed: &[String]) -> bool {
    command_with_policy(args, CommandPolicy::Strict, extra_allowed)
}

/// 按仓装配，只有已有的安装提供方可以生成安装节点。跨仓边写作「仓::任务」。
pub fn assemble(repo: &str, policy: &Effective) -> Result<BTreeMap<String, Job>, String> {
    if repo.contains("::") {
        return Err("仓路径与任务分隔符冲突".into());
    }
    let cmd_policy = policy.command_policy();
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
        if field.conflict.is_some() {
            return Err(format!("{key} 的工具或参数存在冲突"));
        }
        validate_command_with_policy(args, cmd_policy, &extra_allowed)
            .map_err(|reason| format!("{key} · {reason}"))?;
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

    #[test]
    fn hard_forbidden_shell_catches_windows_suffixes_and_whitespace() {
        for exe in [
            "cmd.exe",
            "powershell.exe",
            "sh.exe",
            "/bin/sh ",
            r"C:\Windows\System32\CMD.BAT",
        ] {
            assert!(
                is_hard_forbidden_shell_or_system(exe),
                "should forbid {exe:?}"
            );
        }
        assert!(!is_hard_forbidden_shell_or_system("cargo"));
        assert!(!is_hard_forbidden_shell_or_system("pnpm.cmd"));
    }
}
