//! CI/CD 进程组托管、流式执行、取消守卫、临时工作树保护与失败摘要提取。

use super::{
    CicdResources, CicdTargetConfig, CicdToolchainConfig, RUN_SEQ, ReleaseCheckoutStrategy,
    SecretScrubber, build_effective_toolchain_env_for_dir, resolve_executable_in_path,
};
use gitspace_git::cicd::{ReleaseCheckoutMode, delete_local_branch, detach_head};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// RAII 并发锁守卫（基于目录原子创建）。
pub(crate) struct DirLockGuard {
    pub(super) path: PathBuf,
}

impl DirLockGuard {
    pub(super) fn acquire(path: PathBuf) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir(&path)
            .map_err(|_| io::Error::other("已有本地 CI/CD 任务在运行，请等待结束或中止后再试"))?;
        Ok(Self { path })
    }
}

impl Drop for DirLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.path);
    }
}

/// 只识别包管理器的显式安装子命令，避免将一般脚本当作安装器。
pub(super) fn is_install(argv: &[String]) -> bool {
    argv.first()
        .and_then(|s| Path::new(s).file_stem())
        .and_then(|s| s.to_str())
        .is_some_and(|p| matches!(p, "pnpm" | "npm" | "yarn"))
        && argv
            .get(1)
            .is_some_and(|a| matches!(a.as_str(), "install" | "ci" | "i"))
}

/// RAII 临时游离工作树清理守卫。
pub(crate) struct TempWorktreeGuard {
    pub(super) repo_root: PathBuf,
    pub(super) dir: PathBuf,
}

impl Drop for TempWorktreeGuard {
    fn drop(&mut self) {
        let _ = gitspace_git::remove_detached_worktree(&self.repo_root, &self.dir);
    }
}

/// 格式化单调且唯一的运行 ID 与可读 UTC 时间标签。
pub(crate) fn now_stamp() -> (String, String) {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let run_id = format!("run-{secs}-{millis:03}-{seq}");
    let day_secs = secs % 86400;
    let h = day_secs / 3600;
    let m = (day_secs % 3600) / 60;
    let s = day_secs % 60;
    let label = format!("{h:02}:{m:02}:{s:02} UTC");
    (run_id, label)
}

/// 校验外部配置文件 Unix 权限为 `0600`。
pub(crate) fn check_config_0600(path: &str) -> io::Result<()> {
    let p = Path::new(path);
    if !p.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("外部配置文件不存在 · {path}"),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(p)?.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(io::Error::other(format!(
                "外部配置文件权限须为 0600（当前 {:o}）· {path}",
                mode
            )));
        }
    }
    Ok(())
}

/// 替换结构化参数模板占位符（跳过因 `dry_run_flag` 为空产生的空项）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn expand_deploy_args(
    template: &[String],
    env_id: &str,
    target_key: &str,
    artifact: &str,
    extra: &str,
    worktree: &str,
    branch: &str,
    commit: &str,
    dry_run: bool,
) -> Vec<String> {
    let flag = if dry_run { "--dry-run" } else { "" };
    let mut out = Vec::new();
    for item in template {
        let replaced = item
            .replace("{env}", env_id)
            .replace("{target}", target_key)
            .replace("{artifact}", artifact)
            .replace("{extra_artifact}", extra)
            .replace("{worktree}", worktree)
            .replace("{branch}", branch)
            .replace("{commit}", commit)
            .replace("{dry_run_flag}", flag);
        if item == "{dry_run_flag}" && replaced.is_empty() {
            continue;
        }
        out.push(replaced);
    }
    out
}

