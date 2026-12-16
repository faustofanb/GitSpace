//! GitSpace v2 Dual-Layer Plugin API & External Process Plugin Host.
//!
//! Layer 1 (First-Party Modular Plugins):
//! - `gitspace.workflow`  — Requirement & Worktree Contract Engine (smooth Praxis replacement)
//! - `gitspace.knowledge` — Workspace Knowledge Hub (FTS5/CJK search + Markdown/Mermaid preview)
//! - `gitspace.codegraph` — Multi-Repo CodeGraph Index & Call-Chain Explorer
//! - `gitspace.ai-review` — Cross-Repo Tree AI Review & Shadow Turns
//!
//! Layer 2 (External Third-Party Plugins):
//! - Discovers `plugin.toml` manifests under `~/.gitspace/plugins/`, configured external dirs,
//!   and `<workspace>/.gitspace/plugins/`.
//! - Bridges process-isolated `mcp-stdio` plugins into the unified `gitspace mcp` gateway under
//!   collision-free `plugin.<id>.<tool>` names.
//! - Dispatches lifecycle hooks (`requirement.created`, `worktree.created`, etc.) to `hook-cli`
//!   plugins with optional `fail_closed` validation gating.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PLUGIN_WORKFLOW: &str = "gitspace.workflow";
pub const PLUGIN_KNOWLEDGE: &str = "gitspace.knowledge";
pub const PLUGIN_CODEGRAPH: &str = "gitspace.codegraph";
/// The standalone CodeGraph service owns code indexing unless explicitly opted in.
pub const BUILTIN_CODEGRAPH_DEFAULT: bool = false;
pub const PLUGIN_AI_REVIEW: &str = "gitspace.ai-review";

/// Metadata for a first-party modular built-in plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuiltinPluginDescriptor {
    pub id: &'static str,
    pub name_zh: &'static str,
    pub description_zh: &'static str,
    pub version: &'static str,
    pub default_enabled: bool,
    pub provides_ui: bool,
    pub provides_mcp: bool,
}

/// Authoritative catalog of first-party modular GitSpace v2 plugins.
pub fn builtin_plugins() -> Vec<BuiltinPluginDescriptor> {
    vec![
        BuiltinPluginDescriptor {
            id: PLUGIN_WORKFLOW,
            name_zh: "需求与工作树引擎（替代 Praxis）",
            description_zh: "新建跨仓需求、自动同步模板创建隔离工作树、状态机与验收证据管理，并向 AI 暴露工作流 MCP 工具",
            version: env!("CARGO_PKG_VERSION"),
            default_enabled: true,
            provides_ui: true,
            provides_mcp: true,
        },
        BuiltinPluginDescriptor {
            id: PLUGIN_KNOWLEDGE,
            name_zh: "知识库与文档预览",
            description_zh: "增量索引 knowledge/ 与项目文档（SQLite FTS5 + 中文分词），支持 Markdown/Mermaid/SQL 原生预览与知识 MCP",
            version: env!("CARGO_PKG_VERSION"),
            default_enabled: true,
            provides_ui: true,
            provides_mcp: true,
        },
        BuiltinPluginDescriptor {
            id: PLUGIN_CODEGRAPH,
            name_zh: "内置代码图谱（实验）",
            description_zh: "默认停用。代码索引与调用链请使用独立 CodeGraph。知识库全文检索不受影响。",
            version: env!("CARGO_PKG_VERSION"),
            default_enabled: BUILTIN_CODEGRAPH_DEFAULT,
            provides_ui: true,
            provides_mcp: true,
        },
        BuiltinPluginDescriptor {
            id: PLUGIN_AI_REVIEW,
            name_zh: "跨仓智能审阅与影子树",
            description_zh: "树形压缩目录跨仓 Diff 审阅、静态风险体检、行间批注、AI 交接包与影子树轮次时间线",
            version: env!("CARGO_PKG_VERSION"),
            default_enabled: true,
            provides_ui: true,
            provides_mcp: true,
        },
    ]
}

/// Protocol used by an external third-party plugin process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ExternalPluginProtocol {
    /// Standard MCP JSON-RPC 2.0 over stdin/stdout (exposes tools into `gitspace mcp`).
    #[default]
    McpStdio,
    /// One-shot CLI command receiving lifecycle Hook JSON on stdin.
    HookCli,
}

impl ExternalPluginProtocol {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::McpStdio => "MCP Stdio 工具插件",
            Self::HookCli => "生命周期 Hook 插件",
        }
    }
}

