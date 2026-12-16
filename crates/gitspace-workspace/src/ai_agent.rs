//! Configurable AI / Agent Engine registry, local installation detection, and execution helpers.
//!
//! Supports first-class coding agents (`codex`, `antigravity`/`agy`, `dsh`, `claude`, `opencode`)
//! as well as arbitrary user-defined CLI or desktop agents, with safe background execution.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::apps::{open_path_with_app, run_command_in_external_terminal};
use crate::settings::{AiAgentLaunchMode, AiAgentProfile};

/// Runtime detection summary for a configured AI / Agent profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedAgent {
    pub profile: AiAgentProfile,
    pub available: bool,
    pub resolved_path: Option<String>,
}

fn search_dirs_for_cli() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(path_var) = std::env::var("PATH") {
        for p in std::env::split_paths(&path_var) {
            if !p.as_os_str().is_empty() {
                dirs.push(p);
            }
        }
    }
    let home = std::env::var("HOME").unwrap_or_default();
    for extra in [
        "/opt/homebrew/bin".to_string(),
        "/usr/local/bin".to_string(),
        format!("{home}/.local/bin"),
        format!("{home}/.cargo/bin"),
        format!("{home}/.npm-global/bin"),
        format!("{home}/.volta/bin"),
        format!("{home}/.nvm/current/bin"),
        format!("{home}/.bun/bin"),
    ] {
        let pb = PathBuf::from(extra);
        if !dirs.contains(&pb) {
            dirs.push(pb);
        }
    }
    dirs
}

/// Resolve whether an agent command or macOS `.app` bundle is available on this machine.
pub fn resolve_agent_executable(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    if trimmed.starts_with('/') || trimmed.ends_with(".app") {
        if p.exists() {
            return Some(trimmed.to_string());
        }
        let app_candidate = PathBuf::from("/Applications").join(trimmed);
        if app_candidate.exists() {
            return Some(app_candidate.to_string_lossy().to_string());
        }
        return None;
    }
    // Check PATH & common macOS CLI install directories.
    for dir in search_dirs_for_cli() {
        let cand = dir.join(trimmed);
        if cand.is_file() {
            return Some(cand.to_string_lossy().to_string());
        }
    }
    // Check macOS `/Applications/<Name>.app` fallback for desktop agents like Antigravity.
    for app_name in [format!("{trimmed}.app"), format!("{}.app", capitalize_first(trimmed))] {
        let app_path = PathBuf::from("/Applications").join(&app_name);
        if app_path.exists() {
            return Some(app_path.to_string_lossy().to_string());
        }
    }
    None
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Inspect all configured agents and attach local availability metadata.
pub fn detect_configured_agents(profiles: &[AiAgentProfile]) -> Vec<DetectedAgent> {
    profiles
        .iter()
        .map(|p| {
            let resolved = resolve_agent_executable(&p.command);
            DetectedAgent {
                profile: p.clone(),
                available: resolved.is_some(),
                resolved_path: resolved,
            }
        })
        .collect()
}

/// Validate the command and arguments entered in settings without launching the agent.
/// Installation is optional: a login shell or another machine may resolve the name later.
pub fn validate_agent_launch(profile: &AiAgentProfile) -> Result<(), &'static str> {
    let command = profile.command.trim();
    if command.is_empty() || command.contains(['\0', '\n', '\r']) {
        return Err("请填写单行命令或应用路径");
    }
    if profile.mode == AiAgentLaunchMode::DesktopApp {
        // Desktop launches pass the directory directly, not the stored CLI template.
        return Ok(());
    }
    if command.ends_with(".app") {
        return Err("打开 .app 请选「桌面应用」");
    }
    if !command.contains('/') && command.contains(char::is_whitespace) {
        return Err("命令只填程序名，启动参数请分开填写");
    }
    let args = profile.args_template.trim();
    if args.contains(['\0', '\n', '\r']) {
        return Err("启动参数须写在一行内");
    }
    if split_template_args(args).1.is_some() {
        return Err("请补齐启动参数中的引号");
    }
    if profile.mode == AiAgentLaunchMode::CliPrompt && !args.is_empty() && !args.contains("{prompt}") {
        return Err("CLI 参数须包含 {prompt}，或留空以直接传入提示词");
    }
    Ok(())
}

/// Render an interactive shell command line for launching `profile` on `target_dir` with optional `prompt`.
pub fn format_agent_command_line(
    profile: &AiAgentProfile,
    target_dir: &Path,
    prompt: Option<&str>,
) -> String {
    let bin = resolve_agent_executable(&profile.command)
        .unwrap_or_else(|| profile.command.trim().to_string());
    let path_str = target_dir.to_string_lossy();
    let escaped_path = shell_single_quote(&path_str);
    let prompt_clean = prompt.unwrap_or("").trim();
    let escaped_prompt = shell_single_quote(prompt_clean);

    let tpl = profile.args_template.trim();
    if tpl.is_empty() {
        return shell_single_quote(&bin);
    }

    let args = if prompt_clean.is_empty() {
        // Strip `--prompt {prompt}` / `-p {prompt}` / bare `{prompt}` gracefully when launching bare session.
        tpl.replace("\"{prompt}\"", "")
            .replace("'{prompt}'", "")
            .replace("{prompt}", "")
            .replace("\"{path}\"", &escaped_path)
            .replace("{path}", &escaped_path)
            .split_whitespace()
            .filter(|tok| *tok != "-p" && *tok != "--prompt")
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        tpl.replace("\"{prompt}\"", &escaped_prompt)
            .replace("'{prompt}'", &escaped_prompt)
            .replace("{prompt}", &escaped_prompt)
            .replace("\"{path}\"", &escaped_path)
            .replace("{path}", &escaped_path)
    };

    if args.trim().is_empty() {
        shell_single_quote(&bin)
    } else {
        format!("{} {}", shell_single_quote(&bin), args.trim())
    }
}

