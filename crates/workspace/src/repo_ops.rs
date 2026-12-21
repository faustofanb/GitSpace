//! 仓库联动运维命令共享逻辑。
//! 提供命令自动装配、规范化校验、`policy.json` 草稿写入、诊断定位解析，
//! 以及继承登录 Shell / `mise` 工具链的受控非交互命令执行，供桌面端与 MCP 复用。

use crate::{LocalRegistry, cicd::toolchain};
use gitspace_domain::{
    WorkspaceKey, discovery::Override, jobs::command as valid_command, policy::Policy,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// 仓库命令来源分类（用于在运维页按来源分组与筛选）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandOrigin {
    /// 用户通过桌面端界面手动新增或编辑维护的命令。
    Manual,
    /// 工作区级策略配置（`policy.json -> workspace`）定义的共享命令。
    Workspace,
    /// 单仓级策略配置（`policy.json -> repositories`）定义的仓库命令。
    Repo,
    /// 根据仓库清单文件自动装配的默认命令。
    #[default]
    Auto,
    /// 由外部 AI 客户端经 MCP 新增或维护的命令。
    Ai,
}

impl CommandOrigin {
    /// 全部分类顺序（按展示优先级排列：人工维护 → 单仓 → 工作区 → 自动装配 → AI 新增）。
    pub const ALL: [CommandOrigin; 5] = [
        CommandOrigin::Manual,
        CommandOrigin::Repo,
        CommandOrigin::Workspace,
        CommandOrigin::Auto,
        CommandOrigin::Ai,
    ];

    /// 中文来源名称。
    pub fn label(self) -> &'static str {
        match self {
            CommandOrigin::Manual => "手动维护",
            CommandOrigin::Workspace => "工作区配置",
            CommandOrigin::Repo => "仓库配置",
            CommandOrigin::Auto => "自动装配",
            CommandOrigin::Ai => "AI 新增",
        }
    }
}

/// 命令来源标记表（外层键 `""` 表示工作区级，其余为仓库相对路径；内层为策略键到显式来源）。
pub type CommandOrigins = BTreeMap<String, BTreeMap<String, CommandOrigin>>;

/// 单条可配置或自动装配的仓库命令。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RepoCommand {
    /// 策略键（如 `job.compile`、`job.test`、`service.dev`、`terminal.shell`）。
    pub key: String,
    /// 显示名（键的短名）。
    pub name: String,
    /// 类别键（`compile` / `check` / `test` / `package` / `service` / `terminal`）。
    pub kind_key: String,
    /// 实际可执行程序与参数列表。
    pub args: Vec<String>,
    /// 来源说明（如 `自动装配 · pom.xml`、`工作区配置`、`单仓覆写`、`AI 新增（单仓）`）。
    pub source: String,
    /// 结构化来源分类。
    pub origin: CommandOrigin,
    /// 是否已在当前作用域被显式禁用。
    pub disabled: bool,
    /// 是否存在单仓级覆写。
    pub repo_override: bool,
    /// 是否存在工作区级覆写。
    pub ws_override: bool,
}

impl RepoCommand {
    /// 中文类别标签。
    pub fn kind_label(&self) -> &'static str {
        match self.kind_key.as_str() {
            "compile" => "构建",
            "check" => "检查",
            "test" => "测试",
            "package" => "打包",
            "service" => "服务",
            "terminal" => "终端",
            _ => "命令",
        }
    }

    /// 人工验收保护开启时仅允许 `compile` 类命令执行。
    pub fn allowed_under_manual(&self) -> bool {
        self.kind_key == "compile"
    }

    /// 是否为长驻服务或交互终端命令（非单次任务，不允许由无交互通道直接阻塞执行）。
    pub fn is_long_running(&self) -> bool {
        matches!(self.kind_key.as_str(), "service" | "terminal")
    }
}

/// 单次受控仓库命令执行结果快照。
#[derive(Clone, Debug)]
pub struct RepoCommandOutput {
    /// 合并后的有界输出行（含可选 `--- stderr ---` 分隔行）。
    pub lines: Vec<String>,
    /// 子进程退出码（被信号终止时为 `None`）。
    pub exit_code: Option<i32>,
    /// 实际耗时（毫秒）。
    pub elapsed_ms: u64,
    /// 是否由取消令牌主动中止。
    pub cancelled: bool,
    /// 是否因超出时长上限而被中止。
    pub timed_out: bool,
    /// 输出是否超过行上限而被裁剪。
    pub truncated: bool,
    /// 从输出中提取的真实存在的 `路径:行号` 诊断定位。
    pub diagnostics: Vec<(String, PathBuf, usize)>,
}

