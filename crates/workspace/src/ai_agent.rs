//! 第三方 AI Agent 配置、自动探测与安全调用引擎。
//! 同时支持本机 CLI Agent（如 Claude Code、Codex CLI、Gemini CLI、OpenCode、Aider 或自定义可执行程序）
//! 与 OpenAI 兼容 HTTP API；API Key 优先读环境变量，落盘配置强制 Unix `0600`，绝不写入命令行或日志。

use crate::registry::{LocalRegistry, read_json, require_directory, write_json};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// 第三方 AI Agent 接入类型。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiAgentKind {
    /// 本机 CLI 工具（结构化传参，不经过 shell）。
    #[default]
    Cli,
    /// OpenAI 兼容 Chat Completions 接口（如 Ollama、LM Studio、DeepSeek、OpenAI、中转网关等）。
    OpenAiCompat,
}

impl AiAgentKind {
    /// 简短中文标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Cli => "CLI",
            Self::OpenAiCompat => "API",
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
    /// CLI 参数模板（支持 `{prompt}` 占位符）。
    #[serde(default)]
    pub args: Vec<String>,
    /// 是否通过标准输入传入 Prompt（避免超长 diff 超过命令行长度上限）。
    #[serde(default = "default_true")]
    pub pass_via_stdin: bool,
    /// OpenAI 兼容接口地址（如 `http://127.0.0.1:11434/v1`）。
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

/// 在常见路径及 `$PATH` 中只读查找可执行文件。
fn find_cli_binary(name: &str) -> Option<PathBuf> {
    let mut dirs = Vec::new();
    for p in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        dirs.push(PathBuf::from(p));
    }
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".npm-global/bin"));
        dirs.push(home.join(".volta/bin"));
        dirs.push(home.join(".cargo/bin"));
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&path_var) {
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    for dir in dirs {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// 只读探测本机已安装的常见第三方 AI Agent CLI。
pub fn detect_installed_cli_agents() -> Vec<AiAgentProfile> {
    let specs: &[(&str, &str, &str, &[&str], bool)] = &[
        (
            "claude",
            "Claude Code",
            "claude",
            &["-p", "--output-format", "text"],
            true,
        ),
        ("codex", "Codex CLI", "codex", &["exec", "-"], true),
        ("gemini", "Gemini CLI", "gemini", &["-p", "{prompt}"], false),
        ("opencode", "OpenCode", "opencode", &["run", "{prompt}"], false),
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
        if let Some(path) = find_cli_binary(bin) {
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
            vec!["-p".into(), "--output-format".into(), "text".into()],
            true,
        )
    } else if lower.contains("codex") {
        (vec!["exec".into(), "-".into()], true)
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
        timeout_secs: default_timeout(),
        custom: true,
    }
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
pub fn build_commit_prompt(repo_root: &Path, branch: &str, custom_prompt: &str) -> io::Result<String> {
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

/// 临时 Header 文件守卫（RAII 删除，确保 API Key 不进入命令行参数与日志）。
struct TempHeaderGuard {
    path: PathBuf,
}

impl Drop for TempHeaderGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 调用配置的第三方 AI Agent 生成文本响应（带超时与安全传参）。
pub fn invoke_ai_agent(agent: &AiAgentProfile, prompt: &str, cwd: &Path) -> io::Result<String> {
    let timeout = Duration::from_secs(agent.timeout_secs.clamp(10, 300));
    match agent.kind {
        AiAgentKind::Cli => invoke_cli(agent, prompt, cwd, timeout),
        AiAgentKind::OpenAiCompat => invoke_openai_compat(agent, prompt, timeout),
    }
}

/// 通过结构化 `Command` 调用本机 CLI Agent（绝不拼接 shell）。
fn invoke_cli(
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
    let mut replaced_placeholder = false;
    let args: Vec<String> = agent
        .args
        .iter()
        .map(|a| {
            if a.contains("{prompt}") {
                replaced_placeholder = true;
                a.replace("{prompt}", prompt)
            } else {
                a.clone()
            }
        })
        .collect();
    let mut cmd = Command::new(prog);
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    }
    cmd.args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if agent.pass_via_stdin || !replaced_placeholder {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::other(format!("无法启动「{}」· {e}", agent.name)))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(prompt.as_bytes());
        let _ = stdin.flush();
    }
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let mut out = String::new();
            let mut err = String::new();
            if let Some(mut so) = child.stdout.take() {
                let _ = so.read_to_string(&mut out);
            }
            if let Some(mut se) = child.stderr.take() {
                let _ = se.read_to_string(&mut err);
            }
            if !status.success() {
                let msg = err.trim();
                return Err(io::Error::other(if msg.is_empty() {
                    format!("「{}」返回退出码 {}", agent.name, status.code().unwrap_or(-1))
                } else {
                    format!("「{}」执行失败 · {}", agent.name, truncate_utf8(msg, 300))
                }));
            }
            let clean = strip_code_fence(&out);
            if clean.is_empty() {
                return Err(io::Error::other(format!("「{}」返回空内容", agent.name)));
            }
            return Ok(clean);
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("「{}」响应超时（{}s）", agent.name, timeout.as_secs()),
            ));
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}

/// 通过系统 `curl` 调用 OpenAI 兼容 `chat/completions` 接口（密钥走 `0600` 临时 Header 文件，绝不进命令行）。
fn invoke_openai_compat(
    agent: &AiAgentProfile,
    prompt: &str,
    timeout: Duration,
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
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "请填写模型名称"));
    }
    let url = if base.ends_with("/chat/completions") {
        base.to_owned()
    } else {
        format!("{base}/chat/completions")
    };
    let key = if !agent.api_key_env.trim().is_empty() {
        std::env::var(agent.api_key_env.trim()).unwrap_or_else(|_| agent.api_key.clone())
    } else {
        agent.api_key.clone()
    };

    let payload = serde_json::json!({
        "model": model,
        "messages": [
            { "role": "user", "content": prompt }
        ],
        "temperature": 0.2,
    });
    let body = serde_json::to_vec(&payload)
        .map_err(|e| io::Error::other(format!("请求序列化失败 · {e}")))?;

    let mut header_guard = None;
    let mut cmd = Command::new("curl");
    cmd.args([
        "-sS",
        "--fail-with-body",
        "--max-time",
        &timeout.as_secs().to_string(),
        "-H",
        "Content-Type: application/json",
    ]);
    if !key.trim().is_empty() {
        let mut tmp = tempfile::Builder::new()
            .prefix("gitspace-hdr-")
            .tempfile()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600));
        }
        writeln!(tmp, "Authorization: Bearer {}", key.trim())?;
        tmp.flush()?;
        let (file, path) = tmp.keep().map_err(|e| e.error)?;
        drop(file);
        cmd.arg("-H").arg(format!("@{}", path.display()));
        header_guard = Some(TempHeaderGuard { path });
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
        let err = String::from_utf8_lossy(&output.stderr);
        let body_err = String::from_utf8_lossy(&output.stdout);
        let msg = if err.trim().is_empty() {
            body_err.trim()
        } else {
            err.trim()
        };
        return Err(io::Error::other(format!(
            "接口调用失败 · {}",
            truncate_utf8(msg, 300)
        )));
    }
    let val: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| io::Error::other(format!("响应解析失败 · {e}")))?;
    let content = val
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|s| s.as_str())
        .ok_or_else(|| io::Error::other("接口响应缺少 choices[0].message.content"))?;
    let clean = strip_code_fence(content);
    if clean.is_empty() {
        return Err(io::Error::other("模型返回空内容"));
    }
    Ok(clean)
}
