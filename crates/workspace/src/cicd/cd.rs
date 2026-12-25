//! 原生服务器 CD 传输引擎：SSH/SCP 密钥直连、临时 `0700` Expect 密码与 `sudo` 交互、
//! 构建前远端预检、受控并发上传池、RAII 远端暂存清理守卫、串行远端部署、HTTP 健康检查与快捷运维。
//! 凭据严格经环境变量传入临时 Expect 脚本，绝不出现在命令行参数、持久化配置或日志中。

use super::conf::{
    EnvServerCredentials, SecretScrubber, ServerSshConfig, SshAuthMode, validate_posix_remote_path,
    validate_server_ssh_config,
};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// 远端 `sudo -S -p` 专用提示符（供 Expect 精确识别，避免误匹配业务日志）。
pub const SUDO_PROMPT_MARKER: &str = "GITSPACE_SUDO_PROMPT:";

pub(crate) mod delivery;
#[cfg(all(test, unix))]
mod delivery_regression;

/// CD 底层命令行工具路径覆写（主要用于无网协议桩测试，避免修改进程级 `PATH`）。
#[derive(Clone, Debug, Default)]
pub struct CdToolOverrides {
    /// 自定义 `ssh` 可执行文件路径。
    pub ssh_bin: Option<PathBuf>,
    /// 自定义 `scp` 可执行文件路径。
    pub scp_bin: Option<PathBuf>,
    /// 自定义 `curl` 可执行文件路径。
    pub curl_bin: Option<PathBuf>,
    /// 自定义 `expect` 可执行文件路径。
    pub expect_bin: Option<PathBuf>,
}

impl CdToolOverrides {
    fn ssh(&self) -> PathBuf {
        self.ssh_bin.clone().unwrap_or_else(|| PathBuf::from("ssh"))
    }

    fn scp(&self) -> PathBuf {
        self.scp_bin.clone().unwrap_or_else(|| PathBuf::from("scp"))
    }

    pub(super) fn curl(&self) -> PathBuf {
        self.curl_bin
            .clone()
            .unwrap_or_else(|| PathBuf::from("curl"))
    }

    fn expect(&self) -> PathBuf {
        self.expect_bin
            .clone()
            .unwrap_or_else(|| PathBuf::from("/usr/bin/expect"))
    }
}

/// 安全的 POSIX 单引号转义，防止远端 shell 命令注入。
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// 返回用于 Expect 的临时脚本内容（密码仅从环境变量读取，严禁写入脚本正文或 argv）。
/// 安全不变量：仅在 `GITSPACE_EXPECT_SSH_AUTH=1` 且尚未完成认证时响应密码提示；
/// 遇到交互式主机指纹确认立即 Fail-Closed 退出 13；使用有限总超时退出 124，绝不进入无限等待。
const EXPECT_WRAPPER_SCRIPT: &str = r#"
set timeout 60
set max_secs 1800
if {[info exists env(GITSPACE_EXPECT_MAX_SECS)] && [string is integer -strict $env(GITSPACE_EXPECT_MAX_SECS)] && $env(GITSPACE_EXPECT_MAX_SECS) > 0} {
    set max_secs $env(GITSPACE_EXPECT_MAX_SECS)
}
set start_ts [clock seconds]
set expect_ssh_auth 0
if {[info exists env(GITSPACE_EXPECT_SSH_AUTH)] && $env(GITSPACE_EXPECT_SSH_AUTH) eq "1"} {
    set expect_ssh_auth 1
}
set ssh_authed 0
set ssh_pw ""
set sudo_pw ""
if {[info exists env(GITSPACE_SSH_PASSWORD)]} {
    set ssh_pw $env(GITSPACE_SSH_PASSWORD)
}
if {[info exists env(GITSPACE_SUDO_PASSWORD)]} {
    set sudo_pw $env(GITSPACE_SUDO_PASSWORD)
}
set ssh_tries 0
set sudo_tries 0

spawn -noecho {*}$argv

expect {
    -re "(?i)are you sure you want to continue connecting.*\\?" {
        catch {close}
        catch {wait}
        exit 13
    }
    -exact "GITSPACE_SUDO_PROMPT:" {
        set ssh_authed 1
        if {$sudo_pw eq "" && $ssh_pw ne ""} {
            set send_pw $ssh_pw
        } else {
            set send_pw $sudo_pw
        }
        incr sudo_tries
        if {$sudo_tries > 3 || $send_pw eq ""} {
            catch {close}
            catch {wait}
            exit 12
        }
        send -- "$send_pw\r"
        exp_continue
    }
    -re "(?i)(password|passphrase).*:" {
        if {$expect_ssh_auth == 0 || $ssh_authed == 1} {
            exp_continue
        }
        incr ssh_tries
        if {$ssh_tries > 3 || $ssh_pw eq ""} {
            catch {close}
            catch {wait}
            exit 11
        }
        send -- "$ssh_pw\r"
        set ssh_authed 1
        exp_continue
    }
    timeout {
        if {[expr {[clock seconds] - $start_ts}] >= $max_secs} {
            catch {close}
            catch {wait}
            exit 124
        }
        exp_continue
    }
    eof {
    }
}

catch wait result
set os_err [lindex $result 2]
set exit_code [lindex $result 3]
if {$os_err == 0} {
    exit $exit_code
}
exit 1
"#;

/// 构造 `ssh` 参数列表（不包含可执行文件名）。
fn build_ssh_args(
    server: &ServerSshConfig,
    creds: &EnvServerCredentials,
    remote_cmd: &str,
) -> Vec<String> {
    let mut args = vec![
        "-o".into(),
        "ConnectTimeout=10".into(),
        "-o".into(),
        "ServerAliveInterval=30".into(),
        "-o".into(),
        "ServerAliveCountMax=3".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
    ];
    match server.auth_mode {
        SshAuthMode::Key => {
            args.push("-o".into());
            args.push("BatchMode=yes".into());
            if let Some(key) = server
                .ssh_key_path
                .as_deref()
                .or(creds.ssh_key_path.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("-i".into());
                args.push(key.to_owned());
                args.push("-o".into());
                args.push("IdentitiesOnly=yes".into());
            }
        }
        SshAuthMode::Password => {
            args.push("-o".into());
            args.push("BatchMode=no".into());
            args.push("-o".into());
            args.push("PubkeyAuthentication=no".into());
            args.push("-o".into());
            args.push("NumberOfPasswordPrompts=1".into());
        }
    }
    args.push("-p".into());
    args.push(server.port.to_string());
    args.push(format!("{}@{}", server.user.trim(), server.host.trim()));
    args.push(remote_cmd.to_owned());
    args
}