/// 从失败命令的退出状态与末尾输出中提取高信噪比、脱敏、可操作的中文诊断摘要。
pub(crate) fn summarize_command_failure(
    prog: &str,
    status: std::process::ExitStatus,
    stderr_tail: &[String],
    combined_tail: &[String],
) -> String {
    let mut exit_label = match status.code() {
        Some(c) => format!("退出码 {c}"),
        None => "异常终止".to_owned(),
    };
    let mut signal_hint = String::new();
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            exit_label = match sig {
                9 => "被信号 SIGKILL (9) 终止".to_owned(),
                15 => "被信号 SIGTERM (15) 终止".to_owned(),
                _ => format!("被信号 {sig} 终止"),
            };
            if sig == 9 {
                signal_hint =
                    "（提示：进程被系统强制杀死，可能因内存不足 OOM，可降低并发数或调大堆上限）"
                        .to_owned();
            }
        }
    }

    let is_noise = |s: &str| -> bool {
        let t = s.trim();
        let low = t.to_ascii_lowercase();
        t.is_empty()
            || t == "undefined"
            || low.starts_with("exit status ")
            || low.starts_with("npm err! lifecycle")
            || low.starts_with("npm err! code elifecycle")
            || t.starts_with("---")
            || t.starts_with("===")
    };
    let is_high_signal = |s: &str| -> bool {
        let low = s.to_ascii_lowercase();
        s.contains("ERR_")
            || s.contains("[ERROR]")
            || low.contains("error:")
            || low.contains("error[")
            || low.contains("fatal:")
            || low.contains("exception")
            || low.contains("not found")
            || low.contains("no such file")
            || low.contains("permission denied")
            || low.contains("enoent")
            || low.contains("eacces")
            || low.contains("econnrefused")
            || low.contains("outofmemory")
            || low.contains("heap out of memory")
            || (low.contains("warn") && low.contains("missing"))
            || low.contains("failed to compile")
            || low.contains("build failure")
    };

    let clean_lines = |src: &[String]| -> Vec<String> {
        src.iter()
            .map(|raw| {
                gitspace_domain::strip_ansi_and_control(raw)
                    .trim_end()
                    .to_owned()
            })
            .filter(|line| !is_noise(line))
            .collect()
    };
    let clean_stderr = clean_lines(stderr_tail);
    let clean_combined = clean_lines(combined_tail);
    let all_text = if clean_stderr.is_empty() {
        clean_combined.join("\n")
    } else if clean_combined.is_empty() {
        clean_stderr.join("\n")
    } else {
        format!("{}\n{}", clean_combined.join("\n"), clean_stderr.join("\n"))
    };
    let all_lower = all_text.to_ascii_lowercase();
    let hint = if !signal_hint.is_empty() {
        signal_hint
    } else if all_lower.contains("node_modules missing")
        || (all_lower.contains("command \"") && all_lower.contains("\" not found"))
    {
        "（提示：当前构建目录缺少依赖，请先执行依赖安装或核对所选工作树目录）".to_owned()
    } else if all_lower.contains("can't find stylesheet to import")
        || all_lower.contains("cannot find module")
    {
        "（提示：Monorepo 工作区内部依赖可能尚未构建，请检查 build:deps 或在目标配置中填写前置构建命令）".to_owned()
    } else if all_lower.contains("no such file or directory") || status.code() == Some(127) {
        "（提示：命令或文件不存在，请检查「工具链 / mise」配置与命令参数）".to_owned()
    } else if all_lower.contains("heap out of memory") || all_lower.contains("outofmemoryerror") {
        "（提示：内存不足，请降低并发目标数或调大 Node/JVM 堆上限）".to_owned()
    } else if all_lower.contains("permission denied") || status.code() == Some(126) {
        "（提示：权限不足，请检查文件可执行权限或目录归属）".to_owned()
    } else {
        String::new()
    };

    let mut picked: Vec<String> = Vec::new();
    if let Some(first_hi) = clean_combined.iter().position(|l| is_high_signal(l)) {
        picked.extend(clean_combined[first_hi..].iter().cloned());
        let seen: std::collections::HashSet<&str> =
            clean_combined.iter().map(String::as_str).collect();
        for line in &clean_stderr {
            if !seen.contains(line.as_str()) {
                picked.push(line.clone());
            }
        }
    } else if !clean_stderr.is_empty() {
        picked.extend(clean_stderr);
    } else {
        picked.extend(clean_combined);
    }

    let detail = picked.join("\n");
    if detail.is_empty() {
        format!("「{prog}」执行失败（{exit_label}，无附加输出）{hint}")
    } else if detail.contains('\n') {
        format!("执行失败（{exit_label}）{hint}：\n{detail}")
    } else {
        format!("执行失败（{exit_label}）：{detail}{hint}")
    }
}

