//! 构建工具链环境装配：自动继承用户登录 Shell 的 `PATH` 与常用工具变量、
//! 优先接入 `mise` shims、支持自定义工具目录与按需通过 `mise` 安装开发工具。
//! 仅提取白名单工具链环境变量，绝不抓取或打印无关凭据。

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

fn default_true() -> bool {
    true
}

/// 仅从用户登录 Shell 抓取的工具链与代理相关变量白名单。
const ALLOWED_SHELL_VARS: &[&str] = &[
    "PATH",
    "JAVA_HOME",
    "MAVEN_HOME",
    "M2_HOME",
    "MAVEN_OPTS",
    "GRADLE_HOME",
    "NODE_HOME",
    "GOROOT",
    "GOPATH",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "PNPM_HOME",
    "NVM_DIR",
    "SDKMAN_DIR",
    "MISE_DATA_DIR",
    "MISE_CONFIG_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "NODE_EXTRA_CA_CERTS",
    "CODEX_HOME",
    "CLAUDE_CONFIG_DIR",
];

/// CI/CD 构建工具链与环境继承配置。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CicdToolchainConfig {
    /// 是否继承用户登录 Shell 的 `PATH` 与白名单工具变量（默认开启，解决桌面端启动找不到 `mvn`/`node` 等问题）。
    #[serde(default = "default_true")]
    pub inherit_login_shell_env: bool,
    /// 自定义 `mise` 可执行文件绝对路径（可选，优先于默认路径探测）。
    #[serde(default)]
    pub mise_bin_override: Option<String>,
    /// 是否优先接入 `~/.local/share/mise/shims`（默认开启）。
    #[serde(default = "default_true")]
    pub use_mise: bool,
    /// 用户额外指定的工具可执行目录列表（绝对路径，优先级最高）。
    #[serde(default)]
    pub extra_path_dirs: Vec<String>,
    /// 用户显式覆写的非密构建环境变量（如 `JAVA_HOME`、`MAVEN_HOME`）。
    #[serde(default)]
    pub env_overrides: BTreeMap<String, String>,
}

impl Default for CicdToolchainConfig {
    /// 返回默认继承登录 Shell 与 `mise` 的工具链配置。
    fn default() -> Self {
        Self {
            inherit_login_shell_env: true,
            mise_bin_override: None,
            use_mise: true,
            extra_path_dirs: Vec::new(),
            env_overrides: BTreeMap::new(),
        }
    }
}

/// 单个开发工具的探测结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedTool {
    /// 工具命令名（如 `mvn`、`node`、`java`）。
    pub name: String,
    /// 命中的绝对路径（缺失时为 `None`）。
    #[serde(default)]
    pub path: Option<String>,
    /// 命中来源：`自定义` / `mise` / `homebrew` / `系统` / `未安装`。
    pub source: String,
}

/// 本机与当前工作区构建工具链状态快照。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainStatus {
    /// 检测到的 `mise` 可执行文件路径。
    #[serde(default)]
    pub mise_path: Option<PathBuf>,
    /// 工作区根目录下是否存在 `mise.toml` / `.mise.toml` / `.tool-versions`。
    pub has_mise_config: bool,
    /// 当前装配生效的完整 `PATH`。
    pub effective_path: String,
    /// 常见构建与部署工具的探测清单。
    pub tools: Vec<DetectedTool>,
}

struct ShellEnvCacheEntry {
    env: BTreeMap<String, String>,
    expires_at: Instant,
}

fn shell_env_cache() -> &'static Mutex<Option<ShellEnvCacheEntry>> {
    static CACHE: OnceLock<Mutex<Option<ShellEnvCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

struct SingleVarCacheEntry {
    value: Option<String>,
    expires_at: Instant,
}

fn single_var_cache() -> &'static Mutex<HashMap<String, SingleVarCacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, SingleVarCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 主动清空登录 Shell 与单变量探测缓存（供设置页手动刷新工具链使用）。
pub fn clear_shell_env_cache() {
    if let Ok(mut g) = shell_env_cache().lock() {
        *g = None;
    }
    if let Ok(mut g) = single_var_cache().lock() {
        g.clear();
    }
}

/// 通用并发单飞协调器：避免冷启动多线程同时重复拉起登录 Shell / `mise` 子进程。
struct SingleFlight<K: Eq + std::hash::Hash + Clone> {
    state: Mutex<std::collections::HashSet<K>>,
    cvar: Condvar,
}

impl<K: Eq + std::hash::Hash + Clone> SingleFlight<K> {
    fn new() -> Self {
        Self {
            state: Mutex::new(std::collections::HashSet::new()),
            cvar: Condvar::new(),
        }
    }

    /// 若当前线程获得执行权则返回 RAII 守卫；若其他线程正在探测则阻塞等待其完成后返回 `None`。
    fn enter(&self, key: K) -> Option<SingleFlightGuard<'_, K>> {
        let mut set = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if set.contains(&key) {
            while set.contains(&key) {
                set = self.cvar.wait(set).unwrap_or_else(|e| e.into_inner());
            }
            return None;
        }
        set.insert(key.clone());
        Some(SingleFlightGuard { flight: self, key })
    }
}

struct SingleFlightGuard<'a, K: Eq + std::hash::Hash + Clone> {
    flight: &'a SingleFlight<K>,
    key: K,
}

impl<K: Eq + std::hash::Hash + Clone> Drop for SingleFlightGuard<'_, K> {
    fn drop(&mut self) {
        let mut set = self.flight.state.lock().unwrap_or_else(|e| e.into_inner());
        set.remove(&self.key);
        self.flight.cvar.notify_all();
    }
}

fn shell_env_flight() -> &'static SingleFlight<()> {
    static F: OnceLock<SingleFlight<()>> = OnceLock::new();
    F.get_or_init(SingleFlight::new)
}

fn single_var_flight() -> &'static SingleFlight<String> {
    static F: OnceLock<SingleFlight<String>> = OnceLock::new();
    F.get_or_init(SingleFlight::new)
}

fn mise_env_flight() -> &'static SingleFlight<MiseCacheKey> {
    static F: OnceLock<SingleFlight<MiseCacheKey>> = OnceLock::new();
    F.get_or_init(SingleFlight::new)
}