/// 构造 `scp` 参数列表（不包含可执行文件名）。
fn build_scp_args(
    server: &ServerSshConfig,
    creds: &EnvServerCredentials,
    local_path: &Path,
    remote_path: &str,
) -> Vec<String> {
    let mut args = vec![
        "-o".into(),
        "ConnectTimeout=10".into(),
        "-o".into(),
        "ServerAliveInterval=30".into(),
        "-o".into(),
        "ServerAliveCountMax=3".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
    ];
    match server.auth_mode {
        SshAuthMode::Key => {
            args.push("-o".into());
            args.push("BatchMode=yes".into());
            if let Some(key) = server
                .ssh_key_path
                .as_deref()
                .or(creds.ssh_key_path.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("-i".into());
                args.push(key.to_owned());
                args.push("-o".into());
                args.push("IdentitiesOnly=yes".into());
            }
        }
        SshAuthMode::Password => {
            args.push("-o".into());
            args.push("BatchMode=no".into());
            args.push("-o".into());
            args.push("PubkeyAuthentication=no".into());
            args.push("-o".into());
            args.push("NumberOfPasswordPrompts=1".into());
        }
    }
    args.push("-P".into());
    args.push(server.port.to_string());
    args.push(local_path.display().to_string());
    args.push(format!(
        "{}@{}:{}",
        server.user.trim(),
        server.host.trim(),
        remote_path
    ));
    args
}

