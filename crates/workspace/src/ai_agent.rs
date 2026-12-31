//! 第三方 AI Agent 配置、自动探测、本机配置导入与安全调用引擎。
//! 同时支持本机 CLI Agent（如 Claude Code、Codex CLI、Gemini CLI、OpenCode、Aider 或自定义可执行程序）
//! 与 OpenAI Chat Completions / OpenAI Responses / Anthropic Messages HTTP 接口；
//! CLI 调用自动继承交互式登录 Shell 与 `mise` 工具链环境（含 `PATH`、代理与相关变量），
//! API Key 优先读环境变量（含交互式登录 Shell 回退），落盘配置强制 Unix `0600`，绝不写入命令行或日志。

use crate::cicd::{
    CicdToolchainConfig, build_effective_toolchain_env, build_effective_toolchain_env_for_dir,
    resolve_executable_in_path, resolve_shell_env_var,
};
use crate::registry::{LocalRegistry, read_json, require_directory};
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

/// 单个第三方 AI Agent 配置档案（手写脱敏 `Debug`，防止 `api_key` 与 `extra_env` 明文泄入日志）。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// HTTP 采样温度百分数（如 `20` 表示 `0.20`，有效范围 `0..=200`；`None` 使用默认值 `0.2`）。
    #[serde(default)]
    pub temperature_x100: Option<u16>,
    /// HTTP 最大输出 Token 数（有效范围 `128..=8192`；`None` 使用默认值 `1024`）。
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// Codex CLI 推理力度（`low` | `medium` | `high` | `xhigh`；`None` 使用默认值 `low`）。
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// 是否为用户自定义条目。
    #[serde(default)]
    pub custom: bool,
}

impl std::fmt::Debug for AiAgentProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiAgentProfile")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("pass_via_stdin", &self.pass_via_stdin)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key_env", &self.api_key_env)
            .field("api_key", &if self.api_key.is_empty() { "" } else { "***" })
            .field("extra_env_keys", &self.extra_env.keys().collect::<Vec<_>>())
            .field("timeout_secs", &self.timeout_secs)
            .field("temperature_x100", &self.temperature_x100)
            .field("max_tokens", &self.max_tokens)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("custom", &self.custom)
            .finish()
    }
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
    /// 默认提交说明生成模板预设。
    #[serde(default)]
    pub default_commit_template: CommitTemplate,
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
            default_commit_template: CommitTemplate::default(),
            agents: Vec::new(),
        }
    }
}

impl LocalRegistry {
    /// AI Agent 全局配置文件路径。
    pub fn ai_agents_path(&self) -> PathBuf {
        self.directory().join("ai-agents.json")
    }

    /// 读取第三方 AI Agent 配置；缺失返回默认值，损坏或版本不符时先备份再回退默认值。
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
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(AiAgentsConfig::default()),
            Ok(_) | Err(_) => {
                crate::registry::backup_corrupt_json(&path);
                Ok(AiAgentsConfig::default())
            }
        }
    }

    /// 原子保存第三方 AI Agent 配置（持登记锁、禁受限句柄写入），并在 Unix 上强制 `0600` 与父目录 `sync_all`。
    pub fn save_ai_agents(&self, cfg: &AiAgentsConfig) -> io::Result<()> {
        if self.pinned.is_some() {
            return Err(io::Error::other("受限工作区句柄不可修改全局 AI Agent 配置"));
        }
        self.ensure_registry_initialized()?;
        let _guard = self.lock_registry()?;
        let dir = self.directory();
        let mut clean = cfg.clone();
        clean.schema_version = 1;
        let path = self.ai_agents_path();
        let bytes = serde_json::to_vec_pretty(&clean).map_err(io::Error::other)?;
        let mut temp = tempfile::Builder::new()
            .prefix(".ai-agents.tmp-")
            .tempfile_in(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o600))?;
        }
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(&path).map_err(|e| e.error)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            if let Ok(parent) = std::fs::File::open(dir) {
                let _ = parent.sync_all();
            }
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

/// 按优先级从桌面端应用包内提取首个存在的 `codex` 可执行文件。
fn extract_codex_binary_from_bundle(bundle: &Path) -> Option<PathBuf> {
    for rel in [
        "Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
        "Contents/Resources/codex-cli/bin/codex",
        "Contents/Resources/codex",
    ] {
        let bin = bundle.join(rel);
        if bin.is_file() {
            return Some(bin);
        }
    }
    None
}

/// 在 macOS 上通过 LaunchServices（不依赖 Spotlight、不拉起应用、无弹窗）与 `mdfind` 补充发现桌面端应用包。
#[cfg(target_os = "macos")]
fn discover_codex_app_bundles_macos() -> Vec<PathBuf> {
    const JXA_SCRIPT: &str = r#"
ObjC.import("AppKit");
const ws = $.NSWorkspace.sharedWorkspace;
const out = [];
for (const bid of ["com.openai.codex", "com.openai.chat"]) {
  try {
    if (ws.respondsToSelector("URLsForApplicationsWithBundleIdentifier:")) {
      const urls = ws.URLsForApplicationsWithBundleIdentifier(bid);
      for (let i = 0; i < urls.count; i++) {
        const p = ObjC.unwrap(urls.objectAtIndex(i).path);
        if (p) out.push(p);
      }
    } else {
      const u = ws.URLForApplicationWithBundleIdentifier(bid);
      if (u && !u.isNil()) {
        const p = ObjC.unwrap(u.path);
        if (p) out.push(p);
      }
    }
  } catch (_) {}
}
out.join("\n");
"#;
    let mut bundles = Vec::new();
    if let Some(out) = probe_cli_output(
        Path::new("/usr/bin/osascript"),
        &["-l", "JavaScript", "-e", JXA_SCRIPT],
        Duration::from_millis(1500),
    ) {
        for line in out.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && trimmed.ends_with(".app") {
                bundles.push(PathBuf::from(trimmed));
            }
        }
    }
    if let Some(out) = probe_cli_output(
        Path::new("/usr/bin/mdfind"),
        &[
            "kMDItemCFBundleIdentifier == 'com.openai.chat' || kMDItemCFBundleIdentifier == 'com.openai.codex'",
        ],
        Duration::from_millis(1500),
    ) {
        for line in out.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && trimmed.ends_with(".app") {
                bundles.push(PathBuf::from(trimmed));
            }
        }
    }
    bundles
}

/// 实际扫描 PATH 与桌面端应用包，选出本机语义化版本最新的 `codex` 可执行文件（无硬编码个人路径）。
fn probe_newest_codex_binary() -> Option<PathBuf> {
    let mut candidates = Vec::<PathBuf>::new();
    if let Some(p) = find_cli_binary("codex") {
        candidates.push(p);
    }
    let mut app_bundles = std::collections::BTreeSet::<PathBuf>::new();
    for app in ["ChatGPT.app", "Codex.app"] {
        app_bundles.insert(PathBuf::from("/Applications").join(app));
        if let Some(home) = dirs::home_dir() {
            app_bundles.insert(home.join("Applications").join(app));
        }
    }
    #[cfg(target_os = "macos")]
    {
        for bundle in discover_codex_app_bundles_macos() {
            app_bundles.insert(bundle);
        }
    }
    for bundle in app_bundles {
        if let Some(bin) = extract_codex_binary_from_bundle(&bundle) {
            candidates.push(bin);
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
}

type NewestCodexCache = Mutex<Option<(Instant, Option<PathBuf>)>>;

fn newest_codex_binary_cache() -> &'static NewestCodexCache {
    static CACHE: OnceLock<NewestCodexCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// 按 TTL 单飞缓存探测本机最新 `codex` 可执行文件；`force_refresh` 为真时跳过缓存重新扫描。
fn find_newest_codex_binary_with_refresh(force_refresh: bool) -> Option<PathBuf> {
    if let Ok(mut guard) = newest_codex_binary_cache().lock() {
        if !force_refresh
            && let Some((ts, cached)) = guard.as_ref()
            && ts.elapsed() < DETECT_CLI_AGENTS_TTL
        {
            return cached.clone();
        }
        let found = probe_newest_codex_binary();
        *guard = Some((Instant::now(), found.clone()));
        return found;
    }
    probe_newest_codex_binary()
}

/// 获取当前缓存（或刷新后）的本机最新版本 `codex` 可执行文件。
fn find_newest_codex_binary() -> Option<PathBuf> {
    find_newest_codex_binary_with_refresh(false)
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
        return redact_secret_line(&msg);
    }
    let collect_non_noise = |src: &str| -> String {
        src.lines()
            .map(str::trim_end)
            .filter(|l| !is_noise(l))
            .map(redact_secret_line)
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
            let e = redact_secret_line(clean_err.trim());
            let o = redact_secret_line(clean_out.trim());
            match (e.is_empty(), o.is_empty()) {
                (false, true) => e,
                (true, false) => o,
                (false, false) => format!("{e}\n{o}"),
                (true, true) => String::new(),
            }
        }
    }
}

/// 本机 CLI Agent 探测缓存有效期（60 秒）。
const DETECT_CLI_AGENTS_TTL: Duration = Duration::from_secs(60);

type CliAgentsCache = Mutex<Option<(Instant, Vec<AiAgentProfile>)>>;

fn detected_cli_agents_cache() -> &'static CliAgentsCache {
    static CACHE: OnceLock<CliAgentsCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// 主动失效本机 AI Agent CLI 探测缓存与最新 Codex 路径缓存（保存配置或用户手动刷新时调用）。