/// 供 HTTP AI 调用等场景直接复用已缓存的登录 Shell 工具变量（不触发 `mise env --json`）。
pub(crate) fn probe_login_shell_env_cached() -> BTreeMap<String, String> {
    probe_login_shell_env()
}

/// 按 TTL 缓存用户登录 Shell 白名单工具变量（非空 5 分钟，空/超时 30 秒退避，单飞去重）。
fn probe_login_shell_env() -> BTreeMap<String, String> {
    let now = Instant::now();
    if let Ok(g) = shell_env_cache().lock()
        && let Some(entry) = g.as_ref()
        && entry.expires_at > now
    {
        return entry.env.clone();
    }
    let Some(_flight) = shell_env_flight().enter(()) else {
        if let Ok(g) = shell_env_cache().lock()
            && let Some(entry) = g.as_ref()
        {
            return entry.env.clone();
        }
        return BTreeMap::new();
    };
    let now = Instant::now();
    if let Ok(g) = shell_env_cache().lock()
        && let Some(entry) = g.as_ref()
        && entry.expires_at > now
    {
        return entry.env.clone();
    }
    let env = capture_login_shell_env();
    let ttl = if env.is_empty() {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(300)
    };
    if let Ok(mut g) = shell_env_cache().lock() {
        *g = Some(ShellEnvCacheEntry {
            env: env.clone(),
            expires_at: now + ttl,
        });
    }
    env
}

/// 解析登录 Shell 输出中最后一个 `__GITSPACE_ENV__\0` 标记后的白名单环境变量。
pub(super) fn parse_shell_env_output(raw: &[u8]) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    let marker = b"__GITSPACE_ENV__\0";
    let Some(pos) = raw.windows(marker.len()).rposition(|w| w == marker) else {
        return result;
    };
    for chunk in raw[pos + marker.len()..].split(|&b| b == 0) {
        if chunk.is_empty() {
            continue;
        }
        let entry = String::from_utf8_lossy(chunk);
        if let Some((k, v)) = entry.split_once('=')
            && ALLOWED_SHELL_VARS.contains(&k)
            && !v.is_empty()
        {
            result.insert(k.to_owned(), v.to_owned());
        }
    }
    result
}

/// 按给定参数探测 Shell 环境变量（有界 512 KiB、3 秒超时，超时终止进程组并脱离慢管道）。
fn probe_shell_args(shell: &str, args: &[&str]) -> BTreeMap<String, String> {
    let mut cmd = Command::new(shell);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    super::configure_child_process_group(&mut cmd);
    let Ok(mut child) = cmd.spawn() else {
        return BTreeMap::new();
    };
    let Some(stdout) = child.stdout.take() else {
        super::terminate_child_process_group(&mut child);
        return BTreeMap::new();
    };
    let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let buf_t = Arc::clone(&buf);
    let reader = std::thread::spawn(move || {
        let mut raw = Vec::new();
        let _ = stdout.take(512 * 1024).read_to_end(&mut raw);
        if let Ok(mut g) = buf_t.lock() {
            *g = raw;
        }
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut polls = 0u32;
    let mut ok = false;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                ok = st.success();
                break;
            }
            Ok(None) if Instant::now() < deadline => {
                let sleep_ms = if polls < 5 {
                    2
                } else if polls < 10 {
                    5
                } else {
                    15
                };
                polls = polls.saturating_add(1);
                std::thread::sleep(Duration::from_millis(sleep_ms));
            }
            _ => {
                timed_out = true;
                super::terminate_child_process_group(&mut child);
                break;
            }
        }
    }
    if timed_out || !ok {
        if !timed_out {
            let _ = reader.join();
        }
        return BTreeMap::new();
    }
    let _ = reader.join();
    let raw = buf.lock().map(|g| g.clone()).unwrap_or_default();
    parse_shell_env_output(&raw)
}

/// 执行登录 Shell 探测并解析 `__GITSPACE_ENV__\0` 之后的 NUL 分隔环境变量。
/// 优先使用交互式登录 Shell（`-l -i -c`）以读取 `~/.zshrc` / `~/.bashrc`，失败时回退 `-l -c`。
fn capture_login_shell_env() -> BTreeMap<String, String> {
    let mut candidates = Vec::new();
    if let Ok(sh) = std::env::var("SHELL")
        && !sh.trim().is_empty()
    {
        candidates.push(sh);
    }
    for fallback in ["/bin/zsh", "/bin/bash"] {
        if !candidates.iter().any(|s| s == fallback) && Path::new(fallback).is_file() {
            candidates.push(fallback.into());
        }
    }
    const SCRIPT: &str = "printf '__GITSPACE_ENV__\\0'; env -0";
    for shell in candidates {
        for args in [&["-l", "-i", "-c", SCRIPT][..], &["-l", "-c", SCRIPT][..]] {
            let env = probe_shell_args(&shell, args);
            if env.contains_key("PATH") {
                return env;
            }
        }
    }
    BTreeMap::new()
}

/// 校验环境变量名是否合法（首字符为 ASCII 字母或 `_`，其余为 ASCII 字母、数字或 `_`，长度 `1..=64`）。
fn is_valid_env_var_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

/// 解析单个环境变量探测输出中最后一个 `__GITSPACE_VAL__\0` 标记后的非空值。
fn parse_shell_single_var_output(raw: &[u8]) -> Option<String> {
    let marker = b"__GITSPACE_VAL__\0";
    let pos = raw.windows(marker.len()).rposition(|w| w == marker)?;
    let val = String::from_utf8_lossy(&raw[pos + marker.len()..]);
    let trimmed = val.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// 按给定参数执行 Shell 并有界读取标准输出（返回 `(是否正常退出 0, 变量值)`）。
fn probe_shell_single_var_args(shell: &str, args: &[&str]) -> (bool, Option<String>) {
    let mut cmd = Command::new(shell);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    super::configure_child_process_group(&mut cmd);
    let Ok(mut child) = cmd.spawn() else {
        return (false, None);
    };
    let Some(stdout) = child.stdout.take() else {
        super::terminate_child_process_group(&mut child);
        return (false, None);
    };
    let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let buf_t = Arc::clone(&buf);
    let reader = std::thread::spawn(move || {
        let mut raw = Vec::new();
        let _ = stdout.take(64 * 1024).read_to_end(&mut raw);
        if let Ok(mut g) = buf_t.lock() {
            *g = raw;
        }
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut ok = false;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                ok = st.success();
                break;
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                timed_out = true;
                super::terminate_child_process_group(&mut child);
                break;
            }
        }
    }
    if timed_out || !ok {
        if !timed_out {
            let _ = reader.join();
        }
        return (false, None);
    }
    let _ = reader.join();
    let raw = buf.lock().map(|g| g.clone()).unwrap_or_default();
    (true, parse_shell_single_var_output(&raw))
}