/// 将远端 SSH / SCP / CD 失败退出码及末尾脱敏输出转换为可读中文诊断。
pub fn describe_remote_failure(stage: &str, code: i32, tail: &[String]) -> String {
    let code_hint = match code {
        11 => {
            "SSH 密码认证失败（密码错误、未配置或连续 3 次被拒绝，请检查外部 0600 .conf 中的 SERVER_PASSWORD）"
        }
        12 => {
            "远端 sudo 密码认证失败（密码错误、未配置或该账号无 sudo 权限，请检查 SUDO_PASSWORD）"
        }
        21 => "服务器上传暂存目录不存在或无写权限",
        22 => "服务器应用目录不存在",
        23 => "服务器远端部署脚本不存在",
        24 => "服务器远端部署脚本缺少可执行权限（chmod +x）",
        255 => "SSH 连接中断或认证被拒绝（请检查主机、端口、网络与 SSH 凭据）",
        _ => "",
    };
    let mut non_usage: Vec<String> = Vec::new();
    let mut all_lines: Vec<String> = Vec::new();
    for raw in tail {
        let clean = gitspace_domain::strip_ansi_and_control(raw)
            .trim_end()
            .to_owned();
        let trimmed = clean.trim();
        if trimmed.is_empty() || trimmed == SUDO_PROMPT_MARKER {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("permanently added") && lower.contains("known hosts") {
            continue;
        }
        let is_usage_line = trimmed.starts_with("用法:")
            || trimmed.starts_with("用法：")
            || lower.starts_with("usage:")
            || trimmed.starts_with("./");
        if !is_usage_line {
            non_usage.push(clean.clone());
        }
        all_lines.push(clean);
    }
    let key_lines: Vec<String> = if !non_usage.is_empty() {
        non_usage
    } else {
        all_lines
    };
    if key_lines.is_empty() {
        if code_hint.is_empty() {
            format!("{stage}失败（退出码 {code}，无附加输出）")
        } else {
            format!("{stage}失败（退出码 {code}）：{code_hint}")
        }
    } else {
        let detail = key_lines.join("\n");
        let hint_suffix = if !code_hint.is_empty() && !detail.contains(code_hint) {
            format!("（{code_hint}）")
        } else {
            String::new()
        };
        if detail.contains('\n') {
            format!("{stage}失败（退出码 {code}）{hint_suffix}：\n{detail}")
        } else {
            format!("{stage}失败（退出码 {code}）：{detail}{hint_suffix}")
        }
    }
}

/// 执行单个 SSH/SCP 传输命令；需要密码或 `sudo` 交互时自动通过临时 `0700` Expect 脚本注入环境变量。
/// 全部 stdout/stderr 输出经 `scrubber` 脱敏后再写入日志与回调。返回 `(退出码, 末尾最多 500 行脱敏输出)`。
#[allow(clippy::too_many_arguments)]
fn run_remote_transport_cmd(
    bin: &Path,
    args: &[String],
    server: &ServerSshConfig,
    creds: &EnvServerCredentials,
    tools: &CdToolOverrides,
    scrubber: &SecretScrubber,
    target_log: Option<&Path>,
    use_nice: bool,
    need_sudo_expect: bool,
    cancel: &Arc<AtomicBool>,
    fail_abort: Option<&Arc<AtomicBool>>,
    on_line: &dyn Fn(String),
) -> io::Result<(i32, Vec<String>)> {
    if crate::cicd::is_aborted(cancel, fail_abort.map(Arc::as_ref)) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
    }
    let need_ssh_expect = server.auth_mode == SshAuthMode::Password;
    let use_expect = need_ssh_expect
        || (need_sudo_expect
            && creds
                .sudo_password
                .as_deref()
                .or(creds.ssh_password.as_deref())
                .is_some_and(|s| !s.is_empty()));

    let mut _temp_expect_guard = None;
    let mut cmd = if use_expect {
        let mut temp = tempfile::Builder::new()
            .prefix("gitspace-exp-")
            .suffix(".exp")
            .tempfile()?;
        temp.write_all(EXPECT_WRAPPER_SCRIPT.as_bytes())?;
        temp.flush()?;
        let temp_path = temp.into_temp_path();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o700))?;
        }
        let expect_bin = tools.expect();
        let mut c = if use_nice && cfg!(target_os = "macos") && Path::new("/usr/bin/nice").is_file()
        {
            let mut n = Command::new("/usr/bin/nice");
            n.arg("-n").arg("10").arg(&expect_bin);
            n
        } else {
            Command::new(&expect_bin)
        };
        c.arg(&temp_path).arg(bin).args(args);
        c.env(
            "GITSPACE_EXPECT_SSH_AUTH",
            if need_ssh_expect { "1" } else { "0" },
        );
        c.env("GITSPACE_EXPECT_MAX_SECS", "1800");
        if let Some(pw) = creds.ssh_password.as_deref().filter(|s| !s.is_empty()) {
            c.env("GITSPACE_SSH_PASSWORD", pw);
        }
        if let Some(spw) = creds
            .sudo_password
            .as_deref()
            .or(creds.ssh_password.as_deref())
            .filter(|s| !s.is_empty())
        {
            c.env("GITSPACE_SUDO_PASSWORD", spw);
        }
        _temp_expect_guard = Some(temp_path);
        c
    } else if use_nice && cfg!(target_os = "macos") && Path::new("/usr/bin/nice").is_file() {
        let mut c = Command::new("/usr/bin/nice");
        c.arg("-n").arg("10").arg(bin).args(args);
        c
    } else {
        let mut c = Command::new(bin);
        c.args(args);
        c
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut log_file: Option<File> = target_log.and_then(|p| {
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        OpenOptions::new().create(true).append(true).open(p).ok()
    });

    super::configure_child_process_group(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::other(format!("无法启动远端传输命令「{}」· {e}", bin.display())))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let buf = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut handles = Vec::new();
    if let Some(out) = stdout {
        let b = Arc::clone(&buf);
        handles.push(std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let clean = line.trim_end_matches('\r').to_owned();
                if let Ok(mut guard) = b.lock() {
                    guard.push(clean);
                }
            }
        }));
    }
    if let Some(err) = stderr {
        let b = Arc::clone(&buf);
        handles.push(std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let clean = line.trim_end_matches('\r').to_owned();
                if let Ok(mut guard) = b.lock() {
                    guard.push(clean);
                }
            }
        }));
    }

    let mut drained = 0usize;
    let mut tail: VecDeque<String> = VecDeque::with_capacity(500);
    let status = loop {
        if super::is_aborted(cancel, fail_abort.map(Arc::as_ref)) {
            super::terminate_child_process_group(&mut child);
            for h in handles {
                let _ = h.join();
            }
            let msg = if cancel.load(Ordering::Acquire) {
                "已中止"
            } else {
                "因其他目标上传失败已自动中止"
            };
            return Err(io::Error::new(io::ErrorKind::Interrupted, msg));
        }
        if let Ok(guard) = buf.lock() {
            while drained < guard.len() {
                let safe =
                    gitspace_domain::strip_ansi_and_control(&scrubber.scrub(&guard[drained]));
                if let Some(ref mut f) = log_file {
                    let _ = writeln!(f, "{safe}");
                }
                if !safe.trim().is_empty() {
                    if tail.len() >= 500 {
                        tail.pop_front();
                    }
                    tail.push_back(safe.clone());
                }
                on_line(safe);
                drained += 1;
            }
        }
        if let Some(st) = child.try_wait()? {
            break st;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    for h in handles {
        let _ = h.join();
    }
    if let Ok(guard) = buf.lock() {
        while drained < guard.len() {
            let safe = gitspace_domain::strip_ansi_and_control(&scrubber.scrub(&guard[drained]));
            if let Some(ref mut f) = log_file {
                let _ = writeln!(f, "{safe}");
            }
            if !safe.trim().is_empty() {
                if tail.len() >= 500 {
                    tail.pop_front();
                }
                tail.push_back(safe.clone());
            }
            on_line(safe);
            drained += 1;
        }
    }
    if let Some(ref mut f) = log_file {
        let _ = f.flush();
    }
    Ok((status.code().unwrap_or(-1), tail.into_iter().collect()))
}

/// 构造可选 `sudo` 前缀（密码模式或配置 `sudo_password` 时携带专用提示符）。
fn sudo_prefix(server: &ServerSshConfig, creds: &EnvServerCredentials) -> String {
    if !server.use_sudo {
        return String::new();
    }
    let has_pw = creds
        .sudo_password
        .as_deref()
        .or(creds.ssh_password.as_deref())
        .is_some_and(|s| !s.is_empty());
    if has_pw {
        format!("sudo -S -p {SUDO_PROMPT_MARKER} ")
    } else {
        "sudo -n ".into()
    }
}

/// 构建前远端预检：校验 SSH 配置与连通性、可选 `sudo`、上传目录可写、应用目录与脚本可执行性。
#[allow(clippy::too_many_arguments)]
pub fn preflight_remote_server(
    server: &ServerSshConfig,
    creds: &EnvServerCredentials,
    tools: &CdToolOverrides,
    scrubber: &SecretScrubber,
    cancel: &Arc<AtomicBool>,
    on_line: &dyn Fn(String),
) -> io::Result<()> {
    preflight_delivery(server, creds, tools, scrubber, cancel, on_line, None)
}

/// 仅检查已有父目录的写入与遍历能力，不创建探测文件。
pub(crate) fn preflight_delivery(
    server: &ServerSshConfig,
    creds: &EnvServerCredentials,
    tools: &CdToolOverrides,
    scrubber: &SecretScrubber,
    cancel: &Arc<AtomicBool>,
    on_line: &dyn Fn(String),
    dest: Option<&str>,
) -> io::Result<()> {
    validate_server_ssh_config(server)?;
    if server.auth_mode == SshAuthMode::Password
        && creds
            .ssh_password
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "当前环境启用了 SSH 密码认证，但未从外部 0600 文件读取到 SERVER_PASSWORD",
        ));
    }

    let remote_cmd = if let Some(custom) = server
        .preflight_cmd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        custom.to_owned()
    } else {
        let mut checks = vec!["set -e".to_owned()];
        let sp = sudo_prefix(server, creds);
        let upload_q = shell_quote(server.remote_upload_dir.trim());
        checks.push(format!(
            "test -d {upload_q} && test -x {upload_q} && test -w {upload_q} || {{ echo '上传目录不存在或不可写' >&2; exit 21; }}"
        ));
        if !server.remote_app_dir.trim().is_empty() {
            let app_q = shell_quote(server.remote_app_dir.trim());
            checks.push(format!(
                "test -d {app_q} || {{ echo '服务器应用目录不存在' >&2; exit 22; }}"
            ));
        }
        if !server.remote_script.trim().is_empty() {
            let script_q = shell_quote(server.remote_script.trim());
            checks.push(format!(
                "{sp}test -f {script_q} || {{ echo '远端部署脚本不存在' >&2; exit 23; }}"
            ));
            checks.push(format!(
                "{sp}test -x {script_q} || {{ echo '远端部署脚本缺少可执行权限' >&2; exit 24; }}"
            ));
        }
        if server.use_sudo {
            checks.push(format!(
                "{sp}true || {{ echo 'sudo 权限校验失败' >&2; exit 12; }}"
            ));
        }
        if let Some(d) = dest {
            let resolved =
                resolve_remote_dest_path(d, "env", "target", &server.remote_app_dir, "artifact")?;
            let mut parent = Path::new(&resolved).parent().unwrap_or(Path::new("/"));
            if d.contains("{target}") || d.contains("{env}") || d.contains("{artifact_name}") {
                parent = Path::new(server.remote_app_dir.trim());
            }
            if !parent.as_os_str().is_empty() {
                let q = shell_quote(&parent.display().to_string());
                checks.push(format!("dir={q}; while ! {sp}test -d \"$dir\"; do test \"$dir\" != / || exit 25; dir=$(dirname \"$dir\"); done; {sp}test -x \"$dir\" && {sp}test -w \"$dir\" || {{ echo '目标父目录不可遍历或写入' >&2; exit 25; }}; command -v mktemp >/dev/null"));
            }
        }
        checks.join("; ")
    };

    let ssh_args = build_ssh_args(server, creds, &remote_cmd);
    let (code, tail) = run_remote_transport_cmd(
        &tools.ssh(),
        &ssh_args,
        server,
        creds,
        tools,
        scrubber,
        None,
        false,
        server.use_sudo,
        cancel,
        None,
        on_line,
    )?;
    if code != 0 {
        return Err(io::Error::other(describe_remote_failure(
            "远端服务器预检",
            code,
            &tail,
        )));
    }
    Ok(())
}

