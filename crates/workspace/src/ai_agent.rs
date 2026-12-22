//! 第三方 AI Agent 配置、自动探测、本机配置导入与安全调用引擎。
//! 同时支持本机 CLI Agent（如 Claude Code、Codex CLI、Gemini CLI、OpenCode、Aider 或自定义可执行程序）
//! 与 OpenAI Chat Completions / OpenAI Responses / Anthropic Messages HTTP 接口；
//! CLI 调用自动继承交互式登录 Shell 与 `mise` 工具链环境（含 `PATH`、代理与相关变量），
//! API Key 优先读环境变量（含交互式登录 Shell 回退），落盘配置强制 Unix `0600`，绝不写入命令行或日志。

use crate::cicd::{
    CicdToolchainConfig, build_effective_toolchain_env, build_effective_toolchain_env_for_dir,
    resolve_executable_in_path, resolve_shell_env_var,
};
use crate::registry::{LocalRegistry, read_json, require_directory, write_json};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

/// 第三方 AI Agent 接入类型。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiAgentKind {
    /// 本机 CLI 工具（结构化传参，不经过 shell）。
    #[default]
    Cli,
    /// OpenAI 兼容 Chat Completions 接口（`/chat/completions`）。
    OpenAiCompat,
    /// OpenAI Responses 接口（`/responses`）。
    OpenAiResponses,
    /// Anthropic Messages 接口（`/v1/messages`）。
    AnthropicMessages,
}

impl AiAgentKind {
    /// 简短中文/协议标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Cli => "CLI",
            Self::OpenAiCompat => "OpenAI Chat",
            Self::OpenAiResponses => "OpenAI Responses",
            Self::AnthropicMessages => "Anthropic",
        }
    }
}

/// 单个第三方 AI Agent 配置档案。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiAgentProfile {
    /// 稳定标识。
    pub id: String,
    /// 界面显示名称。
    pub name: String,
    /// 接入方式。
    #[serde(default)]
    pub kind: AiAgentKind,
    /// CLI 程序名或绝对路径（`Cli` 模式）。
    #[serde(default)]
    pub command: String,
    /// CLI 参数模板（支持 `{prompt}` 与 `{output_file}` 占位符）。
    #[serde(default)]
    pub args: Vec<String>,
    /// 是否通过标准输入传入 Prompt（避免超长 diff 超过命令行长度上限）。
    #[serde(default = "default_true")]
    pub pass_via_stdin: bool,
    /// HTTP 接口地址（如 `http://127.0.0.1:11434/v1` 或 `https://api.openai.com/v1`）。
    #[serde(default)]
    pub base_url: String,
    /// 模型名称。
    #[serde(default)]
    pub model: String,
    /// 推荐：存放 API Key 的环境变量名（如 `OPENAI_API_KEY`）。
    #[serde(default)]
    pub api_key_env: String,
    /// 可选：直接保存的 API Key（文件权限 `0600`，绝不写入日志或命令行参数）。
    #[serde(default)]
    pub api_key: String,
    /// 单条 Agent 附加环境变量（例如代理地址、自定义 `CODEX_HOME` 等）。
    #[serde(default)]
    pub extra_env: BTreeMap<String, String>,
    /// 单次调用超时时间（秒）。
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// 是否为用户自定义条目。
    #[serde(default)]
    pub custom: bool,
}

fn default_true() -> bool {
    true
}

fn default_timeout() -> u64 {
    90
}

fn default_schema_version() -> u32 {
    1
}

/// 默认中文多行提交说明生成提示词。
pub fn default_commit_prompt() -> String {
    "请根据下方 Git 变更生成一条符合 Conventional Commits 规范的中文提交说明。\n\
     要求：\n\
     1. 第一行格式为 `<type>(<可选范围>): <简短中文主题>`（type 取 feat/fix/refactor/docs/chore/test/perf），不超过 50 字。\n\
     2. 若涉及多项改动，空一行后用 `- ` 列出 2~5 条简洁中文要点说明。\n\
     3. 只输出最终提交说明正文，不要包含任何解释、前后缀或 Markdown 代码块围栏。"
        .to_owned()
}

/// 全局共享的第三方 AI Agent 配置（`<app_data_root>/ai-agents.json`，`0600`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiAgentsConfig {
    /// 结构版本。
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 默认调用的 Agent ID。
    #[serde(default)]
    pub default_agent: Option<String>,
    /// 自定义提交说明生成提示词。
    #[serde(default = "default_commit_prompt")]
    pub commit_prompt: String,
    /// 用户自定义或覆写的 Agent 列表。
    #[serde(default)]
    pub agents: Vec<AiAgentProfile>,
}

impl Default for AiAgentsConfig {
    /// 返回默认配置（运行时自动合并本机只读探测到的 CLI Agent）。
    fn default() -> Self {
        Self {
            schema_version: 1,
            default_agent: None,
            commit_prompt: default_commit_prompt(),
            agents: Vec::new(),
        }
    }
}

impl LocalRegistry {
    /// AI Agent 全局配置文件路径。
    pub fn ai_agents_path(&self) -> PathBuf {
        self.directory().join("ai-agents.json")
    }

    /// 读取第三方 AI Agent 配置；缺失或损坏时回退默认值。
    pub fn load_ai_agents(&self) -> io::Result<AiAgentsConfig> {
        let path = self.ai_agents_path();
        if require_directory(self.directory()).is_err() {
            return Ok(AiAgentsConfig::default());
        }
        match read_json::<AiAgentsConfig>(&path) {
            Ok(mut cfg) if cfg.schema_version == 1 => {
                if cfg.commit_prompt.trim().is_empty() {
                    cfg.commit_prompt = default_commit_prompt();
                }
                Ok(cfg)
            }
            Ok(_) | Err(_) => Ok(AiAgentsConfig::default()),
        }
    }