/// 解析指定环境变量值：优先读取当前进程环境，未命中时从交互式登录 Shell 按名读取（单飞去重 + 正/负 300s TTL 缓存）。
pub fn resolve_shell_env_var(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if !is_valid_env_var_name(trimmed) {
        return None;
    }
    if let Ok(val) = std::env::var(trimmed)
        && !val.trim().is_empty()
    {
        return Some(val);
    }
    let now = Instant::now();
    if let Ok(cache) = single_var_cache().lock()
        && let Some(entry) = cache.get(trimmed)
        && entry.expires_at > now
    {
        return entry.value.clone();
    }
    let Some(_flight) = single_var_flight().enter(trimmed.to_owned()) else {
        if let Ok(cache) = single_var_cache().lock()
            && let Some(entry) = cache.get(trimmed)
        {
            return entry.value.clone();
        }
        return None;
    };
    let now = Instant::now();
    if let Ok(cache) = single_var_cache().lock()
        && let Some(entry) = cache.get(trimmed)
        && entry.expires_at > now
    {
        return entry.value.clone();
    }
    let mut candidates = Vec::new();
    if let Ok(sh) = std::env::var("SHELL")
        && !sh.trim().is_empty()
    {
        candidates.push(sh);
    }
    for fallback in ["/bin/zsh", "/bin/bash"] {
        if !candidates.iter().any(|s| s == fallback) && Path::new(fallback).is_file() {
            candidates.push(fallback.into());
        }
    }
    let script = format!("printf '__GITSPACE_VAL__\\0%s' \"${{{trimmed}:-}}\"");
    let mut found = None;
    'outer: for shell in candidates {
        for args in [
            &["-l", "-i", "-c", script.as_str()][..],
            &["-l", "-c", script.as_str()][..],
        ] {
            let (ok, val) = probe_shell_single_var_args(&shell, args);
            if let Some(v) = val {
                found = Some(v);
                break 'outer;
            }
            // 首个 Shell 正常退出 0 即说明变量未设置，不再继续拉起后续备选 Shell。
            if ok {
                break 'outer;
            }
        }
    }
    let ttl = Duration::from_secs(300);
    if let Ok(mut cache) = single_var_cache().lock() {
        if cache.len() >= 64 {
            cache.retain(|_, e| e.expires_at > now);
            if cache.len() >= 64 {
                cache.clear();
            }
        }
        cache.insert(
            trimmed.to_owned(),
            SingleVarCacheEntry {
                value: found.clone(),
                expires_at: now + ttl,
            },
        );
    }
    found
}

/// 按顺序向去重目录列表追加非空路径。
fn push_unique_dir(dirs: &mut Vec<String>, seen: &mut BTreeSet<String>, raw: &str) {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return;
    }
    if seen.insert(trimmed.to_owned()) {
        dirs.push(trimmed.to_owned());
    }
}

type ConfigStamp = Vec<(PathBuf, bool, u64, Option<SystemTime>)>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MiseCacheKey {
    mise_bin: String,
    cwd: PathBuf,
    stamp: ConfigStamp,
}

struct MiseCacheEntry {
    env: BTreeMap<String, String>,
    expires_at: Instant,
}

/// 采集 `mise` 配置文件的轻量元信息签名（变更后自动失效缓存）。
fn mise_config_stamp(cwd: &Path) -> ConfigStamp {
    let mut files = Vec::new();
    for dir in cwd.ancestors().take(8) {
        for name in [
            "mise.toml",
            ".mise.toml",
            ".mise.local.toml",
            ".tool-versions",
        ] {
            files.push(dir.join(name));
        }
    }
    if let Some(cfg_dir) = std::env::var_os("MISE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".config/mise")))
    {
        files.push(cfg_dir.join("config.toml"));
    }
    files
        .into_iter()
        .map(|p| match std::fs::metadata(&p) {
            Ok(m) => (p, true, m.len(), m.modified().ok()),
            Err(_) => (p, false, 0, None),
        })
        .collect()
}

fn mise_env_cache() -> &'static Mutex<HashMap<MiseCacheKey, MiseCacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<MiseCacheKey, MiseCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 按目录调用 `mise env --json` 抓取白名单工具链变量（单飞去重 + 配置签名未变时 600s TTL 缓存）。
fn probe_mise_env_for_dir(mise_bin: &str, cwd: &Path) -> BTreeMap<String, String> {
    let key = MiseCacheKey {
        mise_bin: mise_bin.to_owned(),
        cwd: cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf()),
        stamp: mise_config_stamp(cwd),
    };
    let now = Instant::now();
    if let Ok(cache) = mise_env_cache().lock()
        && let Some(entry) = cache.get(&key)
        && entry.expires_at > now
    {
        return entry.env.clone();
    }
    let Some(_flight) = mise_env_flight().enter(key.clone()) else {
        if let Ok(cache) = mise_env_cache().lock()
            && let Some(entry) = cache.get(&key)
        {
            return entry.env.clone();
        }
        return BTreeMap::new();
    };
    let now = Instant::now();
    if let Ok(cache) = mise_env_cache().lock()
        && let Some(entry) = cache.get(&key)
        && entry.expires_at > now
    {
        return entry.env.clone();
    }
    let out = probe_mise_env_uncached(mise_bin, cwd);
    let ttl = if out.is_empty() {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(600)
    };
    if let Ok(mut cache) = mise_env_cache().lock() {
        if cache.len() >= 64 {
            let expired: Vec<MiseCacheKey> = cache
                .iter()
                .filter(|(_, v)| v.expires_at <= now)
                .map(|(k, _)| k.clone())
                .collect();
            for k in expired {
                cache.remove(&k);
            }
            if cache.len() >= 64
                && let Some(oldest) = cache
                    .iter()
                    .min_by_key(|(_, v)| v.expires_at)
                    .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest);
            }
        }
        cache.insert(
            key,
            MiseCacheEntry {
                env: out.clone(),
                expires_at: now + ttl,
            },
        );
    }
    out
}