/// 在 Unix 上为子进程创建独立进程组，便于中止时一次性终止整棵子进程树。
pub(crate) fn configure_child_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

/// 强制终止子进程及其整个进程组，防止孙进程持续占用 stdout/stderr 管道导致等待卡顿。
pub(crate) fn terminate_child_process_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        if pid > 1 {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// 判断用户主动中止或原子失败快速中止标志是否已置位。
pub(crate) fn is_aborted(cancel: &AtomicBool, fail_abort: Option<&AtomicBool>) -> bool {
    cancel.load(Ordering::Acquire) || fail_abort.is_some_and(|f| f.load(Ordering::Acquire))
}

/// 构造组合取消标志视图（用于向 Git 原语传入单原子标志）。
pub(crate) struct CombinedCancelGuard {
    combined: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl CombinedCancelGuard {
    pub(super) fn spawn(cancel: Arc<AtomicBool>, fail_abort: Arc<AtomicBool>) -> Self {
        let combined = Arc::new(AtomicBool::new(is_aborted(&cancel, Some(&fail_abort))));
        let done = Arc::new(AtomicBool::new(false));
        let c_out = Arc::clone(&combined);
        let d_flag = Arc::clone(&done);
        let handle = std::thread::spawn(move || {
            while !d_flag.load(Ordering::Acquire) {
                if cancel.load(Ordering::Acquire) || fail_abort.load(Ordering::Acquire) {
                    c_out.store(true, Ordering::SeqCst);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        });
        Self {
            combined,
            done,
            handle: Some(handle),
        }
    }

    pub(super) fn flag(&self) -> &AtomicBool {
        &self.combined
    }
}

impl Drop for CombinedCancelGuard {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// 判定 `node_modules` 是否完整可用（避免中断/半截安装后永久跳过依赖安装）。
pub(crate) fn is_node_modules_ready(work_dir: &Path) -> bool {
    let nm = work_dir.join("node_modules");
    if !nm.is_dir() {
        return false;
    }
    let has_entry = fs::read_dir(&nm)
        .ok()
        .is_some_and(|mut it| it.next().is_some());
    if !has_entry {
        return false;
    }
    if work_dir.join("pnpm-lock.yaml").is_file() && !nm.join(".modules.yaml").is_file() {
        return false;
    }
    if work_dir.join("package-lock.json").is_file() && !nm.join(".package-lock.json").is_file() {
        return false;
    }
    true
}

/// 判断脚本内容是否包含复合 shell 运算符（复合命令不宜盲目追加子工具参数）。
pub(crate) fn is_compound_shell_script(script: &str) -> bool {
    script.contains("&&") || script.contains("||") || script.contains(';') || script.contains('|')
}

/// 探测 JS/pnpm Monorepo 构建前需要自动补齐的依赖安装或工作区预构建命令（100% 通用，零客户硬编码）。
pub(crate) fn resolve_js_preflight_commands(
    work_dir: &Path,
    build_cmd: &[String],
    pre_build_cmd: &[String],
    workers: usize,
) -> Vec<(String, Vec<String>)> {
    let mut steps = Vec::new();
    let Some(raw_prog) = build_cmd.first() else {
        return steps;
    };
    let prog_name = Path::new(raw_prog)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(raw_prog.as_str())
        .to_ascii_lowercase();
    let prog_base = prog_name
        .strip_suffix(".cmd")
        .or_else(|| prog_name.strip_suffix(".exe"))
        .unwrap_or(&prog_name);
    let is_js_pm = matches!(prog_base, "pnpm" | "npm" | "yarn");
    let is_yarn_pnp = work_dir.join(".pnp.cjs").is_file() || work_dir.join(".pnp.mjs").is_file();

    if is_install(build_cmd) {
        return if pre_build_cmd.is_empty() {
            Vec::new()
        } else {
            vec![("执行前置构建".into(), pre_build_cmd.to_vec())]
        };
    }

    // 1. 缺失或不完整 node_modules 时自动补齐依赖安装（跳过 Yarn PnP，保留显式包管理器路径）
    if is_js_pm
        && !is_install(pre_build_cmd)
        && !is_yarn_pnp
        && work_dir.join("package.json").is_file()
        && !is_node_modules_ready(work_dir)
    {
        let install_argv = if work_dir.join("pnpm-lock.yaml").is_file() {
            let bin = if prog_base == "pnpm" {
                raw_prog.clone()
            } else {
                "pnpm".into()
            };
            vec![
                bin,
                "install".into(),
                "--frozen-lockfile".into(),
                "--prefer-offline".into(),
            ]
        } else if work_dir.join("yarn.lock").is_file() {
            let bin = if prog_base == "yarn" {
                raw_prog.clone()
            } else {
                "yarn".into()
            };
            let flag = if work_dir.join(".yarnrc.yml").is_file() {
                "--immutable"
            } else {
                "--frozen-lockfile"
            };
            vec![bin, "install".into(), flag.into()]
        } else if work_dir.join("package-lock.json").is_file() {
            let bin = if prog_base == "npm" {
                raw_prog.clone()
            } else {
                "npm".into()
            };
            vec![bin, "ci".into()]
        } else {
            vec![raw_prog.clone(), "install".into()]
        };
        steps.push(("安装缺失依赖".into(), install_argv));
    }

    // 2. 显式前置构建命令优先；否则探测 pnpm 单包过滤构建是否需要预构建 build:deps
    if !pre_build_cmd.is_empty() {
        steps.push(("执行前置构建".into(), pre_build_cmd.to_vec()));
        // 显式安装只替代自动安装。其他既有前置脚本保持覆盖语义。
        if !is_install(pre_build_cmd) {
            return steps;
        }
    }

    if prog_base == "pnpm" && work_dir.join("pnpm-workspace.yaml").is_file() {
        let mut filters: Vec<&str> = Vec::new();
        let mut args_iter = build_cmd[1..].iter();
        let mut script_name: Option<&str> = None;
        let mut saw_run = false;
        while let Some(arg) = args_iter.next() {
            if arg == "-F" || arg == "--filter" {
                if let Some(val) = args_iter.next() {
                    filters.push(val.as_str());
                }
            } else if let Some(rest) = arg
                .strip_prefix("--filter=")
                .or_else(|| arg.strip_prefix("-F="))
            {
                filters.push(rest);
            } else if arg == "-C" || arg == "--dir" {
                let _ = args_iter.next();
            } else if arg == "run" {
                saw_run = true;
            } else if script_name.is_none() && (saw_run || !arg.starts_with('-')) {
                script_name = Some(arg.as_str());
            }
        }
        let targets_build_script = script_name
            .is_some_and(|s| s != "build:deps" && s.to_ascii_lowercase().contains("build"));
        let has_single_pkg_filter = !filters.is_empty()
            && filters.iter().all(|f| !f.trim().is_empty())
            && !filters.iter().any(|f| f.trim().ends_with("..."));
        if has_single_pkg_filter
            && targets_build_script
            && let Ok(raw_pkg) = fs::read_to_string(work_dir.join("package.json"))
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw_pkg)
            && let Some(deps_script) = val
                .get("scripts")
                .and_then(|s| s.get("build:deps"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let mut argv = vec![raw_prog.clone(), "run".into(), "build:deps".into()];
            if deps_script.contains("turbo")
                && !deps_script.contains("--concurrency")
                && !is_compound_shell_script(deps_script)
            {
                argv.push(format!("--concurrency={}", workers.clamp(1, 8)));
            }
            steps.push(("预构建工作区依赖".into(), argv));
        }
    }

    steps
}

/// 受控执行单个外部命令并实时逐行回传输出，支持独立日志文件、工具链环境注入、进程组隔离与协作式取消。
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_streaming_cmd(
    argv: &[String],
    cwd: &Path,
    resources: &CicdResources,
    target_cfg: Option<&CicdTargetConfig>,
    toolchain: &CicdToolchainConfig,
    extra_tool_bins: &[PathBuf],
    target_log: Option<&Path>,
    is_build: bool,
    scrubber: &SecretScrubber,
    cancel: &Arc<AtomicBool>,
    fail_abort: Option<&Arc<AtomicBool>>,
    log: &dyn Fn(String),
) -> io::Result<()> {
    run_streaming_cmd_with_env(
        argv,
        cwd,
        resources,
        target_cfg,
        toolchain,
        extra_tool_bins,
        None,
        target_log,
        is_build,
        scrubber,
        cancel,
        fail_abort,
        log,
    )
}

/// 受控执行外部命令并注入额外环境变量（如 `GITSPACE_OUTPUT` 与自定义 `step.env`）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_streaming_cmd_with_env(
    argv: &[String],
    cwd: &Path,
    resources: &CicdResources,
    target_cfg: Option<&CicdTargetConfig>,
    toolchain: &CicdToolchainConfig,
    extra_tool_bins: &[PathBuf],
    extra_env: Option<&std::collections::BTreeMap<String, String>>,
    target_log: Option<&Path>,
    is_build: bool,
    scrubber: &SecretScrubber,
    cancel: &Arc<AtomicBool>,
    fail_abort: Option<&Arc<AtomicBool>>,
    log: &dyn Fn(String),
) -> io::Result<()> {
    if is_aborted(cancel, fail_abort.map(Arc::as_ref)) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
    }
    let (raw_prog, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "命令为空"))?;
    let (effective_path, mut tool_env) =
        build_effective_toolchain_env_for_dir(toolchain, extra_tool_bins, Some(cwd));

    let mut target_file: Option<File> =
        target_log.and_then(|p| OpenOptions::new().create(true).append(true).open(p).ok());

    let prog = if raw_prog.contains('/') {
        let p = Path::new(raw_prog);
        let candidate = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        if !candidate.is_file() {
            let msg = scrubber.scrub(&format!(
                "未找到可执行命令或脚本「{raw_prog}」（已按工作目录解析：{}）",
                candidate.display()
            ));
            if let Some(ref mut f) = target_file {
                let _ = writeln!(f, "[GitSpace] 工作目录: {}", cwd.display());
                let _ = writeln!(
                    f,
                    "[GitSpace] 执行命令: {}",
                    scrubber.scrub(&argv.join(" "))
                );
                let _ = writeln!(f, "[GitSpace] {msg}");
                let _ = f.flush();
            }
            return Err(io::Error::new(io::ErrorKind::NotFound, msg));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&candidate)?.permissions().mode();
            if mode & 0o111 == 0 {
                let msg = scrubber.scrub(&format!(
                    "脚本或命令「{raw_prog}」缺少可执行权限（chmod +x）· {}",
                    candidate.display()
                ));
                if let Some(ref mut f) = target_file {
                    let _ = writeln!(f, "[GitSpace] 工作目录: {}", cwd.display());
                    let _ = writeln!(
                        f,
                        "[GitSpace] 执行命令: {}",
                        scrubber.scrub(&argv.join(" "))
                    );
                    let _ = writeln!(f, "[GitSpace] {msg}");
                    let _ = f.flush();
                }
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, msg));
            }
        }
        candidate.display().to_string()
    } else {
        let candidate = resolve_executable_in_path(raw_prog, &effective_path);
        if !candidate.contains('/') || !Path::new(&candidate).is_file() {
            let msg = scrubber.scrub(&format!(
                "未找到可执行命令「{raw_prog}」（已在登录 Shell / mise / 自定义工具目录的 PATH 中搜索；请点击「工具链 / mise」检查配置或安装）"
            ));
            if let Some(ref mut f) = target_file {
                let _ = writeln!(f, "[GitSpace] 工作目录: {}", cwd.display());
                let _ = writeln!(
                    f,
                    "[GitSpace] 执行命令: {}",
                    scrubber.scrub(&argv.join(" "))
                );
                let _ = writeln!(f, "[GitSpace] {msg}");
                let _ = f.flush();
            }
            return Err(io::Error::new(io::ErrorKind::NotFound, msg));
        }
        candidate
    };

    if let Some(ref mut f) = target_file {
        let cmd_line = scrubber.scrub(&format!("{prog} {}", args.join(" ")));
        let _ = writeln!(f, "[GitSpace] 工作目录: {}", cwd.display());
        let _ = writeln!(f, "[GitSpace] 执行命令: {cmd_line}");
        let _ = f.flush();
    }

    let use_taskpolicy = is_build
        && cfg!(target_os = "macos")
        && target_cfg.and_then(|t| t.background_io_override) == Some(true)
        && Path::new("/usr/sbin/taskpolicy").is_file();

    let mut cmd = if is_build && resources.background_nice && cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/nice");
        c.arg("-n").arg("10");
        if use_taskpolicy {
            c.arg("/usr/sbin/taskpolicy").arg("-b");
        }
        c.arg(&prog).args(args);
        c
    } else if use_taskpolicy {
        let mut c = Command::new("/usr/sbin/taskpolicy");
        c.arg("-b").arg(&prog).args(args);
        c
    } else {
        let mut c = Command::new(&prog);
        c.args(args);
        c
    };

    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if is_build {
        let workers = target_cfg
            .and_then(|t| t.workers_override)
            .unwrap_or(resources.build_workers)
            .clamp(1, 8)
            .to_string();
        let node_heap = target_cfg
            .and_then(|t| t.node_heap_override_mb)
            .unwrap_or(resources.node_heap_mb)
            .clamp(512, 16384);
        let existing_node = tool_env
            .get("NODE_OPTIONS")
            .cloned()
            .or_else(|| std::env::var("NODE_OPTIONS").ok())
            .unwrap_or_default();
        let node_opts = if existing_node.contains("max-old-space-size") {
            existing_node
        } else {
            format!("{existing_node} --max-old-space-size={node_heap}")
                .trim()
                .to_owned()
        };
        tool_env.insert("NODE_OPTIONS".into(), node_opts);
        tool_env.insert("UV_THREADPOOL_SIZE".into(), workers.clone());
        tool_env.insert("GOMAXPROCS".into(), workers.clone());
        tool_env.insert("RAYON_NUM_THREADS".into(), workers);
        let existing_maven = tool_env
            .get("MAVEN_OPTS")
            .cloned()
            .or_else(|| std::env::var("MAVEN_OPTS").ok())
            .unwrap_or_default();
        if !existing_maven.contains("-Xmx") {
            let maven_opts = format!("{existing_maven} -Xmx{}m", resources.jvm_heap_mb)
                .trim()
                .to_owned();
            tool_env.insert("MAVEN_OPTS".into(), maven_opts);
        }
    }

    tool_env.insert("PATH".into(), effective_path);
    if let Some(extras) = extra_env {
        for (k, v) in extras {
            tool_env.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in tool_env {
        cmd.env(k, v);
    }

    configure_child_process_group(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::other(format!("无法启动命令「{prog}」· {e}")))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let log_buf = Arc::new(Mutex::new(Vec::<(bool, String)>::new()));
    let mut handles = Vec::new();
    if let Some(out) = stdout {
        let buf = Arc::clone(&log_buf);
        handles.push(std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let clean = line.trim_end_matches('\r').to_owned();
                if let Ok(mut b) = buf.lock() {
                    b.push((false, clean));
                }
            }
        }));
    }
    if let Some(err) = stderr {
        let buf = Arc::clone(&log_buf);
        handles.push(std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let clean = line.trim_end_matches('\r').to_owned();
                if let Ok(mut b) = buf.lock() {
                    b.push((true, clean));
                }
            }
        }));
    }
    let mut stderr_tail: VecDeque<String> = VecDeque::with_capacity(500);
    let mut combined_tail: VecDeque<String> = VecDeque::with_capacity(500);
    let mut record_line = |is_err: bool, raw_line: &str| {
        let line = scrubber.scrub(raw_line);
        if let Some(ref mut f) = target_file {
            let _ = writeln!(f, "{line}");
        }
        if combined_tail.len() >= 500 {
            combined_tail.pop_front();
        }
        combined_tail.push_back(line.clone());
        if is_err {
            if stderr_tail.len() >= 500 {
                stderr_tail.pop_front();
            }
            stderr_tail.push_back(line.clone());
        }
        log(line);
    };
    let drain_batch = |buf: &Arc<Mutex<Vec<(bool, String)>>>| -> Vec<(bool, String)> {
        buf.lock()
            .map(|mut b| std::mem::take(&mut *b))
            .unwrap_or_default()
    };
    let status = loop {
        if is_aborted(cancel, fail_abort.map(Arc::as_ref)) {
            terminate_child_process_group(&mut child);
            for h in handles {
                let _ = h.join();
            }
            let msg = if cancel.load(Ordering::Acquire) {
                "已中止"
            } else {
                "因其他目标失败已自动中止"
            };
            return Err(io::Error::new(io::ErrorKind::Interrupted, msg));
        }
        for (is_err, line) in drain_batch(&log_buf) {
            record_line(is_err, &line);
        }
        if let Some(st) = child.try_wait()? {
            break st;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    for h in handles {
        let _ = h.join();
    }
    for (is_err, line) in drain_batch(&log_buf) {
        record_line(is_err, &line);
    }
    if !status.success() {
        let stderr_slice: Vec<String> = stderr_tail.into_iter().collect();
        let combined_slice: Vec<String> = combined_tail.into_iter().collect();
        let summary = scrubber.scrub(&summarize_command_failure(
            raw_prog,
            status,
            &stderr_slice,
            &combined_slice,
        ));
        if let Some(ref mut f) = target_file {
            let _ = writeln!(f, "[GitSpace] {summary}");
            let _ = f.flush();
        }
        return Err(io::Error::other(summary));
    }
    if let Some(ref mut f) = target_file {
        let _ = f.flush();
    }
    Ok(())
}

/// 格式化字节大小供界面展示。
pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// 校验独立部署目录未指向主开发仓本身（避免 `allow_clean_reset` 误删开发代码）。
pub(crate) fn ensure_safe_reusable_dir(
    deploy_dir: &Path,
    repo_root: &Path,
    allow_reset: bool,
) -> io::Result<()> {
    if !allow_reset {
        return Ok(());
    }
    let dep_canon = deploy_dir
        .canonicalize()
        .unwrap_or_else(|_| deploy_dir.to_path_buf());
    let repo_canon = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    if dep_canon == repo_canon {
        return Err(io::Error::other(
            "安全拦截：禁止对主开发仓根目录执行独立部署目录清理重置（请配置未纳管的独立部署目录）",
        ));
    }
    Ok(())
}

/// 将应用层 `ReleaseCheckoutStrategy` 转换为 Git 原语 `ReleaseCheckoutMode`。
pub(crate) fn to_git_checkout_mode(
    strategy: &ReleaseCheckoutStrategy,
    repo_root: &Path,
    tmp_dir: &Path,
) -> io::Result<ReleaseCheckoutMode> {
    match strategy {
        ReleaseCheckoutStrategy::ReusableDeployDir {
            path,
            allow_clean_reset,
        } => {
            ensure_safe_reusable_dir(path, repo_root, *allow_clean_reset)?;
            Ok(ReleaseCheckoutMode::ReusableDir {
                dir: path.clone(),
                allow_clean_reset: *allow_clean_reset,
            })
        }
        ReleaseCheckoutStrategy::IsolatedWorktree { .. } => Ok(ReleaseCheckoutMode::TempWorktree {
            dir: tmp_dir.to_path_buf(),
        }),
        ReleaseCheckoutStrategy::InPlaceCheckout => Ok(ReleaseCheckoutMode::InPlace),
    }
}

/// 单个目标完成源准备后的返回元组别名。
pub(super) type SourcePrepOutput = (
    PathBuf,
    Option<TempWorktreeGuard>,
    Option<(PathBuf, String)>,
);

/// 单个目标完成源准备与构建后的上下文。
pub(crate) struct PreparedTarget {
    pub(super) idx: usize,
    pub(super) work_dir: PathBuf,
    pub(super) artifact: Option<PathBuf>,
    pub(super) extra_artifact: Option<PathBuf>,
    pub(super) tmp_guard: Option<TempWorktreeGuard>,
    /// 若 `keep_branch == false`，保存 `(目标仓目录, 分支名)` 供释放工作树后安全删除。
    pub(super) cleanup_branch: Option<(PathBuf, String)>,
}

/// 释放临时工作树与可选临时发布分支（严格保证先删树再删分支）。
pub(crate) fn cleanup_prepared(items: Vec<PreparedTarget>) {
    for mut item in items {
        drop(item.tmp_guard.take());
        if let Some((repo_dir, branch)) = item.cleanup_branch.take() {
            let _ = detach_head(&item.work_dir);
            let _ = delete_local_branch(&repo_dir, &branch);
        }
    }
}