    /// 原子保存第三方 AI Agent 配置，并在 Unix 上强制设置 `0600` 权限保护密钥。
    pub fn save_ai_agents(&self, cfg: &AiAgentsConfig) -> io::Result<()> {
        if !self.directory().exists() {
            std::fs::create_dir_all(self.directory())?;
        }
        let mut clean = cfg.clone();
        clean.schema_version = 1;
        let path = self.ai_agents_path();
        write_json(&path, &clean, true)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}

/// 复用工具链环境装配（交互式登录 Shell + `mise` + Homebrew + Node 常见目录）只读查找可执行文件。
fn find_cli_binary(name: &str) -> Option<PathBuf> {
    let mut cfg = CicdToolchainConfig::default();
    if let Some(home) = dirs::home_dir() {
        cfg.extra_path_dirs
            .push(home.join(".npm-global/bin").display().to_string());
    }
    let (effective_path, _) = build_effective_toolchain_env(&cfg, &[]);
    let resolved = resolve_executable_in_path(name, &effective_path);
    let path = PathBuf::from(&resolved);
    if path.is_file() { Some(path) } else { None }
}

/// CLI 语义化版本元组：`(major, minor, patch, is_stable, prerelease_nums)`。
type CliSemver = (u64, u64, u64, bool, Vec<u64>);

/// 解析 CLI `--version` 输出中的语义化版本（如 `codex-cli 0.179.0-alpha.5.1`）。
/// 返回 `(major, minor, patch, is_stable, prerelease_nums)`，用于比较新旧：
/// 同 `X.Y.Z` 时正式版高于预发布版。
fn parse_cli_semver(output: &str) -> Option<CliSemver> {
    for raw in output.split_whitespace() {
        let token = raw.trim_start_matches(|c: char| !c.is_ascii_digit());
        if token.is_empty() {
            continue;
        }
        let (core, pre) = match token.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (token, None),
        };
        let mut parts = core.split('.');
        let (Some(maj_s), Some(min_s), Some(pat_s)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Ok(maj), Ok(min), Ok(pat)) = (
            maj_s.parse::<u64>(),
            min_s.parse::<u64>(),
            pat_s
                .trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u64>(),
        ) else {
            continue;
        };
        let is_stable = pre.is_none();
        let pre_nums = pre
            .map(|p| {
                p.split(['.', '-'])
                    .filter_map(|seg| seg.parse::<u64>().ok())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        return Some((maj, min, pat, is_stable, pre_nums));
    }
    None
}

/// 在给定超时时间内执行只读探测命令并读取其合并输出（无 shell 拼接）。
fn probe_cli_output(bin: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let so_t = child.stdout.take().map(|so| {
        let b = Arc::clone(&stdout_buf);
        std::thread::spawn(move || {
            let mut raw = Vec::new();
            let _ = so.take(64 * 1024).read_to_end(&mut raw);
            if let Ok(mut g) = b.lock() {
                *g = raw;
            }
        })
    });
    let se_t = child.stderr.take().map(|se| {
        let b = Arc::clone(&stderr_buf);
        std::thread::spawn(move || {
            let mut raw = Vec::new();
            let _ = se.take(64 * 1024).read_to_end(&mut raw);
            if let Ok(mut g) = b.lock() {
                *g = raw;
            }
        })
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(30)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(t) = so_t {
                    let _ = t.join();
                }
                if let Some(t) = se_t {
                    let _ = t.join();
                }
                return None;
            }
        }
    };
    if let Some(t) = so_t {
        let _ = t.join();
    }
    if let Some(t) = se_t {
        let _ = t.join();
    }
    if !status.success() {
        return None;
    }
    let out = stdout_buf
        .lock()
        .map(|g| String::from_utf8_lossy(&g).into_owned())
        .unwrap_or_default();
    let err = stderr_buf
        .lock()
        .map(|g| String::from_utf8_lossy(&g).into_owned())
        .unwrap_or_default();
    let combined = format!("{out}\n{err}");
    if combined.trim().is_empty() {
        None
    } else {
        Some(combined)
    }
}

/// 进程级缓存：动态探测本机最新版本的 `codex` 可执行文件（同时检查 PATH 与桌面端内置 CLI，无硬编码个人路径）。
fn find_newest_codex_binary() -> Option<PathBuf> {
    static CACHED: OnceLock<Option<PathBuf>> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            let mut candidates = Vec::<PathBuf>::new();
            if let Some(p) = find_cli_binary("codex") {
                candidates.push(p);
            }
            let mut app_bundles = Vec::<PathBuf>::new();
            for app in ["ChatGPT.app", "Codex.app"] {
                app_bundles.push(PathBuf::from("/Applications").join(app));
                if let Some(home) = dirs::home_dir() {
                    app_bundles.push(home.join("Applications").join(app));
                }
            }
            #[cfg(target_os = "macos")]
            {
                if let Some(out) = probe_cli_output(
                    Path::new("/usr/bin/mdfind"),
                    &["kMDItemCFBundleIdentifier == 'com.openai.chat' || kMDItemCFBundleIdentifier == 'com.openai.codex'"],
                    Duration::from_millis(1500),
                ) {
                    for line in out.lines() {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() && trimmed.ends_with(".app") {
                            app_bundles.push(PathBuf::from(trimmed));
                        }
                    }
                }
            }
            for bundle in app_bundles {
                for rel in [
                    "Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
                    "Contents/Resources/codex",
                ] {
                    let bin = bundle.join(rel);
                    if bin.is_file() {
                        candidates.push(bin);
                    }
                }
            }
            let mut seen = std::collections::BTreeSet::<PathBuf>::new();
            let mut unique = Vec::new();
            for c in candidates {
                let key = std::fs::canonicalize(&c).unwrap_or_else(|_| c.clone());
                if seen.insert(key) {
                    unique.push(c);
                }
            }
            if unique.len() <= 1 {
                return unique.into_iter().next();
            }
            let mut best: Option<(Option<CliSemver>, PathBuf)> = None;
            for cand in unique {
                let ver = probe_cli_output(&cand, &["--version"], Duration::from_millis(1500))
                    .and_then(|s| parse_cli_semver(&s));
                let replace = match &best {
                    None => true,
                    Some((cur_ver, _)) => ver > *cur_ver,
                };
                if replace {
                    best = Some((ver, cand));
                }
            }
            best.map(|(_, p)| p)
        })
        .clone()
}