/// 实际拉起 `mise env --json` 子进程并解析白名单变量。
fn probe_mise_env_uncached(mise_bin: &str, cwd: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut cmd = Command::new(mise_bin);
    cmd.args(["env", "--json"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    super::configure_child_process_group(&mut cmd);
    let Ok(mut child) = cmd.spawn() else {
        return out;
    };
    let Some(stdout) = child.stdout.take() else {
        super::terminate_child_process_group(&mut child);
        return out;
    };
    let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let buf_t = Arc::clone(&buf);
    let reader = std::thread::spawn(move || {
        let mut raw = Vec::new();
        let _ = stdout.take(256 * 1024).read_to_end(&mut raw);
        if let Ok(mut g) = buf_t.lock() {
            *g = raw;
        }
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut polls = 0u32;
    let mut ok = false;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                ok = st.success();
                break;
            }
            Ok(None) if Instant::now() < deadline => {
                let sleep_ms = if polls < 5 {
                    2
                } else if polls < 10 {
                    5
                } else {
                    15
                };
                polls = polls.saturating_add(1);
                std::thread::sleep(Duration::from_millis(sleep_ms));
            }
            _ => {
                timed_out = true;
                super::terminate_child_process_group(&mut child);
                break;
            }
        }
    }
    if timed_out || !ok {
        if !timed_out {
            let _ = reader.join();
        }
        return out;
    }
    let _ = reader.join();
    let raw = buf.lock().map(|g| g.clone()).unwrap_or_default();
    if let Ok(parsed) = serde_json::from_slice::<BTreeMap<String, String>>(&raw) {
        for (k, v) in parsed {
            if ALLOWED_SHELL_VARS.contains(&k.as_str()) && !v.is_empty() {
                out.insert(k, v);
            }
        }
    }
    out
}

/// 构造生效的 `(PATH, 合并后白名单环境变量表)`（无目录上下文时使用全局环境）。
pub fn build_effective_toolchain_env(
    cfg: &CicdToolchainConfig,
    extra_tool_bins: &[PathBuf],
) -> (String, BTreeMap<String, String>) {
    build_effective_toolchain_env_for_dir(cfg, extra_tool_bins, None)
}

/// 追加目录到去重列表，可选跳过指定目录（用于避免 `mise/shims` 与第三方 wrapper shim 互调死循环）。
fn push_filtered_dir(
    dirs: &mut Vec<String>,
    seen: &mut BTreeSet<String>,
    raw: &str,
    skip_dir: Option<&str>,
) {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return;
    }
    if skip_dir.is_some_and(|s| s == trimmed) {
        return;
    }
    if seen.insert(trimmed.to_owned()) {
        dirs.push(trimmed.to_owned());
    }
}

/// 按可选目标目录构造生效的 `(PATH, 合并后白名单环境变量表)`。
/// 启用 `mise` 且目录存在时会叠加 `mise env --json`，并过滤已失效的旧版 `*_HOME` 路径。
/// 当 `mise env --json` 成功解析真实安装目录时，会从 `PATH` 中剔除 `mise/shims`，防止与第三方
/// wrapper shim（如 `~/.local/bin/pnpm`）互相 `exec` 造成死循环无输出；失败时才把 `shims` 置于末尾兜底。
pub fn build_effective_toolchain_env_for_dir(
    cfg: &CicdToolchainConfig,
    extra_tool_bins: &[PathBuf],
    cwd: Option<&Path>,
) -> (String, BTreeMap<String, String>) {
    let mut dirs = Vec::new();
    let mut seen = BTreeSet::new();

    // 1. 用户显式追加的工具目录
    for raw in &cfg.extra_path_dirs {
        push_unique_dir(&mut dirs, &mut seen, raw);
    }

    // 2. 外部 `.conf` 中提取的工具所在目录（如 MAVEN_BIN / JAVA_HOME/bin）
    for p in extra_tool_bins {
        if let Some(dir) = if p.is_dir() {
            Some(p.as_path())
        } else {
            p.parent()
        } {
            let s = dir.display().to_string();
            push_unique_dir(&mut dirs, &mut seen, &s);
        }
    }

    // 3. 记录 `mise` shims 目录路径（绝不抢先插入 PATH 头部，避免与 wrapper shim 互调死循环）
    let home = dirs::home_dir();
    let mise_shims_dir = if cfg.use_mise {
        std::env::var_os("MISE_DATA_DIR")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".local/share/mise")))
            .map(|d| d.join("shims"))
            .filter(|d| d.is_dir())
            .map(|d| d.display().to_string().trim_end_matches('/').to_owned())
    } else {
        None
    };

    // 4. 登录 Shell 继承的 PATH 与白名单工具变量（忽略磁盘上已不存在的旧版 *_HOME）
    let mut shell_dirs = Vec::new();
    let mut shell_seen = BTreeSet::new();
    let mut env_map = BTreeMap::new();
    if cfg.inherit_login_shell_env {
        let shell_env = probe_login_shell_env();
        for (k, v) in shell_env {
            if k == "PATH" {
                for seg in v.split(':') {
                    push_unique_dir(&mut shell_dirs, &mut shell_seen, seg);
                }
            } else {
                let must_exist = matches!(
                    k.as_str(),
                    "JAVA_HOME" | "MAVEN_HOME" | "M2_HOME" | "GRADLE_HOME" | "GOROOT" | "NODE_HOME"
                );
                if must_exist && !Path::new(&v).exists() {
                    continue;
                }
                env_map.insert(k.clone(), v.clone());
            }
        }
    }

    // 4.5. 目录级 `mise env --json`（优先于全局登录 Shell PATH 与 *_HOME）
    let mut mise_env_ok = false;
    let skip_shims = mise_shims_dir.as_deref();
    if cfg.use_mise
        && let Some(dir) = cwd.filter(|d| d.is_dir()).or(home.as_deref())
    {
        let mut probe_dirs = dirs.clone();
        let mut probe_seen = seen.clone();
        for seg in &shell_dirs {
            push_filtered_dir(&mut probe_dirs, &mut probe_seen, seg, skip_shims);
        }
        for sys_dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
            if Path::new(sys_dir).is_dir() {
                push_unique_dir(&mut probe_dirs, &mut probe_seen, sys_dir);
            }
        }
        let mise_bin = resolve_mise_binary(cfg, &probe_dirs.join(":"));
        if Path::new(&mise_bin).is_file() {
            let mise_env = probe_mise_env_for_dir(&mise_bin, dir);
            if let Some(mpath) = mise_env.get("PATH").filter(|p| !p.trim().is_empty()) {
                mise_env_ok = true;
                for seg in mpath.split(':') {
                    push_filtered_dir(&mut dirs, &mut seen, seg, skip_shims);
                }
            }
            for (k, v) in mise_env {
                if k != "PATH" {
                    env_map.insert(k, v);
                }
            }
        }
    }

    // 无论是剔除（`mise env` 成功）还是延迟兜底（`mise env` 失败），此处均先跳过 `mise/shims`。
    for seg in shell_dirs {
        push_filtered_dir(&mut dirs, &mut seen, &seg, skip_shims);
    }

    // 5. 常见本机工具安装目录兜底
    for sys_dir in [
        "/opt/homebrew/bin",
        "/opt/homebrew/sbin",
        "/opt/homebrew/opt/node/bin",
        "/usr/local/bin",
    ] {
        if Path::new(sys_dir).is_dir() {
            push_unique_dir(&mut dirs, &mut seen, sys_dir);
        }
    }
    if let Some(ref h) = home {
        for rel in [
            ".local/bin",
            ".cargo/bin",
            ".asdf/shims",
            ".volta/bin",
            "Library/pnpm",
        ] {
            let p = h.join(rel);
            if p.is_dir() {
                push_unique_dir(&mut dirs, &mut seen, &p.display().to_string());
            }
        }
    }

    // 6. 当前进程 PATH 兜底
    if let Some(cur) = std::env::var_os("PATH") {
        let s = cur.to_string_lossy();
        for seg in s.split(':') {
            push_filtered_dir(&mut dirs, &mut seen, seg, skip_shims);
        }
    }

    // 7. 仅当 `mise env --json` 未成功时，将 `mise/shims` 追加到 PATH 末尾兜底
    if !mise_env_ok && let Some(ref sh) = mise_shims_dir {
        push_unique_dir(&mut dirs, &mut seen, sh);
    }

    let effective_path = dirs.join(":");
    // 用户自定义覆写优先级最高
    for (k, v) in &cfg.env_overrides {
        let key = k.trim();
        if !key.is_empty() && key != "PATH" {
            env_map.insert(key.to_owned(), v.clone());
        }
    }
    env_map.insert("PATH".into(), effective_path.clone());
    (effective_path, env_map)
}