/// RAII 远端暂存文件清理守卫。未显式标记成功或未开启保留时，析构时自动通过 SSH 执行 `rm -f --`。
pub struct RemoteStagingGuard {
    server: ServerSshConfig,
    creds: EnvServerCredentials,
    tools: CdToolOverrides,
    scrubber: Arc<SecretScrubber>,
    keep_on_success: bool,
    succeeded: AtomicBool,
    cleaned: AtomicBool,
    paths: Mutex<Vec<String>>,
    /// 本次上传确认前的源文件名、摘要，按连接隔离。
    sources: Mutex<BTreeMap<String, (String, String)>>,
}

impl RemoteStagingGuard {
    /// 创建远端暂存清理守卫。
    pub fn new(
        server: ServerSshConfig,
        creds: EnvServerCredentials,
        tools: CdToolOverrides,
        scrubber: Arc<SecretScrubber>,
        keep_on_success: bool,
    ) -> Self {
        Self {
            server,
            creds,
            tools,
            scrubber,
            keep_on_success,
            succeeded: AtomicBool::new(false),
            cleaned: AtomicBool::new(false),
            paths: Mutex::new(Vec::new()),
            sources: Mutex::default(),
        }
    }

    /// 登记一条远端暂存上传路径（应在启动 `scp` 前调用，保证中断时也可清理半成品）。
    pub fn register(&self, remote_path: String) {
        if let Ok(mut list) = self.paths.lock()
            && !list.contains(&remote_path)
        {
            list.push(remote_path);
        }
    }

    /// 所有上传在复制前以登录用户排他占位，碰到已有文件或符号链接一律拒绝。
    pub(crate) fn reserve(&self, item: &UploadItem, cancel: &Arc<AtomicBool>) -> io::Result<()> {
        let remote = &item.remote_staged_path;
        validate_posix_remote_path(remote, "暂存文件")?;
        if !item.local_artifact.symlink_metadata()?.is_file() {
            return Err(io::Error::other("请先打包为独立普通文件"));
        }
        let digest = super::archive::file_sha256(&item.local_artifact)?;
        let name = item
            .local_artifact
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| io::Error::other("本地制品名无效"))?;
        let q = shell_quote(remote);
        let cmd = format!("set -e; umask 077; test ! -e {q}; test ! -L {q}; set -C; : > {q}");
        let (code, tail) = run_remote_transport_cmd(
            &self.tools.ssh(),
            &build_ssh_args(&self.server, &self.creds, &cmd),
            &self.server,
            &self.creds,
            &self.tools,
            &self.scrubber,
            None,
            false,
            false,
            cancel,
            None,
            &|_| {},
        )?;
        if code != 0 {
            return Err(io::Error::other(describe_remote_failure(
                "创建独占暂存",
                code,
                &tail,
            )));
        }
        self.register(remote.clone());
        self.sources
            .lock()
            .map_err(|_| io::Error::other("上传摘要不可用"))?
            .insert(remote.clone(), (name.to_owned(), digest));
        Ok(())
    }

    /// 来源只能在同一连接内读取。
    pub(crate) fn source(&self, path: &str) -> Option<(String, String)> {
        self.sources.lock().ok()?.get(path).cloned()
    }

    /// 原子移交本次已登记路径，避免守卫在脚本消费后重复删除。
    pub(crate) fn take(&self, path: &str) -> bool {
        let Ok(mut paths) = self.paths.lock() else {
            return false;
        };
        let Some(pos) = paths.iter().position(|p| p == path) else {
            return false;
        };
        paths.swap_remove(pos);
        true
    }

    /// 收尾时是否按已有连接设置保留上传暂存。
    pub(crate) fn keep_on_success(&self) -> bool {
        self.keep_on_success
    }

    /// 标记全部部署已成功结束。
    pub fn mark_succeeded(&self) {
        self.succeeded.store(true, Ordering::Relaxed);
    }

    /// 立即清理已登记的全部远端暂存路径。
    pub fn cleanup_now(&self) {
        self.cleanup_with_log(&|_| {});
    }

    /// 未交接的上传残留逐项独立处理，正常收尾时把失败原因写入运行日志。
    pub(crate) fn cleanup_with_log(&self, log: &dyn Fn(String)) {
        if self.cleaned.swap(true, Ordering::Relaxed) {
            return;
        }
        let targets = match self.paths.lock() {
            Ok(g) => g.clone(),
            Err(_) => return,
        };
        if targets.is_empty() {
            return;
        }
        let never_cancel = Arc::new(AtomicBool::new(false));
        for path in targets {
            let label = self.scrubber.scrub(&path);
            if validate_posix_remote_path(&path, "上传暂存").is_err() {
                log("[WARN] 暂存路径异常，已跳过自动清理".into());
                continue;
            }
            let rm_cmd = format!("rm -f -- {}", shell_quote(&path));
            let ssh_args = build_ssh_args(&self.server, &self.creds, &rm_cmd);
            let result = run_remote_transport_cmd(
                &self.tools.ssh(),
                &ssh_args,
                &self.server,
                &self.creds,
                &self.tools,
                &self.scrubber,
                None,
                false,
                false,
                &never_cancel,
                None,
                &|_| {},
            );
            let reason = match result {
                Ok((0, _)) => continue,
                Ok((status, tail)) => {
                    describe_remote_failure("清理未交接的上传暂存", status, &tail)
                }
                Err(e) => self.scrubber.scrub(&e.to_string()),
            };
            log(format!(
                "[WARN] SSH 上传用户清理 {label} 失败，残留待核验 · {reason}"
            ));
        }
    }
}