/// 从 CLI 的 `stderr`/`stdout` 中完整提取错误原因（跳过 `rmcp::transport::worker` 等 MCP 噪音，不截断）。
fn summarize_cli_failure(stderr: &str, stdout: &str) -> String {
    let is_noise = |line: &str| -> bool {
        let t = line.trim();
        t.is_empty()
            || t.starts_with("--------")
            || t.contains("rmcp::transport::worker")
            || t.contains("codex_mcp_startup")
            || t.to_ascii_lowercase().starts_with("warning:")
    };
    let clean_err = gitspace_domain::strip_ansi_and_control(stderr);
    let clean_out = gitspace_domain::strip_ansi_and_control(stdout);
    let extract_json_error = |src: &str| -> Option<String> {
        for line in src.lines().rev() {
            let trimmed = line.trim();
            if is_noise(trimmed) {
                continue;
            }
            let payload = trimmed
                .find("ERROR:")
                .map(|idx| trimmed[idx + "ERROR:".len()..].trim())
                .unwrap_or(trimmed);
            if let Some(json_start) = payload.find('{')
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&payload[json_start..])
            {
                if let Some(msg) = val
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(msg.to_owned());
                }
                if let Some(msg) = val
                    .get("message")
                    .and_then(|m| m.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(msg.to_owned());
                }
            }
        }
        None
    };
    if let Some(msg) = extract_json_error(&clean_err).or_else(|| extract_json_error(&clean_out)) {
        return msg;
    }
    let collect_non_noise = |src: &str| -> String {
        src.lines()
            .map(str::trim_end)
            .filter(|l| !is_noise(l))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let err_lines = collect_non_noise(&clean_err);
    let out_lines = collect_non_noise(&clean_out);
    match (err_lines.is_empty(), out_lines.is_empty()) {
        (false, true) => err_lines,
        (true, false) => out_lines,
        (false, false) => {
            if err_lines.contains(&out_lines) {
                err_lines
            } else if out_lines.contains(&err_lines) {
                out_lines
            } else {
                format!("{err_lines}\n{out_lines}")
            }
        }
        (true, true) => {
            let e = clean_err.trim();
            let o = clean_out.trim();
            match (e.is_empty(), o.is_empty()) {
                (false, true) => e.to_owned(),
                (true, false) => o.to_owned(),
                (false, false) => format!("{e}\n{o}"),
                (true, true) => String::new(),
            }
        }
    }
}

/// 只读探测本机已安装的常见第三方 AI Agent CLI。
pub fn detect_installed_cli_agents() -> Vec<AiAgentProfile> {
    let specs: &[(&str, &str, &str, &[&str], bool)] = &[
        (
            "claude",
            "Claude Code",
            "claude",
            &["-p", "--output-format", "text", "--no-session-persistence"],
            true,
        ),
        (
            "codex",
            "Codex CLI",
            "codex",
            &[
                "exec",
                "--ephemeral",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "--color",
                "never",
                "-c",
                "approval_policy=\"never\"",
                "-c",
                "model_reasoning_effort=\"low\"",
                "-o",
                "{output_file}",
                "-",
            ],
            true,
        ),
        ("gemini", "Gemini CLI", "gemini", &["-p", "{prompt}"], false),
        (
            "opencode",
            "OpenCode",
            "opencode",
            &["run", "{prompt}"],
            false,
        ),
        (
            "aider",
            "Aider",
            "aider",
            &["--no-git", "--message", "{prompt}"],
            false,
        ),
    ];
    let mut found = Vec::new();
    for (id, name, bin, args, stdin) in specs {
        let resolved = if *id == "codex" {
            find_newest_codex_binary()
        } else {
            find_cli_binary(bin)
        };
        if let Some(path) = resolved {
            found.push(AiAgentProfile {
                id: (*id).to_owned(),
                name: (*name).to_owned(),
                kind: AiAgentKind::Cli,
                command: path.display().to_string(),
                args: args.iter().map(|s| (*s).to_owned()).collect(),
                pass_via_stdin: *stdin,
                base_url: String::new(),
                model: String::new(),
                api_key_env: String::new(),
                api_key: String::new(),
                extra_env: BTreeMap::new(),
                timeout_secs: default_timeout(),
                custom: false,
            });
        }
    }
    found
}

/// 合并已探测 CLI 与用户自定义 Agent（同 ID 时自定义优先）。
pub fn merge_available_agents(cfg: &AiAgentsConfig) -> Vec<AiAgentProfile> {
    let mut list = detect_installed_cli_agents();
    for custom in &cfg.agents {
        if let Some(pos) = list.iter().position(|a| a.id == custom.id) {
            list[pos] = custom.clone();
        } else {
            list.push(custom.clone());
        }
    }
    list
}

/// 解析当前生效的默认 Agent（优先 `default_agent`，否则取第一个可用项）。
pub fn resolve_default_agent(cfg: &AiAgentsConfig) -> Option<AiAgentProfile> {
    let all = merge_available_agents(cfg);
    if let Some(def_id) = cfg.default_agent.as_deref()
        && let Some(hit) = all.iter().find(|a| a.id == def_id)
    {
        return Some(hit.clone());
    }
    all.into_iter().next()
}

/// 生成规范自定义 Agent ID。
pub fn make_agent_id(name: &str) -> String {
    let mut slug = String::from("agent-");
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && slug.len() > 6 {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_end_matches('-');
    if trimmed.len() <= 6 {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("agent-{ts}")
    } else {
        trimmed.to_owned()
    }
}

/// 从文件弹窗选中的 CLI 程序路径生成默认 `AiAgentProfile`。
pub fn infer_cli_agent_from_path(path: &Path) -> AiAgentProfile {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("自定义 Agent")
        .trim()
        .to_owned();
    let lower = name.to_ascii_lowercase();
    let (args, pass_via_stdin) = if lower.contains("claude") {
        (
            vec![
                "-p".into(),
                "--output-format".into(),
                "text".into(),
                "--no-session-persistence".into(),
            ],
            true,
        )
    } else if lower.contains("codex") {
        (
            vec![
                "exec".into(),
                "--ephemeral".into(),
                "--skip-git-repo-check".into(),
                "--sandbox".into(),
                "read-only".into(),
                "--color".into(),
                "never".into(),
                "-o".into(),
                "{output_file}".into(),
                "-".into(),
            ],
            true,
        )
    } else if lower.contains("gemini") {
        (vec!["-p".into(), "{prompt}".into()], false)
    } else if lower.contains("opencode") {
        (vec!["run".into(), "{prompt}".into()], false)
    } else {
        (Vec::new(), true)
    };
    AiAgentProfile {
        id: make_agent_id(&name),
        name,
        kind: AiAgentKind::Cli,
        command: path.display().to_string(),
        args,
        pass_via_stdin,
        base_url: String::new(),
        model: String::new(),
        api_key_env: String::new(),
        api_key: String::new(),
        extra_env: BTreeMap::new(),
        timeout_secs: default_timeout(),
        custom: true,
    }
}

/// 剥离 TOML 字符串值首尾引号并跳过行尾注释。
fn parse_toml_string_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        let mut out = String::new();
        let mut escaped = false;
        for ch in rest.chars() {
            if escaped {
                match ch {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    other => out.push(other),
                }
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                return Some(out);
            } else {
                out.push(ch);
            }
        }
        None
    } else if let Some(rest) = trimmed.strip_prefix('\'') {
        let end = rest.find('\'')?;
        Some(rest[..end].to_owned())
    } else {
        None
    }
}