/// 判断给定路径是否为可执行常规文件。
fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// 优先使用 `cfg.mise_bin_override`（需为可执行常规文件），否则在 `effective_path` 中查找 `mise`。
fn resolve_mise_binary(cfg: &CicdToolchainConfig, effective_path: &str) -> String {
    if let Some(ov) = cfg
        .mise_bin_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = Path::new(ov);
        if is_executable_file(p) {
            return ov.to_owned();
        }
    }
    resolve_executable_in_path("mise", effective_path)
}

/// 在指定 `effective_path` 中解析命令绝对路径（已含 `/` 的路径原样返回）。
pub fn resolve_executable_in_path(prog: &str, effective_path: &str) -> String {
    let trimmed = prog.trim();
    if trimmed.is_empty() || trimmed.contains('/') {
        return prog.to_owned();
    }
    for seg in effective_path.split(':') {
        let dir = seg.trim();
        if dir.is_empty() {
            continue;
        }
        let candidate = Path::new(dir).join(trimmed);
        if is_executable_file(&candidate) {
            return candidate.display().to_string();
        }
    }
    prog.to_owned()
}

/// 根据命中路径归类工具来源标签。
fn classify_source(resolved: &str, cfg: &CicdToolchainConfig) -> String {
    for extra in &cfg.extra_path_dirs {
        let trimmed = extra.trim().trim_end_matches('/');
        if !trimmed.is_empty() && resolved.starts_with(trimmed) {
            return "自定义".into();
        }
    }
    if resolved.contains("/mise/") {
        "mise".into()
    } else if resolved.starts_with("/opt/homebrew/") {
        "homebrew".into()
    } else if resolved.starts_with("/usr/bin/") || resolved.starts_with("/bin/") {
        "系统".into()
    } else {
        "用户环境".into()
    }
}

/// 探测本机与工作区的构建工具链就绪状态。
pub fn detect_toolchains(cfg: &CicdToolchainConfig, workspace_root: &Path) -> ToolchainStatus {
    let cwd = workspace_root.is_dir().then_some(workspace_root);
    let (effective_path, _) = build_effective_toolchain_env_for_dir(cfg, &[], cwd);
    let mise_resolved = resolve_mise_binary(cfg, &effective_path);
    let mise_path = PathBuf::from(&mise_resolved)
        .is_file()
        .then(|| PathBuf::from(&mise_resolved));
    let has_mise_config = ["mise.toml", ".mise.toml", ".tool-versions"]
        .iter()
        .any(|name| workspace_root.join(name).is_file());

    let tool_names = [
        "mise", "java", "mvn", "node", "pnpm", "npm", "yarn", "cargo", "go", "ssh", "scp",
        "expect", "zip", "unzip",
    ];
    let mut tools = Vec::new();
    for name in tool_names {
        let resolved = resolve_executable_in_path(name, &effective_path);
        let found = resolved.contains('/') && Path::new(&resolved).is_file();
        if found {
            let source = classify_source(&resolved, cfg);
            tools.push(DetectedTool {
                name: name.to_owned(),
                path: Some(resolved),
                source,
            });
        } else {
            tools.push(DetectedTool {
                name: name.to_owned(),
                path: None,
                source: "未安装".into(),
            });
        }
    }

    ToolchainStatus {
        mise_path,
        has_mise_config,
        effective_path,
        tools,
    }
}