/// Runtime launch specification inside `plugin.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalPluginRuntime {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub protocol: ExternalPluginProtocol,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

fn default_timeout_ms() -> u64 {
    8_000
}

/// Declared capabilities inside `plugin.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExternalPluginCapabilities {
    #[serde(default)]
    pub mcp_tools: bool,
    #[serde(default)]
    pub hooks: Vec<String>,
    /// If true, a non-zero exit code from a hook blocks the triggering workflow operation.
    #[serde(default)]
    pub fail_closed: bool,
}

/// Parsed `plugin.toml` manifest for an external third-party plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalPluginManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    pub runtime: ExternalPluginRuntime,
    #[serde(default)]
    pub capabilities: ExternalPluginCapabilities,
}

fn default_schema_version() -> u32 {
    1
}

fn default_version() -> String {
    "0.1.0".to_string()
}

/// Scope where an external plugin was discovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginScope {
    Global,
    CustomDir,
    Workspace,
}

impl PluginScope {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Global => "全局插件",
            Self::CustomDir => "自定义目录",
            Self::Workspace => "当前工作区",
        }
    }
}

/// Discovered external third-party plugin record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalPluginRecord {
    pub manifest: ExternalPluginManifest,
    pub plugin_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub scope: PluginScope,
    pub enabled: bool,
}

/// Tool schema probed from an external `mcp-stdio` plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalToolSpec {
    pub plugin_id: String,
    pub raw_name: String,
    pub namespaced_name: String,
    pub description: String,
    pub input_schema: Value,
}

/// Standard lifecycle events emitted to subscribed `hook-cli` plugins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LifecycleHookEvent {
    RequirementCreated,
    RequirementUpdated,
    WorktreeCreated,
    KnowledgeUpdated,
    ReviewCompleted,
}

impl LifecycleHookEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RequirementCreated => "requirement.created",
            Self::RequirementUpdated => "requirement.updated",
            Self::WorktreeCreated => "worktree.created",
            Self::KnowledgeUpdated => "knowledge.updated",
            Self::ReviewCompleted => "review.completed",
        }
    }
}

/// Outcome returned from invoking one external lifecycle hook plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookOutcome {
    pub plugin_id: String,
    pub event: String,
    pub ok: bool,
    pub fail_closed: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Default global directory for third-party plugins: `~/.gitspace/plugins`.
pub fn default_global_plugins_dir() -> PathBuf {
    if let Ok(explicit) = std::env::var("GITSPACE_PLUGINS_DIR") {
        if !explicit.trim().is_empty() {
            return PathBuf::from(explicit);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".gitspace").join("plugins");
    }
    PathBuf::from(".gitspace/plugins")
}

/// Sanitize a plugin ID into a safe MCP tool namespace segment.
pub fn sanitize_plugin_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

/// Build the collision-free MCP tool name for an external plugin tool.
pub fn namespaced_tool_name(plugin_id: &str, raw_tool_name: &str) -> String {
    format!("plugin.{}.{}", sanitize_plugin_id(plugin_id), raw_tool_name)
}

/// Parse a `plugin.<plugin_segment>.<raw_tool_name>` back into `(plugin_segment, raw_tool_name)`.
pub fn parse_namespaced_tool(tool_name: &str) -> Option<(&str, &str)> {
    let rest = tool_name.strip_prefix("plugin.")?;
    rest.split_once('.')
}

/// Validate a plugin ID (`[a-zA-Z0-9._-]`, non-empty, <= 64 chars).
pub fn is_valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Discover all external third-party plugins across global, custom, and workspace plugin directories.
/// Workspace-scoped plugins override global plugins with the same `id`.
pub fn discover_external_plugins(
    workspace_root: Option<&Path>,
    extra_dirs: &[PathBuf],
    enabled_overrides: &BTreeMap<String, bool>,
) -> Vec<ExternalPluginRecord> {
    let mut scan_order: Vec<(PathBuf, PluginScope)> = vec![(default_global_plugins_dir(), PluginScope::Global)];
    for dir in extra_dirs {
        scan_order.push((dir.clone(), PluginScope::CustomDir));
    }
    if let Some(ws_root) = workspace_root {
        scan_order.push((ws_root.join(".gitspace").join("plugins"), PluginScope::Workspace));
    }

    let mut by_id: BTreeMap<String, ExternalPluginRecord> = BTreeMap::new();
    for (dir, scope) in scan_order {
        if !dir.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut child_dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        child_dirs.sort();

        for plugin_dir in child_dirs {
            let manifest_path = plugin_dir.join("plugin.toml");
            if !manifest_path.is_file() {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&manifest_path) else {
                continue;
            };
            let Ok(manifest) = toml::from_str::<ExternalPluginManifest>(&raw) else {
                continue;
            };
            if !is_valid_plugin_id(&manifest.id) || manifest.runtime.command.trim().is_empty() {
                continue;
            }
            let enabled = enabled_overrides.get(&manifest.id).copied().unwrap_or(true);
            by_id.insert(
                manifest.id.clone(),
                ExternalPluginRecord {
                    manifest,
                    plugin_dir,
                    manifest_path,
                    scope,
                    enabled,
                },
            );
        }
    }

    by_id.into_values().collect()
}