/// 只读解析本机 Codex (`config.toml` + `auth.json`) 与 Claude (`settings.json`) 配置为 API Agent 档案。
/// 绝不修改原配置文件，也不打印或记录任何凭据内容。
pub fn import_agents_from_local_cli_configs() -> Vec<AiAgentProfile> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let codex_dir = std::env::var_os("CODEX_HOME")
        .or_else(|| resolve_shell_env_var("CODEX_HOME").map(Into::into))
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"));
    let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .or_else(|| resolve_shell_env_var("CLAUDE_CONFIG_DIR").map(Into::into))
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"));
    import_agents_from_dirs(&codex_dir, &claude_dir)
}

/// 从指定目录只读导入 Codex 与 Claude 配置（与真实用户目录解耦，便于单元测试）。
fn import_agents_from_dirs(codex_dir: &Path, claude_dir: &Path) -> Vec<AiAgentProfile> {
    let mut imported = Vec::new();

    // 1. 解析 Claude Code settings.json
    let claude_settings = claude_dir.join("settings.json");
    if let Ok(val) = read_json::<serde_json::Value>(&claude_settings) {
        let env_obj = val.get("env").and_then(|v| v.as_object());
        let base_url = env_obj
            .and_then(|e| e.get("ANTHROPIC_BASE_URL"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_owned();
        let auth_token = env_obj
            .and_then(|e| e.get("ANTHROPIC_AUTH_TOKEN"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_owned();
        let api_key_raw = env_obj
            .and_then(|e| e.get("ANTHROPIC_API_KEY"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_owned();
        let model = val
            .get("model")
            .and_then(|v| v.as_str())
            .or_else(|| {
                env_obj
                    .and_then(|e| e.get("ANTHROPIC_MODEL"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("claude-sonnet-4-20250514")
            .trim()
            .to_owned();

        let (api_key_env, api_key) = if !auth_token.is_empty() {
            ("ANTHROPIC_AUTH_TOKEN".to_owned(), auth_token)
        } else if !api_key_raw.is_empty() {
            ("ANTHROPIC_API_KEY".to_owned(), api_key_raw)
        } else {
            (String::new(), String::new())
        };

        if !base_url.is_empty() || !api_key.is_empty() {
            let url = if base_url.is_empty() {
                "https://api.anthropic.com".to_owned()
            } else {
                base_url
            };
            imported.push(AiAgentProfile {
                id: "import-claude-settings".to_owned(),
                name: "Claude API (本机配置)".to_owned(),
                kind: AiAgentKind::AnthropicMessages,
                command: String::new(),
                args: Vec::new(),
                pass_via_stdin: false,
                base_url: url,
                model: if model.is_empty() {
                    "claude-sonnet-4-20250514".to_owned()
                } else {
                    model
                },
                api_key_env,
                api_key,
                extra_env: BTreeMap::new(),
                timeout_secs: default_timeout(),
                custom: true,
            });
        }
    }

    // 2. 解析 Codex config.toml + auth.json
    let codex_toml_path = codex_dir.join("config.toml");
    if let Ok(raw_toml) = std::fs::read_to_string(&codex_toml_path) {
        let mut section = String::new();
        let mut top_model = String::new();
        let mut top_provider = String::new();
        let mut providers: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

        for line in raw_toml.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                section = trimmed[1..trimmed.len() - 1].trim().to_owned();
                continue;
            }
            let Some((key_raw, val_raw)) = trimmed.split_once('=') else {
                continue;
            };
            let key = key_raw.trim();
            let Some(val) = parse_toml_string_value(val_raw) else {
                continue;
            };
            if section.is_empty() {
                match key {
                    "model" => top_model = val,
                    "model_provider" => top_provider = val,
                    _ => {}
                }
            } else if let Some(prov_name) = section.strip_prefix("model_providers.") {
                let pname = prov_name.trim().trim_matches('"').trim_matches('\'');
                if !pname.is_empty() {
                    providers
                        .entry(pname.to_owned())
                        .or_default()
                        .insert(key.to_owned(), val);
                }
            }
        }

        let auth_key = read_json::<serde_json::Value>(&codex_dir.join("auth.json"))
            .ok()
            .and_then(|v| {
                v.get("OPENAI_API_KEY")
                    .and_then(|k| k.as_str())
                    .map(|s| s.trim().to_owned())
            })
            .unwrap_or_default();

        let prov_map = if !top_provider.is_empty() {
            providers.get(&top_provider)
        } else {
            providers.values().next()
        };
        let base_url = prov_map
            .and_then(|m| m.get("base_url"))
            .cloned()
            .unwrap_or_default();
        let wire_api = prov_map
            .and_then(|m| m.get("wire_api"))
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_else(|| "responses".to_owned());
        let env_key = prov_map
            .and_then(|m| m.get("env_key"))
            .cloned()
            .unwrap_or_default();
        let exp_token = prov_map
            .and_then(|m| m.get("experimental_bearer_token"))
            .cloned()
            .unwrap_or_default();

        let has_auth = !env_key.is_empty() || !exp_token.is_empty() || !auth_key.is_empty();
        if !base_url.is_empty() || has_auth {
            let kind = if wire_api == "chat" || wire_api == "chat_completions" {
                AiAgentKind::OpenAiCompat
            } else {
                AiAgentKind::OpenAiResponses
            };
            let url = if base_url.is_empty() {
                "https://api.openai.com/v1".to_owned()
            } else {
                base_url
            };
            let (api_key_env, api_key) = if !env_key.is_empty() {
                (env_key, exp_token)
            } else if !exp_token.is_empty() {
                (String::new(), exp_token)
            } else {
                (String::new(), auth_key)
            };
            imported.push(AiAgentProfile {
                id: "import-codex-config".to_owned(),
                name: "Codex API (本机配置)".to_owned(),
                kind,
                command: String::new(),
                args: Vec::new(),
                pass_via_stdin: false,
                base_url: url,
                model: if top_model.is_empty() {
                    "gpt-4o-mini".to_owned()
                } else {
                    top_model
                },
                api_key_env,
                api_key,
                extra_env: BTreeMap::new(),
                timeout_secs: default_timeout(),
                custom: true,
            });
        }
    }

    imported
}

/// 剥离模型偶尔包裹的首尾 Markdown 代码块围栏，得到干净提交文本。
fn strip_code_fence(raw: &str) -> String {
    let t = raw.trim();
    if let Some(rest) = t.strip_prefix("```") {
        let inner = match rest.find('\n') {
            Some(pos) => &rest[pos + 1..],
            None => rest,
        };
        if let Some(clean) = inner.strip_suffix("```") {
            return clean.trim().to_owned();
        }
    }
    t.to_owned()
}

/// 按 UTF-8 安全字符边界截断字符串。
fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// 从指定仓库/工作树读取暂存差异（为空则回退工作区变更）并拼接提交说明生成 Prompt。
pub fn build_commit_prompt(
    repo_root: &Path,
    branch: &str,
    custom_prompt: &str,
) -> io::Result<String> {
    let git_out = |args: &[&str]| -> String {
        Command::new("git")
            .current_dir(repo_root)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .args(["--no-pager", "-c", "core.quotePath=false"])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    };

    let staged_stat = git_out(&["diff", "--cached", "--stat"]);
    let staged_diff = git_out(&["diff", "--cached", "--no-color"]);
    let (scope_label, stat, diff_text) = if !staged_diff.trim().is_empty() {
        ("已暂存变更", staged_stat, staged_diff)
    } else {
        let st = git_out(&["status", "--short"]);
        let mut wt_diff = git_out(&["diff", "--no-color"]);
        // 若无已跟踪文件差异但存在未跟踪文件，补充最多 4 个未跟踪文件的前 3 KiB 内容片段。
        if wt_diff.trim().is_empty() {
            let mut extra = String::new();
            for line in st.lines().filter(|l| l.starts_with("?? ")).take(4) {
                let rel = line.trim_start_matches("?? ").trim();
                let abs = repo_root.join(rel);
                if let Ok(mut f) = std::fs::File::open(&abs) {
                    let mut buf = [0u8; 3072];
                    if let Ok(n) = f.read(&mut buf) {
                        extra.push_str(&format!("\n--- 新增文件: {rel} ---\n"));
                        extra.push_str(&String::from_utf8_lossy(&buf[..n]));
                        extra.push('\n');
                    }
                }
            }
            wt_diff = extra;
        }
        ("当前工作区变更（暂存区为空）", st, wt_diff)
    };

    if stat.trim().is_empty() && diff_text.trim().is_empty() {
        return Err(io::Error::other("当前工作区没有可用于生成提交说明的变更"));
    }

    let head = if custom_prompt.trim().is_empty() {
        default_commit_prompt()
    } else {
        custom_prompt.trim().to_owned()
    };
    let clipped_diff = truncate_utf8(&diff_text, 24 * 1024);
    Ok(format!(
        "{head}\n\n分支：{branch}\n范围：{scope_label}\n\n文件清单：\n{}\n\n变更内容：\n{clipped_diff}",
        stat.trim()
    ))
}

/// 临时文件守卫（RAII 删除，用于 Header 文件与 CLI `-o` 输出文件）。
struct TempFileGuard {
    path: PathBuf,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 调用配置的第三方 AI Agent 生成文本响应（带超时与安全传参）。
pub fn invoke_ai_agent(agent: &AiAgentProfile, prompt: &str, cwd: &Path) -> io::Result<String> {
    let timeout = Duration::from_secs(agent.timeout_secs.clamp(10, 300));
    match agent.kind {
        AiAgentKind::Cli => invoke_cli(agent, prompt, cwd, timeout),
        AiAgentKind::OpenAiCompat
        | AiAgentKind::OpenAiResponses
        | AiAgentKind::AnthropicMessages => invoke_http_api(agent, prompt, timeout),
    }
}

/// 在已配置参数列表中按需注入 `-m <model>`（若用户已显式传 `-m` 或 `--model` 则不覆盖）。
fn maybe_inject_model_flag(args: &mut Vec<String>, model: &str) {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return;
    }
    if args
        .iter()
        .any(|a| a == "-m" || a == "--model" || a.starts_with("--model="))
    {
        return;
    }
    let insert_at = args.iter().position(|a| a == "-").unwrap_or(args.len());
    args.insert(insert_at, trimmed.to_owned());
    args.insert(insert_at, "-m".to_owned());
}

/// 通过结构化 `Command` 调用本机 CLI Agent（绝不拼接 shell）。
/// 若配置的旧版 `codex` 因模型不受支持而失败，会自动回退至探测到的最新版本重试一次。
fn invoke_cli(
    agent: &AiAgentProfile,
    prompt: &str,
    cwd: &Path,
    timeout: Duration,
) -> io::Result<String> {
    let first = invoke_cli_once(agent, prompt, cwd, timeout);
    let Err(err) = first else {
        return first;
    };
    let prog = agent.command.trim();
    let is_codex = Path::new(prog)
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("codex"));
    let lower_err = err.to_string().to_ascii_lowercase();
    let model_unsupported =
        lower_err.contains("model_not_found") || lower_err.contains("not supported");
    if is_codex
        && model_unsupported
        && let Some(newer) = find_newest_codex_binary()
    {
        let same = std::fs::canonicalize(&newer).ok() == std::fs::canonicalize(prog).ok()
            || newer == Path::new(prog);
        if !same {
            let mut retry_profile = agent.clone();
            retry_profile.command = newer.display().to_string();
            return invoke_cli_once(&retry_profile, prompt, cwd, timeout);
        }
    }
    Err(err)
}

/// 单次结构化 `Command` 调用本机 CLI Agent。
/// 自动装配交互式登录 Shell 与 `mise` 环境，并发有界读取 `stdout`/`stderr` 防止管道缓冲死锁。
fn invoke_cli_once(
    agent: &AiAgentProfile,
    prompt: &str,
    cwd: &Path,
    timeout: Duration,
) -> io::Result<String> {
    let prog = agent.command.trim();
    if prog.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Agent「{}」未配置 CLI 程序路径", agent.name),
        ));
    }

    let mut extra_bins = Vec::new();
    let prog_path = PathBuf::from(prog);
    if prog_path.exists() {
        extra_bins.push(prog_path.clone());
        if let Ok(canon) = std::fs::canonicalize(&prog_path)
            && canon != prog_path
        {
            extra_bins.push(canon);
        }
    }
    let mut toolchain_cfg = CicdToolchainConfig::default();
    if let Some(home) = dirs::home_dir() {
        toolchain_cfg
            .extra_path_dirs
            .push(home.join(".npm-global/bin").display().to_string());
    }
    let (effective_path, env_map) = build_effective_toolchain_env_for_dir(
        &toolchain_cfg,
        &extra_bins,
        cwd.is_dir().then_some(cwd),
    );
    let resolved_prog = {
        let candidate = resolve_executable_in_path(prog, &effective_path);
        if Path::new(&candidate).is_file() {
            candidate
        } else {
            prog.to_owned()
        }
    };

    let mut output_guard: Option<TempFileGuard> = None;
    let mut replaced_placeholder = false;
    let mut args = Vec::with_capacity(agent.args.len() + 2);
    for a in &agent.args {
        let mut s = a.clone();
        if s.contains("{prompt}") {
            replaced_placeholder = true;
            s = s.replace("{prompt}", prompt);
        }
        if s.contains("{output_file}") {
            let guard_path = if let Some(ref g) = output_guard {
                g.path.clone()
            } else {
                let tmp = tempfile::Builder::new()
                    .prefix("gitspace-ai-out-")
                    .tempfile()?;
                let (file, path) = tmp.keep().map_err(|e| e.error)?;
                drop(file);
                output_guard = Some(TempFileGuard { path: path.clone() });
                path
            };
            s = s.replace("{output_file}", &guard_path.display().to_string());
        }
        args.push(s);
    }
    maybe_inject_model_flag(&mut args, &agent.model);

    let mut cmd = Command::new(&resolved_prog);
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    }
    for (k, v) in env_map {
        cmd.env(k, v);
    }
    cmd.env("PATH", &effective_path);
    cmd.env_remove("CLAUDECODE");
    for (k, v) in &agent.extra_env {
        let key = k.trim();
        if !key.is_empty() && !v.is_empty() {
            cmd.env(key, v);
        }
    }

    cmd.args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if agent.pass_via_stdin || !replaced_placeholder {
            Stdio::piped()
        } else {
            Stdio::null()
        });

    let mut child = cmd.spawn().map_err(|e| {
        io::Error::other(format!(
            "无法启动「{}」（{resolved_prog}）· {e}",
            agent.name
        ))
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(prompt.as_bytes());
        let _ = stdin.flush();
    }

    // 立即并发有界读取 stdout / stderr，避免输出超过系统管道缓冲区时发生死锁。
    let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stdout_thread = child.stdout.take().map(|so| {
        let b = Arc::clone(&stdout_buf);
        std::thread::spawn(move || {
            let mut raw = Vec::new();
            let _ = so.take(1024 * 1024).read_to_end(&mut raw);
            if let Ok(mut g) = b.lock() {
                *g = raw;
            }
        })
    });
    let stderr_thread = child.stderr.take().map(|se| {
        let b = Arc::clone(&stderr_buf);
        std::thread::spawn(move || {
            let mut raw = Vec::new();
            let _ = se.take(256 * 1024).read_to_end(&mut raw);
            if let Ok(mut g) = b.lock() {
                *g = raw;
            }
        })
    });

    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(t) = stdout_thread {
                let _ = t.join();
            }
            if let Some(t) = stderr_thread {
                let _ = t.join();
            }
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("「{}」响应超时（{}s）", agent.name, timeout.as_secs()),
            ));
        }
        std::thread::sleep(Duration::from_millis(80));
    };
    if let Some(t) = stdout_thread {
        let _ = t.join();
    }
    if let Some(t) = stderr_thread {
        let _ = t.join();
    }

    let out = stdout_buf
        .lock()
        .map(|g| String::from_utf8_lossy(&g).into_owned())
        .unwrap_or_default();
    let err = stderr_buf
        .lock()
        .map(|g| String::from_utf8_lossy(&g).into_owned())
        .unwrap_or_default();

    if !status.success() {
        let msg = summarize_cli_failure(&err, &out);
        let code = status.code().unwrap_or(-1);
        return Err(io::Error::other(if msg.is_empty() {
            format!("「{}」（{resolved_prog}）返回退出码 {code}", agent.name)
        } else {
            format!(
                "「{}」（{resolved_prog}）执行失败（退出码 {code}）· {msg}",
                agent.name
            )
        }));
    }

    let from_file = output_guard
        .as_ref()
        .and_then(|g| std::fs::read_to_string(&g.path).ok())
        .unwrap_or_default();
    let candidate = if !from_file.trim().is_empty() {
        from_file
    } else {
        out
    };
    let clean = strip_code_fence(&candidate);
    if clean.is_empty() {
        return Err(io::Error::other(format!("「{}」返回空内容", agent.name)));
    }
    Ok(clean)
}