/// 校验 `mise` 工具规格白名单（如 `java@21`、`maven@3.9.9`、`node@20`）。
fn validate_mise_tool_spec(spec: &str) -> io::Result<()> {
    if spec.starts_with('-')
        || !spec
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '@' | ':' | '-'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("mise 工具规格包含非法字符 · {spec}"),
        ));
    }
    Ok(())
}

/// 通过 `mise` 安装指定开发工具（如 `java@21`）或留空执行当前工作区 `mise install`。
pub fn install_tool_with_mise(
    tool_spec: &str,
    cwd: &Path,
    cfg: &CicdToolchainConfig,
    cancel: &Arc<AtomicBool>,
    on_line: &(dyn Fn(String) + Send + Sync),
) -> io::Result<i32> {
    let (effective_path, env_map) = build_effective_toolchain_env_for_dir(cfg, &[], Some(cwd));
    let mise_bin = resolve_executable_in_path("mise", &effective_path);
    if !mise_bin.contains('/') || !Path::new(&mise_bin).is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "未检测到 mise，请先安装 mise（如 brew install mise）或配置额外工具目录",
        ));
    }
    let spec = tool_spec.trim();
    let args: Vec<String> = if spec.is_empty() {
        vec!["install".into()]
    } else {
        validate_mise_tool_spec(spec)?;
        vec!["use".into(), "-g".into(), spec.to_owned()]
    };
    on_line(format!("执行: {mise_bin} {}", args.join(" ")));
    let mut cmd = Command::new(&mise_bin);
    cmd.args(&args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env_map {
        cmd.env(k, v);
    }

    super::configure_child_process_group(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::other(format!("无法启动 mise（{mise_bin}）· {e}")))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let buf = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut handles = Vec::new();
    if let Some(out) = stdout {
        let b = Arc::clone(&buf);
        handles.push(std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Ok(mut g) = b.lock() {
                    g.push(line);
                }
            }
        }));
    }
    if let Some(err) = stderr {
        let b = Arc::clone(&buf);
        handles.push(std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if let Ok(mut g) = b.lock() {
                    g.push(line);
                }
            }
        }));
    }
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            super::terminate_child_process_group(&mut child);
            for h in handles {
                let _ = h.join();
            }
            return Err(io::Error::new(io::ErrorKind::Interrupted, "已中止"));
        }
        let batch = buf
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        for line in batch {
            on_line(line);
        }
        if let Some(st) = child.try_wait()? {
            break st;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    for h in handles {
        let _ = h.join();
    }
    let batch = buf
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();
    for line in batch {
        on_line(line);
    }
    Ok(status.code().unwrap_or(-1))
}

/// 单个本地 `mise` 任务的只读元数据快照。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiseTaskInfo {
    /// 任务名（如 `pipeline:deploy`、`build`）。
    pub name: String,
    /// 可选任务说明。
    #[serde(default)]
    pub description: String,
    /// 定义该任务的配置或脚本来源路径。
    #[serde(default)]
    pub source: String,
    /// 前置依赖任务名列表（`depends`）。
    #[serde(default)]
    pub depends: Vec<String>,
    /// 软顺序等待任务名列表（`wait_for`）。
    #[serde(default)]
    pub wait_for: Vec<String>,
    /// 后置依赖任务名列表（`depends_post`）。
    #[serde(default)]
    pub depends_post: Vec<String>,
    /// 运行命令预览行。
    #[serde(default)]
    pub run: Vec<String>,
    /// 是否为隐藏任务。
    #[serde(default)]
    pub hide: bool,
}

/// 工作区本地 `mise` 任务扫描快照。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiseTasksSnapshot {
    /// 本机是否检测到可用的 `mise` 可执行文件。
    pub mise_available: bool,
    /// 工作区根目录是否存在 `mise.toml` / `.mise.toml` 或任务目录。
    pub has_config: bool,
    /// 发现的本地任务清单（按任务名排序）。
    #[serde(default)]
    pub tasks: Vec<MiseTaskInfo>,
    /// 可选扫描失败或提示信息。
    #[serde(default)]
    pub error: Option<String>,
}

/// 从 JSON 数组字段中宽容提取任务名字符串（兼容字符串与嵌套数组条目）。
fn parse_mise_dep_list(val: Option<&serde_json::Value>) -> Vec<String> {
    let Some(arr) = val.and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        match item {
            serde_json::Value::String(s) if !s.trim().is_empty() => out.push(s.trim().to_owned()),
            serde_json::Value::Array(inner) => {
                if let Some(first) = inner.first().and_then(serde_json::Value::as_str)
                    && !first.trim().is_empty()
                {
                    out.push(first.trim().to_owned());
                }
            }
            _ => {}
        }
    }
    out
}

/// 解析 `mise tasks ls --local --json` 的原始输出字节。
pub(super) fn parse_mise_tasks_json(raw: &[u8]) -> Result<Vec<MiseTaskInfo>, String> {
    let trimmed = String::from_utf8_lossy(raw);
    let text = trimmed.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let root: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("解析 mise 任务 JSON 失败 · {e}"))?;
    let Some(arr) = root.as_array() else {
        return Err("mise 任务列表返回结构不是 JSON 数组".into());
    };
    let mut tasks = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(name) = entry
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let description = entry
            .get("description")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let source = entry
            .get("source")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let hide = entry
            .get("hide")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let run = entry
            .get("run")
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        tasks.push(MiseTaskInfo {
            name: name.to_owned(),
            description,
            source,
            depends: parse_mise_dep_list(entry.get("depends")),
            wait_for: parse_mise_dep_list(entry.get("wait_for")),
            depends_post: parse_mise_dep_list(entry.get("depends_post")),
            run,
            hide,
        });
    }
    tasks.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(tasks)
}

/// 检查工作区根目录是否存在 `mise` 配置文件或任务脚本目录。
fn workspace_has_mise_tasks_source(workspace_root: &Path) -> bool {
    [
        "mise.toml",
        ".mise.toml",
        "mise/tasks",
        ".mise/tasks",
        "mise-tasks",
        ".mise-tasks",
    ]
    .iter()
    .any(|rel| workspace_root.join(rel).exists())
}