/// Execute a headless CLI prompt through `profile` inside `cwd` and capture its UTF-8 stdout.
pub fn run_agent_prompt_cli(
    profile: &AiAgentProfile,
    cwd: &Path,
    prompt: &str,
) -> Result<String, String> {
    let resolved = resolve_agent_executable(&profile.command)
        .ok_or_else(|| format!("未检测到 Agent 可执行程序：{}", profile.command))?;
    if resolved.ends_with(".app") {
        return Err(format!("{} 为桌面应用模式，不支持无头命令行输出", profile.name));
    }

    let tpl = profile.args_template.trim();
    let path_str = cwd.to_string_lossy().to_string();
    let raw_args: Vec<String> = if tpl.is_empty() {
        vec![prompt.to_string()]
    } else {
        // Keep accepting previously persisted templates; only new edits require balanced quotes.
        split_template_args(tpl)
            .0
            .into_iter()
            .map(|tok| {
                tok.replace("{prompt}", prompt)
                    .replace("{path}", &path_str)
            })
            .collect()
    };

    let mut cmd = Command::new(&resolved);
    cmd.current_dir(cwd).args(&raw_args);
    // Ensure full user login-shell PATH + common Homebrew/user bins are visible in child PATH.
    let mut path_parts: Vec<String> = crate::git_cmd::login_shell_path()
        .split(':')
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .collect();
    for dir in search_dirs_for_cli() {
        let s = dir.to_string_lossy().to_string();
        if !path_parts.iter().any(|p| p == &s) {
            path_parts.push(s);
        }
    }
    cmd.env("PATH", path_parts.join(":"));

    let output = cmd
        .output()
        .map_err(|e| format!("启动 {} 失败：{e}", profile.name))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let brief: String = stderr.chars().take(180).collect();
        return Err(format!("{} 返回非零退出码：{brief}", profile.name));
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        return Err(format!("{} 返回空内容", profile.name));
    }
    Ok(stdout)
}

/// Launch a configured AI / Agent on `target_dir` (either as desktop app or in external terminal).
pub fn launch_agent_externally(
    profile: &AiAgentProfile,
    target_dir: &Path,
    prompt: Option<&str>,
    external_terminal_app: &str,
) -> Result<String, String> {
    match profile.mode {
        AiAgentLaunchMode::DesktopApp => {
            let app = resolve_agent_executable(&profile.command)
                .unwrap_or_else(|| profile.command.clone());
            open_path_with_app(&app, target_dir)
                .map_err(|e| format!("启动 {} 失败：{e}", profile.name))?;
            Ok(format!("已在 {} 中打开 {}", profile.name, target_dir.display()))
        }
        AiAgentLaunchMode::InteractiveTerminal | AiAgentLaunchMode::CliPrompt => {
            let cmd_line = format_agent_command_line(profile, target_dir, prompt);
            let term = if external_terminal_app.trim().is_empty() {
                "Terminal"
            } else {
                external_terminal_app.trim()
            };
            run_command_in_external_terminal(term, target_dir, Some(&profile.name), Some(&cmd_line))
                .map_err(|e| format!("在终端启动 {} 失败：{e}", profile.name))?;
            Ok(format!("已在 {term} 中启动 {}", profile.name))
        }
    }
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Return parsed CLI tokens and any unmatched opening quote for form validation.
fn split_template_args(input: &str) -> (Vec<String>, Option<char>) {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    (out, quote)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every shipped preset, including the desktop template, remains editable.
    #[test]
    fn validates_default_agent_launches() {
        for profile in AiAgentProfile::default_profiles() {
            assert_eq!(validate_agent_launch(&profile), Ok(()), "{}", profile.id);
        }
    }

    /// An empty CLI template passes the prompt directly; a custom one must place it.
    #[test]
    fn validates_agent_launch_by_mode() {
        let mut profile = AiAgentProfile {
            id: "local".into(),
            name: "Local".into(),
            command: "/path with spaces/local".into(),
            args_template: String::new(),
            mode: AiAgentLaunchMode::CliPrompt,
            enabled: true,
        };
        assert_eq!(validate_agent_launch(&profile), Ok(()));
        profile.args_template = "--cwd '{path}'".into();
        assert!(validate_agent_launch(&profile).is_err());
        profile.mode = AiAgentLaunchMode::InteractiveTerminal;
        assert_eq!(validate_agent_launch(&profile), Ok(()));
        profile.args_template = "--cwd '{path}".into();
        assert!(validate_agent_launch(&profile).is_err());
        profile.args_template.clear();
        profile.command = "local --flag".into();
        assert!(validate_agent_launch(&profile).is_err());
        profile.command = "Local.app".into();
        assert!(validate_agent_launch(&profile).is_err());
        profile.mode = AiAgentLaunchMode::DesktopApp;
        assert_eq!(validate_agent_launch(&profile), Ok(()));
        profile.command.clear();
        assert!(validate_agent_launch(&profile).is_err());
    }
}