/// 从 `package.json` 极简安全提取 `scripts` 中的脚本名。
fn parse_package_scripts(raw: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(idx) = raw.find("\"scripts\"") else {
        return out;
    };
    let tail = &raw[idx + "\"scripts\"".len()..];
    let Some(open) = tail.find('{') else {
        return out;
    };
    let inner = &tail[open + 1..];
    let mut depth = 1usize;
    let mut in_str = false;
    let mut esc = false;
    let mut cur_key = String::new();
    let mut reading_key = false;
    let mut at_key_pos = true;
    for ch in inner.chars() {
        if in_str {
            if esc {
                esc = false;
                if reading_key {
                    cur_key.push(ch);
                }
                continue;
            }
            match ch {
                '\\' => esc = true,
                '"' => {
                    in_str = false;
                    if reading_key && depth == 1 {
                        let name = cur_key.trim();
                        if !name.is_empty() && name.len() <= 48 {
                            out.insert(name.to_owned());
                        }
                        reading_key = false;
                        cur_key.clear();
                    }
                }
                _ => {
                    if reading_key {
                        cur_key.push(ch);
                    }
                }
            }
            continue;
        }
        match ch {
            '"' => {
                in_str = true;
                if depth == 1 && at_key_pos {
                    reading_key = true;
                    cur_key.clear();
                }
            }
            '{' => {
                depth += 1;
                at_key_pos = false;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            ':' if depth == 1 => at_key_pos = false,
            ',' if depth == 1 => at_key_pos = true,
            _ => {}
        }
    }
    out
}

/// 判断工作区级命令是否匹配目标仓库检测到的技术栈标记（单仓显式覆写不受此过滤限制）。
fn command_matches_repo_stack(args: &[String], detected: &[String]) -> bool {
    if detected.is_empty() {
        return true;
    }
    let Some(raw_bin) = args.iter().find(|tok| {
        let t = tok.trim();
        !t.is_empty() && !t.contains('=') && !matches!(t, "env" | "rtk" | "proxy")
    }) else {
        return true;
    };
    let bin = raw_bin
        .rsplit('/')
        .next()
        .unwrap_or(raw_bin)
        .to_ascii_lowercase();
    let has = |marker: &str| detected.iter().any(|d| d == marker);
    match bin.as_str() {
        "pnpm" | "npm" | "yarn" | "bun" | "npx" | "node" | "vite" | "tsc" | "eslint"
        | "prettier" => has("package.json"),
        "mvn" | "mvnw" => has("pom.xml"),
        "gradle" | "gradlew" => has("gradle"),
        "cargo" | "rustc" => has("Cargo.toml"),
        "go" => has("go.mod"),
        _ => true,
    }
}

/// 读取仓库根清单并叠加 `policy.json` 的工作区/单仓覆写，自动装配默认命令。
pub fn assemble_repo_commands(
    root: &Path,
    rel: &str,
    policy: &Policy,
) -> (Vec<RepoCommand>, Vec<String>) {
    let mut map: BTreeMap<String, RepoCommand> = BTreeMap::new();
    let mut detected = Vec::new();
    let mut insert_auto = |key: &str, kind_key: &str, args: &[&str], origin: &str| {
        let name = key.split_once('.').map_or(key, |(_, tail)| tail).to_owned();
        map.insert(
            key.to_owned(),
            RepoCommand {
                key: key.to_owned(),
                name,
                kind_key: kind_key.to_owned(),
                args: args.iter().map(|s| (*s).to_owned()).collect(),
                source: format!("自动装配 · {origin}"),
                origin: CommandOrigin::Auto,
                disabled: false,
                repo_override: false,
                ws_override: false,
            },
        );
    };

    if root.join("pom.xml").is_file() {
        detected.push("pom.xml".into());
        insert_auto(
            "job.compile",
            "compile",
            &["mvn", "-DskipTests", "compile"],
            "pom.xml",
        );
        insert_auto("job.test", "test", &["mvn", "test"], "pom.xml");
        insert_auto(
            "job.package",
            "package",
            &["mvn", "-DskipTests", "package"],
            "pom.xml",
        );
    }
    let pkg_path = root.join("package.json");
    if pkg_path.is_file() {
        detected.push("package.json".into());
        let pm = if root.join("pnpm-lock.yaml").is_file() {
            "pnpm"
        } else if root.join("yarn.lock").is_file() {
            "yarn"
        } else if root.join("bun.lock").is_file() || root.join("bun.lockb").is_file() {
            "bun"
        } else {
            "npm"
        };
        let scripts = std::fs::read_to_string(&pkg_path)
            .map(|s| parse_package_scripts(&s))
            .unwrap_or_default();
        for s in ["dev", "serve", "start"] {
            if scripts.contains(s) {
                insert_auto("service.dev", "service", &[pm, "run", s], "package.json");
                break;
            }
        }
        if scripts.contains("build") {
            insert_auto(
                "job.build",
                "compile",
                &[pm, "run", "build"],
                "package.json",
            );
        }
        for s in ["lint", "typecheck", "check"] {
            if scripts.contains(s) {
                insert_auto("job.lint", "check", &[pm, "run", s], "package.json");
                break;
            }
        }
        if scripts.contains("test") {
            insert_auto("job.test", "test", &[pm, "run", "test"], "package.json");
        }
    }
    if root.join("Cargo.toml").is_file() {
        detected.push("Cargo.toml".into());
        insert_auto("job.check", "check", &["cargo", "check"], "Cargo.toml");
        insert_auto("job.test", "test", &["cargo", "test"], "Cargo.toml");
    }
    if root.join("go.mod").is_file() {
        detected.push("go.mod".into());
        insert_auto("job.build", "compile", &["go", "build", "./..."], "go.mod");
        insert_auto("job.test", "test", &["go", "test", "./..."], "go.mod");
    }
    if root.join("build.gradle").is_file() || root.join("build.gradle.kts").is_file() {
        detected.push("gradle".into());
        insert_auto(
            "job.compile",
            "compile",
            &["gradle", "compileJava"],
            "gradle",
        );
        insert_auto("job.test", "test", &["gradle", "test"], "gradle");
    }

    let apply_layer = |map: &mut BTreeMap<String, RepoCommand>,
                       layer: &gitspace_domain::discovery::Layer,
                       is_repo: bool| {
        for (k, v) in layer {
            if !(k.starts_with("job.") || k.starts_with("service.") || k.starts_with("terminal.")) {
                continue;
            }
            let src_label = if is_repo {
                "单仓覆写"
            } else {
                "工作区配置"
            };
            let name = k.split_once('.').map_or(k.as_str(), |(_, t)| t).to_owned();
            match v {
                Override::Disable => {
                    let entry = map.entry(k.clone()).or_insert_with(|| RepoCommand {
                        key: k.clone(),
                        name,
                        kind_key: if k.starts_with("service.") {
                            "service".into()
                        } else if k.starts_with("terminal.") {
                            "terminal".into()
                        } else {
                            "check".into()
                        },
                        args: vec![],
                        source: src_label.into(),
                        origin: if is_repo {
                            CommandOrigin::Repo
                        } else {
                            CommandOrigin::Workspace
                        },
                        disabled: true,
                        repo_override: false,
                        ws_override: false,
                    });
                    entry.disabled = true;
                    entry.origin = if is_repo {
                        CommandOrigin::Repo
                    } else {
                        CommandOrigin::Workspace
                    };
                    entry.source = format!("{src_label}（已禁用）");
                    if is_repo {
                        entry.repo_override = true;
                    } else {
                        entry.ws_override = true;
                    }
                }
                Override::Clear => {
                    if let Some(entry) = map.get_mut(k) {
                        entry.args.clear();
                        entry.disabled = true;
                        entry.origin = if is_repo {
                            CommandOrigin::Repo
                        } else {
                            CommandOrigin::Workspace
                        };
                        entry.source = format!("{src_label}（已清空）");
                        if is_repo {
                            entry.repo_override = true;
                        } else {
                            entry.ws_override = true;
                        }
                    }
                }
                Override::Set(list) if !list.is_empty() => {
                    let (kind_key, args) = if k.starts_with("job.") && list.len() >= 2 {
                        let parsed = match list[0].as_str() {
                            "compile" | "check" | "test" | "package" => Some(list[0].clone()),
                            _ => None,
                        };
                        if let Some(kind) = parsed {
                            (kind, list[1..].to_vec())
                        } else {
                            ("check".into(), list.clone())
                        }
                    } else if k.starts_with("service.") {
                        ("service".into(), list.clone())
                    } else if k.starts_with("terminal.") {
                        ("terminal".into(), list.clone())
                    } else {
                        ("check".into(), list.clone())
                    };
                    let entry = RepoCommand {
                        key: k.clone(),
                        name,
                        kind_key,
                        args,
                        source: src_label.into(),
                        origin: if is_repo {
                            CommandOrigin::Repo
                        } else {
                            CommandOrigin::Workspace
                        },
                        disabled: false,
                        repo_override: is_repo,
                        ws_override: !is_repo || map.get(k).is_some_and(|old| old.ws_override),
                    };
                    if !is_repo && !command_matches_repo_stack(&entry.args, &detected) {
                        continue;
                    }
                    map.insert(k.clone(), entry);
                }
                _ => {}
            }
        }
    };

    apply_layer(&mut map, &policy.workspace, false);
    if let Some(repo_layer) = policy.repositories.get(rel) {
        apply_layer(&mut map, repo_layer, true);
    }

    let mut commands: Vec<RepoCommand> = map.into_values().collect();
    commands.sort_by(|a, b| {
        let rank = |k: &str| match k {
            "compile" => 0,
            "service" => 1,
            "check" => 2,
            "test" => 3,
            "package" => 4,
            "terminal" => 5,
            _ => 6,
        };
        rank(&a.kind_key)
            .cmp(&rank(&b.kind_key))
            .then_with(|| a.name.cmp(&b.name))
    });
    (commands, detected)
}

/// 将持久化记录的显式来源标记（手动维护 / AI 新增）应用到已装配命令，
/// 并稳定重排使 `AI 新增` 默认排在非 AI 命令之后，避免临时验证命令挤占快捷命令栏。
pub fn apply_command_origins(
    commands: &mut [RepoCommand],
    repo_rel: &str,
    origins: &CommandOrigins,
) {
    let repo_map = origins.get(repo_rel);
    let ws_map = origins.get("");
    for cmd in commands.iter_mut() {
        let matched = if cmd.repo_override {
            repo_map
                .and_then(|m| m.get(&cmd.key).copied())
                .filter(|o| matches!(o, CommandOrigin::Manual | CommandOrigin::Ai))
                .map(|o| (o, "单仓"))
        } else if cmd.ws_override {
            ws_map
                .and_then(|m| m.get(&cmd.key).copied())
                .filter(|o| matches!(o, CommandOrigin::Manual | CommandOrigin::Ai))
                .map(|o| (o, "工作区"))
        } else {
            None
        };
        if let Some((origin, scope_label)) = matched {
            cmd.origin = origin;
            let suffix = if cmd.disabled { "（已禁用）" } else { "" };
            cmd.source = format!("{}（{scope_label}）{suffix}", origin.label());
        }
    }
    commands.sort_by_key(|c| u8::from(c.origin == CommandOrigin::Ai));
}

/// 按用户自定义的命令策略键顺序对已装配命令列表进行稳定排序；未收录的命令保持原相对顺序追加在后。
pub fn apply_repo_command_order(commands: &mut [RepoCommand], order: &[String]) {
    if order.is_empty() || commands.len() <= 1 {
        return;
    }
    let rank: BTreeMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(idx, key)| (key.as_str(), idx))
        .collect();
    commands.sort_by_key(|c| rank.get(c.key.as_str()).copied().unwrap_or(usize::MAX));
}