/// 发现工作区本地 `mise` 任务清单（调用 `mise tasks ls --local --json`，有界 256 KiB / 2 秒超时）。
pub fn discover_mise_tasks(workspace_root: &Path, cfg: &CicdToolchainConfig) -> MiseTasksSnapshot {
    let has_config = workspace_has_mise_tasks_source(workspace_root);
    let (effective_path, env_map) =
        build_effective_toolchain_env_for_dir(cfg, &[], Some(workspace_root));
    let mise_bin = resolve_executable_in_path("mise", &effective_path);
    let mise_available = mise_bin.contains('/') && Path::new(&mise_bin).is_file();
    if !mise_available {
        return MiseTasksSnapshot {
            mise_available: false,
            has_config,
            tasks: Vec::new(),
            error: has_config.then(|| "检测到 mise 配置，但本机未找到 mise 可执行文件".into()),
        };
    }
    if !has_config {
        return MiseTasksSnapshot {
            mise_available: true,
            has_config: false,
            tasks: Vec::new(),
            error: None,
        };
    }

    let mut cmd = Command::new(&mise_bin);
    cmd.args(["tasks", "ls", "--local", "--json", "-C"])
        .arg(workspace_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env_map {
        cmd.env(k, v);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return MiseTasksSnapshot {
                mise_available: true,
                has_config: true,
                tasks: Vec::new(),
                error: Some(format!("启动 mise 失败 · {e}")),
            };
        }
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return MiseTasksSnapshot {
            mise_available: true,
            has_config: true,
            tasks: Vec::new(),
            error: Some("无法读取 mise 标准输出".into()),
        };
    };
    let stderr = child.stderr.take();
    let out_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let err_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let out_t = Arc::clone(&out_buf);
    let r_out = std::thread::spawn(move || {
        let mut raw = Vec::new();
        let _ = stdout.take(256 * 1024).read_to_end(&mut raw);
        if let Ok(mut g) = out_t.lock() {
            *g = raw;
        }
    });
    let r_err = stderr.map(|se| {
        let err_t = Arc::clone(&err_buf);
        std::thread::spawn(move || {
            let mut raw = Vec::new();
            let _ = se.take(32 * 1024).read_to_end(&mut raw);
            if let Ok(mut g) = err_t.lock() {
                *g = raw;
            }
        })
    });

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut finished_ok = false;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                finished_ok = st.success();
                break;
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                timed_out = true;
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let _ = r_out.join();
    if let Some(h) = r_err {
        let _ = h.join();
    }
    if timed_out {
        return MiseTasksSnapshot {
            mise_available: true,
            has_config: true,
            tasks: Vec::new(),
            error: Some("扫描 mise 任务超时（2s）".into()),
        };
    }
    if !finished_ok {
        let err_text = err_buf
            .lock()
            .ok()
            .map(|g| String::from_utf8_lossy(&g).trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "mise 返回非零状态".into());
        return MiseTasksSnapshot {
            mise_available: true,
            has_config: true,
            tasks: Vec::new(),
            error: Some(err_text),
        };
    }
    let raw = out_buf.lock().map(|g| g.clone()).unwrap_or_default();
    match parse_mise_tasks_json(&raw) {
        Ok(tasks) => MiseTasksSnapshot {
            mise_available: true,
            has_config: true,
            tasks,
            error: None,
        },
        Err(msg) => MiseTasksSnapshot {
            mise_available: true,
            has_config: true,
            tasks: Vec::new(),
            error: Some(msg),
        },
    }
}

/// 校验 `mise` 任务名白名单（防参数注入：禁止 `-` 开头与非法字符）。
pub fn validate_mise_task_name(name: &str) -> io::Result<()> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.len() > 96
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("mise 任务名包含非法字符或为空 · {trimmed}"),
        ));
    }
    Ok(())
}