pub fn invalidate_cli_agents_cache() {
    if let Ok(mut guard) = detected_cli_agents_cache().lock() {
        *guard = None;
    }
    if let Ok(mut guard) = newest_codex_binary_cache().lock() {
        *guard = None;
    }
}

/// 复用预装配的工具链 `PATH` 查找可执行文件（避免循环内重复调用登录 Shell 与 `mise`）。
fn find_cli_binary_in_path(name: &str, effective_path: &str) -> Option<PathBuf> {
    let resolved = resolve_executable_in_path(name, effective_path);
    let path = PathBuf::from(&resolved);
    if path.is_file() { Some(path) } else { None }
}

/// 只读探测本机已安装的常见第三方 AI Agent CLI（进程内缓存 60 秒，单次装配工具链环境）。
pub fn detect_installed_cli_agents() -> Vec<AiAgentProfile> {
    if let Ok(guard) = detected_cli_agents_cache().lock()
        && let Some((ts, cached)) = guard.as_ref()
        && ts.elapsed() < DETECT_CLI_AGENTS_TTL
    {
        return cached.clone();
    }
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
    // 单次装配工具链环境并复用于全部 CLI 探测，消除 4× 重复 `mise_config_stamp` 与 PATH 拼装。
    let mut cfg = CicdToolchainConfig::default();
    if let Some(home) = dirs::home_dir() {
        cfg.extra_path_dirs
            .push(home.join(".npm-global/bin").display().to_string());
    }
    let (effective_path, _) = build_effective_toolchain_env(&cfg, &[]);
    let mut found = Vec::new();
    for (id, name, bin, args, stdin) in specs {
        let resolved = if *id == "codex" {
            find_newest_codex_binary()
        } else {
            find_cli_binary_in_path(bin, &effective_path)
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
                temperature_x100: None,
                max_tokens: None,
                reasoning_effort: None,
                custom: false,
            });
        }
    }
    if let Ok(mut guard) = detected_cli_agents_cache().lock() {
        *guard = Some((Instant::now(), found.clone()));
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
        temperature_x100: None,
        max_tokens: None,
        reasoning_effort: None,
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
                temperature_x100: None,
                max_tokens: None,
                reasoning_effort: None,
                custom: true,
            });
        }
    }

    // 2. 解析 Codex config.toml + auth.json（通过 read_regular 限制大小与拒绝软链）
    let codex_toml_path = codex_dir.join("config.toml");
    if let Ok(bytes) = crate::registry::read_regular(&codex_toml_path, 512 * 1024)
        && let Ok(raw_toml) = String::from_utf8(bytes)
    {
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
                temperature_x100: None,
                max_tokens: None,
                reasoning_effort: None,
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

/// 提交说明生成模板预设。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitTemplate {
    /// Conventional Commits 中文说明（默认）。
    #[default]
    ConventionalZh,
    /// Conventional Commits 英文说明。
    ConventionalEn,
    /// 简洁单行或两行摘要。
    Concise,
    /// 包含背景与要点的详细说明。
    Detailed,
}

impl CommitTemplate {
    /// 返回面向界面的中文模板名称。
    pub fn label(self) -> &'static str {
        match self {
            Self::ConventionalZh => "Conventional 中文",
            Self::ConventionalEn => "Conventional 英文",
            Self::Concise => "简洁摘要",
            Self::Detailed => "详细要点",
        }
    }

    /// 返回追加到提交说明 Prompt 的模板指引。
    pub fn guidance(self) -> &'static str {
        match self {
            Self::ConventionalZh => {
                "格式要求：使用中文 Conventional Commits，首行 `<type>(<scope>): <不超过50字主题>`，必要时空一行用 `- ` 列出要点。"
            }
            Self::ConventionalEn => {
                "Format: Use English Conventional Commits, first line `<type>(<scope>): <imperative summary under 72 chars>`, optional bullet body."
            }
            Self::Concise => {
                "格式要求：只输出 1 行简洁中文提交说明（不超过 50 字），不要输出正文要点。"
            }
            Self::Detailed => {
                "格式要求：首行使用 `<type>(<scope>): <主题>`，空一行后分条详述关键改动动机、影响范围与边界处理（3~6 条 `- ` 要点）。"
            }
        }
    }
}

/// 生成提交说明时的上下文与微调选项。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommitPromptOptions {
    /// 目标提交说明模板。
    pub template: CommitTemplate,
    /// 当前是否处于修补末次提交（Amend）模式。
    pub amend: bool,
    /// 可选的一键微调指令（例如「精简为一两句」）。
    pub refine_instruction: Option<String>,
    /// 微调时基于的上一版草稿正文。
    pub previous_draft: Option<String>,
}

/// 提交前 Diff 风险自检的严重级别。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskSeverity {
    /// 高危：可能导致崩溃、数据丢失或安全/凭据泄露。
    High,
    /// 中危：存在边界缺陷、竞态风险或潜在回归。
    Medium,
    /// 低危：可维护性隐患或遗留调试代码。
    Low,
}

impl RiskSeverity {
    /// 返回中文严重级别标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::High => "高危",
            Self::Medium => "中危",
            Self::Low => "低危",
        }
    }
}

/// 提交前 Diff 风险自检提取的单条风险项。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRiskFinding {
    /// 风险严重级别。
    pub severity: RiskSeverity,
    /// 经 `work_path` 校验的仓库相对路径。
    pub file: PathBuf,
    /// 可选的目标源码行号（1-based）。
    pub line: Option<usize>,
    /// 简短风险标题。
    pub title: String,
    /// 风险细节说明。
    pub detail: String,
    /// 修复或复核建议。
    pub suggestion: String,
}

/// 提交前 Diff 风险自检的完整结构化报告（仅限用户按需触发，绝不自动提交或推送）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRiskReport {
    /// 执行本次自检的 Agent 名称。
    pub agent_name: String,
    /// 报告总体摘要。
    pub summary: String,
    /// 按严重级别降序（`High -> Medium -> Low`）排列的风险条目。
    pub findings: Vec<DiffRiskFinding>,
    /// 本次纳入检查的已暂存文件数。
    pub checked_files: usize,
    /// 模型输出未通过 JSON 结构化解析（降级仅展示原文摘要，不代表无风险）。
    #[serde(default)]
    pub parse_failed: bool,
}

/// 仅匹配高置信度的敏感凭据文件名/扩展名（与审阅快照门禁解耦，避免跳过含 `password`/`token` 的正常源码）。
fn is_sensitive_diff_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(lower.as_str());
    if (name == ".env" || name.starts_with(".env."))
        && !matches!(
            name,
            ".env.example" | ".env.sample" | ".env.template" | ".env.dist"
        )
    {
        return true;
    }
    if matches!(
        name,
        "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
            | ".netrc"
            | ".npmrc"
            | ".pypirc"
            | "htpasswd"
            | ".htpasswd"
            | "credentials.json"
            | "master.key"
            | "secrets.json"
            | "secrets.yaml"
            | "secrets.yml"
            | "secrets.toml"
    ) {
        return true;
    }
    if (name.starts_with("service-account") || name.starts_with("service_account"))
        && name.ends_with(".json")
    {
        return true;
    }
    matches!(
        Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or(""),
        "pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "kdbx" | "ovpn"
    )
}

/// 判断差异路径是否属于锁文件或生成产物（降权仅保留单行摘要）。
fn is_deferred_diff_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(lower.as_str());
    matches!(
        name,
        "cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "go.sum"
            | "poetry.lock"
            | "composer.lock"
    ) || lower.ends_with(".min.js")
        || lower.ends_with(".min.css")
        || lower.ends_with(".svg")
        || lower.ends_with(".snap")
}