/// 校验并规范化仓库命令配置为 `(policy_key, override_values)`。
/// 拒绝非法命令标识、不支持的类别、以及不符合 `gitspace_domain::jobs::command` 白名单的程序。
pub fn normalize_repo_command_spec(
    name: &str,
    kind: &str,
    args: &[String],
) -> Result<(String, Vec<String>), String> {
    let kind = kind.trim();
    if !matches!(kind, "compile" | "check" | "test" | "package" | "service") {
        return Err(format!(
            "不支持的命令类别：{kind}（仅允许 compile / check / test / package / service）"
        ));
    }
    let raw = name.trim();
    let short = if kind == "service" {
        if raw.starts_with("job.") || raw.starts_with("terminal.") {
            return Err("service 类别命令标识只能使用无前缀短名或 service. 前缀".into());
        }
        raw.strip_prefix("service.").unwrap_or(raw)
    } else {
        if raw.starts_with("service.") || raw.starts_with("terminal.") {
            return Err(format!("{kind} 类别命令标识只能使用无前缀短名或 job. 前缀"));
        }
        raw.strip_prefix("job.").unwrap_or(raw)
    };
    if short.is_empty()
        || short.len() > 64
        || !short
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(
            "命令标识须为 1..=64 位 ASCII 字母、数字、连字符或下划线（不含 . 或 ::）".into(),
        );
    }
    if args.is_empty() || !valid_command(args) {
        return Err(
            "命令与参数不能为空，首项须为受允许的可执行程序名（禁止路径、shell 包装器、sudo/git/ssh）"
                .into(),
        );
    }
    let (policy_key, values) = if kind == "service" {
        (format!("service.{short}"), args.to_vec())
    } else {
        let mut v = Vec::with_capacity(args.len() + 1);
        v.push(kind.to_owned());
        v.extend(args.iter().cloned());
        (format!("job.{short}"), v)
    };
    Ok((policy_key, values))
}