impl Drop for RemoteStagingGuard {
    fn drop(&mut self) {
        let should_keep = self.keep_on_success && self.succeeded.load(Ordering::Relaxed);
        if !should_keep {
            self.cleanup_now();
        }
    }
}

/// 单个待上传目标描述。
#[derive(Clone, Debug)]
pub struct UploadItem {
    /// 目标在运行时请求数组中的下标。
    pub idx: usize,
    /// 目标标识。
    pub target_id: String,
    /// 仓库相对路径。
    pub repo_rel: String,
    /// 本地产物文件或目录绝对路径。
    pub local_artifact: PathBuf,
    /// 远端唯一暂存上传路径。
    pub remote_staged_path: String,
    /// 上传独立日志文件路径（可选）。
    pub upload_log_path: Option<PathBuf>,
}

/// 使用有界线程池并发执行 `scp` 上传；默认启用原子快速失败，任一上传失败即中止其他在途与待上传项。
/// 返回 `(全部成功, 是否取消, 下标 -> 已上传远端暂存路径映射)`。
#[allow(clippy::too_many_arguments)]
pub fn upload_artifacts_parallel(
    items: &[UploadItem],
    upload_jobs: usize,
    background_nice: bool,
    server: &ServerSshConfig,
    creds: &EnvServerCredentials,
    tools: &CdToolOverrides,
    scrubber: &SecretScrubber,
    staging_guard: &RemoteStagingGuard,
    cancel: &Arc<AtomicBool>,
    on_start: &(dyn Fn(usize, &str) + Send + Sync),
    on_done: &(dyn Fn(usize, Result<String, String>, u64) + Send + Sync),
    on_log: &(dyn Fn(String) + Send + Sync),
) -> (bool, bool, BTreeMap<usize, String>) {
    upload_artifacts_parallel_with_policy(
        items,
        upload_jobs,
        background_nice,
        true,
        server,
        creds,
        tools,
        scrubber,
        staging_guard,
        cancel,
        on_start,
        on_done,
        on_log,
    )
}

/// 使用有界线程池并发执行 `scp` 上传，支持配置 `fail_fast`（原子失败即自动中止其余上传）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn upload_artifacts_parallel_with_policy(
    items: &[UploadItem],
    upload_jobs: usize,
    background_nice: bool,
    fail_fast: bool,
    server: &ServerSshConfig,
    creds: &EnvServerCredentials,
    tools: &CdToolOverrides,
    scrubber: &SecretScrubber,
    staging_guard: &RemoteStagingGuard,
    cancel: &Arc<AtomicBool>,
    on_start: &(dyn Fn(usize, &str) + Send + Sync),
    on_done: &(dyn Fn(usize, Result<String, String>, u64) + Send + Sync),
    on_log: &(dyn Fn(String) + Send + Sync),
) -> (bool, bool, BTreeMap<usize, String>) {
    if items.is_empty() {
        return (true, false, BTreeMap::new());
    }
    let queue = Mutex::new((0..items.len()).collect::<VecDeque<usize>>());
    let any_failed = AtomicBool::new(false);
    let any_cancelled = AtomicBool::new(false);
    let fail_abort = Arc::new(AtomicBool::new(false));
    let fail_abort_ref = fail_fast.then_some(&fail_abort);
    let uploaded: Mutex<BTreeMap<usize, String>> = Mutex::new(BTreeMap::new());
    let workers = upload_jobs.clamp(1, 6).min(items.len()).max(1);

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let next = {
                        let Ok(mut q) = queue.lock() else {
                            return;
                        };
                        q.pop_front()
                    };
                    let Some(pos) = next else {
                        return;
                    };
                    let item = &items[pos];
                    if cancel.load(Ordering::Acquire) {
                        any_cancelled.store(true, Ordering::SeqCst);
                        on_done(item.idx, Err("用户中止".into()), 0);
                        continue;
                    }
                    if fail_fast && fail_abort.load(Ordering::Acquire) {
                        on_done(item.idx, Err("因其他目标上传失败已跳过".into()), 0);
                        continue;
                    }
                    let started = Instant::now();
                    // 仅成功独占后才登记清理权，旧版上传与续跑补传均不能认领历史残留。
                    let res = staging_guard.reserve(item, cancel).and_then(|()| {
                        on_start(item.idx, &item.remote_staged_path);
                        on_log(format!(
                            "[{}] 开始上传产物 → {}:{}",
                            item.repo_rel,
                            server.host.trim(),
                            item.remote_staged_path
                        ));
                        let scp_args = build_scp_args(
                            server,
                            creds,
                            &item.local_artifact,
                            &item.remote_staged_path,
                        );
                        run_remote_transport_cmd(
                            &tools.scp(),
                            &scp_args,
                            server,
                            creds,
                            tools,
                            scrubber,
                            item.upload_log_path.as_deref(),
                            background_nice,
                            false,
                            cancel,
                            fail_abort_ref,
                            &|line| on_log(format!("[{}][上传] {line}", item.repo_rel)),
                        )
                    });
                    let elapsed = started.elapsed().as_millis() as u64;
                    match res {
                        Ok((0, _)) => {
                            if let Ok(mut map) = uploaded.lock() {
                                map.insert(item.idx, item.remote_staged_path.clone());
                            }
                            on_done(item.idx, Ok(item.remote_staged_path.clone()), elapsed);
                        }
                        Ok((code, tail)) => {
                            any_failed.store(true, Ordering::SeqCst);
                            if fail_fast {
                                fail_abort.store(true, Ordering::SeqCst);
                            }
                            on_done(
                                item.idx,
                                Err(describe_remote_failure("上传产物", code, &tail)),
                                elapsed,
                            );
                        }
                        Err(e) => {
                            if e.kind() == io::ErrorKind::Interrupted {
                                if cancel.load(Ordering::Acquire) {
                                    any_cancelled.store(true, Ordering::SeqCst);
                                }
                            } else {
                                any_failed.store(true, Ordering::SeqCst);
                                if fail_fast {
                                    fail_abort.store(true, Ordering::SeqCst);
                                }
                            }
                            let reason = scrubber.scrub(&e.to_string());
                            on_log(format!("[{}][上传] {reason}", item.repo_rel));
                            on_done(item.idx, Err(reason), elapsed);
                        }
                    }
                }
            });
        }
    });

    let all_ok = !any_failed.load(Ordering::Acquire);
    let cancelled = any_cancelled.load(Ordering::Acquire);
    let map = uploaded.into_inner().unwrap_or_default();
    (all_ok, cancelled, map)
}

