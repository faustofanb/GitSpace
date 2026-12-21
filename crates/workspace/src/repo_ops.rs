//! 仓库联动运维命令共享逻辑。
//! 提供命令自动装配、规范化校验、`policy.json` 草稿写入、诊断定位解析，
//! 以及继承登录 Shell / `mise` 工具链的受控非交互命令执行，供桌面端与 MCP 复用。

use crate::{LocalRegistry, cicd::toolchain};
use gitspace_domain::{
    WorkspaceKey, discovery::Override, jobs::command as valid_command, policy::Policy,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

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
    /// 来源说明（如 `自动装配 · pom.xml`、`工作区配置`、`单仓覆写`）。
    pub source: String,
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
                        disabled: true,
                        repo_override: false,
                        ws_override: false,
                    });
                    entry.disabled = true;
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
                        disabled: false,
                        repo_override: is_repo,
                        ws_override: !is_repo || map.get(k).is_some_and(|old| old.ws_override),
                    };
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
    cap: usize,
    clipped: AtomicBool,
    revision: AtomicUsize,
}

impl LiveLogBuffer {
    /// 创建指定最大行数的日志缓冲区。
    pub fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            lines: Mutex::new(Vec::new()),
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

    /// 读取当前更新版本号（无锁）。
    pub fn revision(&self) -> usize {
        self.revision.load(Ordering::Acquire)
    }

    /// 取得当前日志快照及是否发生过截断。
    pub fn snapshot(&self) -> (Vec<String>, bool) {
        let lines = self.lines.lock().map(|g| g.clone()).unwrap_or_default();
        (lines, self.clipped.load(Ordering::Acquire))
    }
}

/// 将单行输出按 `\r` 规范切分后写入本地缓冲与可选实时缓冲。
fn record_stream_line(
    raw: String,
    buf: &mut Vec<String>,
    cap: usize,
    clipped: &mut bool,
    live: Option<&Arc<LiveLogBuffer>>,
) {
    let cleaned = raw.trim_end_matches('\r');
    let line = cleaned
        .rsplit('\r')
        .find(|s| !s.is_empty())
        .unwrap_or(cleaned)
        .to_owned();
    if let Some(sink) = live {
        sink.push(line.clone());
    }
    buf.push(line);
    if buf.len() > cap {
        buf.remove(0);
        *clipped = true;
    }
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
    let child = Command::new(&resolved_prog)
        .args(rest)
        .current_dir(cwd)
        .envs(env_map)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    collect_streaming_child(child, cwd, started, timeout, cancel, live)
}

/// 在指定工作目录内通过用户 Shell 流式执行单仓终端命令，继承目录级工具链环境。
pub fn run_shell_command_streaming(
    cwd: &Path,
    script: &str,
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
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
    let child = Command::new(&shell)
        .args(["-c", trimmed])
        .current_dir(cwd)
        .envs(env_map)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    collect_streaming_child(child, cwd, started, None, cancel, live)
}

/// 共用子进程流式采集、取消与超时回收逻辑。
fn collect_streaming_child(
    mut child: std::process::Child,
    cwd: &Path,
    started: Instant,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
) -> io::Result<RepoCommandOutput> {
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let live_out = live.cloned();
    let t_out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut clipped = false;
        if let Some(s) = stdout {
            for line in BufReader::new(s).lines().map_while(Result::ok) {
                record_stream_line(line, &mut buf, 800, &mut clipped, live_out.as_ref());
            }
        }
        (buf, clipped)
    });
    let live_err = live.cloned();
    let t_err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut clipped = false;
        if let Some(s) = stderr {
            for line in BufReader::new(s).lines().map_while(Result::ok) {
                record_stream_line(line, &mut buf, 400, &mut clipped, live_err.as_ref());
            }
        }
        (buf, clipped)
    });
    let mut cancelled = false;
    let mut timed_out = false;
    let status = loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            cancelled = true;
            let _ = child.kill();
            break child.wait();
        }
        if timeout.is_some_and(|limit| started.elapsed() >= limit) {
            timed_out = true;
            let _ = child.kill();
            break child.wait();
        }
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => break Err(e),
        }
    };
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
}