/// 原子写入或移除单条仓库命令覆写到 `policy.json` 草稿；返回操作前该作用域是否已存在该键。
pub fn upsert_repo_command_policy(
    db: &LocalRegistry,
    ws_key: WorkspaceKey,
    repo_rel: &str,
    repo_scope: bool,
    policy_key: &str,
    value: Option<Override>,
) -> io::Result<bool> {
    let raw = db.read_policy_draft_text(ws_key)?;
    let mut pol = LocalRegistry::parse_policy(&raw)?;
    let existed = if repo_scope {
        pol.repositories
            .get(repo_rel)
            .is_some_and(|l| l.contains_key(policy_key))
    } else {
        pol.workspace.contains_key(policy_key)
    };
    let layer = if repo_scope {
        pol.repositories.entry(repo_rel.to_owned()).or_default()
    } else {
        &mut pol.workspace
    };
    match value {
        Some(ov) => {
            layer.insert(policy_key.to_owned(), ov);
        }
        None => {
            layer.remove(policy_key);
        }
    }
    pol.repositories.retain(|_, l| !l.is_empty());
    let formatted = LocalRegistry::format_policy(&pol);
    db.save_policy_draft_text(ws_key, &formatted)?;
    Ok(existed)
}

/// 线程安全的有界实时日志缓冲区，供后台子进程流式写入与界面定时拉取。
pub struct LiveLogBuffer {
    lines: Mutex<Vec<String>>,
    partial: Mutex<String>,
    cap: usize,
    clipped: AtomicBool,
    revision: AtomicUsize,
}

impl LiveLogBuffer {
    /// 创建指定最大行数的日志缓冲区。
    pub fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            lines: Mutex::new(Vec::new()),
            partial: Mutex::new(String::new()),
            cap: cap.max(16),
            clipped: AtomicBool::new(false),
            revision: AtomicUsize::new(0),
        })
    }

    /// 追加一行日志（超限丢弃最旧行）并递增版本号。
    pub fn push(&self, line: String) {
        if let Ok(mut buf) = self.lines.lock() {
            buf.push(line);
            if buf.len() > self.cap {
                let drop_n = buf.len() - self.cap;
                buf.drain(..drop_n);
                self.clipped.store(true, Ordering::Release);
            }
            self.revision.fetch_add(1, Ordering::Release);
        }
    }

    /// 更新当前尚未以换行结束的实时行（如交互提示或即时回显）；内容变化时递增版本号。
    pub fn set_partial(&self, text: String) {
        if let Ok(mut cur) = self.partial.lock()
            && *cur != text
        {
            *cur = text;
            self.revision.fetch_add(1, Ordering::Release);
        }
    }

    /// 读取当前更新版本号（无锁）。
    pub fn revision(&self) -> usize {
        self.revision.load(Ordering::Acquire)
    }

    /// 取得当前日志快照及是否发生过截断。
    pub fn snapshot(&self) -> (Vec<String>, bool) {
        let lines = self.lines.lock().map(|g| g.clone()).unwrap_or_default();
        (lines, self.clipped.load(Ordering::Acquire))
    }

    /// 取得当前已完成日志行、未换行实时行及是否发生过截断。
    pub fn snapshot_with_partial(&self) -> (Vec<String>, String, bool) {
        let lines = self.lines.lock().map(|g| g.clone()).unwrap_or_default();
        let partial = self.partial.lock().map(|g| g.clone()).unwrap_or_default();
        (lines, partial, self.clipped.load(Ordering::Acquire))
    }
}

/// 线程安全的交互式标准输入句柄，用于在命令运行期间直接向 PTY 写入按键与粘贴文本。
pub struct LiveStdinHandle {
    stdin: Mutex<Option<std::process::ChildStdin>>,
}

impl LiveStdinHandle {
    /// 创建尚未绑定子进程的输入句柄。
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            stdin: Mutex::new(None),
        })
    }

    /// 判断底层标准输入管道当前是否可用。
    pub fn is_open(&self) -> bool {
        self.stdin.lock().is_ok_and(|g| g.is_some())
    }

    /// 向运行中的子进程标准输入写入字节并立即刷新。
    pub fn write_bytes(&self, bytes: &[u8]) -> io::Result<()> {
        use std::io::Write;
        let mut guard = self
            .stdin
            .lock()
            .map_err(|_| io::Error::other("终端输入锁不可用"))?;
        let Some(stdin) = guard.as_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "当前终端不支持交互输入或已结束",
            ));
        };
        stdin.write_all(bytes)?;
        stdin.flush()
    }

    /// 绑定子进程标准输入。
    fn attach(&self, stdin: std::process::ChildStdin) {
        if let Ok(mut guard) = self.stdin.lock() {
            *guard = Some(stdin);
        }
    }

    /// 取出并关闭子进程标准输入。
    fn take(&self) -> Option<std::process::ChildStdin> {
        self.stdin.lock().ok().and_then(|mut g| g.take())
    }
}

/// 清除输出中的 ANSI 转义序列（CSI / OSC / 双字符 ESC）以及不可见控制字符，保留 UTF-8 中文与制表符。
pub fn strip_ansi_and_control(input: &str) -> String {
    gitspace_domain::strip_ansi_and_control(input)
}

/// 将单行原始字节解码、清洗 ANSI 转义并写入本地缓冲与可选实时缓冲。
fn push_decoded_segment(
    raw: &[u8],
    buf: &mut Vec<String>,
    cap: usize,
    clipped: &mut bool,
    live: Option<&Arc<LiveLogBuffer>>,
) {
    if raw.is_empty() {
        return;
    }
    let decoded = String::from_utf8_lossy(raw);
    let cleaned = strip_ansi_and_control(&decoded);
    let trimmed = cleaned.trim_end_matches('\r');
    if trimmed.trim().is_empty() {
        return;
    }
    let line = trimmed.to_owned();
    if let Some(sink) = live {
        sink.push(line.clone());
    }
    buf.push(line);
    if buf.len() > cap {
        buf.remove(0);
        *clipped = true;
    }
}