/// 对单行文本执行常见凭据与密钥模式脱敏，避免将真实密钥发送到外部 AI Agent 或回传至 MCP。
pub(crate) fn redact_secret_line(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    if lower.contains("-----begin ") && lower.contains("private key-----") {
        return "[REDACTED_PRIVATE_KEY_HEADER]".to_owned();
    }
    for header_key in ["authorization:", "cookie:", "set-cookie:", "x-api-key:"] {
        if let Some(pos) = lower.find(header_key) {
            let cut = pos + header_key.len();
            if cut <= line.len() && line.is_char_boundary(cut) {
                return format!("{} [REDACTED]", line[..cut].trim_end());
            }
        }
    }
    let mut out = line.to_owned();
    // 脱敏 URL 内嵌口令：`scheme://user:pass@host`
    let mut url_cursor = 0usize;
    while let Some(rel) = out[url_cursor..].find("://") {
        let auth_start = url_cursor + rel + 3;
        let rest = &out[auth_start..];
        let end_rel = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')'))
            .unwrap_or(rest.len());
        let auth = &rest[..end_rel];
        if let Some(at_rel) = auth.rfind('@')
            && let Some(colon_rel) = auth[..at_rel].find(':')
        {
            let pw_start = auth_start + colon_rel + 1;
            let pw_end = auth_start + at_rel;
            if pw_end > pw_start && &out[pw_start..pw_end] != "[REDACTED]" {
                out.replace_range(pw_start..pw_end, "[REDACTED]");
                url_cursor = pw_start + "[REDACTED]".len() + 1;
                continue;
            }
        }
        url_cursor = auth_start + end_rel;
    }
    // 脱敏带可选前缀的 `key=value` / `key: value` 单值凭据（覆盖 `DB_PASSWORD`、`JWT_SECRET`、`OPENAI_API_KEY`、`dbPassword` 等，同时跳过 `tokenizer=`/`secret_count=` 等非敏感后缀）。
    for kv_name in [
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "access_key",
        "private_key",
    ] {
        let mut cursor = 0usize;
        while cursor < out.len() {
            let low_slice = out[cursor..].to_ascii_lowercase();
            let Some(rel_pos) = low_slice.find(kv_name) else {
                break;
            };
            let pos = cursor + rel_pos;
            let after_name = pos + kv_name.len();
            if after_name >= out.len() || !out.is_char_boundary(after_name) {
                cursor = after_name.min(out.len());
                continue;
            }
            // 仅要求敏感关键词紧邻值分隔符（或空白后接分隔符），避免误伤 `tokenizer=`/`secret_count=`。
            let next_ch = out[after_name..].chars().next();
            if next_ch.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                cursor = after_name;
                continue;
            }
            // 往前检查前缀仅允许合法标识符字符，若前缀结尾含 `_` 或驼峰/字母数字则视作同一敏感键名。
            let pre_ws = out[after_name..]
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .map(char::len_utf8)
                .sum::<usize>();
            let sep_pos = after_name + pre_ws;
            let Some(sep) = out[sep_pos..]
                .chars()
                .next()
                .filter(|c| *c == '=' || *c == ':')
            else {
                cursor = after_name;
                continue;
            };
            let key_end = sep_pos + sep.len_utf8();
            let ws_len = out[key_end..]
                .chars()
                .take_while(|c| c.is_whitespace() && !matches!(c, '\n' | '\r'))
                .map(char::len_utf8)
                .sum::<usize>();
            let val_start = key_end + ws_len;
            let rest = &out[val_start..];
            if rest.is_empty() {
                break;
            }
            let val_end = if let Some(q) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') {
                let after_q = &rest[1..];
                after_q
                    .find(q)
                    .map(|idx| val_start + 1 + idx + 1)
                    .unwrap_or(out.len())
            } else {
                let len = rest
                    .find(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')' | ']' | '}'))
                    .unwrap_or(rest.len());
                val_start + len
            };
            if val_end <= val_start || &out[val_start..val_end] == "[REDACTED]" {
                let step = out[val_start..].chars().next().map_or(1, char::len_utf8);
                cursor = val_end.max(val_start + step).min(out.len());
                continue;
            }
            out.replace_range(val_start..val_end, "[REDACTED]");
            cursor = val_start + "[REDACTED]".len();
        }
    }
    for marker in [
        "Bearer ", "sk-", "sk_live_", "sk_test_", "ghp_", "gho_", "ghu_", "ghs_", "glpat-",
        "xoxb-", "xoxp-", "xoxa-", "AIza", "AKIA",
    ] {
        let mut cursor = 0usize;
        while cursor < out.len() {
            let Some(rel_pos) = out[cursor..].find(marker) else {
                break;
            };
            let pos = cursor + rel_pos;
            let preceded_by_ident = out[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
            let start = pos + marker.len();
            if preceded_by_ident {
                cursor = start;
                continue;
            }
            let rest = &out[start..];
            let end_offset = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
                .unwrap_or(rest.len());
            if end_offset == 0 {
                cursor = start;
                continue;
            }
            let end = start + end_offset;
            if &out[start..end] == "[REDACTED]" {
                cursor = end;
                continue;
            }
            out.replace_range(start..end, "[REDACTED]");
            cursor = start + "[REDACTED]".len();
        }
    }
    out
}

/// 从 `+++ b/...` 或 `--- a/...` 差异头解析真实路径（保留空格并剥离可选引号，忽略 `/dev/null`）。
fn parse_header_path(line: &str, prefix: &str, strip_dir: &str) -> Option<String> {
    let raw = line.strip_prefix(prefix)?.trim_end_matches(['\r', '\n']);
    let unquoted = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(raw);
    if unquoted == "/dev/null" {
        return None;
    }
    Some(
        unquoted
            .strip_prefix(strip_dir)
            .unwrap_or(unquoted)
            .to_owned(),
    )
}

/// 从 `diff --git a/... b/...` 回退解析路径（优先处理带引号或含空格的 `a/X b/X`）。
fn parse_diff_git_fallback_path(rest: &str) -> String {
    let rest = rest.trim_end_matches(['\r', '\n']);
    if rest.starts_with('"') {
        if let Some(idx) = rest.rfind("\" \"b/") {
            let right = &rest[idx + 5..];
            let right = right.strip_suffix('"').unwrap_or(right);
            if !right.is_empty() {
                return right.to_owned();
            }
        }
        if let Some(idx) = rest.rfind(" \"b/") {
            let right = &rest[idx + 4..];
            let right = right.strip_suffix('"').unwrap_or(right);
            if !right.is_empty() {
                return right.to_owned();
            }
        }
    }
    if let Some(after_a) = rest.strip_prefix("a/")
        && let Some(idx) = after_a.rfind(" b/")
    {
        let right = after_a[idx + 3..].trim_matches('"');
        if !right.is_empty() {
            return right.to_owned();
        }
    }
    rest.split_whitespace()
        .nth(1)
        .map(|p| {
            let p = p.trim_matches('"');
            p.strip_prefix("b/").unwrap_or(p).to_owned()
        })
        .unwrap_or_default()
}

/// 按 `diff --git` 文件区块执行敏感路径/内容脱敏、行级凭据脱敏与锁文件降权，并按预算截断。
pub(crate) fn redact_and_prioritize_diff(diff: &str, max_bytes: usize) -> (String, usize) {
    let mut sections: Vec<(Option<String>, String, String)> = Vec::new();
    let mut cur_fallback = String::new();
    let mut cur_old_path: Option<String> = None;
    let mut cur_new_path: Option<String> = None;
    let mut cur_body = String::new();
    let mut in_hunk = false;
    let flush = |sections: &mut Vec<(Option<String>, String, String)>,
                 fallback_path: &mut String,
                 old_path: &mut Option<String>,
                 new_path: &mut Option<String>,
                 body: &mut String| {
        if !body.is_empty() {
            let old = old_path.take();
            let final_path = new_path
                .take()
                .or_else(|| old.clone())
                .unwrap_or_else(|| std::mem::take(fallback_path));
            fallback_path.clear();
            sections.push((old, final_path, std::mem::take(body)));
        }
    };
    for line in diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush(
                &mut sections,
                &mut cur_fallback,
                &mut cur_old_path,
                &mut cur_new_path,
                &mut cur_body,
            );
            cur_fallback = parse_diff_git_fallback_path(rest);
            in_hunk = false;
        } else if !in_hunk {
            if line.starts_with("@@ ")
                || line.starts_with("Binary files ")
                || line.starts_with("GIT binary patch")
            {
                in_hunk = true;
            } else if cur_new_path.is_none()
                && let Some(p) = parse_header_path(line, "+++ ", "b/")
            {
                cur_new_path = Some(p);
            } else if cur_old_path.is_none()
                && let Some(p) = parse_header_path(line, "--- ", "a/")
            {
                cur_old_path = Some(p);
            } else if cur_new_path.is_none()
                && let Some(p) = line
                    .strip_prefix("rename to ")
                    .or_else(|| line.strip_prefix("copy to "))
            {
                let trimmed = p.trim_end_matches(['\r', '\n']).trim_matches('"');
                if !trimmed.is_empty() {
                    cur_new_path = Some(trimmed.to_owned());
                }
            } else if cur_old_path.is_none()
                && let Some(p) = line
                    .strip_prefix("rename from ")
                    .or_else(|| line.strip_prefix("copy from "))
            {
                let trimmed = p.trim_end_matches(['\r', '\n']).trim_matches('"');
                if !trimmed.is_empty() {
                    cur_old_path = Some(trimmed.to_owned());
                }
            }
        }
        cur_body.push_str(line);
    }
    flush(
        &mut sections,
        &mut cur_fallback,
        &mut cur_old_path,
        &mut cur_new_path,
        &mut cur_body,
    );
    if sections.is_empty() {
        return (String::new(), 0);
    }
    let file_count = sections.len();
    let mut primary = Vec::new();
    let mut deferred = Vec::new();
    for (old_path, path, body) in sections {
        let check_path = if path.is_empty() {
            "diff.patch"
        } else {
            path.as_str()
        };
        if is_deferred_diff_path(check_path) {
            deferred.push(format!("[锁文件/生成产物略去详细补丁：{check_path}]\n"));
            continue;
        }
        let blocked_new = is_sensitive_diff_path(check_path) || body.as_bytes().contains(&0);
        let blocked_old = old_path
            .as_deref()
            .filter(|o| !o.is_empty() && *o != check_path)
            .is_some_and(is_sensitive_diff_path);
        if blocked_new || blocked_old {
            primary.push(format!("--- 敏感文件 {check_path}（已脱敏跳过正文）---\n"));
            continue;
        }
        let mut cleaned = String::with_capacity(body.len());
        let mut in_private_key = false;
        for seg in body.split_inclusive('\n') {
            let trimmed = seg.trim_end_matches(['\r', '\n']);
            let low = trimmed.to_ascii_lowercase();
            if low.contains("-----begin ") && low.contains("private key-----") {
                in_private_key = true;
                cleaned.push_str("[REDACTED_PRIVATE_KEY]\n");
                continue;
            }
            if in_private_key {
                if low.contains("-----end ") && low.contains("private key-----") {
                    in_private_key = false;
                }
                continue;
            }
            let eol = &seg[trimmed.len()..];
            cleaned.push_str(&redact_secret_line(trimmed));
            cleaned.push_str(eol);
        }
        primary.push(cleaned);
    }
    let mut out = String::new();
    let per_file_cap = if primary.len() > 1 {
        (max_bytes / 2).max(4096).min(max_bytes)
    } else {
        max_bytes
    };
    for block in primary.into_iter().chain(deferred) {
        if out.len() >= max_bytes {
            out.push_str("\n…（已达提示词字节预算，后续补丁已截断）\n");
            break;
        }
        let remain = max_bytes - out.len();
        if block.len() > per_file_cap && remain >= per_file_cap {
            out.push_str(truncate_utf8(&block, per_file_cap));
            out.push_str("\n…（单文件达配额上限，已截断）\n");
            continue;
        }
        if block.len() <= remain {
            out.push_str(&block);
        } else {
            out.push_str(truncate_utf8(&block, remain));
            out.push_str("\n…（已达提示词字节预算，当前文件已截断）\n");
            break;
        }
    }
    (out, file_count)
}