/// 规范化 POSIX 远端目录前缀（去除末尾多余 `/`，根目录保留 `/`）。
fn trim_remote_dir_slash(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed == "/" {
        "/"
    } else {
        trimmed.trim_end_matches('/')
    }
}

/// 折叠路径中连续出现的 `/`。
fn collapse_slashes(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_slash = false;
    for ch in raw.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            out.push(ch);
            prev_slash = false;
        }
    }
    out
}

/// 展开并严格校验目标远端落盘路径模板（支持 `{remote_app_dir}`、`{env}`、`{target}`、`{artifact_name}`）。
pub fn resolve_remote_dest_path(
    template: &str,
    env_id: &str,
    target_key: &str,
    remote_app_dir: &str,
    artifact_name: &str,
) -> io::Result<String> {
    let raw = template.trim();
    if raw.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "目标远端落盘路径不能为空",
        ));
    }
    let app_dir = trim_remote_dir_slash(remote_app_dir);
    if raw.contains("{remote_app_dir}") && app_dir.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "目标远端落盘路径引用了 {remote_app_dir}，但当前环境服务器未配置 remote_app_dir",
        ));
    }
    let expanded = raw
        .replace("{remote_app_dir}", app_dir)
        .replace("{env}", env_id.trim())
        .replace("{target}", target_key.trim())
        .replace("{artifact_name}", artifact_name.trim());
    if expanded.contains('{') || expanded.contains('}') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("目标远端落盘路径存在未识别或未展开的占位符 · {expanded}"),
        ));
    }
    let collapsed = collapse_slashes(&expanded);
    validate_posix_remote_path(&collapsed, "目标远端落盘路径")?;
    Ok(collapsed)
}

/// 预检期解析后的单个目标远端 CD 执行计划。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedRemoteCdPlan {
    /// 展开校验后的目标落盘路径（若有）。
    pub(crate) resolved_dest: Option<String>,
    /// 展开校验后的远端部署命令预览（若有）。
    pub(crate) command_preview: Option<String>,
}

/// 在构建与上传之前校验单个目标的远端 CD 合约（路径、脚本、占位符与参数完整性）。
pub(crate) fn validate_cd_target_plan(
    server: &ServerSshConfig,
    env_id: &str,
    target: &super::CicdTargetConfig,
) -> io::Result<ResolvedRemoteCdPlan> {
    validate_server_ssh_config(server)?;
    let hint_name = Path::new(target.artifact_path.trim())
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && !s.contains('*'))
        .unwrap_or("artifact");
    let resolved_dest = target
        .remote_dest_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|tpl| {
            resolve_remote_dest_path(
                tpl,
                env_id,
                &target.deploy_target_key,
                &server.remote_app_dir,
                hint_name,
            )
        })
        .transpose()?;
    let script = target
        .remote_script_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let s = server.remote_script.trim();
            (!s.is_empty()).then_some(s)
        });
    if let Some(s) = script {
        validate_posix_remote_path(s, "目标远端部署脚本")?;
    }
    if resolved_dest.is_none() && script.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "目标「{}」未配置远端部署脚本或目标落盘路径，无法执行远端发布",
                target.label
            ),
        ));
    }
    let command_preview = if let Some(script_path) = script {
        let raw_args = if !target.remote_script_args_override.is_empty() {
            &target.remote_script_args_override
        } else {
            &server.remote_script_args
        };
        if raw_args.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "目标「{}」缺少有效的远端 CD 参数模板，请在 CI/CD 配置中点击「提取部署配置（deploy/）」或为该目标配置远端参数覆写",
                    target.label
                ),
            ));
        }
        let target_key = target.deploy_target_key.trim();
        let app_dir = trim_remote_dir_slash(&server.remote_app_dir);
        let mut preview_args = Vec::with_capacity(raw_args.len());
        for item in raw_args {
            if item.contains('\0') || item.contains('\n') || item.contains('\r') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("目标「{}」的远端参数包含非法换行或空字符", target.label),
                ));
            }
            if item.contains("{target}")
                && (target_key.is_empty()
                    || target_key
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control()))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "目标「{}」的远端参数引用了 {{target}}，但 deploy_target_key 为空或含非法字符",
                        target.label
                    ),
                ));
            }
            if item.contains("{remote_app_dir}") && app_dir.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "目标「{}」的远端参数引用了 {{remote_app_dir}}，但当前环境服务器未配置 remote_app_dir",
                        target.label
                    ),
                ));
            }
            let effective_art = resolved_dest.as_deref().unwrap_or("<remote_staged>");
            let replaced = item
                .replace("{env}", env_id)
                .replace("{target}", target_key)
                .replace("{artifact}", effective_art)
                .replace("{remote_artifact}", effective_art)
                .replace("{remote_staged}", "<remote_staged>")
                .replace("{remote_app_dir}", app_dir)
                .replace("{artifact_name}", hint_name)
                .replace("{branch}", "<branch>")
                .replace("{commit}", "<commit>")
                .replace("{dry_run_flag}", "");
            if replaced.contains('{') || replaced.contains('}') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "目标「{}」的远端参数存在未识别占位符 · {item}",
                        target.label
                    ),
                ));
            }
            if item == "{dry_run_flag}" && replaced.is_empty() {
                continue;
            }
            preview_args.push(replaced);
        }
        if preview_args.is_empty() {
            Some(script_path.to_owned())
        } else {
            Some(format!("{script_path} {}", preview_args.join(" ")))
        }
    } else {
        None
    };
    Ok(ResolvedRemoteCdPlan {
        resolved_dest,
        command_preview,
    })
}

/// 替换远端部署脚本参数占位符并逐项执行 POSIX 单引号转义。
#[allow(clippy::too_many_arguments)]
fn expand_remote_args(
    args: &[String],
    env_id: &str,
    target_key: &str,
    artifact_effective: &str,
    staged_path: &str,
    remote_app_dir: &str,
    artifact_name: &str,
    branch: &str,
    commit: &str,
    dry_run: bool,
) -> Vec<String> {
    let flag = if dry_run { "--dry-run" } else { "" };
    let app_dir = trim_remote_dir_slash(remote_app_dir);
    let mut out = Vec::new();
    for item in args {
        let replaced = item
            .replace("{env}", env_id)
            .replace("{target}", target_key)
            .replace("{artifact}", artifact_effective)
            .replace("{remote_artifact}", artifact_effective)
            .replace("{remote_staged}", staged_path)
            .replace("{remote_app_dir}", app_dir)
            .replace("{artifact_name}", artifact_name)
            .replace("{branch}", branch)
            .replace("{commit}", commit)
            .replace("{dry_run_flag}", flag);
        if item == "{dry_run_flag}" && replaced.is_empty() {
            continue;
        }
        out.push(shell_quote(&replaced));
    }
    out
}