/// 以原始字节块流式读取子进程输出：同时按 `\n` 与 `\r` 切分、容忍非法 UTF-8 字节并实时推送。
fn drain_stream_to_live(
    mut stream: impl std::io::Read + Send + 'static,
    cap: usize,
    live: Option<Arc<LiveLogBuffer>>,
) -> (Vec<String>, bool) {
    let mut buf = Vec::new();
    let mut clipped = false;
    let mut pending = Vec::<u8>::new();
    let mut chunk = [0u8; 4096];
    let mut prev_cr = false;
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                for &b in &chunk[..n] {
                    if b == b'\n' {
                        if prev_cr {
                            prev_cr = false;
                            continue;
                        }
                        push_decoded_segment(&pending, &mut buf, cap, &mut clipped, live.as_ref());
                        pending.clear();
                    } else if b == b'\r' {
                        prev_cr = true;
                        push_decoded_segment(&pending, &mut buf, cap, &mut clipped, live.as_ref());
                        pending.clear();
                    } else {
                        prev_cr = false;
                        pending.push(b);
                    }
                }
                if pending.len() > 256 {
                    push_decoded_segment(&pending, &mut buf, cap, &mut clipped, live.as_ref());
                    pending.clear();
                }
                if let Some(sink) = live.as_ref() {
                    if pending.is_empty() {
                        sink.set_partial(String::new());
                    } else {
                        let decoded = String::from_utf8_lossy(&pending);
                        sink.set_partial(strip_ansi_and_control(&decoded));
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    if !pending.is_empty() {
        push_decoded_segment(&pending, &mut buf, cap, &mut clipped, live.as_ref());
    }
    if let Some(sink) = live.as_ref() {
        sink.set_partial(String::new());
    }
    (buf, clipped)
}

/// 构造流式运行子进程：macOS 实时输出场景优先经 `/usr/bin/script` 分配 PTY 以解除 `pnpm`/`vite` 行缓冲，
/// 其余场景直接建立管道并放入独立进程组，便于取消时连同子孙进程一并回收。
fn spawn_streaming_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
    use_pty: bool,
) -> io::Result<(std::process::Child, Option<std::process::ChildStdin>)> {
    let want_pty = use_pty && cfg!(target_os = "macos") && Path::new("/usr/bin/script").is_file();
    let mut cmd = if want_pty {
        let mut pty = Command::new("/usr/bin/script");
        pty.args(["-q", "/dev/null"]).arg(program).args(args);
        pty
    } else {
        let mut direct = Command::new(program);
        direct.args(args);
        direct
    };
    cmd.current_dir(cwd)
        .envs(env_map)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if want_pty {
        cmd.env("TERM", "dumb")
            .env("NO_COLOR", "1")
            .env("FORCE_COLOR", "0")
            .env("NPM_CONFIG_COLOR", "false")
            .env_remove("CI")
            .stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    let stdin = if want_pty { child.stdin.take() } else { None };
    Ok((child, stdin))
}

/// 递归收集指定根进程的全部子孙 PID 及独立进程组 PGID（排除自身 PID 所属组，供清理 PTY 子树使用）。
pub fn collect_descendant_tree(root_pid: u32) -> (Vec<u32>, BTreeSet<u32>) {
    let mut desc_pids = Vec::new();
    let mut desc_pgids = BTreeSet::new();
    #[cfg(unix)]
    {
        let self_pid = std::process::id();
        let Ok(out) = Command::new("/bin/ps")
            .args(["-eo", "pid=,ppid=,pgid="])
            .env("LC_ALL", "C")
            .output()
        else {
            return (desc_pids, desc_pgids);
        };
        if !out.status.success() {
            return (desc_pids, desc_pgids);
        }
        let mut children_map: BTreeMap<u32, Vec<(u32, u32)>> = BTreeMap::new();
        let mut self_pgid = 0u32;
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut it = line.split_whitespace();
            let (Some(p), Some(pp), Some(pg)) = (it.next(), it.next(), it.next()) else {
                continue;
            };
            let (Ok(pid), Ok(ppid), Ok(pgid)) =
                (p.parse::<u32>(), pp.parse::<u32>(), pg.parse::<u32>())
            else {
                continue;
            };
            if pid == self_pid {
                self_pgid = pgid;
            }
            children_map.entry(ppid).or_default().push((pid, pgid));
        }
        let mut queue = vec![root_pid];
        let mut visited = BTreeSet::new();
        visited.insert(root_pid);
        while let Some(cur) = queue.pop() {
            if let Some(kids) = children_map.get(&cur) {
                for &(kid, pgid) in kids {
                    if kid != self_pid && visited.insert(kid) {
                        desc_pids.push(kid);
                        if pgid > 1 && pgid != self_pgid {
                            desc_pgids.insert(pgid);
                        }
                        queue.push(kid);
                    }
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = root_pid;
    (desc_pids, desc_pgids)
}

/// 在取消或超时时按 `Ctrl-C -> SIGTERM(进程树及独立PGID) -> SIGKILL(进程树及独立PGID)` 优雅回收子孙进程。
fn terminate_process_group(
    child: &mut std::process::Child,
    mut child_stdin: Option<std::process::ChildStdin>,
) {
    use std::io::Write;
    let root_pid = child.id();
    let (desc_pids, desc_pgids) = collect_descendant_tree(root_pid);
    if let Some(mut stdin) = child_stdin.take() {
        let _ = stdin.write_all(b"\x03");
        let _ = stdin.flush();
        drop(stdin);
        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    #[cfg(unix)]
    {
        let root_pgid = format!("-{root_pid}");
        let _ = Command::new("/bin/kill")
            .args(["-TERM", "--", &root_pgid])
            .status();
        for pgid in &desc_pgids {
            let _ = Command::new("/bin/kill")
                .args(["-TERM", "--", &format!("-{pgid}")])
                .status();
        }
        for pid in &desc_pids {
            let _ = Command::new("/bin/kill")
                .args(["-TERM", "--", &pid.to_string()])
                .status();
        }
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &root_pgid])
            .status();
        for pgid in &desc_pgids {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{pgid}")])
                .status();
        }
        for pid in &desc_pids {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &pid.to_string()])
                .status();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// 在指定工作目录内受控执行单条非交互命令，继承登录 Shell / `mise` 工具链并支持超时与取消。
pub fn run_repo_command_blocking(
    cwd: &Path,
    args: &[String],
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
) -> io::Result<RepoCommandOutput> {
    run_repo_command_streaming(cwd, args, toolchain_cfg, timeout, cancel, None)
}

/// 在指定工作目录内受控执行单条非交互命令，并将 stdout/stderr 逐行实时推送至 `live`。
pub fn run_repo_command_streaming(
    cwd: &Path,
    args: &[String],
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
) -> io::Result<RepoCommandOutput> {
    run_repo_command_with_stdin(cwd, args, toolchain_cfg, timeout, cancel, live, None)
}

/// 在指定工作目录内受控执行命令，同时支持实时日志流与交互式标准输入。
#[allow(clippy::too_many_arguments)]
pub fn run_repo_command_with_stdin(
    cwd: &Path,
    args: &[String],
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
    live_stdin: Option<&Arc<LiveStdinHandle>>,
) -> io::Result<RepoCommandOutput> {
    if !valid_command(args) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "命令未通过可执行程序白名单校验",
        ));
    }
    if !cwd.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("工作目录不存在 · {}", cwd.display()),
        ));
    }
    let Some((prog, rest)) = args.split_first() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "命令为空"));
    };
    let (effective_path, env_map) =
        toolchain::build_effective_toolchain_env_for_dir(toolchain_cfg, &[], Some(cwd));
    let resolved_prog = toolchain::resolve_executable_in_path(prog, &effective_path);
    if let Some(sink) = live
        && matches!(prog.as_str(), "mvn" | "java" | "javac" | "gradle")
        && let Some(jh) = env_map.get("JAVA_HOME")
    {
        sink.push(format!("# JAVA_HOME={jh}"));
    }

    let started = Instant::now();
    let (child, child_stdin) =
        spawn_streaming_command(&resolved_prog, rest, cwd, &env_map, live.is_some())?;
    collect_streaming_child(
        child,
        child_stdin,
        cwd,
        started,
        timeout,
        cancel,
        live,
        live_stdin,
    )
}

