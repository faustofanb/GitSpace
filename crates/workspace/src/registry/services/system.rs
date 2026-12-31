//! macOS 进程观测和 PTY 适配器。只持有本次启动留下的 Child，不从磁盘接管进程。
use super::*;
use gitspace_domain::services::Process;
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

/// 句柄跨视图存活。磁盘只持久化归属，不含输入、环境或日志。
struct Handle {
    child: Child,
    streams: Vec<Arc<Mutex<Vec<u8>>>>,
}
static HANDLES: LazyLock<Mutex<BTreeMap<Uuid, Handle>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// 直接使用已批准工具的绝对路径和独立参数，不通过 shell 拼接。
fn program(
    plan: &Launch,
    workspace: &Path,
    ops_prefs: &crate::OpsPrefs,
    cmd_policy: gitspace_domain::jobs::CommandPolicy,
    extra_allowed: &[String],
) -> io::Result<Command> {
    let mut cmd = run::command_with_policy(
        plan.cwd(),
        workspace,
        &plan.args(),
        ops_prefs,
        cmd_policy,
        extra_allowed,
    )?;
    if plan.instance().terminal {
        if !cfg!(target_os = "macos") {
            return Err(io::Error::other("当前平台没有已验证的 PTY 适配器"));
        }
        // macOS script 的 file 后接受独立 argv。禁用会话转录，不把输入写入文件。
        let mut pty = Command::new("/usr/bin/script");
        pty.args(["-q", "/dev/null"])
            .arg(cmd.get_program())
            .args(cmd.get_args())
            .current_dir(plan.cwd())
            .env_clear();
        for (k, v) in cmd.get_envs() {
            if let Some(v) = v {
                pty.env(k, v);
            }
        }
        pty.env("TERM", "dumb")
            .env_remove("CI")
            .stdin(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            pty.process_group(0);
        }
        cmd = pty;
    }
    if let Some(number) = plan.instance().port {
        cmd.env("PORT", number.to_string());
    }
    for (var, (_, port)) in &plan.instance().dependencies {
        cmd.env(var, format!("http://localhost:{port}"));
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    Ok(cmd)
}

/// 读取启动时刻及组号，查询失败时绝不据此发送信号。
fn process(pid: u32) -> io::Result<Option<Process>> {
    let output = Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "pgid=", "-o", "lstart="])
        .env("LC_ALL", "C")
        .output()?;
    if !output.status.success() {
        if output.status.code() == Some(1) && output.stderr.is_empty() {
            return Ok(None);
        }
        return Err(io::Error::other("无法核对系统进程表"));
    }
    let info = String::from_utf8_lossy(&output.stdout);
    let (group, start) = info
        .trim()
        .split_once(char::is_whitespace)
        .ok_or_else(|| io::Error::other("无法取得进程启动时间"))?;
    let group = group.parse().map_err(io::Error::other)?;
    let birth = start.trim().to_string();
    if birth.is_empty() {
        return Err(io::Error::other("缺少进程出生时间"));
    }
    Ok(Some(Process { pid, group, birth }))
}

/// 检查遗留成员。退出的父进程不意味着同组服务已经全部结束。
fn group_absent(group: u32) -> bool {
    Command::new("/bin/ps")
        .args(["-A", "-o", "pgid="])
        .output()
        .is_ok_and(|o| {
            o.status.success()
                && !o.stdout.is_empty()
                && !String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .any(|s| s.trim().parse() == Ok(group))
        })
}

/// 端口只向本机申请。运行前重新申请同一个号码，失败不尝试关闭监听者。
pub(super) fn reserve(port: u16) -> io::Result<TcpListener> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .map_err(|e| io::Error::other(format!("本机端口 {port} 不可用 · {e}")))
}

/// 确认 PTY 或服务的进程句柄、启动时间及组。失败时仅回收刚创建的子进程。
pub(super) fn spawn(
    plan: &Launch,
    workspace: &Path,
    ops_prefs: &crate::OpsPrefs,
    cmd_policy: gitspace_domain::jobs::CommandPolicy,
    extra_allowed: &[String],
) -> io::Result<Process> {
    let lease = plan.instance().port.map(reserve).transpose()?;
    let mut cmd = program(plan, workspace, ops_prefs, cmd_policy, extra_allowed)?;
    let mut live = HANDLES
        .lock()
        .map_err(|_| io::Error::other("进程表需要核对"))?;
    drop(lease);
    let mut child = cmd.spawn()?;
    let pid = child.id();
    let streams = [
        child.stdout.take().map(run::drain),
        child.stderr.take().map(run::drain),
    ]
    .into_iter()
    .flatten()
    .collect();
    let proc = match process(pid) {
        Ok(Some(p)) if p.group == pid => p,
        _ => {
            run::terminate(&mut child);
            return Err(io::Error::other("无法证明新进程归属，已停止本次启动"));
        }
    };
    live.insert(plan.instance().id, Handle { child, streams });
    Ok(proc)
}