/// Scaffold a runnable example Python `mcp-stdio` third-party plugin inside `plugins_root`.
pub fn scaffold_example_plugin(plugins_root: &Path) -> Result<PathBuf> {
    let dir = plugins_root.join("example-hello");
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;

    let manifest = r#"schema_version = 1
id = "example.hello"
name = "示例外部插件 (Hello MCP)"
version = "0.1.0"
description = "演示如何通过标准 MCP stdio 协议扩展 GitSpace 工具集"
author = "GitSpace"

[runtime]
command = "python3"
args = ["plugin.py"]
protocol = "mcp-stdio"
timeout_ms = 5000

[capabilities]
mcp_tools = true
hooks = []
fail_closed = false
"#;

    let script = r#"#!/usr/bin/env python3
import json, sys

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req.get("id")
    method = req.get("method")
    if method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": rid,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "example-hello", "version": "0.1.0"},
            },
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/list":
        resp = {
            "jsonrpc": "2.0",
            "id": rid,
            "result": {
                "tools": [
                    {
                        "name": "ping",
                        "description": "示例外部插件连通性测试",
                        "inputSchema": {
                            "type": "object",
                            "properties": {"message": {"type": "string"}},
                        },
                    }
                ]
            },
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        args = req.get("params", {}).get("arguments", {}) or {}
        msg = args.get("message", "pong")
        resp = {
            "jsonrpc": "2.0",
            "id": rid,
            "result": {
                "content": [{"type": "text", "text": json.dumps({"ok": True, "echo": msg}, ensure_ascii=False)}]
            },
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
"#;

    fs::write(dir.join("plugin.toml"), manifest)?;
    fs::write(dir.join("plugin.py"), script)?;
    Ok(dir)
}

/// Probe the tool list exposed by an external `mcp-stdio` plugin using the warm persistent session pool.
pub fn probe_external_plugin_tools(plugin: &ExternalPluginRecord) -> Result<Vec<ExternalToolSpec>> {
    if plugin.manifest.runtime.protocol != ExternalPluginProtocol::McpStdio
        || !plugin.manifest.capabilities.mcp_tools
    {
        return Ok(Vec::new());
    }
    let result = run_mcp_stdio_method(plugin, "tools/list", json!({}))?;
    let tools_arr = result
        .get("tools")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut specs = Vec::new();
    for item in tools_arr {
        let Some(raw_name) = item.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let description = item
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let input_schema = item
            .get("inputSchema")
            .cloned()
            .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
        specs.push(ExternalToolSpec {
            plugin_id: plugin.manifest.id.clone(),
            raw_name: raw_name.to_string(),
            namespaced_name: namespaced_tool_name(&plugin.manifest.id, raw_name),
            description: format!("[插件:{}] {description}", plugin.manifest.name),
            input_schema,
        });
    }
    Ok(specs)
}

/// Invoke a single tool on an external `mcp-stdio` plugin via the warm persistent session pool.
pub fn call_external_plugin_tool(
    plugin: &ExternalPluginRecord,
    raw_tool_name: &str,
    arguments: Value,
) -> Result<Value> {
    if plugin.manifest.runtime.protocol != ExternalPluginProtocol::McpStdio {
        return Err(anyhow!("plugin {} is not mcp-stdio", plugin.manifest.id));
    }
    run_mcp_stdio_method(
        plugin,
        "tools/call",
        json!({
            "name": raw_tool_name,
            "arguments": arguments
        }),
    )
}

const MCP_POOL_IDLE_TTL: Duration = Duration::from_secs(300);

struct PersistentMcpSession {
    fingerprint: String,
    child: Child,
    pid: u32,
    stdin: ChildStdin,
    resp_rx: mpsc::Receiver<Value>,
    stderr_tail: Arc<Mutex<Vec<String>>>,
    next_id: i64,
    last_used: Instant,
}

impl PersistentMcpSession {
    fn fingerprint_for(plugin: &ExternalPluginRecord) -> String {
        let rt = &plugin.manifest.runtime;
        format!(
            "{}|{:?}|{}|{:?}",
            rt.command,
            rt.args,
            plugin.plugin_dir.display(),
            rt.env
        )
    }

    fn spawn(plugin: &ExternalPluginRecord, timeout: Duration) -> Result<Self> {
        let rt = &plugin.manifest.runtime;
        let mut cmd = Command::new(&rt.command);
        cmd.args(&rt.args)
            .current_dir(&plugin.plugin_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &rt.env {
            cmd.env(k, v);
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("spawn external plugin {}", plugin.manifest.id))?;
        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("failed to open stdin for plugin {}", plugin.manifest.id))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("failed to open stdout for plugin {}", plugin.manifest.id))?;
        let stderr = child.stderr.take();

        let (resp_tx, resp_rx) = mpsc::channel::<Value>();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                    if resp_tx.send(val).is_err() {
                        break;
                    }
                }
            }
        });

        let stderr_tail = Arc::new(Mutex::new(Vec::<String>::new()));
        if let Some(stderr) = stderr {
            let buf_ref = Arc::clone(&stderr_tail);
            thread::spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    if let Ok(mut guard) = buf_ref.lock() {
                        guard.push(line);
                        if guard.len() > 40 {
                            let excess = guard.len() - 40;
                            guard.drain(0..excess);
                        }
                    }
                }
            });
        }

        let mut sess = Self {
            fingerprint: Self::fingerprint_for(plugin),
            child,
            pid,
            stdin,
            resp_rx,
            stderr_tail,
            next_id: 2,
            last_used: Instant::now(),
        };

        // Perform one-time MCP JSON-RPC initialize handshake.
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "gitspace-plugin-host", "version": env!("CARGO_PKG_VERSION")}
            }
        });
        let init_notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        if let Err(e) = sess.send_and_wait(1, &init_req, timeout) {
            sess.terminate();
            return Err(e);
        }
        let _ = writeln!(sess.stdin, "{}", serde_json::to_string(&init_notif)?);
        let _ = sess.stdin.flush();
        Ok(sess)
    }

    fn send_and_wait(&mut self, req_id: i64, req: &Value, timeout: Duration) -> Result<Value> {
        let encoded = serde_json::to_string(req)?;
        writeln!(self.stdin, "{encoded}")?;
        self.stdin.flush()?;

        let deadline = Instant::now() + timeout;
        loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(anyhow!("external plugin timed out after {} ms", timeout.as_millis()));
            };
            match self.resp_rx.recv_timeout(remaining) {
                Ok(val) => {
                    if val.get("id").and_then(|v| v.as_i64()) == Some(req_id) {
                        self.last_used = Instant::now();
                        if let Some(err) = val.get("error") {
                            return Err(anyhow!("plugin JSON-RPC error: {err}"));
                        }
                        return Ok(val.get("result").cloned().unwrap_or(Value::Null));
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(anyhow!("external plugin timed out after {} ms", timeout.as_millis()));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(anyhow!("plugin closed stdout unexpectedly"));
                }
            }
        }
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn terminate(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for PersistentMcpSession {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn mcp_session_pool() -> &'static Mutex<HashMap<String, PersistentMcpSession>> {
    static POOL: OnceLock<Mutex<HashMap<String, PersistentMcpSession>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Explicitly shut down and reap a warm `mcp-stdio` plugin session (e.g. when disabled or edited).
pub fn shutdown_mcp_plugin_session(plugin_id: &str) {
    if let Ok(mut pool) = mcp_session_pool().lock() {
        if let Some(mut sess) = pool.remove(plugin_id) {
            sess.terminate();
        }
    }
}

/// Reap all idle warm `mcp-stdio` sessions older than `max_idle`. Returns number of reaped processes.
pub fn reap_idle_mcp_sessions(max_idle: Duration) -> usize {
    let Ok(mut pool) = mcp_session_pool().lock() else {
        return 0;
    };
    let now = Instant::now();
    let stale: Vec<String> = pool
        .iter()
        .filter(|(_, s)| now.saturating_duration_since(s.last_used) > max_idle)
        .map(|(k, _)| k.clone())
        .collect();
    let n = stale.len();
    for k in stale {
        if let Some(mut sess) = pool.remove(&k) {
            sess.terminate();
        }
    }
    n
}

/// Return the PID of an active warm `mcp-stdio` session for `plugin_id` (if running).
pub fn active_mcp_session_pid(plugin_id: &str) -> Option<u32> {
    let mut pool = mcp_session_pool().lock().ok()?;
    let sess = pool.get_mut(plugin_id)?;
    if sess.is_alive() {
        Some(sess.pid)
    } else {
        if let Some(mut dead) = pool.remove(plugin_id) {
            dead.terminate();
        }
        None
    }
}

/// Return recent captured `stderr` lines (up to 40) from an active external plugin session.
pub fn mcp_plugin_stderr_tail(plugin_id: &str) -> Vec<String> {
    let Ok(pool) = mcp_session_pool().lock() else {
        return Vec::new();
    };
    pool.get(plugin_id)
        .and_then(|s| s.stderr_tail.lock().ok().map(|v| v.clone()))
        .unwrap_or_default()
}

fn run_mcp_stdio_method(
    plugin: &ExternalPluginRecord,
    method: &str,
    params: Value,
) -> Result<Value> {
    let timeout = Duration::from_millis(plugin.manifest.runtime.timeout_ms.clamp(500, 30_000));
    let key = plugin.manifest.id.clone();
    let fp = PersistentMcpSession::fingerprint_for(plugin);

    // Proactively reap long-idle sessions from other plugins.
    let _ = reap_idle_mcp_sessions(MCP_POOL_IDLE_TTL);

    for attempt in 0..2 {
        let mut sess = {
            let mut pool = mcp_session_pool()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(mut existing) = pool.remove(&key) {
                if existing.fingerprint == fp && existing.is_alive() {
                    existing
                } else {
                    existing.terminate();
                    PersistentMcpSession::spawn(plugin, timeout)?
                }
            } else {
                PersistentMcpSession::spawn(plugin, timeout)?
            }
        };

        let req_id = sess.next_id;
        sess.next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
            "params": params
        });

        match sess.send_and_wait(req_id, &req, timeout) {
            Ok(res) => {
                if let Ok(mut pool) = mcp_session_pool().lock() {
                    pool.insert(key, sess);
                }
                return Ok(res);
            }
            Err(err) => {
                let msg = err.to_string();
                let is_rpc_error = msg.starts_with("plugin JSON-RPC error:");
                if is_rpc_error {
                    // Process is healthy; keep warm in pool and return protocol error.
                    if let Ok(mut pool) = mcp_session_pool().lock() {
                        pool.insert(key, sess);
                    }
                    return Err(err);
                }
                // Transport broken or timed out: terminate & retry once on first attempt.
                sess.terminate();
                if attempt == 1 {
                    return Err(anyhow!(
                        "external plugin {} failed ({msg})",
                        plugin.manifest.id
                    ));
                }
            }
        }
    }
    Err(anyhow!("external plugin {} exchange failed", plugin.manifest.id))
}