/// 解析 OpenAI Responses API 响应正文（优先 `output_text`，否则拼接 `output[].content[].text`）。
fn extract_openai_responses_text(val: &serde_json::Value) -> Option<String> {
    if let Some(s) = val.get("output_text").and_then(|v| v.as_str())
        && !s.trim().is_empty()
    {
        return Some(s.to_owned());
    }
    let items = val.get("output").and_then(|v| v.as_array())?;
    let mut parts = Vec::new();
    for item in items {
        if let Some(content) = item.get("content").and_then(|v| v.as_array()) {
            for block in content {
                if let Some(t) = block.get("text").and_then(|v| v.as_str())
                    && !t.trim().is_empty()
                {
                    parts.push(t);
                }
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// 解析 Anthropic Messages API 响应正文（拼接 `content[].text`）。
fn extract_anthropic_messages_text(val: &serde_json::Value) -> Option<String> {
    let blocks = val.get("content").and_then(|v| v.as_array())?;
    let mut parts = Vec::new();
    for block in blocks {
        let is_text = block
            .get("type")
            .and_then(|v| v.as_str())
            .is_none_or(|t| t == "text");
        if is_text
            && let Some(t) = block.get("text").and_then(|v| v.as_str())
            && !t.trim().is_empty()
        {
            parts.push(t);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// 通过系统 `curl` 调用 HTTP API（支持 OpenAI Chat / Responses 与 Anthropic Messages；密钥走 `0600` 临时 Header 文件）。
fn invoke_http_api(agent: &AiAgentProfile, prompt: &str, timeout: Duration) -> io::Result<String> {
    let base = agent.base_url.trim().trim_end_matches('/');
    if base.is_empty() || !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "接口地址须以 http:// 或 https:// 开头",
        ));
    }
    let model = agent.model.trim();
    if model.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "请填写模型名称",
        ));
    }

    let key = if !agent.api_key_env.trim().is_empty() {
        resolve_shell_env_var(agent.api_key_env.trim()).unwrap_or_else(|| agent.api_key.clone())
    } else {
        agent.api_key.clone()
    };

    let (url, payload, is_anthropic) = match agent.kind {
        AiAgentKind::OpenAiCompat => {
            let u = if base.ends_with("/chat/completions") {
                base.to_owned()
            } else {
                format!("{base}/chat/completions")
            };
            let p = serde_json::json!({
                "model": model,
                "messages": [{ "role": "user", "content": prompt }],
                "temperature": 0.2,
            });
            (u, p, false)
        }
        AiAgentKind::OpenAiResponses => {
            let u = if base.ends_with("/responses") {
                base.to_owned()
            } else {
                format!("{base}/responses")
            };
            let p = serde_json::json!({
                "model": model,
                "input": prompt,
            });
            (u, p, false)
        }
        AiAgentKind::AnthropicMessages => {
            let u = if base.ends_with("/messages") {
                base.to_owned()
            } else if base.ends_with("/v1") {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            };
            let p = serde_json::json!({
                "model": model,
                "max_tokens": 1024,
                "messages": [{ "role": "user", "content": prompt }],
            });
            (u, p, true)
        }
        AiAgentKind::Cli => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "CLI 模式不应走 HTTP 调用路径",
            ));
        }
    };

    let body = serde_json::to_vec(&payload)
        .map_err(|e| io::Error::other(format!("请求序列化失败 · {e}")))?;

    let (_, env_map) = build_effective_toolchain_env(&CicdToolchainConfig::default(), &[]);
    let mut header_guard = None;
    let mut cmd = Command::new("curl");
    for (k, v) in env_map {
        cmd.env(k, v);
    }
    for (k, v) in &agent.extra_env {
        let ek = k.trim();
        if !ek.is_empty() && !v.is_empty() {
            cmd.env(ek, v);
        }
    }
    cmd.args([
        "-sS",
        "--fail-with-body",
        "--max-time",
        &timeout.as_secs().to_string(),
        "-H",
        "Content-Type: application/json",
    ]);
    if is_anthropic {
        cmd.args(["-H", "anthropic-version: 2023-06-01"]);
    }
    if !key.trim().is_empty() {
        let mut tmp = tempfile::Builder::new()
            .prefix("gitspace-hdr-")
            .tempfile()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600));
        }
        if is_anthropic && agent.api_key_env.trim() != "ANTHROPIC_AUTH_TOKEN" {
            writeln!(tmp, "x-api-key: {}", key.trim())?;
        } else {
            writeln!(tmp, "Authorization: Bearer {}", key.trim())?;
        }
        tmp.flush()?;
        let (file, path) = tmp.keep().map_err(|e| e.error)?;
        drop(file);
        cmd.arg("-H").arg(format!("@{}", path.display()));
        header_guard = Some(TempFileGuard { path });
    }
    cmd.args(["--data-binary", "@-", &url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::other(format!("无法调用 curl 请求接口 · {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&body);
        let _ = stdin.flush();
    }
    let output = child.wait_with_output()?;
    drop(header_guard);

    if !output.status.success() {
        let err = gitspace_domain::strip_ansi_and_control(&String::from_utf8_lossy(&output.stderr))
            .trim()
            .to_owned();
        let body_err =
            gitspace_domain::strip_ansi_and_control(&String::from_utf8_lossy(&output.stdout))
                .trim()
                .to_owned();
        let msg = match (err.is_empty(), body_err.is_empty()) {
            (true, true) => String::new(),
            (false, true) => err,
            (true, false) => body_err,
            (false, false) => {
                if err.contains(&body_err) {
                    err
                } else {
                    format!("{err}\n{body_err}")
                }
            }
        };
        return Err(io::Error::other(if msg.is_empty() {
            format!(
                "接口调用失败（退出码 {}）",
                output.status.code().unwrap_or(-1)
            )
        } else if msg.contains('\n') {
            format!("接口调用失败：\n{msg}")
        } else {
            format!("接口调用失败 · {msg}")
        }));
    }
    let val: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| io::Error::other(format!("响应解析失败 · {e}")))?;
    let content = match agent.kind {
        AiAgentKind::OpenAiCompat => val
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|s| s.as_str())
            .map(str::to_owned)
            .ok_or_else(|| io::Error::other("接口响应缺少 choices[0].message.content"))?,
        AiAgentKind::OpenAiResponses => extract_openai_responses_text(&val).ok_or_else(|| {
            io::Error::other("接口响应缺少 output_text 或 output[].content[].text")
        })?,
        AiAgentKind::AnthropicMessages => extract_anthropic_messages_text(&val)
            .ok_or_else(|| io::Error::other("接口响应缺少 content[].text"))?,
        AiAgentKind::Cli => String::new(),
    };
    let clean = strip_code_fence(&content);
    if clean.is_empty() {
        return Err(io::Error::other("模型返回空内容"));
    }
    Ok(clean)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn write_exec_script(dir: &Path, name: &str, body: &str) -> io::Result<PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, body)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    #[test]
    fn extracts_openai_responses_and_anthropic_texts() {
        let resp_direct = serde_json::json!({ "output_text": "feat: add parser" });
        assert_eq!(
            extract_openai_responses_text(&resp_direct).as_deref(),
            Some("feat: add parser")
        );
        let resp_nested = serde_json::json!({
            "output": [{
                "content": [
                    { "type": "output_text", "text": "fix: repair env" },
                    { "type": "output_text", "text": "- keep PATH" }
                ]
            }]
        });
        assert_eq!(
            extract_openai_responses_text(&resp_nested).as_deref(),
            Some("fix: repair env\n- keep PATH")
        );

        let anth = serde_json::json!({
            "content": [
                { "type": "thinking", "text": "internal" },
                { "type": "text", "text": "docs: update guide" }
            ]
        });
        assert_eq!(
            extract_anthropic_messages_text(&anth).as_deref(),
            Some("docs: update guide")
        );
    }

    #[test]
    fn imports_local_codex_and_claude_configs_without_modifying_sources() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let codex_dir = tmp.path().join("codex");
        let claude_dir = tmp.path().join("claude");
        std::fs::create_dir_all(&codex_dir)?;
        std::fs::create_dir_all(&claude_dir)?;

        let codex_toml = r#"
