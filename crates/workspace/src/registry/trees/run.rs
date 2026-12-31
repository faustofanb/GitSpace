//! 已批准的初始化与安装。只接受结构化参数，无继承凭据、交互输入或拼接命令。

use super::*;
use std::{
    env,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// 按调用方传入的运维偏好检查系统内存压力（不直读宿主用户配置，确保测试与隔离工作区纯净）。
pub(crate) fn resources_with_prefs(prefs: &crate::OpsPrefs) -> io::Result<()> {
    if !prefs.vm_pressure_guard {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        let status = Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.memorystatus_vm_pressure_level"])
            .output()?;
        if !status.status.success() || status.stdout != b"1\n" {
            return Err(io::Error::other("内存压力升高或资源不可核实，已暂停本步骤"));
        }
    }
    Ok(())
}

/// 按显式传入的运维偏好构造受控初始化命令（应用 Node/JVM 堆上限与内存压力检查，默认严格模式）。
pub(crate) fn command_with_prefs(
    cwd: &Path,
    workspace: &Path,
    args: &[String],
    prefs: &crate::OpsPrefs,
) -> io::Result<Command> {
    command_with_policy(
        cwd,
        workspace,
        args,
        prefs,
        gitspace_domain::jobs::CommandPolicy::Strict,
        &[],
    )
}

/// 按显式运维偏好、已激活命令策略及白名单构造受控命令。
pub(crate) fn command_with_policy(
    cwd: &Path,
    workspace: &Path,
    args: &[String],
    prefs: &crate::OpsPrefs,
    policy: gitspace_domain::jobs::CommandPolicy,
    extra_allowed: &[String],
) -> io::Result<Command> {
    let (name, rest) = args
        .split_first()
        .ok_or_else(|| io::Error::other("缺少初始化程序"))?;
    gitspace_domain::jobs::validate_command_with_policy(args, policy, extra_allowed)
        .map_err(io::Error::other)?;
    let original = env::var_os("PATH").ok_or_else(|| io::Error::other("未配置程序搜索路径"))?;
    let dirs = env::split_paths(&original)
        .filter(|dir| dir.is_absolute())
        .filter_map(|p| p.canonicalize().ok())
        .filter(|p| !p.starts_with(workspace))
        .collect::<Vec<_>>();
    let binary = dirs
        .iter()
        .map(|dir| dir.join(name))
        .find(|p| p.is_file() && p.canonicalize().is_ok_and(|f| !f.starts_with(workspace)))
        .ok_or_else(|| io::Error::other("未找到仓外工具，请核对安装路径"))?;
    resources_with_prefs(prefs)?;
    let mut cmd = Command::new(binary);
    cmd.args(rest)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", env::join_paths(&dirs).map_err(io::Error::other)?)
        .env("CI", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env(
            "NODE_OPTIONS",
            format!("--max-old-space-size={}", prefs.node_heap_mb),
        )
        .env("JAVA_TOOL_OPTIONS", format!("-Xmx{}m", prefs.jvm_heap_mb))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    Ok(cmd)
}

use gitspace_application::jobs::Location;
use gitspace_domain::jobs::State;
use std::{
    io::Read,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

/// 原始字节只驻留内存，持久化仅允许结构化诊断。
pub(crate) struct Output {
    /// 命令级别结果。
    pub state: State,
    /// 仓内可核对的位置。
    pub locations: Vec<Location>,
    /// 当前窗口可读的截断日志。
    pub lines: Vec<String>,
}

/// 即使已截断也要继续排空管道，避免子进程阻塞。子孙进程滞留时不能无限等待。
pub(crate) fn drain(mut stream: impl Read + Send + 'static) -> Arc<Mutex<Vec<u8>>> {
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let result = bytes.clone();
    std::thread::spawn(move || {
        let mut chunk = [0; 8192];
        while let Ok(count) = stream.read(&mut chunk) {
            if count == 0 {
                break;
            }
            if let Ok(mut buf) = bytes.lock() {
                let excess = (buf.len() + count).saturating_sub(65536);
                buf.drain(..excess);
                buf.extend_from_slice(&chunk[..count]);
            }
        }
    });
    result
}

/// 过滤终端控制符和可能含认证信息的行。程序输出不是凭据来源。
pub(crate) fn safe_line(s: &str) -> Option<String> {
    let line = s.trim();
    let lower = line.to_ascii_lowercase();
    if line.is_empty()
        || line.len() > 512
        || line.chars().any(char::is_control)
        || [
            "key",
            "auth",
            "passwd",
            "password",
            "secret",
            "cookie",
            "token",
            "bearer",
            "credential",
            "http:",
            "https:",
            "@",
            "ghp_",
            "github_pat_",
            "private",
            "session",
            "access_",
            "ssh-",
        ]
        .iter()
        .any(|p| lower.contains(p))
        || line.split_whitespace().any(|v| {
            v.len() > 40
                && v.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-+/=".contains(&c))
        })
    {
        return None;
    }
    Some(line.into())
}

/// 只终止本次创建且尚未回收的进程组，不使用端口猜测归属。
pub(crate) fn terminate(child: &mut std::process::Child) {
    if matches!(child.try_wait(), Ok(None)) {
        #[cfg(unix)]
        let _ = Command::new("/bin/kill")
            .args(["-TERM", "--", &format!("-{}", child.id())])
            .status();
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// 按调用方传入的运维偏好执行受控任务（循环外预计算超时上限，不重复读盘）。
pub(crate) fn execute_with_prefs(
    cwd: &Path,
    workspace: &Path,
    args: &[String],
    cancel: &AtomicBool,
    prefs: &crate::OpsPrefs,
) -> io::Result<Output> {
    execute_with_policy(
        cwd,
        workspace,
        args,
        cancel,
        prefs,
        gitspace_domain::jobs::CommandPolicy::Strict,
        &[],
    )
}

/// 按显式运维偏好、已激活命令策略及额外白名单执行受控任务。
pub(crate) fn execute_with_policy(
    cwd: &Path,
    workspace: &Path,
    args: &[String],
    cancel: &AtomicBool,
    prefs: &crate::OpsPrefs,
    policy: gitspace_domain::jobs::CommandPolicy,
    extra_allowed: &[String],
) -> io::Result<Output> {
    let mut cmd = command_with_policy(cwd, workspace, args, prefs, policy, extra_allowed)?;
    let timeout_limit = Duration::from_secs(prefs.default_timeout_secs.clamp(30, 3600));
    let start = Instant::now();
    if cancel.load(Ordering::Acquire) {
        return Err(io::Error::other("用户已中止"));
    }
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let streams = [
        child.stdout.take().map(drain),
        child.stderr.take().map(drain),
    ];
    let state = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                break if status.success() {
                    State::Passed
                } else {
                    State::Failed(status.to_string())
                };
            }
            Err(e) => {
                terminate(&mut child);
                break State::Unknown(e.to_string());
            }
            _ => {}
        }
        let stop = if cancel.load(Ordering::Acquire) {
            Some(State::Cancelled)
        } else if start.elapsed() > timeout_limit {
            Some(State::Unknown("执行超时，请核对现场".into()))
        } else {
            resources_with_prefs(prefs)
                .err()
                .map(|e| State::Unknown(e.to_string()))
        };
        if let Some(s) = stop {
            terminate(&mut child);
            break s;
        }
        std::thread::sleep(Duration::from_millis(350));
    };
    for _ in 0..10 {
        if streams.iter().flatten().all(|s| Arc::strong_count(s) == 1) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut lines = vec![];
    for stream in streams.into_iter().flatten() {
        if let Ok(buf) = stream.lock() {
            lines.extend(String::from_utf8_lossy(&buf).lines().filter_map(safe_line))
        }
    }
    let line_cap = prefs.max_log_lines.clamp(200, 5000);
    lines.drain(..lines.len().saturating_sub(line_cap));
    let locations = lines
        .iter()
        .filter_map(|s| Location::parse(s))
        .take(24)
        .collect();
    Ok(Output {
        state,
        locations,
        lines,
    })
}