/// Dispatch a lifecycle event to every enabled external `hook-cli` plugin subscribed to `event`.
///
/// Returns all hook outcomes; callers can inspect `fail_closed && !ok` to block invalid actions.
pub fn dispatch_lifecycle_hook(
    plugins: &[ExternalPluginRecord],
    event: LifecycleHookEvent,
    payload: &Value,
) -> Vec<HookOutcome> {
    let event_name = event.as_str();
    let mut outcomes = Vec::new();
    let payload_str = serde_json::to_string(&json!({
        "event": event_name,
        "payload": payload,
    }))
    .unwrap_or_else(|_| "{}".to_string());

    for plugin in plugins {
        if !plugin.enabled {
            continue;
        }
        if !plugin
            .manifest
            .capabilities
            .hooks
            .iter()
            .any(|h| h == event_name || h == "*")
        {
            continue;
        }
        let rt = &plugin.manifest.runtime;
        let mut cmd = Command::new(&rt.command);
        cmd.args(&rt.args)
            .arg("--hook")
            .arg(event_name)
            .current_dir(&plugin.plugin_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &rt.env {
            cmd.env(k, v);
        }

        match cmd.spawn() {
            Ok(mut child) => {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(payload_str.as_bytes());
                }
                match child.wait_with_output() {
                    Ok(out) => outcomes.push(HookOutcome {
                        plugin_id: plugin.manifest.id.clone(),
                        event: event_name.to_string(),
                        ok: out.status.success(),
                        fail_closed: plugin.manifest.capabilities.fail_closed,
                        stdout: String::from_utf8_lossy(&out.stdout).trim().to_string(),
                        stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                    }),
                    Err(e) => outcomes.push(HookOutcome {
                        plugin_id: plugin.manifest.id.clone(),
                        event: event_name.to_string(),
                        ok: false,
                        fail_closed: plugin.manifest.capabilities.fail_closed,
                        stdout: String::new(),
                        stderr: e.to_string(),
                    }),
                }
            }
            Err(e) => outcomes.push(HookOutcome {
                plugin_id: plugin.manifest.id.clone(),
                event: event_name.to_string(),
                ok: false,
                fail_closed: plugin.manifest.capabilities.fail_closed,
                stdout: String::new(),
                stderr: e.to_string(),
            }),
        }
    }
    outcomes
}