/// 从指定仓库/工作树通过 `gitspace-git` 读取暂存差异（为空则回退工作区变更与脱敏未跟踪片段）并拼接提交说明生成 Prompt。
pub fn build_commit_prompt(
    repo_root: &Path,
    branch: &str,
    custom_prompt: &str,
) -> io::Result<String> {
    build_commit_prompt_with_options(
        repo_root,
        branch,
        custom_prompt,
        &CommitPromptOptions::default(),
        None,
    )
}

/// 携带模板、Amend 上下文、最近提交风格与微调指令构建脱敏后的提交说明 Prompt。
pub fn build_commit_prompt_with_options(
    repo_root: &Path,
    branch: &str,
    custom_prompt: &str,
    opts: &CommitPromptOptions,
    cancel: Option<&gitspace_git::CancelToken>,
) -> io::Result<String> {
    let ctx = gitspace_git::history::read_commit_context(repo_root, 8, cancel)?;
    let (scope_label, stat, raw_diff) = if ctx.has_staged || ctx.staged_error.is_some() {
        if ctx.staged_diff.trim().is_empty()
            && let Some(err) = &ctx.staged_error
        {
            if ctx.staged_stat.trim().is_empty() {
                return Err(io::Error::other(format!("读取已暂存差异失败：{err}")));
            }
            let note = if ctx.staged_diff_truncated {
                format!("[已暂存补丁超出读取上限，仅附文件清单：{err}]\n")
            } else {
                format!("[读取已暂存补丁失败，仅附文件清单：{err}]\n")
            };
            (
                "已暂存变更（补丁超限，仅附文件清单）",
                ctx.staged_stat,
                note,
            )
        } else {
            ("已暂存变更", ctx.staged_stat, ctx.staged_diff)
        }
    } else {
        let mut wt_diff = ctx.working_diff;
        // 若无已跟踪文件差异但存在未跟踪文件，仅读取非敏感普通文件脱敏片段（最多 4 个 × 3 KiB）。
        if wt_diff.trim().is_empty() && !ctx.untracked_paths.is_empty() {
            let root_canon = repo_root.canonicalize().ok();
            let mut extra = String::new();
            let mut taken = 0usize;
            for rel in &ctx.untracked_paths {
                if taken >= 4 {
                    break;
                }
                let abs = repo_root.join(rel);
                let Ok(meta) = std::fs::symlink_metadata(&abs) else {
                    continue;
                };
                if !meta.is_file() || meta.file_type().is_symlink() {
                    continue;
                }
                if let (Some(root_c), Ok(abs_c)) = (&root_canon, abs.canonicalize())
                    && !abs_c.starts_with(root_c)
                {
                    continue;
                }
                let Ok(mut f) = std::fs::File::open(&abs) else {
                    continue;
                };
                let mut buf = [0u8; 3072];
                let Ok(n) = f.read(&mut buf) else {
                    continue;
                };
                let rel_str = rel.display().to_string();
                if is_sensitive_diff_path(&rel_str) || buf[..n].contains(&0) {
                    extra.push_str(&format!(
                        "diff --git a/{rel_str} b/{rel_str}\n--- 新增文件: {rel_str}（敏感或二进制，已跳过正文）---\n"
                    ));
                    taken += 1;
                    continue;
                }
                extra.push_str(&format!(
                    "diff --git a/{rel_str} b/{rel_str}\n--- 新增文件: {rel_str} ---\n"
                ));
                let text = String::from_utf8_lossy(&buf[..n]);
                for line in text.split_inclusive('\n') {
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    let eol = &line[trimmed.len()..];
                    extra.push_str(&redact_secret_line(trimmed));
                    extra.push_str(eol);
                }
                extra.push('\n');
                taken += 1;
            }
            wt_diff = extra;
        }
        ("当前工作区变更（暂存区为空）", ctx.working_stat, wt_diff)
    };

    if stat.trim().is_empty() && raw_diff.trim().is_empty() {
        return Err(io::Error::other("当前工作区没有可用于生成提交说明的变更"));
    }

    let head = if custom_prompt.trim().is_empty() {
        default_commit_prompt()
    } else {
        custom_prompt.trim().to_owned()
    };
    let (clipped_diff, _) = redact_and_prioritize_diff(&raw_diff, 24 * 1024);
    let mut prompt = format!("{head}\n\n{}", opts.template.guidance());
    if !ctx.recent_subjects.is_empty() {
        prompt.push_str("\n\n近期提交风格参考（最多 8 条）：\n");
        for subj in &ctx.recent_subjects {
            prompt.push_str("- ");
            prompt.push_str(&redact_secret_line(subj));
            prompt.push('\n');
        }
    }
    if opts.amend && !ctx.head_message.trim().is_empty() {
        prompt.push_str("\n当前正在修补（Amend）末次提交，原提交说明为：\n");
        let redacted_head = ctx
            .head_message
            .trim()
            .lines()
            .map(redact_secret_line)
            .collect::<Vec<_>>()
            .join("\n");
        prompt.push_str(truncate_utf8(&redacted_head, 2048));
        prompt.push('\n');
    }
    if let Some(instr) = opts
        .refine_instruction
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(prev) = opts
            .previous_draft
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        prompt.push_str(&format!(
            "\n微调要求：{instr}\n基于以下草稿修订（仍以实际变更内容为准，只输出最终正文）：\n{}\n",
            truncate_utf8(prev, 4096)
        ));
    }
    let redacted_stat = stat
        .trim()
        .lines()
        .map(redact_secret_line)
        .collect::<Vec<_>>()
        .join("\n");
    prompt.push_str(&format!(
        "\n分支：{branch}\n范围：{scope_label}\n\n文件清单：\n{redacted_stat}\n\n变更内容（已脱敏）：\n{clipped_diff}",
    ));
    Ok(prompt)
}

/// 决策 4A：构建提交前 Diff 风险自检 Prompt（严格仅读取已暂存、已脱敏的 Diff）。
pub fn build_risk_check_prompt(
    repo_root: &Path,
    branch: &str,
    cancel: Option<&gitspace_git::CancelToken>,
) -> io::Result<(String, usize)> {
    let ctx = gitspace_git::history::read_commit_context(repo_root, 4, cancel)?;
    if !ctx.has_staged && ctx.staged_error.is_none() && ctx.staged_diff.trim().is_empty() {
        return Err(io::Error::other(
            "暂存区为空：请先暂存待提交的变更后再执行提交前 AI 自检",
        ));
    }
    if ctx.staged_diff.trim().is_empty()
        && let Some(err) = &ctx.staged_error
    {
        return Err(io::Error::other(format!(
            "已暂存差异读取失败或超限，无法执行自检：{err}"
        )));
    }
    let (redacted_diff, file_count) = redact_and_prioritize_diff(&ctx.staged_diff, 28 * 1024);
    let redacted_stat = ctx
        .staged_stat
        .trim()
        .lines()
        .map(redact_secret_line)
        .collect::<Vec<_>>()
        .join("\n");
    let prompt = format!(
        "请作为资深代码审阅专家，对下方 Git 已暂存变更（已脱敏）进行提交前风险自检。\n\
         重点排查：逻辑缺陷、边界与空值/panic 风险、安全漏洞与凭据泄露、并发竞态、遗留调试代码。\n\
         严格只输出一个 JSON 对象，不要附加任何解释或 Markdown 围栏，格式如下：\n\
         {{\"summary\":\"一句话总评\",\"findings\":[{{\"severity\":\"high|medium|low\",\"file\":\"相对路径\",\"line\":42,\"title\":\"风险标题\",\"detail\":\"说明\",\"suggestion\":\"建议\"}}]}}\n\
         若未发现明显风险，请返回空数组 findings: []。\n\n\
         分支：{branch}\n已暂存文件清单：\n{redacted_stat}\n\n已暂存差异：\n{redacted_diff}",
    );
    Ok((prompt, file_count))
}

