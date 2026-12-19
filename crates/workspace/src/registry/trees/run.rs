//! 已批准的初始化与安装。只接受结构化参数，无继承凭据、交互输入或拼接命令。

use super::*;
use std::{
    env,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// macOS 资源压力未知时也不发起新步骤。
fn resources() -> io::Result<()> {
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

/// 只从用户已有的绝对程序目录定位。不会因 PATH 中有当前目录而执行同名仓内程序。
pub(super) fn execute(cwd: &Path, workspace: &Path, args: &[String]) -> io::Result<()> {
    let (name, rest) = args
        .split_first()
        .ok_or_else(|| io::Error::other("缺少初始化程序"))?;
    if matches!(
        name.as_str(),
        "sh" | "zsh" | "bash" | "cmd" | "powershell" | "env" | "sudo"
    ) || name.contains(['/', '\\'])
    {
        return Err(io::Error::other("初始化只接受独立程序和分项参数"));
    }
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
    resources()?;
    let mut cmd = Command::new(binary);
    cmd.args(rest)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", env::join_paths(&dirs).map_err(io::Error::other)?)
        .env("CI", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("NODE_OPTIONS", "--max-old-space-size=4096")
        .env("JAVA_TOOL_OPTIONS", "-Xmx2g")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let start = Instant::now();
    let mut child = cmd.spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "程序 {name} 失败 · {status}，检查现场后可单步重试"
                )))
            };
        }
        let guard = resources();
        if guard.is_err() || start.elapsed() > Duration::from_secs(900) {
            #[cfg(unix)]
            let _ = Command::new("/bin/kill")
                .args(["-TERM", "--", &format!("-{}", child.id())])
                .status();
            let _ = child.kill();
            let _ = child.wait();
            guard?;
            return Err(io::Error::other("初始化超时，请核对实际结果"));
        }
        std::thread::sleep(Duration::from_millis(650));
    }
}