/// 在远端串行执行单个目标的原子落盘与部署脚本调用，返回子进程精确退出码。
#[allow(clippy::too_many_arguments)]
pub fn deploy_remote_target(
    server: &ServerSshConfig,
    creds: &EnvServerCredentials,
    tools: &CdToolOverrides,
    scrubber: &SecretScrubber,
    env_id: &str,
    target_key: &str,
    staged_path: &str,
    remote_dest_path: Option<&str>,
    remote_script_override: Option<&str>,
    remote_args_override: &[String],
    branch: &str,
    commit: &str,
    cd_log_path: Option<&Path>,
    cancel: &Arc<AtomicBool>,
    on_line: &dyn Fn(String),
) -> io::Result<i32> {
    deploy_remote_target_with_tail(
        server,
        creds,
        tools,
        scrubber,
        env_id,
        target_key,
        staged_path,
        remote_dest_path,
        remote_script_override,
        remote_args_override,
        branch,
        commit,
        cd_log_path,
        cancel,
        on_line,
    )
    .map(|(code, _)| code)
}

/// 在远端串行执行单个目标的原子落盘与部署脚本调用，返回 `(退出码, 末尾脱敏输出行)`。
#[allow(clippy::too_many_arguments)]
pub fn deploy_remote_target_with_tail(
    server: &ServerSshConfig,
    creds: &EnvServerCredentials,
    tools: &CdToolOverrides,
    scrubber: &SecretScrubber,
    env_id: &str,
    target_key: &str,
    staged_path: &str,
    remote_dest_path: Option<&str>,
    remote_script_override: Option<&str>,
    remote_args_override: &[String],
    branch: &str,
    commit: &str,
    cd_log_path: Option<&Path>,
    cancel: &Arc<AtomicBool>,
    on_line: &dyn Fn(String),
) -> io::Result<(i32, Vec<String>)> {
    // 兼容入口无上传守卫，调用方提供的外部文件不得自动删除。
    let (receipt, tail) = delivery::deliver(
        server,
        creds,
        tools,
        scrubber,
        env_id,
        target_key,
        staged_path,
        remote_dest_path,
        remote_script_override,
        remote_args_override,
        branch,
        commit,
        cd_log_path,
        cancel,
        on_line,
        delivery::DeliveryOptions {
            policy: &Default::default(),
            owner: None,
            connection: "",
            artifact_name: None,
        },
    )?;
    if receipt.cancelled {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "远端执行已中断，结果待核验",
        ));
    }
    receipt
        .main_code
        .map(|code| (code, tail))
        .ok_or_else(|| io::Error::other(receipt.error.unwrap_or_else(|| "远端结果待核验".into())))
}

/// 轮询 HTTP 健康检查地址，直至返回 `2xx` 或超时/取消。
pub fn wait_for_http_health(
    url: &str,
    timeout_secs: u64,
    tools: &CdToolOverrides,
    cancel: &Arc<AtomicBool>,
    on_line: &dyn Fn(String),
) -> io::Result<()> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("健康检查 URL 仅支持 http:// 或 https:// · {trimmed}"),
        ));
    }
    let deadline = Instant::now() + Duration::from_secs(timeout_secs.max(1));
    let curl = tools.curl();
    let mut attempt = 0u32;
    let mut last_status: String;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
        }
        attempt += 1;
        let out = Command::new(&curl)
            .args([
                "-fsS",
                "-o",
                "/dev/null",
                "-w",
                "%{http_code}",
                "--max-time",
                "5",
                trimmed,
            ])
            .stdin(Stdio::null())
            .output();
        match out {
            Ok(o) => {
                let code_str = String::from_utf8_lossy(&o.stdout).trim().to_owned();
                if o.status.success()
                    && let Ok(code) = code_str.parse::<u16>()
                    && (200..300).contains(&code)
                {
                    on_line(format!("健康检查通过 · HTTP {code}（第 {attempt} 次探测）"));
                    return Ok(());
                }
                let err_line =
                    gitspace_domain::strip_ansi_and_control(&String::from_utf8_lossy(&o.stderr))
                        .lines()
                        .map(str::trim_end)
                        .filter(|l| !l.trim().is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                last_status = if !code_str.is_empty() && code_str != "000" {
                    format!("HTTP {code_str}")
                } else if !err_line.is_empty() {
                    err_line
                } else {
                    "连接失败".into()
                };
                on_line(format!("健康检查等待中（第 {attempt} 次）· {last_status}"));
            }
            Err(e) => {
                last_status = format!("无法执行 curl · {e}");
                on_line(format!("健康检查等待中（第 {attempt} 次）· {last_status}"));
            }
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other(format!(
                "健康检查超时（{timeout_secs}s，最后状态：{last_status}）· {trimmed}"
            )));
        }
        // 分段可取消睡眠，最长等待 3 秒。
        let wait_end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < wait_end && Instant::now() < deadline {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// 远端快捷运维操作类型。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteOpKind {
    /// 查看远端服务状态。
    Status,
    /// 列出远端可回滚备份版本。
    ListBackups,
    /// 回滚到指定或上一备份版本。
    Rollback {
        /// 可选备份版本号（仅允许 `[A-Za-z0-9._-]` 且不以 `-` 开头）。
        version: Option<String>,
    },
    /// 查看近期远端服务日志。
    ServiceLogs,
    /// 按模块与动作调用远端部署脚本（如 `jar status`、`frontend list-backups`、`service restart`）。
    ModuleCommand {
        /// 模块名（仅允许 `[A-Za-z0-9._-]` 且不以 `-` 开头）。
        module: String,
        /// 动作名（仅允许 `[A-Za-z0-9._-]` 且不以 `-` 开头）。
        action: String,
        /// 可选附加目标参数（如项目名或版本号）。
        target: Option<String>,
        /// 可选第二附加参数（如前端回滚时的版本号）。
        extra: Option<String>,
    },
}