model = "o4-mini"
model_provider = "relay"

[model_providers.relay]
base_url = "https://relay.example.invalid/v1"
wire_api = "responses"
env_key = "RELAY_API_KEY"
"#;
        let claude_json = r#"{
  "model": "claude-sonnet-4-20250514",
  "env": {
    "ANTHROPIC_BASE_URL": "https://anth.example.invalid",
    "ANTHROPIC_AUTH_TOKEN": "tok-placeholder"
  }
}"#;
        std::fs::write(codex_dir.join("config.toml"), codex_toml)?;
        std::fs::write(claude_dir.join("settings.json"), claude_json)?;

        let imported = import_agents_from_dirs(&codex_dir, &claude_dir);
        assert_eq!(imported.len(), 2);

        let claude = imported
            .iter()
            .find(|a| a.id == "import-claude-settings")
            .ok_or_else(|| io::Error::other("missing claude import"))?;
        assert_eq!(claude.kind, AiAgentKind::AnthropicMessages);
        assert_eq!(claude.base_url, "https://anth.example.invalid");
        assert_eq!(claude.api_key_env, "ANTHROPIC_AUTH_TOKEN");
        assert_eq!(claude.model, "claude-sonnet-4-20250514");

        let codex = imported
            .iter()
            .find(|a| a.id == "import-codex-config")
            .ok_or_else(|| io::Error::other("missing codex import"))?;
        assert_eq!(codex.kind, AiAgentKind::OpenAiResponses);
        assert_eq!(codex.base_url, "https://relay.example.invalid/v1");
        assert_eq!(codex.api_key_env, "RELAY_API_KEY");
        assert_eq!(codex.model, "o4-mini");

        // 确认原文件未被改动
        assert_eq!(
            std::fs::read_to_string(codex_dir.join("config.toml"))?,
            codex_toml
        );
        assert_eq!(
            std::fs::read_to_string(claude_dir.join("settings.json"))?,
            claude_json
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn invoke_cli_handles_output_file_env_isolation_and_large_output() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let script = write_exec_script(
            tmp.path(),
            "fake-agent.sh",
            "#!/bin/sh\n\
             out=\"$1\"\n\
             echo \"claudecode=${CLAUDECODE:-unset}\" > \"$out\"\n\
             echo \"custom=${MY_TEST_FLAG:-unset}\" >> \"$out\"\n\
             # 输出超过 128 KiB 验证不会阻塞管道死锁\n\
             i=0\n\
             while [ $i -lt 3000 ]; do\n\
               printf '01234567890123456789012345678901234567890123456789\\n'\n\
               i=$((i + 1))\n\
             done\n",
        )?;
        let mut extra_env = BTreeMap::new();
        extra_env.insert("MY_TEST_FLAG".to_owned(), "enabled".to_owned());
        let profile = AiAgentProfile {
            id: "test-fake".to_owned(),
            name: "Fake Agent".to_owned(),
            kind: AiAgentKind::Cli,
            command: script.display().to_string(),
            args: vec!["{output_file}".to_owned()],
            pass_via_stdin: true,
            base_url: String::new(),
            model: String::new(),
            api_key_env: String::new(),
            api_key: String::new(),
            extra_env,
            timeout_secs: 15,
            custom: true,
        };
        let out = invoke_ai_agent(&profile, "hello", tmp.path())?;
        assert!(out.contains("claudecode=unset"));
        assert!(out.contains("custom=enabled"));

        let fail_script = write_exec_script(
            tmp.path(),
            "fail-agent.sh",
            "#!/bin/sh\necho 'boom diagnostic' >&2\nexit 7\n",
        )?;
        let fail_profile = AiAgentProfile {
            command: fail_script.display().to_string(),
            args: Vec::new(),
            ..profile
        };
        let err = invoke_ai_agent(&fail_profile, "hello", tmp.path())
            .err()
            .ok_or_else(|| io::Error::other("expected failure"))?;
        let msg = err.to_string();
        assert!(msg.contains("退出码 7"));
        assert!(msg.contains("boom diagnostic"));
        Ok(())
    }

    #[test]
    fn parse_cli_semver_orders_prerelease_and_major_minor() {
        let old = parse_cli_semver("codex-cli 0.164.0");
        let newer_alpha = parse_cli_semver("codex-cli 0.179.0-alpha.5.1");
        let newer_stable = parse_cli_semver("codex-cli 0.179.0");
        assert!(old < newer_alpha);
        assert!(newer_alpha < newer_stable);
        assert!(parse_cli_semver("no version here").is_none());
    }

    #[test]
    fn summarize_cli_failure_extracts_real_error_past_rmcp_noise() {
        let noisy_stderr = "\
2026-01-01T00:00:00Z ERROR rmcp::transport::worker: worker quit with fatal: Transport channel closed\n\
warning: codex_mcp_startup failed for helper\n\
--------\n\
ERROR: {\"error\":{\"code\":\"model_not_found\",\"message\":\"The requested model is not available on this CLI version\"}}\n";
        let summary = summarize_cli_failure(noisy_stderr, "");
        assert_eq!(
            summary,
            "The requested model is not available on this CLI version"
        );
        assert!(!summary.contains("rmcp::transport::worker"));

        let plain = "warning: minor note\nreal failure line 1\nreal failure line 2\n";
        let plain_summary = summarize_cli_failure(plain, "");
        assert!(plain_summary.contains("real failure line 1"));
        assert!(plain_summary.contains("real failure line 2"));
    }

    #[test]
    fn summarize_cli_failure_keeps_long_json_and_multiline_stderr_stdout() {
        let long_msg = "model_error_detail: ".to_owned() + &"x".repeat(480);
        let json_err = format!("ERROR: {{\"error\":{{\"message\":\"{long_msg}\"}}}}\n");
        let extracted = summarize_cli_failure(&json_err, "");
        assert_eq!(extracted, long_msg);

        let stderr =
            "line-1\nline-2\nline-3\nline-4\nline-5\nline-6\n".to_owned() + &"z".repeat(360);
        let stdout = "stdout diagnostic detail line";
        let combined = summarize_cli_failure(&stderr, stdout);
        assert!(combined.contains("line-1"));
        assert!(combined.contains("line-6"));
        assert!(combined.contains(&"z".repeat(360)));
        assert!(combined.contains(stdout));
    }
}