/// 验证占用者属于本次进程组后才连接。只探测本机，不跟随跳转。
fn probe(it: &Instance, p: &Process) -> bool {
    if it.terminal {
        return true;
    }
    let Some(port) = it.port else { return false };
    let Ok(out) = Command::new("/usr/sbin/lsof")
        .args(["-nP", "-t", &format!("-iTCP:{port}"), "-sTCP:LISTEN"])
        .output()
    else {
        return false;
    };
    if !out.status.success()
        || out.stdout.is_empty()
        || !String::from_utf8_lossy(&out.stdout).lines().all(|id| {
            id.parse::<u32>()
                .is_ok_and(|pid| process(pid).is_ok_and(|v| v.is_some_and(|v| v.group == p.group)))
        })
    {
        return false;
    }
    let delay = Duration::from_millis(320);
    let Ok(mut stream) =
        TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), delay)
    else {
        return false;
    };
    if it.probe == "tcp" {
        return true;
    }
    if !gitspace_domain::services::probe(&it.probe) {
        return false;
    }
    let Some(path) = it.probe.strip_prefix("http:") else {
        return false;
    };
    let mut data = [0; 128];
    if stream.set_read_timeout(Some(delay)).is_err()
        || stream.set_write_timeout(Some(delay)).is_err()
        || write!(
            stream,
            "GET {path} HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )
        .is_err()
    {
        return false;
    }
    if stream.read_exact(&mut data[..12]).is_err() {
        return false;
    }
    let response = String::from_utf8_lossy(&data[..12]);
    response.starts_with("HTTP/")
        && response.split_whitespace().nth(1).is_some_and(|s| {
            s.parse::<u16>()
                .is_ok_and(|code| (200..300).contains(&code))
        })
}

/// 读取活动输出快照，剔除敏感行。关窗不发送任何输入。
pub(super) fn lines(id: Uuid) -> Vec<String> {
    let mut lines = vec![];
    if let Ok(map) = HANDLES.lock()
        && let Some(h) = map.get(&id)
    {
        for bytes in &h.streams {
            if let Ok(raw) = bytes.lock() {
                lines.extend(
                    String::from_utf8_lossy(&raw)
                        .lines()
                        .filter_map(run::safe_line),
                );
            }
        }
    }
    lines.drain(..lines.len().saturating_sub(100));
    lines
}

/// 真实退出与归属不明必须区分，外部进程占用同一 PID 不能继承控制权。
pub(super) fn observe(it: &Instance) -> io::Result<View> {
    let mut instance = it.clone();
    let mut owned = false;
    let mut healthy = false;
    let mut note = "缺少进程凭据，待核对";
    let lines = lines(it.id);
    if let Some(p) = &it.process {
        let child = {
            let mut map = HANDLES
                .lock()
                .map_err(|_| io::Error::other("进程表不可用"))?;
            if let Some(handle) = map.get_mut(&it.id) {
                if handle.child.try_wait()?.is_some() {
                    map.remove(&it.id);
                    None
                } else {
                    Some(handle.child.id())
                }
            } else {
                None
            }
        };
        let actual = process(p.pid)?;
        owned = it.owned(actual.as_ref(), child);
        if owned {
            healthy = probe(it, p);
            note = if it.terminal {
                "交互 PTY"
            } else if healthy {
                "探针通过"
            } else {
                "进程存活 · 探针未通过"
            };
        } else if actual.as_ref() != Some(p) && group_absent(p.group) {
            instance.ended = true;
            note = "进程已退出";
        } else {
            note = "句柄丢失或仍有同组进程 · 仅核查"
        }
    }
    Ok(View {
        instance,
        owned,
        healthy,
        lines,
        note: note.into(),
    })
}

/// 发送前再次核实同一 Child，拒绝旧标签、其他轮次以及脚本自动代输。
pub(super) fn send(it: &Instance, line: &str) -> io::Result<()> {
    if !it.terminal || line.len() > 2048 || line.chars().any(char::is_control) {
        return Err(io::Error::other("只接受单行终端输入"));
    }
    let mut live = HANDLES
        .lock()
        .map_err(|_| io::Error::other("会话表不可用"))?;
    let h = live
        .get_mut(&it.id)
        .ok_or_else(|| io::Error::other("无可交互的会话"))?;
    let pid = h.child.id();
    if h.child.try_wait()?.is_some() || !it.owned(process(pid)?.as_ref(), Some(pid)) {
        return Err(io::Error::other("终端已退出或进程归属变化"));
    }
    let stdin = h
        .child
        .stdin
        .as_mut()
        .ok_or_else(|| io::Error::other("无可写的终端"))?;
    writeln!(stdin, "{line}")?;
    stdin.flush()
}

/// 只对原活跃进程组发送 TERM。拒绝按端口查杀或强停不响应的进程。
pub(super) fn stop(it: &Instance) -> io::Result<()> {
    let mut map = HANDLES.lock().map_err(|_| io::Error::other("会话不可用"))?;
    let h = map
        .get_mut(&it.id)
        .ok_or_else(|| io::Error::other("无进程句柄"))?;
    let pid = h.child.id();
    if h.child.try_wait()?.is_some() || !it.owned(process(pid)?.as_ref(), Some(pid)) {
        return Err(io::Error::other("进程归属已变化"));
    }
    if !Command::new("/bin/kill")
        .args(["-TERM", &format!("-{pid}")])
        .status()?
        .success()
    {
        return Err(io::Error::other("原组未接受停止请求"));
    }
    h.child.stdin.take();
    Ok(())
}