/// 解析模型返回的提交前风险自检文本为结构化报告（过滤越界路径，失败时安全降级）。
pub fn parse_risk_report(agent_name: String, raw: &str, checked_files: usize) -> DiffRiskReport {
    let clean = strip_code_fence(raw);
    let json_slice = if let (Some(start), Some(end)) = (clean.find('{'), clean.rfind('}'))
        && end >= start
    {
        &clean[start..=end]
    } else {
        clean.as_str()
    };
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(json_slice) {
        let summary = val
            .get("summary")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("已完成已暂存变更风险自检")
            .to_owned();
        let mut findings = Vec::new();
        if let Some(items) = val.get("findings").and_then(|v| v.as_array()) {
            for item in items.iter().take(40) {
                let Some(file_raw) = item
                    .get("file")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let rel = PathBuf::from(file_raw);
                if !gitspace_domain::history::work_path(&rel) {
                    continue;
                }
                let sev = match item
                    .get("severity")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_ascii_lowercase())
                    .as_deref()
                {
                    Some("high" | "critical" | "error") => RiskSeverity::High,
                    Some("low" | "info" | "minor") => RiskSeverity::Low,
                    _ => RiskSeverity::Medium,
                };
                let title = item
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("待复核风险项")
                    .to_owned();
                let detail = item
                    .get("detail")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_owned();
                let suggestion = item
                    .get("suggestion")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_owned();
                let line = item
                    .get("line")
                    .and_then(|v| v.as_u64())
                    .filter(|&n| n > 0 && n <= 1_000_000)
                    .map(|n| n as usize);
                findings.push(DiffRiskFinding {
                    severity: sev,
                    file: rel,
                    line,
                    title,
                    detail,
                    suggestion,
                });
            }
        }
        findings.sort_by_key(|f| f.severity);
        findings.truncate(20);
        return DiffRiskReport {
            agent_name,
            summary,
            findings,
            checked_files,
            parse_failed: false,
        };
    }
    DiffRiskReport {
        agent_name,
        summary: truncate_utf8(clean.trim(), 1200).to_owned(),
        findings: Vec::new(),
        checked_files,
        parse_failed: true,
    }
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
    let mut noop = |_chunk: &str| {};
    invoke_ai_agent_streaming(agent, prompt, cwd, None, &mut noop)
}

/// 支持协作取消与流式增量回调的第三方 AI Agent 调用入口。
pub fn invoke_ai_agent_streaming(
    agent: &AiAgentProfile,
    prompt: &str,
    cwd: &Path,
    cancel: Option<&gitspace_git::CancelToken>,
    on_chunk: &mut dyn FnMut(&str),
) -> io::Result<String> {
    if let Some(token) = cancel {
        token.check()?;
    }
    let timeout = Duration::from_secs(agent.timeout_secs.clamp(10, 300));
    match agent.kind {
        AiAgentKind::Cli => invoke_cli(agent, prompt, cwd, timeout, cancel, on_chunk),
        AiAgentKind::OpenAiCompat
        | AiAgentKind::OpenAiResponses
        | AiAgentKind::AnthropicMessages => invoke_http_api(agent, prompt, timeout, cancel),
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

/// 判断可执行路径或命令名是否为 `codex`。
fn is_codex_command(prog: &str) -> bool {
    Path::new(prog)
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("codex"))
}

/// 判断 CLI 错误信息是否指向模型不被支持或缺失。
fn is_codex_model_unsupported_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("model_not_found") || lower.contains("not supported")
}

/// 检查 CLI 参数中是否已显式指定模型（`-m`、`--model` 或 `-c/--config model=...`）。
fn cli_args_pin_model(args: &[String]) -> bool {
    let is_model_assignment = |s: &str| {
        s.trim_start()
            .strip_prefix("model")
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "-m" || arg == "--model" || arg.starts_with("--model=") {
            return true;
        }
        if (arg == "-c" || arg == "--config")
            && let Some(val) = iter.next()
            && is_model_assignment(val)
        {
            return true;
        }
        if let Some(val) = arg.strip_prefix("--config=")
            && is_model_assignment(val)
        {
            return true;
        }
    }
    false
}

/// 判断是否应追加 `--ignore-user-config` 重试一次 `codex exec`（仅针对未显式钉死模型且因 ChatGPT 账号不支持配置默认模型报错的场景）。
fn should_retry_codex_without_user_config(profile: &AiAgentProfile, err_msg: &str) -> bool {
    if !profile.model.trim().is_empty() || cli_args_pin_model(&profile.args) {
        return false;
    }
    if profile.args.first().map(String::as_str) != Some("exec")
        || profile.args.iter().any(|a| a == "--ignore-user-config")
    {
        return false;
    }
    err_msg
        .to_ascii_lowercase()
        .contains("not supported when using codex with a chatgpt account")
}

/// 构造在 `exec` 子命令后插入 `--ignore-user-config` 的回退档案。
fn build_codex_ignore_user_config_profile(profile: &AiAgentProfile) -> AiAgentProfile {
    let mut fallback = profile.clone();
    if fallback.args.first().map(String::as_str) == Some("exec") {
        fallback.args.insert(1, "--ignore-user-config".to_owned());
    }
    fallback
}