/// 在指定工作目录内通过用户 Shell 流式执行单仓终端命令，继承目录级工具链环境。
pub fn run_shell_command_streaming(
    cwd: &Path,
    script: &str,
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
) -> io::Result<RepoCommandOutput> {
    run_shell_command_with_stdin(cwd, script, toolchain_cfg, cancel, live, None)
}

/// 在指定工作目录内通过用户 Shell 执行终端命令，同时支持实时日志流与交互式标准输入。
pub fn run_shell_command_with_stdin(
    cwd: &Path,
    script: &str,
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
    live_stdin: Option<&Arc<LiveStdinHandle>>,
) -> io::Result<RepoCommandOutput> {
    if !cwd.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("工作目录不存在 · {}", cwd.display()),
        ));
    }
    let trimmed = script.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "命令为空"));
    }
    let (_, env_map) =
        toolchain::build_effective_toolchain_env_for_dir(toolchain_cfg, &[], Some(cwd));
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty() && Path::new(s).is_file())
        .or_else(|| {
            ["/bin/zsh", "/bin/bash", "/bin/sh"]
                .into_iter()
                .find(|p| Path::new(p).is_file())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "/bin/sh".into());
    let started = Instant::now();
    let shell_args = ["-c".to_owned(), trimmed.to_owned()];
    let (child, child_stdin) =
        spawn_streaming_command(&shell, &shell_args, cwd, &env_map, live.is_some())?;
    collect_streaming_child(
        child,
        child_stdin,
        cwd,
        started,
        None,
        cancel,
        live,
        live_stdin,
    )
}

/// 共用子进程流式采集、取消与超时回收逻辑。
#[allow(clippy::too_many_arguments)]
fn collect_streaming_child(
    mut child: std::process::Child,
    mut child_stdin: Option<std::process::ChildStdin>,
    cwd: &Path,
    started: Instant,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
    live_stdin: Option<&Arc<LiveStdinHandle>>,
) -> io::Result<RepoCommandOutput> {
    if let Some(handle) = live_stdin
        && let Some(stdin) = child_stdin.take()
    {
        handle.attach(stdin);
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let live_out = live.cloned();
    let t_out = std::thread::spawn(move || match stdout {
        Some(s) => drain_stream_to_live(s, 800, live_out),
        None => (Vec::new(), false),
    });
    let live_err = live.cloned();
    let t_err = std::thread::spawn(move || match stderr {
        Some(s) => drain_stream_to_live(s, 400, live_err),
        None => (Vec::new(), false),
    });
    let mut cancelled = false;
    let mut timed_out = false;
    let status = loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            cancelled = true;
            let stdin = child_stdin
                .take()
                .or_else(|| live_stdin.and_then(|h| h.take()));
            terminate_process_group(&mut child, stdin);
            break child.try_wait().and_then(|opt| match opt {
                Some(st) => Ok(st),
                None => child.wait(),
            });
        }
        if timeout.is_some_and(|limit| started.elapsed() >= limit) {
            timed_out = true;
            let stdin = child_stdin
                .take()
                .or_else(|| live_stdin.and_then(|h| h.take()));
            terminate_process_group(&mut child, stdin);
            break child.try_wait().and_then(|opt| match opt {
                Some(st) => Ok(st),
                None => child.wait(),
            });
        }
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => break Err(e),
        }
    };
    drop(child_stdin);
    drop(live_stdin.and_then(|h| h.take()));
    let (mut lines, out_clipped) = t_out.join().unwrap_or_default();
    let (err_lines, err_clipped) = t_err.join().unwrap_or_default();
    let mut truncated = out_clipped || err_clipped;
    if !err_lines.is_empty() {
        if !lines.is_empty() {
            lines.push("--- stderr ---".into());
        }
        lines.extend(err_lines);
    }
    if lines.len() > 800 {
        let drop_n = lines.len() - 800;
        lines.drain(..drop_n);
        truncated = true;
    }
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let exit_code = status.ok().and_then(|s| s.code());
    let diagnostics = parse_diagnostic_locations(cwd, &lines, 8);
    Ok(RepoCommandOutput {
        lines,
        exit_code,
        elapsed_ms,
        cancelled,
        timed_out,
        truncated,
        diagnostics,
    })
}