/// 受控流式执行本地 `mise run <task>`（不经 shell 拼接，输出经 [`SecretScrubber`] 脱敏）。
#[allow(clippy::too_many_arguments)]
pub fn execute_mise_task(
    workspace_root: &Path,
    task_name: &str,
    extra_args: &[String],
    log_root: &Path,
    keep_logs: usize,
    manual_protected: bool,
    scrubber: &super::conf::SecretScrubber,
    toolchain: &CicdToolchainConfig,
    cancel: &Arc<AtomicBool>,
    on_line: &(dyn Fn(String) + Send + Sync),
) -> io::Result<super::bash_parser::BashScriptRunResult> {
    let task = task_name.trim();
    validate_mise_task_name(task)?;
    for arg in extra_args {
        if arg.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "mise 任务参数包含非法空字符",
            ));
        }
    }
    let is_dry = extra_args
        .iter()
        .any(|a| matches!(a.as_str(), "--dry-run" | "-n"));
    if manual_protected && !is_dry {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "当前处于人工验收保护期，仅允许携带 --dry-run / -n 预演 mise 任务",
        ));
    }

    let (effective_path, env_map) =
        build_effective_toolchain_env_for_dir(toolchain, &[], Some(workspace_root));
    let mise_bin = resolve_executable_in_path("mise", &effective_path);
    if !mise_bin.contains('/') || !Path::new(&mise_bin).is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "未检测到 mise，请先安装 mise 或配置额外工具目录",
        ));
    }

    let (stamp, _) = super::now_stamp();
    let run_id = format!("mise-{}", stamp.trim_start_matches("run-"));
    let _ = super::logs::prune_old_entries(log_root, keep_logs.max(1), "mise-");
    let writer = super::logs::RunLogWriter::create(log_root, &run_id)
        .ok()
        .map(Arc::new);
    let run_log_path = writer
        .as_ref()
        .map(|w| w.run_log_path.display().to_string());

    let started = Instant::now();
    let mut argv: Vec<String> = vec![
        "run".into(),
        "-C".into(),
        workspace_root.display().to_string(),
    ];
    if is_dry {
        argv.push("--dry-run".into());
    }
    argv.push(task.to_owned());
    let pass_args: Vec<&String> = extra_args
        .iter()
        .filter(|a| !matches!(a.as_str(), "--" | "--dry-run" | "-n"))
        .collect();
    if !pass_args.is_empty() {
        argv.push("--".into());
        argv.extend(pass_args.into_iter().cloned());
    }
    let mut cmd = Command::new(&mise_bin);
    cmd.args(&argv)
        .current_dir(workspace_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env_map {
        cmd.env(k, v);
    }
    cmd.env("PATH", effective_path);

    super::configure_child_process_group(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::other(format!("无法启动 mise 任务 · {e}")))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let buf = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut handles = Vec::new();
    if let Some(out) = stdout {
        let b = Arc::clone(&buf);
        handles.push(std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let clean = line.trim_end_matches('\r').to_owned();
                if let Ok(mut g) = b.lock() {
                    g.push(clean);
                }
            }
        }));
    }
    if let Some(err) = stderr {
        let b = Arc::clone(&buf);
        handles.push(std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let clean = line.trim_end_matches('\r').to_owned();
                if let Ok(mut g) = b.lock() {
                    g.push(clean);
                }
            }
        }));
    }

    let mut log_tail: Vec<String> = Vec::new();
    let mut cancelled = false;
    let emit = |raw: &str, tail: &mut Vec<String>| {
        let safe = gitspace_domain::strip_ansi_and_control(&scrubber.scrub(raw));
        if let Some(ref w) = writer {
            w.append_run(&safe);
        }
        if tail.len() >= 1000 {
            let drop_n = tail.len() - 999;
            tail.drain(..drop_n);
        }
        tail.push(safe.clone());
        on_line(safe);
    };
    let status = loop {
        if cancel.load(Ordering::Acquire) {
            cancelled = true;
            super::terminate_child_process_group(&mut child);
            let st = child.wait()?;
            break st;
        }
        let batch = buf
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        for line in batch {
            emit(&line, &mut log_tail);
        }
        if let Some(st) = child.try_wait()? {
            break st;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    for h in handles {
        let _ = h.join();
    }
    let batch = buf
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();
    for line in batch {
        emit(&line, &mut log_tail);
    }
    let exit_code = status.code().unwrap_or(-1);
    let passed = !cancelled && exit_code == 0;
    Ok(super::bash_parser::BashScriptRunResult {
        script_path: PathBuf::from(&mise_bin),
        args: argv,
        exit_code,
        passed,
        cancelled,
        elapsed_ms: started.elapsed().as_millis() as u64,
        run_log_path,
        log_tail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_env_var_names_strictly() {
        assert!(is_valid_env_var_name("OPENAI_API_KEY"));
        assert!(is_valid_env_var_name("_LOCAL_TOKEN_2"));
        assert!(!is_valid_env_var_name(""));
        assert!(!is_valid_env_var_name("1INVALID"));
        assert!(!is_valid_env_var_name("BAD-NAME"));
        assert!(!is_valid_env_var_name("FOO;rm -rf /"));
        assert!(!is_valid_env_var_name(&"A".repeat(65)));
    }

    #[test]
    fn parses_single_var_marker_output() {
        let raw = b"shell banner\n__GITSPACE_VAL__\0secret-token-value\n";
        assert_eq!(
            parse_shell_single_var_output(raw).as_deref(),
            Some("secret-token-value")
        );
        assert_eq!(parse_shell_single_var_output(b"__GITSPACE_VAL__\0"), None);
        assert_eq!(parse_shell_single_var_output(b"no marker here"), None);
    }

    #[test]
    fn push_filtered_dir_excludes_mise_shims_when_requested() {
        let mut dirs = Vec::new();
        let mut seen = BTreeSet::new();
        let shims = "/tmp/example/mise/shims";
        push_filtered_dir(&mut dirs, &mut seen, shims, Some(shims));
        push_filtered_dir(&mut dirs, &mut seen, "/opt/homebrew/bin/", Some(shims));
        assert_eq!(dirs, vec!["/opt/homebrew/bin".to_owned()]);
        // 不传 skip 时仍可兜底追加
        push_filtered_dir(&mut dirs, &mut seen, shims, None);
        assert_eq!(dirs, vec!["/opt/homebrew/bin".to_owned(), shims.to_owned()]);
    }

    #[test]
    fn effective_toolchain_env_never_puts_mise_shims_first() {
        let cfg = CicdToolchainConfig {
            inherit_login_shell_env: true,
            mise_bin_override: None,
            use_mise: true,
            extra_path_dirs: vec![],
            env_overrides: BTreeMap::new(),
        };
        let (effective_path, _) = build_effective_toolchain_env_for_dir(&cfg, &[], None);
        let first = effective_path.split(':').next().unwrap_or("");
        assert!(
            !first.ends_with("/mise/shims"),
            "mise/shims must not be placed first in PATH: {first}"
        );
    }

    #[test]
    fn parses_mise_tasks_json_and_dep_variants() {
        let json = br#"[
            {"name":"deploy:web","description":"Deploy web","depends":["deploy:api"],"wait_for":[["deploy:db"]],"run":["echo web"],"hide":false},
            {"name":"deploy:api","description":"Deploy api","depends":[],"run":["echo api"],"hide":false}
        ]"#;
        let parsed = parse_mise_tasks_json(json).unwrap_or_default();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "deploy:api");
        assert_eq!(parsed[1].name, "deploy:web");
        assert_eq!(parsed[1].depends, vec!["deploy:api"]);
        assert_eq!(parsed[1].wait_for, vec!["deploy:db"]);
    }

    #[test]
    fn validates_mise_task_names_strictly() {
        assert!(validate_mise_task_name("pipeline:deploy").is_ok());
        assert!(validate_mise_task_name("build_web-1.0").is_ok());
        assert!(validate_mise_task_name("").is_err());
        assert!(validate_mise_task_name("-bad").is_err());
        assert!(validate_mise_task_name("bad;rm").is_err());
    }

    #[test]
    fn mise_config_stamp_changes_when_config_file_mutates() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let s1 = mise_config_stamp(tmp.path());
        std::fs::write(tmp.path().join("mise.toml"), "[tools]\nnode = \"20\"\n")?;
        let s2 = mise_config_stamp(tmp.path());
        assert_ne!(s1, s2);
        std::fs::write(tmp.path().join("mise.toml"), "[tools]\nnode = \"22.0\"\n")?;
        let s3 = mise_config_stamp(tmp.path());
        assert_ne!(s2, s3);
        Ok(())
    }
}