/// 判断两个可执行路径是否指向同一文件（仅在两端规范化均成功时按规范路径比较，避免双 `None` 误判相等）。
fn is_same_executable(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// 通过结构化 `Command` 调用本机 CLI Agent（绝不拼接 shell）。
/// 若配置的旧版 `codex` 因模型不受支持而失败，会自动重新探测新版重试，必要时忽略 `~/.codex/config.toml` 默认模型兜底重试一次。
fn invoke_cli(
    agent: &AiAgentProfile,
    prompt: &str,
    cwd: &Path,
    timeout: Duration,
    cancel: Option<&gitspace_git::CancelToken>,
    on_chunk: &mut dyn FnMut(&str),
) -> io::Result<String> {
    invoke_cli_with_newer_codex(agent, prompt, cwd, timeout, cancel, on_chunk, || {
        find_newest_codex_binary_with_refresh(true)
    })
}

/// 可注入新版 `codex` 探测闭包的 CLI 调用实现（便于单元测试校验回退顺序）。
fn invoke_cli_with_newer_codex<F>(
    agent: &AiAgentProfile,
    prompt: &str,
    cwd: &Path,
    timeout: Duration,
    cancel: Option<&gitspace_git::CancelToken>,
    on_chunk: &mut dyn FnMut(&str),
    resolve_newer_codex: F,
) -> io::Result<String>
where
    F: FnOnce() -> Option<PathBuf>,
{
    let first = invoke_cli_once(agent, prompt, cwd, timeout, cancel, on_chunk);
    let Err(mut last_err) = first else {
        return first;
    };
    if last_err.kind() == io::ErrorKind::Interrupted {
        return Err(last_err);
    }
    let prog = agent.command.trim();
    if is_codex_command(prog) && is_codex_model_unsupported_error(&last_err.to_string()) {
        let mut last_profile = agent.clone();
        // 重试 1：刷新并切换至本机探测到的最新版本 Codex 二进制。
        if let Some(newer) = resolve_newer_codex()
            && !is_same_executable(&newer, Path::new(prog))
        {
            let mut retry_profile = agent.clone();
            retry_profile.command = newer.display().to_string();
            match invoke_cli_once(&retry_profile, prompt, cwd, timeout, cancel, on_chunk) {
                Ok(out) => return Ok(out),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                Err(e) => {
                    last_err = e;
                    last_profile = retry_profile;
                }
            }
        }
        // 重试 2：若仍因 ChatGPT 账号不支持配置默认模型失败，临时跳过用户 config.toml 重试一次。
        if should_retry_codex_without_user_config(&last_profile, &last_err.to_string()) {
            let fallback_profile = build_codex_ignore_user_config_profile(&last_profile);
            match invoke_cli_once(&fallback_profile, prompt, cwd, timeout, cancel, on_chunk) {
                Ok(out) => return Ok(out),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                Err(e) => {
                    let lower = e.to_string().to_ascii_lowercase();
                    if !lower.contains("unexpected argument") && !lower.contains("unknown option") {
                        last_err = e;
                    }
                }
            }
        }
        let msg = last_err.to_string();
        if is_codex_model_unsupported_error(&msg) {
            return Err(io::Error::new(
                last_err.kind(),
                format!(
                    "{msg}（可在「设置 → 第三方 AI Agent」点击「重新探测」识别新版 Codex，或核对 ~/.codex/config.toml 中的 model 配置）"
                ),
            ));
        }
    }
    Err(last_err)
}

/// 单次结构化 `Command` 调用本机 CLI Agent。
/// 自动装配交互式登录 Shell 与 `mise` 环境，并发有界读取 `stdout`/`stderr` 并支持流式推送与协作取消。
fn invoke_cli_once(
    agent: &AiAgentProfile,
    prompt: &str,
    cwd: &Path,
    timeout: Duration,
    cancel: Option<&gitspace_git::CancelToken>,
    on_chunk: &mut dyn FnMut(&str),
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
    if let Some(effort) = agent
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| matches!(*s, "low" | "medium" | "high" | "xhigh"))
    {
        let mut replaced = false;
        for a in &mut args {
            if a.starts_with("model_reasoning_effort=") {
                *a = format!("model_reasoning_effort=\"{effort}\"");
                replaced = true;
            }
        }
        let is_codex = Path::new(&resolved_prog)
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("codex"));
        if !replaced && is_codex {
            let pos = args.iter().position(|a| a == "exec").map_or(0, |i| i + 1);
            args.insert(pos, "-c".to_owned());
            args.insert(pos + 1, format!("model_reasoning_effort=\"{effort}\""));
        }
    }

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
            if crate::repo_ops::validate_env_entry(key, v).is_err() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("Agent 附加环境变量 {key} 未通过安全校验"),
                ));
            }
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

    crate::cicd::configure_child_process_group(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| {
        io::Error::other(format!(
            "无法启动「{}」（{resolved_prog}）· {e}",
            agent.name
        ))
    })?;
    // 先启动 stdout / stderr 并发有界读取线程，再由独立线程写入 stdin，避免大 prompt 与大输出相互死锁。
    let stdin_pipe = child.stdin.take();
    let stream_stdout = output_guard.is_none();
    let (chunk_tx, chunk_rx) = std::sync::mpsc::channel::<String>();
    let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stdout_thread = child.stdout.take().map(|mut so| {
        let b = Arc::clone(&stdout_buf);
        std::thread::spawn(move || {
            let mut raw = Vec::new();
            let mut pending = Vec::<u8>::new();
            let mut buf = [0u8; 4096];
            loop {
                match so.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let remain = (1024 * 1024usize).saturating_sub(raw.len());
                        let take = n.min(remain);
                        if take > 0 {
                            raw.extend_from_slice(&buf[..take]);
                            if stream_stdout {
                                pending.extend_from_slice(&buf[..take]);
                                loop {
                                    match std::str::from_utf8(&pending) {
                                        Ok(text) => {
                                            if !text.is_empty() {
                                                let _ = chunk_tx.send(text.to_owned());
                                            }
                                            pending.clear();
                                            break;
                                        }
                                        Err(err) => {
                                            let valid = err.valid_up_to();
                                            if valid > 0 {
                                                if let Ok(text) =
                                                    std::str::from_utf8(&pending[..valid])
                                                {
                                                    let _ = chunk_tx.send(text.to_owned());
                                                }
                                                pending.drain(..valid);
                                            }
                                            if let Some(bad_len) = err.error_len() {
                                                let _ = chunk_tx.send("\u{FFFD}".to_owned());
                                                let drain_end = bad_len.min(pending.len());
                                                pending.drain(..drain_end);
                                                continue;
                                            }
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            if stream_stdout && !pending.is_empty() {
                let _ = chunk_tx.send(String::from_utf8_lossy(&pending).into_owned());
            }
            if let Ok(mut g) = b.lock() {
                *g = raw;
            }
        })
    });
    let stderr_thread = child.stderr.take().map(|mut se| {
        let b = Arc::clone(&stderr_buf);
        std::thread::spawn(move || {
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                match se.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let remain = (256 * 1024usize).saturating_sub(raw.len());
                        let take = n.min(remain);
                        if take > 0 {
                            raw.extend_from_slice(&buf[..take]);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            if let Ok(mut g) = b.lock() {
                *g = raw;
            }
        })
    });
    let stdin_thread = stdin_pipe.map(|mut stdin| {
        let bytes = prompt.as_bytes().to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
            let _ = stdin.flush();
        })
    });

    let start = Instant::now();
    let status = loop {
        while let Ok(chunk) = chunk_rx.try_recv() {
            on_chunk(&chunk);
        }
        if cancel.is_some_and(gitspace_git::CancelToken::is_cancelled) {
            crate::cicd::terminate_child_process_group(&mut child);
            // 取消时不阻塞等待可能仍持有继承管道的孙进程线程，避免永久挂起。
            drop(stdin_thread);
            drop(stdout_thread);
            drop(stderr_thread);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "已取消 AI 生成"));
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= timeout {
            crate::cicd::terminate_child_process_group(&mut child);
            drop(stdin_thread);
            drop(stdout_thread);
            drop(stderr_thread);
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("「{}」响应超时（{}s）", agent.name, timeout.as_secs()),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if let Some(t) = stdin_thread {
        let _ = t.join();
    }
    if let Some(t) = stdout_thread {
        let _ = t.join();
    }
    if let Some(t) = stderr_thread {
        let _ = t.join();
    }
    while let Ok(chunk) = chunk_rx.try_recv() {
        on_chunk(&chunk);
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
        let mut msg = summarize_cli_failure(&err, &out);
        if !agent.api_key.trim().is_empty() {
            msg = msg.replace(agent.api_key.trim(), "[REDACTED]");
        }
        for val in agent.extra_env.values() {
            let vt = val.trim();
            if vt.len() >= 6 {
                msg = msg.replace(vt, "[REDACTED]");
            }
        }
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
        .and_then(|g| crate::registry::read_regular(&g.path, 1024 * 1024).ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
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

/// 通过系统 `curl` 调用 HTTP API（支持 OpenAI Chat / Responses 与 Anthropic Messages；密钥走 `0600` 临时 Header 文件，支持取消）。
fn invoke_http_api(
    agent: &AiAgentProfile,
    prompt: &str,
    timeout: Duration,
    cancel: Option<&gitspace_git::CancelToken>,
) -> io::Result<String> {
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

    let temperature = f64::from(agent.temperature_x100.unwrap_or(20).clamp(0, 200)) / 100.0;
    let max_tokens = agent.max_tokens.unwrap_or(1024).clamp(128, 8192);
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
                "temperature": temperature,
                "max_tokens": max_tokens,
            });
            (u, p, false)
        }
        AiAgentKind::OpenAiResponses => {
            let u = if base.ends_with("/responses") {
                base.to_owned()
            } else {
                format!("{base}/responses")
            };
            let mut p = serde_json::json!({
                "model": model,
                "input": prompt,
                "temperature": temperature,
                "max_output_tokens": max_tokens,
            });
            if let Some(effort) = agent
                .reasoning_effort
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                p["reasoning"] = serde_json::json!({ "effort": effort });
            }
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
                "max_tokens": max_tokens,
                "temperature": temperature.min(1.0),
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

    let env_map = crate::cicd::toolchain::probe_login_shell_env_cached();
    let mut header_guard = None;
    let mut cmd = Command::new("curl");
    for (k, v) in env_map {
        cmd.env(k, v);
    }
    for (k, v) in &agent.extra_env {
        let ek = k.trim();
        if !ek.is_empty() && !v.is_empty() {
            if crate::repo_ops::validate_env_entry(ek, v).is_err() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("Agent 附加环境变量 {ek} 未通过安全校验"),
                ));
            }
            cmd.env(ek, v);
        }
    }
    if url.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "接口地址不能包含控制字符",
        ));
    }
    let mut cfg_temp = tempfile::Builder::new()
        .prefix("gitspace-ai-url-")
        .tempfile()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(cfg_temp.path(), std::fs::Permissions::from_mode(0o600))?;
    }
    let escaped_url = url.replace('\\', "\\\\").replace('"', "\\\"");
    writeln!(cfg_temp, "url = \"{escaped_url}\"")?;
    cfg_temp.flush()?;
    let (cfg_file, cfg_path) = cfg_temp.keep().map_err(|e| e.error)?;
    drop(cfg_file);
    let _url_cfg_guard = TempFileGuard {
        path: cfg_path.clone(),
    };
    cmd.args([
        "-q",
        "-sS",
        "--fail-with-body",
        "--proto",
        "=http,https",
        "--max-time",
        &timeout.as_secs().to_string(),
        "-K",
    ])
    .arg(&cfg_path)
    .args(["-H", "Content-Type: application/json"]);
    if is_anthropic {
        cmd.args(["-H", "anthropic-version: 2023-06-01"]);
    }
    let trimmed_key = key.trim();
    if !trimmed_key.is_empty() {
        if trimmed_key.contains(['\r', '\n', '\0']) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "API 密钥包含非法换行或空字符，已拒绝构造 HTTP 请求头",
            ));
        }
        let mut tmp = tempfile::Builder::new()
            .prefix("gitspace-hdr-")
            .tempfile()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600))?;
        }
        if is_anthropic && agent.api_key_env.trim() != "ANTHROPIC_AUTH_TOKEN" {
            writeln!(tmp, "x-api-key: {trimmed_key}")?;
        } else {
            writeln!(tmp, "Authorization: Bearer {trimmed_key}")?;
        }
        tmp.flush()?;
        let (file, path) = tmp.keep().map_err(|e| e.error)?;
        drop(file);
        cmd.arg("-H").arg(format!("@{}", path.display()));
        header_guard = Some(TempFileGuard { path });
    }
    cmd.args(["--data-binary", "@-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::cicd::configure_child_process_group(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::other(format!("无法调用 curl 请求接口 · {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&body);
            let _ = stdin.flush();
        });
    }
    let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let so_t = child.stdout.take().map(|so| {
        let b = Arc::clone(&stdout_buf);
        std::thread::spawn(move || {
            let mut raw = Vec::new();
            let _ = so.take(1024 * 1024).read_to_end(&mut raw);
            if let Ok(mut g) = b.lock() {
                *g = raw;
            }
        })
    });
    let se_t = child.stderr.take().map(|se| {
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
        if cancel.is_some_and(gitspace_git::CancelToken::is_cancelled) {
            crate::cicd::terminate_child_process_group(&mut child);
            if let Some(t) = so_t {
                let _ = t.join();
            }
            if let Some(t) = se_t {
                let _ = t.join();
            }
            drop(header_guard);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "已取消 AI 请求"));
        }
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if start.elapsed() >= timeout + Duration::from_secs(5) {
            crate::cicd::terminate_child_process_group(&mut child);
            if let Some(t) = so_t {
                let _ = t.join();
            }
            if let Some(t) = se_t {
                let _ = t.join();
            }
            drop(header_guard);
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("「{}」接口响应超时（{}s）", agent.name, timeout.as_secs()),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if let Some(t) = so_t {
        let _ = t.join();
    }
    if let Some(t) = se_t {
        let _ = t.join();
    }
    drop(header_guard);
    let out_bytes = stdout_buf.lock().map(|g| g.clone()).unwrap_or_default();
    let err_bytes = stderr_buf.lock().map(|g| g.clone()).unwrap_or_default();

    if !status.success() {
        let err = gitspace_domain::strip_ansi_and_control(&String::from_utf8_lossy(&err_bytes))
            .trim()
            .to_owned();
        let body_err =
            gitspace_domain::strip_ansi_and_control(&String::from_utf8_lossy(&out_bytes))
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
        let msg = if trimmed_key.is_empty() {
            msg
        } else {
            msg.replace(trimmed_key, "***")
        };
        return Err(io::Error::other(if msg.is_empty() {
            format!("接口调用失败（退出码 {}）", status.code().unwrap_or(-1))
        } else if msg.contains('\n') {
            format!("接口调用失败：\n{msg}")
        } else {
            format!("接口调用失败 · {msg}")
        }));
    }
    let val: serde_json::Value = serde_json::from_slice(&out_bytes)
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
            temperature_x100: None,
            max_tokens: None,
            reasoning_effort: None,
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

    #[test]
    fn redact_and_prioritize_diff_scrubs_secrets_and_defers_lockfiles() {
        let raw = "\
diff --git a/Cargo.lock b/Cargo.lock
index 111..222 100644
+checksum = \"deadbeef\"
diff --git a/.env.local b/.env.local
new file mode 100644
+DATABASE_URL=secret
diff --git a/src/auth.rs b/src/auth.rs
+let hdr = \"Authorization: Bearer placeholder\";
diff --git a/src/main.rs b/src/main.rs
+let tok = \"sk-abc123456789\";
+let ok = 42;
";
        let (out, count) = redact_and_prioritize_diff(raw, 4096);
        assert_eq!(count, 4);
        assert!(!out.contains("DATABASE_URL=secret"));
        assert!(out.contains("敏感文件 .env.local"));
        assert!(out.contains("src/auth.rs"));
        assert!(!out.contains("placeholder"));
        assert!(!out.contains("sk-abc123456789"));
        assert!(out.contains("[REDACTED]"));
        assert!(out.contains("let ok = 42;"));
        let pos_main = out.find("src/main.rs").unwrap_or(usize::MAX);
        let pos_lock = out.find("略去详细补丁：Cargo.lock").unwrap_or(0);
        assert!(pos_main < pos_lock);
    }

    #[cfg(unix)]
    #[test]
    fn invoke_cli_streaming_cancels_promptly_and_emits_chunks() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let stream_script = write_exec_script(
            tmp.path(),
            "stream-agent.sh",
            "#!/bin/sh\nprintf 'feat(git): '\nsleep 0.08\nprintf '流式输出\\n'\n",
        )?;
        let profile = AiAgentProfile {
            id: "test-stream".to_owned(),
            name: "Stream Agent".to_owned(),
            kind: AiAgentKind::Cli,
            command: stream_script.display().to_string(),
            args: Vec::new(),
            pass_via_stdin: false,
            base_url: String::new(),
            model: String::new(),
            api_key_env: String::new(),
            api_key: String::new(),
            extra_env: BTreeMap::new(),
            timeout_secs: 15,
            temperature_x100: None,
            max_tokens: None,
            reasoning_effort: None,
            custom: true,
        };
        let mut chunks = Vec::new();
        let full = invoke_ai_agent_streaming(&profile, "", tmp.path(), None, &mut |c| {
            chunks.push(c.to_owned());
        })?;
        assert_eq!(full, "feat(git): 流式输出");
        assert!(!chunks.is_empty());

        let slow_script = write_exec_script(
            tmp.path(),
            "slow-agent.sh",
            "#!/bin/sh\nsleep 10\necho late\n",
        )?;
        let slow_profile = AiAgentProfile {
            command: slow_script.display().to_string(),
            ..profile
        };
        let cancel = gitspace_git::CancelToken::new();
        let cancel_bg = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            cancel_bg.cancel();
        });
        let err =
            invoke_ai_agent_streaming(&slow_profile, "", tmp.path(), Some(&cancel), &mut |_| {})
                .err()
                .ok_or_else(|| io::Error::other("expected cancel error"))?;
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        Ok(())
    }

    #[test]
    fn parse_risk_report_handles_json_fences_path_guards_and_fallback() {
        let fenced = "```json\n{\n  \"summary\": \"发现 2 项需复核\",\n  \"findings\": [\n    {\"severity\":\"low\",\"file\":\"src/lib.rs\",\"line\":10,\"title\":\"低危提示\",\"detail\":\"d\",\"suggestion\":\"s\"},\n    {\"severity\":\"high\",\"file\":\"../escape.rs\",\"line\":1,\"title\":\"越界\",\"detail\":\"d\",\"suggestion\":\"s\"},\n    {\"severity\":\"high\",\"file\":\"src/main.rs\",\"line\":42,\"title\":\"高危 panic\",\"detail\":\"unwrap\",\"suggestion\":\"返回 Err\"}\n  ]\n}\n```";
        let report = parse_risk_report("TestAgent".into(), fenced, 3);
        assert_eq!(report.summary, "发现 2 项需复核");
        assert_eq!(report.checked_files, 3);
        assert_eq!(report.findings.len(), 2);
        assert_eq!(report.findings[0].severity, RiskSeverity::High);
        assert_eq!(report.findings[0].file, PathBuf::from("src/main.rs"));
        assert_eq!(report.findings[0].line, Some(42));
        assert_eq!(report.findings[1].severity, RiskSeverity::Low);

        let fallback = parse_risk_report("TestAgent".into(), "未返回 JSON 的普通建议", 1);
        assert_eq!(fallback.summary, "未返回 JSON 的普通建议");
        assert!(fallback.findings.is_empty());
        assert!(fallback.parse_failed);
        assert!(!report.parse_failed);
    }

    #[test]
    fn redact_secret_line_covers_urls_tokens_and_cookies() {
        let url_line = "url = https://alice:s3cr3tPass@git.example.com/org/repo.git";
        let red_url = redact_secret_line(url_line);
        assert!(!red_url.contains("s3cr3tPass"));
        assert!(red_url.contains("alice:[REDACTED]@git.example.com"));

        let multi = "token: glpat-abc12345 xoxb-999-aaa AIzaSyDummyKey123 sk_live_xyz789";
        let red_multi = redact_secret_line(multi);
        assert!(!red_multi.contains("glpat-abc12345"));
        assert!(!red_multi.contains("999-aaa"));
        assert!(!red_multi.contains("SyDummyKey123"));
        assert!(!red_multi.contains("xyz789"));

        let cookie = "Cookie: session=topsecret123; theme=dark";
        let red_cookie = redact_secret_line(cookie);
        assert!(!red_cookie.contains("topsecret123"));
        assert!(red_cookie.contains("[REDACTED]"));
    }

    #[test]
    fn redact_and_prioritize_diff_keeps_auth_source_and_caps_per_file() {
        let auth_diff = "diff --git a/src/auth.rs b/src/auth.rs\n--- a/src/auth.rs\n+++ b/src/auth.rs\n@@ -1,2 +1,2 @@\n-let password = \"old_pw\";\n+let password = \"new_pw\";\n+let token_ok = check_token(user);\n";
        let (out, count) = redact_and_prioritize_diff(auth_diff, 4096);
        assert_eq!(count, 1);
        assert!(out.contains("check_token(user)"));
        assert!(!out.contains("old_pw"));
        assert!(!out.contains("new_pw"));

        let big_body = "x".repeat(12_000);
        let two_files = format!(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n+{big_body}\ndiff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -1 +1 @@\n+fn keep_me() {{}}\n"
        );
        let (capped, count2) = redact_and_prioritize_diff(&two_files, 12_000);
        assert_eq!(count2, 2);
        assert!(capped.contains("单文件达配额上限"));
        assert!(capped.contains("fn keep_me()"));
    }

    #[test]
    fn redact_secret_line_handles_multiple_secrets_and_benign_prefixes() {
        let line =
            "task-id=123 disk-size=10 token=sk-first123456 backup=sk-second789012 ghp_abc123";
        let redacted = redact_secret_line(line);
        assert!(redacted.contains("task-id=123"));
        assert!(redacted.contains("disk-size=10"));
        assert!(!redacted.contains("first123456"));
        assert!(!redacted.contains("second789012"));
        assert!(!redacted.contains("abc123"));
        assert_eq!(redacted.matches("[REDACTED]").count(), 3);
    }

    #[test]
    fn redact_secret_line_handles_prefixed_secret_keys() {
        let line = "DB_PASSWORD=supersecret OPENAI_API_KEY=sk-proj-99999 dbPassword: camelVal ok=1";
        let redacted = redact_secret_line(line);
        assert!(!redacted.contains("supersecret"));
        assert!(!redacted.contains("sk-proj-99999"));
        assert!(!redacted.contains("camelVal"));
        assert!(redacted.contains("ok=1"));
        assert_eq!(redacted.matches("[REDACTED]").count(), 3);
    }

    #[test]
    fn redact_secret_line_handles_unicode_whitespace_without_panic() {
        let line = "token:\u{3000}secret123 secret:\u{00a0}val456 ok=1";
        let redacted = redact_secret_line(line);
        assert!(!redacted.contains("secret123"));
        assert!(!redacted.contains("val456"));
        assert!(redacted.contains("ok=1"));
    }

    #[test]
    fn redact_and_prioritize_diff_handles_spaces_in_sensitive_paths() {
        let diff = "diff --git a/my dir/.env b/my dir/.env\nnew file mode 100644\n--- /dev/null\n+++ b/my dir/.env\n@@ -0,0 +1 @@\n+FOO=secretvalue\n";
        let (out, count) = redact_and_prioritize_diff(diff, 4096);
        assert_eq!(count, 1);
        assert!(out.contains("敏感文件 my dir/.env"));
        assert!(!out.contains("secretvalue"));

        let rename_diff = "diff --git a/.env b/safe.txt\nsimilarity index 90%\nrename from .env\nrename to safe.txt\n--- a/.env\n+++ b/safe.txt\n@@ -1 +1 @@\n-BAR=oldsecret\n+BAR=newval\n";
        let (out2, count2) = redact_and_prioritize_diff(rename_diff, 4096);
        assert_eq!(count2, 1);
        assert!(out2.contains("敏感文件 safe.txt"));
        assert!(!out2.contains("oldsecret"));
        assert!(!out2.contains("newval"));

        // hunk 正文中的 `+++ harmless.rs` / `--- harmless.rs` 绝不能覆盖 `.env` 敏感路径判定。
        let spoof_diff = "diff --git a/.env b/.env\nnew file mode 100644\n--- /dev/null\n+++ b/.env\n@@ -0,0 +1,2 @@\n+++ harmless.rs\n+DB_HOST=internal.example\n";
        let (out3, count3) = redact_and_prioritize_diff(spoof_diff, 4096);
        assert_eq!(count3, 1);
        assert!(out3.contains("敏感文件 .env"));
        assert!(!out3.contains("internal.example"));

        let quoted_bin = "diff --git \"a/my dir/.env\" \"b/my dir/.env\"\nnew file mode 100644\nGIT binary patch\n";
        let (out4, count4) = redact_and_prioritize_diff(quoted_bin, 4096);
        assert_eq!(count4, 1);
        assert!(out4.contains("敏感文件 my dir/.env"));
    }

    #[test]
    fn invoke_http_api_rejects_newline_in_api_key() {
        let agent = AiAgentProfile {
            id: "test-http".into(),
            name: "TestHTTP".into(),
            kind: AiAgentKind::OpenAiCompat,
            command: String::new(),
            args: Vec::new(),
            pass_via_stdin: true,
            base_url: "http://127.0.0.1:1/v1".into(),
            model: "test".into(),
            api_key_env: String::new(),
            api_key: "sk-good\r\nX-Injected: evil".into(),
            extra_env: BTreeMap::new(),
            timeout_secs: 5,
            temperature_x100: None,
            max_tokens: None,
            reasoning_effort: None,
            custom: true,
        };
        let Err(err) = invoke_http_api(&agent, "hello", Duration::from_secs(5), None) else {
            panic!("must reject CR/LF in API key");
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn extract_codex_binary_from_bundle_prefers_native_app_then_entrypoint_then_legacy()
    -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let bundle = tmp.path().join("FakeDesktop.app");
        let native = bundle.join("Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex");
        let entry = bundle.join("Contents/Resources/codex-cli/bin/codex");
        let legacy = bundle.join("Contents/Resources/codex");

        assert!(extract_codex_binary_from_bundle(&bundle).is_none());

        if let Some(parent) = legacy.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&legacy, b"legacy")?;
        assert_eq!(extract_codex_binary_from_bundle(&bundle), Some(legacy));

        if let Some(parent) = entry.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&entry, b"entry")?;
        assert_eq!(extract_codex_binary_from_bundle(&bundle), Some(entry));

        if let Some(parent) = native.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&native, b"native")?;
        assert_eq!(extract_codex_binary_from_bundle(&bundle), Some(native));
        Ok(())
    }

    #[test]
    fn should_retry_codex_without_user_config_respects_explicit_model_and_error_scope() {
        let chatgpt_err =
            "The 'sample-model' model is not supported when using Codex with a ChatGPT account.";
        let base = AiAgentProfile {
            id: "codex".into(),
            name: "Codex CLI".into(),
            kind: AiAgentKind::Cli,
            command: "/tmp/codex".into(),
            args: vec![
                "exec".into(),
                "--ephemeral".into(),
                "-c".into(),
                "model_reasoning_effort=\"low\"".into(),
            ],
            pass_via_stdin: true,
            base_url: String::new(),
            model: String::new(),
            api_key_env: String::new(),
            api_key: String::new(),
            extra_env: BTreeMap::new(),
            timeout_secs: 30,
            temperature_x100: None,
            max_tokens: None,
            reasoning_effort: None,
            custom: false,
        };
        assert!(should_retry_codex_without_user_config(&base, chatgpt_err));
        assert!(!should_retry_codex_without_user_config(
            &base,
            "model_not_found on custom relay provider"
        ));

        let mut with_profile_model = base.clone();
        with_profile_model.model = "custom-model".into();
        assert!(!should_retry_codex_without_user_config(
            &with_profile_model,
            chatgpt_err
        ));

        for extra_args in [
            vec!["-m", "custom-model"],
            vec!["--model", "custom-model"],
            vec!["--model=custom-model"],
            vec!["-c", "model=\"custom-model\""],
            vec!["--config", " model = \"custom-model\""],
            vec!["--config=model=\"custom-model\""],
            vec!["--ignore-user-config"],
        ] {
            let mut p = base.clone();
            p.args.extend(extra_args.into_iter().map(str::to_owned));
            assert!(
                !should_retry_codex_without_user_config(&p, chatgpt_err),
                "unexpected retry for args: {:?}",
                p.args
            );
        }

        let mut non_exec = base;
        non_exec.args = vec!["--ephemeral".into()];
        assert!(!should_retry_codex_without_user_config(
            &non_exec,
            chatgpt_err
        ));
    }

    #[cfg(unix)]
    #[test]
    fn invoke_cli_retries_codex_with_newer_binary_before_ignore_user_config() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let old_dir = tmp.path().join("old");
        let new_dir = tmp.path().join("new");
        std::fs::create_dir_all(&old_dir)?;
        std::fs::create_dir_all(&new_dir)?;
        let old_bin = write_exec_script(
            &old_dir,
            "codex",
            "#!/bin/sh\necho \"The 'sample-model' model is not supported when using Codex with a ChatGPT account.\" >&2\nexit 1\n",
        )?;
        let new_bin = write_exec_script(
            &new_dir,
            "codex",
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"--ignore-user-config\" ]; then\n    echo 'should not ignore config when newer codex succeeds' >&2\n    exit 9\n  fi\ndone\necho 'feat: newer codex ok'\n",
        )?;
        let profile = AiAgentProfile {
            id: "codex".into(),
            name: "Codex CLI".into(),
            kind: AiAgentKind::Cli,
            command: old_bin.display().to_string(),
            args: vec!["exec".into(), "--ephemeral".into()],
            pass_via_stdin: false,
            base_url: String::new(),
            model: String::new(),
            api_key_env: String::new(),
            api_key: String::new(),
            extra_env: BTreeMap::new(),
            timeout_secs: 15,
            temperature_x100: None,
            max_tokens: None,
            reasoning_effort: None,
            custom: false,
        };
        let out = invoke_cli_with_newer_codex(
            &profile,
            "",
            tmp.path(),
            Duration::from_secs(15),
            None,
            &mut |_| {},
            || Some(new_bin),
        )?;
        assert_eq!(out, "feat: newer codex ok");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn invoke_cli_retries_codex_with_ignore_user_config_on_chatgpt_model_error() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let bin = write_exec_script(
            tmp.path(),
            "codex",
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"--ignore-user-config\" ]; then\n    echo 'feat: ignore config ok'\n    exit 0\n  fi\ndone\necho \"The 'sample-model' model is not supported when using Codex with a ChatGPT account.\" >&2\nexit 1\n",
        )?;
        let profile = AiAgentProfile {
            id: "codex".into(),
            name: "Codex CLI".into(),
            kind: AiAgentKind::Cli,
            command: bin.display().to_string(),
            args: vec!["exec".into(), "--ephemeral".into()],
            pass_via_stdin: false,
            base_url: String::new(),
            model: String::new(),
            api_key_env: String::new(),
            api_key: String::new(),
            extra_env: BTreeMap::new(),
            timeout_secs: 15,
            temperature_x100: None,
            max_tokens: None,
            reasoning_effort: None,
            custom: false,
        };
        let out = invoke_cli_with_newer_codex(
            &profile,
            "",
            tmp.path(),
            Duration::from_secs(15),
            None,
            &mut |_| {},
            || None,
        )?;
        assert_eq!(out, "feat: ignore config ok");
        Ok(())
    }

    #[test]
    fn is_same_executable_does_not_treat_two_missing_paths_as_equal() {
        let a = Path::new("/nonexistent-gitspace-test-a/codex");
        let b = Path::new("/nonexistent-gitspace-test-b/codex");
        assert!(!is_same_executable(a, b));
        assert!(is_same_executable(a, a));
    }
}