/// 从命令输出行中提取最多 `limit` 个位于 `cwd` 内且真实存在的 `路径:行号` 定位。
pub fn parse_diagnostic_locations(
    cwd: &Path,
    lines: &[String],
    limit: usize,
) -> Vec<(String, PathBuf, usize)> {
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    for line in lines {
        if found.len() >= limit {
            break;
        }
        for token in line.split_whitespace() {
            if found.len() >= limit {
                break;
            }
            let cleaned = token
                .trim_start_matches(['(', '[', '"', '\''])
                .trim_end_matches([')', ']', ',', ';', '"', '\'']);
            let mut parts = cleaned.split(':');
            let Some(path_part) = parts.next() else {
                continue;
            };
            let Some(line_part) = parts.next() else {
                continue;
            };
            if path_part.is_empty()
                || path_part.starts_with("http")
                || !path_part.contains('.')
                || !line_part.bytes().all(|b| b.is_ascii_digit())
            {
                continue;
            }
            let Ok(line_no) = line_part.parse::<usize>() else {
                continue;
            };
            if line_no == 0 {
                continue;
            }
            let candidate = Path::new(path_part);
            let abs = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                cwd.join(candidate)
            };
            if let Ok(canon) = abs.canonicalize()
                && canon.is_file()
                && canon.starts_with(cwd)
                && seen.insert((canon.clone(), line_no))
            {
                let rel = canon
                    .strip_prefix(cwd)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| path_part.to_owned());
                found.push((rel, canon, line_no));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证 `LiveLogBuffer` 有界滚动、版本递增与快照读取。
    #[test]
    fn live_log_buffer_is_bounded_and_tracks_revision() {
        let buf = LiveLogBuffer::new(16);
        assert_eq!(buf.revision(), 0);
        for i in 0..20 {
            buf.push(format!("line-{i}"));
        }
        assert_eq!(buf.revision(), 20);
        let (lines, clipped) = buf.snapshot();
        assert!(clipped);
        assert_eq!(lines.len(), 16);
        assert_eq!(lines.first().map(String::as_str), Some("line-4"));
        assert_eq!(lines.last().map(String::as_str), Some("line-19"));
    }

    /// 验证 `run_shell_command_streaming` 能在进程运行过程中实时写入日志缓冲并返回退出码。
    #[test]
    fn shell_streaming_pushes_lines_and_returns_output() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let live = LiveLogBuffer::new(32);
        let cfg = toolchain::CicdToolchainConfig {
            inherit_login_shell_env: false,
            use_mise: false,
            extra_path_dirs: vec![],
            env_overrides: BTreeMap::new(),
        };
        let out = run_shell_command_streaming(
            tmp.path(),
            "echo alpha && echo beta >&2",
            &cfg,
            None,
            Some(&live),
        )?;
        assert_eq!(out.exit_code, Some(0));
        let (streamed, _) = live.snapshot();
        assert!(streamed.iter().any(|l| l == "alpha"));
        assert!(streamed.iter().any(|l| l == "beta"));
        Ok(())
    }

    /// 验证 `strip_ansi_and_control` 移除 CSI/OSC 与控制符，并保留中文 UTF-8 与制表符。
    #[test]
    fn strip_ansi_preserves_utf8_and_removes_sequences() {
        let raw = "\x1b[32m✓\x1b[0m\t服务已就绪\x1b]0;title\x07\x08\x00 http://localhost:5173";
        assert_eq!(
            strip_ansi_and_control(raw),
            "✓\t服务已就绪 http://localhost:5173"
        );
    }

    /// 验证原始字节流切分能处理 `\r` 进度行、非法 UTF-8 字节与非零退出码。
    #[test]
    fn shell_streaming_handles_cr_invalid_utf8_and_exit_code() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let live = LiveLogBuffer::new(64);
        let cfg = toolchain::CicdToolchainConfig {
            inherit_login_shell_env: false,
            use_mise: false,
            extra_path_dirs: vec![],
            env_overrides: BTreeMap::new(),
        };
        let out = run_shell_command_streaming(
            tmp.path(),
            "printf 'step1\\rstep2\\nraw\\377end\\n'; exit 7",
            &cfg,
            None,
            Some(&live),
        )?;
        assert_eq!(out.exit_code, Some(7));
        let (streamed, _) = live.snapshot();
        assert!(streamed.iter().any(|l| l.contains("step1")));
        assert!(streamed.iter().any(|l| l.contains("step2")));
        assert!(
            streamed
                .iter()
                .any(|l| l.contains("raw") && l.contains("end"))
        );
        Ok(())
    }

    /// 验证取消令牌能够通过 `Ctrl-C` / 进程组信号及时终止运行中的子进程。
    #[test]
    fn shell_streaming_cancels_cleanly() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let live = LiveLogBuffer::new(32);
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let cfg = toolchain::CicdToolchainConfig {
            inherit_login_shell_env: false,
            use_mise: false,
            extra_path_dirs: vec![],
            env_overrides: BTreeMap::new(),
        };
        let timer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            cancel_bg.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let out = run_shell_command_streaming(
            tmp.path(),
            "echo started-ok; sleep 30",
            &cfg,
            Some(&cancel),
            Some(&live),
        )?;
        let _ = timer.join();
        assert!(out.cancelled);
        assert!(started.elapsed() < Duration::from_secs(5));
        let (streamed, _) = live.snapshot();
        assert!(streamed.iter().any(|l| l.contains("started-ok")));
        Ok(())
    }

    /// 验证 `LiveStdinHandle` 能向运行中的交互式命令写入输入并收到回显结果。
    #[test]
    fn shell_streaming_accepts_live_stdin() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let live = LiveLogBuffer::new(32);
        let stdin = LiveStdinHandle::new();
        let stdin_writer = stdin.clone();
        let cfg = toolchain::CicdToolchainConfig {
            inherit_login_shell_env: false,
            use_mise: false,
            extra_path_dirs: vec![],
            env_overrides: BTreeMap::new(),
        };
        let feeder = std::thread::spawn(move || {
            for _ in 0..40 {
                if stdin_writer.is_open() {
                    let _ = stdin_writer.write_bytes(b"hello-pty\r");
                    return;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        });
        let out = run_shell_command_with_stdin(
            tmp.path(),
            "IFS= read -r line && printf 'got:%s\\n' \"$line\"",
            &cfg,
            None,
            Some(&live),
            Some(&stdin),
        )?;
        let _ = feeder.join();
        assert_eq!(out.exit_code, Some(0));
        let (streamed, _) = live.snapshot();
        assert!(streamed.iter().any(|l| l.contains("got:hello-pty")));
        Ok(())
    }

    /// 验证自定义命令顺序按已知键稳定置前，未收录的新增命令保持原顺序追加在后，空顺序不改动列表。
    #[test]
    fn apply_repo_command_order_sorts_known_and_appends_new() {
        let mk = |key: &str| RepoCommand {
            key: key.to_owned(),
            name: key.split_once('.').map_or(key, |(_, n)| n).to_owned(),
            kind_key: "check".into(),
            args: vec!["echo".into(), key.to_owned()],
            source: "测试".into(),
            origin: CommandOrigin::Auto,
            disabled: false,
            repo_override: false,
            ws_override: false,
        };
        let mut cmds = vec![
            mk("job.build"),
            mk("service.dev"),
            mk("job.lint"),
            mk("job.test"),
            mk("job.extra"),
        ];
        apply_repo_command_order(&mut cmds, &[]);
        let keys: Vec<&str> = cmds.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(
            keys,
            vec!["job.build", "service.dev", "job.lint", "job.test", "job.extra"]
        );

        let order = vec![
            "job.test".to_owned(),
            "job.missing".to_owned(),
            "service.dev".to_owned(),
        ];
        apply_repo_command_order(&mut cmds, &order);
        let keys: Vec<&str> = cmds.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(
            keys,
            vec!["job.test", "service.dev", "job.build", "job.lint", "job.extra"]
        );
    }

    /// 验证来源标记识别单仓/工作区作用域并将 AI 新增命令默认排在非 AI 命令之后。
    #[test]
    fn apply_command_origins_classifies_and_defers_ai_commands() {
        let mk = |key: &str, repo_override: bool, ws_override: bool, origin: CommandOrigin| {
            RepoCommand {
                key: key.to_owned(),
                name: key.split_once('.').map_or(key, |(_, n)| n).to_owned(),
                kind_key: "check".into(),
                args: vec!["echo".into(), key.to_owned()],
                source: origin.label().into(),
                origin,
                disabled: false,
                repo_override,
                ws_override,
            }
        };
        let mut cmds = vec![
            mk("job.ai-check", true, false, CommandOrigin::Repo),
            mk("job.manual-build", true, false, CommandOrigin::Repo),
            mk("job.ws-lint", false, true, CommandOrigin::Workspace),
            mk("job.auto-test", false, false, CommandOrigin::Auto),
        ];
        let mut origins = CommandOrigins::new();
        origins.insert(
            "frontend".into(),
            BTreeMap::from([
                ("job.ai-check".into(), CommandOrigin::Ai),
                ("job.manual-build".into(), CommandOrigin::Manual),
            ]),
        );
        origins.insert(
            "".into(),
            BTreeMap::from([("job.ws-lint".into(), CommandOrigin::Manual)]),
        );
        apply_command_origins(&mut cmds, "frontend", &origins);

        let keys: Vec<&str> = cmds.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(
            keys,
            vec!["job.manual-build", "job.ws-lint", "job.auto-test", "job.ai-check"]
        );
        assert_eq!(cmds[0].origin, CommandOrigin::Manual);
        assert_eq!(cmds[0].source, "手动维护（单仓）");
        assert_eq!(cmds[1].origin, CommandOrigin::Manual);
        assert_eq!(cmds[1].source, "手动维护（工作区）");
        assert_eq!(cmds[2].origin, CommandOrigin::Auto);
        assert_eq!(cmds[3].origin, CommandOrigin::Ai);
        assert_eq!(cmds[3].source, "AI 新增（单仓）");
    }

    /// 验证工作区级命令按目标仓技术栈自动过滤，后端 Maven 仓不混入前端 pnpm 命令。
    #[test]
    fn workspace_commands_filter_by_repo_stack() {
        let maven_markers = vec!["pom.xml".to_owned()];
        let node_markers = vec!["package.json".to_owned()];
        assert!(!command_matches_repo_stack(
            &["pnpm".into(), "install".into()],
            &maven_markers
        ));
        assert!(!command_matches_repo_stack(
            &["rtk".into(), "proxy".into(), "pnpm".into(), "dev".into()],
            &maven_markers
        ));
        assert!(command_matches_repo_stack(
            &["mvn".into(), "test".into()],
            &maven_markers
        ));
        assert!(command_matches_repo_stack(
            &["pnpm".into(), "install".into()],
            &node_markers
        ));
        assert!(!command_matches_repo_stack(
            &["mvn".into(), "compile".into()],
            &node_markers
        ));
        assert!(command_matches_repo_stack(
            &["echo".into(), "hello".into()],
            &maven_markers
        ));
    }
}