/// 校验远端脚本子命令词元（防 Shell 注入：仅允许 `[A-Za-z0-9._-]` 且禁止 `-` 开头）。
pub fn validate_remote_token(token: &str, label: &str) -> io::Result<()> {
    let t = token.trim();
    if t.is_empty()
        || t.starts_with('-')
        || t.len() > 96
        || !t
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label}包含非法字符或为空：{t}"),
        ));
    }
    Ok(())
}

/// 校验回滚版本号白名单，杜绝参数注入。
fn validate_rollback_version(ver: &str) -> io::Result<()> {
    if ver.is_empty()
        || ver.starts_with('-')
        || !ver
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("回滚版本号包含非法字符 · {ver}"),
        ));
    }
    Ok(())
}

/// 当启用 `sudo` 且自定义远端命令包含 shell 复合运算符时，用 `sh -c` 包裹以保持整体提权语义。
fn wrap_remote_op_cmd(sp: &str, tpl: &str, use_sudo: bool) -> String {
    let is_compound =
        tpl.contains("&&") || tpl.contains("||") || tpl.contains(';') || tpl.contains('|');
    if use_sudo && is_compound {
        format!("{sp}sh -c {}", shell_quote(tpl))
    } else {
        format!("{sp}{tpl}")
    }
}

/// 在目标服务器上执行只读状态查看、备份列表、版本回滚或服务日志读取，返回 `(退出码, 脱敏输出行)`。
pub fn execute_remote_op(
    server: &ServerSshConfig,
    creds: &EnvServerCredentials,
    tools: &CdToolOverrides,
    scrubber: &SecretScrubber,
    op: RemoteOpKind,
    cancel: &Arc<AtomicBool>,
) -> io::Result<(i32, Vec<String>)> {
    validate_server_ssh_config(server)?;
    let sp = sudo_prefix(server, creds);
    let default_script = server.remote_script.trim();

    let remote_cmd = match op {
        RemoteOpKind::Status => {
            if let Some(tpl) = server
                .remote_ops
                .status_cmd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                wrap_remote_op_cmd(&sp, tpl, server.use_sudo)
            } else if !default_script.is_empty() {
                format!("{sp}{} status", shell_quote(default_script))
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "未配置远端部署脚本或状态查询命令模板",
                ));
            }
        }
        RemoteOpKind::ListBackups => {
            if let Some(tpl) = server
                .remote_ops
                .list_backups_cmd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                wrap_remote_op_cmd(&sp, tpl, server.use_sudo)
            } else if !default_script.is_empty() {
                format!("{sp}{} list-backups", shell_quote(default_script))
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "未配置远端部署脚本或备份列表命令模板",
                ));
            }
        }
        RemoteOpKind::Rollback { version } => {
            if let Some(ref v) = version {
                validate_rollback_version(v)?;
            }
            if let Some(tpl) = server
                .remote_ops
                .rollback_cmd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let ver_q = version.as_deref().map(shell_quote).unwrap_or_default();
                wrap_remote_op_cmd(&sp, &tpl.replace("{version}", &ver_q), server.use_sudo)
            } else if !default_script.is_empty() {
                if let Some(ref v) = version {
                    format!(
                        "{sp}{} rollback {}",
                        shell_quote(default_script),
                        shell_quote(v)
                    )
                } else {
                    format!("{sp}{} rollback", shell_quote(default_script))
                }
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "未配置远端部署脚本或回滚命令模板",
                ));
            }
        }
        RemoteOpKind::ServiceLogs => {
            if let Some(tpl) = server
                .remote_ops
                .service_logs_cmd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                wrap_remote_op_cmd(&sp, tpl, server.use_sudo)
            } else if !default_script.is_empty() {
                format!("{sp}{} service logs", shell_quote(default_script))
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "未配置远端部署脚本或服务日志命令模板",
                ));
            }
        }
        RemoteOpKind::ModuleCommand {
            module,
            action,
            target,
            extra,
        } => {
            if default_script.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "未配置远端部署脚本路径，请先在环境配置中填写服务器部署脚本",
                ));
            }
            validate_remote_token(&module, "模块名")?;
            validate_remote_token(&action, "动作名")?;
            let mut parts = vec![
                shell_quote(default_script),
                shell_quote(module.trim()),
                shell_quote(action.trim()),
            ];
            if let Some(t) = target.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                validate_remote_token(t, "目标参数")?;
                parts.push(shell_quote(t));
            }
            if let Some(x) = extra.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                validate_remote_token(x, "附加参数")?;
                parts.push(shell_quote(x));
            }
            format!("{sp}{}", parts.join(" "))
        }
    };

    let ssh_args = build_ssh_args(server, creds, &remote_cmd);
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let lines_cb = Arc::clone(&lines);
    let (code, _) = run_remote_transport_cmd(
        &tools.ssh(),
        &ssh_args,
        server,
        creds,
        tools,
        scrubber,
        None,
        false,
        server.use_sudo,
        cancel,
        None,
        &move |l| {
            let cleaned = gitspace_domain::strip_ansi_and_control(&l);
            if let Ok(mut g) = lines_cb.lock() {
                g.push(cleaned);
            }
        },
    )?;
    let out = lines.lock().map(|g| g.clone()).unwrap_or_default();
    Ok((code, out))
}

#[cfg(test)]
mod batch1_tests {
    use super::*;

    #[test]
    fn expect_wrapper_script_enforces_security_invariants() {
        assert!(!EXPECT_WRAPPER_SCRIPT.contains("set timeout -1"));
        assert!(!EXPECT_WRAPPER_SCRIPT.contains("send -- \"yes\\r\""));
        assert!(EXPECT_WRAPPER_SCRIPT.contains("GITSPACE_EXPECT_SSH_AUTH"));
        assert!(EXPECT_WRAPPER_SCRIPT.contains("GITSPACE_EXPECT_MAX_SECS"));
        assert!(EXPECT_WRAPPER_SCRIPT.contains("exit 13"));
        assert!(EXPECT_WRAPPER_SCRIPT.contains("exit 124"));
    }

    #[test]
    fn wrap_remote_op_cmd_quotes_compound_cmds_under_sudo() {
        assert_eq!(
            wrap_remote_op_cmd("sudo -n ", "cd /app && ./status.sh", true),
            "sudo -n sh -c 'cd /app && ./status.sh'"
        );
        assert_eq!(
            wrap_remote_op_cmd("sudo -n ", "systemctl status app", true),
            "sudo -n systemctl status app"
        );
        assert_eq!(
            wrap_remote_op_cmd("", "cd /app && ./status.sh", false),
            "cd /app && ./status.sh"
        );
    }
}