/// Build an index mapping sanitized plugin IDs to their `ExternalPluginRecord` for fast MCP routing.
pub fn index_plugins_by_sanitized_id(
    plugins: &[ExternalPluginRecord],
) -> HashMap<String, ExternalPluginRecord> {
    plugins
        .iter()
        .filter(|p| p.enabled)
        .map(|p| (sanitize_plugin_id(&p.manifest.id), p.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn scaffolds_discovers_probes_and_calls_external_mcp_plugin() {
        let tmp = TempDir::new().unwrap();
        let plugins_root = tmp.path().join("plugins");
        scaffold_example_plugin(&plugins_root).unwrap();

        let discovered = discover_external_plugins(None, &[plugins_root], &BTreeMap::new());
        assert_eq!(discovered.len(), 1);
        let plugin = &discovered[0];
        assert_eq!(plugin.manifest.id, "example.hello");
        assert!(plugin.enabled);

        let tools = probe_external_plugin_tools(plugin).unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].namespaced_name, "plugin.example_hello.ping");
        assert_eq!(
            parse_namespaced_tool(&tools[0].namespaced_name),
            Some(("example_hello", "ping"))
        );

        let pid_after_probe = active_mcp_session_pid(&plugin.manifest.id).unwrap();

        let call_res =
            call_external_plugin_tool(plugin, "ping", json!({"message": "hello-v2"})).unwrap();
        let txt = call_res["content"][0]["text"].as_str().unwrap();
        assert!(txt.contains("hello-v2"));

        // Verify warm persistent subprocess reuse (same PID across probe + call!).
        let pid_after_call = active_mcp_session_pid(&plugin.manifest.id).unwrap();
        assert_eq!(pid_after_probe, pid_after_call);

        // Clean shutdown removes session and reaps child process.
        shutdown_mcp_plugin_session(&plugin.manifest.id);
        assert!(active_mcp_session_pid(&plugin.manifest.id).is_none());
    }

    #[test]
    fn dispatches_fail_closed_lifecycle_hook() {
        let tmp = TempDir::new().unwrap();
        let pdir = tmp.path().join("plugins").join("guard");
        fs::create_dir_all(&pdir).unwrap();
        fs::write(
            pdir.join("plugin.toml"),
            r#"
schema_version = 1
id = "guard.req"
name = "Req Guard"

[runtime]
command = "python3"
args = ["hook.py"]
protocol = "hook-cli"

[capabilities]
hooks = ["requirement.created"]
fail_closed = true
"#,
        )
        .unwrap();
        fs::write(
            pdir.join("hook.py"),
            r#"
import json, sys
data = json.loads(sys.stdin.read())
title = data["payload"].get("title", "")
if "FORBIDDEN" in title:
    sys.stderr.write("blocked by policy")
    sys.exit(2)
print("allowed:" + title)
"#,
        )
        .unwrap();

        let plugins = discover_external_plugins(None, &[tmp.path().join("plugins")], &BTreeMap::new());
        let ok_res = dispatch_lifecycle_hook(
            &plugins,
            LifecycleHookEvent::RequirementCreated,
            &json!({"title": "正常需求"}),
        );
        assert_eq!(ok_res.len(), 1);
        assert!(ok_res[0].ok);
        assert!(ok_res[0].stdout.contains("allowed:正常需求"));

        let blocked = dispatch_lifecycle_hook(
            &plugins,
            LifecycleHookEvent::RequirementCreated,
            &json!({"title": "FORBIDDEN"}),
        );
        assert_eq!(blocked.len(), 1);
        assert!(!blocked[0].ok);
        assert!(blocked[0].fail_closed);
        assert!(blocked[0].stderr.contains("blocked by policy"));
    }
}
