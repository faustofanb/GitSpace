//! 外部受控 `0600` `.conf` 配置文件的读取、严格白名单校验、无损回写与日志敏感词脱敏。
//! 密码字段仅存在于运行时内存结构体 [`EnvServerCredentials`] 中，绝不序列化进 `cicd-config.json` 或写入日志。

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt, fs,
    io::{self, Write},
    path::Path,
};

fn default_ssh_port() -> u16 {
    22
}

fn default_remote_upload_dir() -> String {
    "/tmp".into()
}

fn default_health_timeout() -> u64 {
    120
}

/// SSH 认证方式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshAuthMode {
    /// SSH 密钥认证（默认，配合 `BatchMode=yes` 无交互执行）。
    #[default]
    Key,
    /// SSH 密码认证（仅经环境变量传给临时 `0700` Expect 脚本，绝不进入命令行参数）。
    Password,
}

impl SshAuthMode {
    /// 中文显示标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Key => "SSH 密钥",
            Self::Password => "SSH 密码",
        }
    }
}

/// 服务器快捷运维命令模板（可选覆写；留空则按远端部署脚本标准子命令拼接）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteOpsTemplates {
    /// 查看服务状态命令模板。
    #[serde(default)]
    pub status_cmd: Option<String>,
    /// 列出可回滚备份命令模板。
    #[serde(default)]
    pub list_backups_cmd: Option<String>,
    /// 执行版本回滚命令模板（支持 `{version}` 占位符）。
    #[serde(default)]
    pub rollback_cmd: Option<String>,
    /// 查看近期服务日志命令模板。
    #[serde(default)]
    pub service_logs_cmd: Option<String>,
}

/// 部署环境的非敏感服务器 SSH 与 CD 配置（持久化于 `cicd-config.json`，严禁包含任何密码）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSshConfig {
    /// 服务器 IP 或域名。
    pub host: String,
    /// SSH 端口（默认 `22`）。
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    /// SSH 登录用户名。
    pub user: String,
    /// 认证方式（默认密钥认证）。
    #[serde(default)]
    pub auth_mode: SshAuthMode,
    /// SSH 私钥路径（可选，留空沿用系统默认 SSH 配置/Agent）。
    #[serde(default)]
    pub ssh_key_path: Option<String>,
    /// 执行远端部署脚本/落盘时是否使用 `sudo`。
    #[serde(default)]
    pub use_sudo: bool,
    /// 外部 `.conf` 中的环境变量前缀（如 `TEST`、`PROD`）。
    #[serde(default)]
    pub conf_prefix: String,
    /// 服务器应用部署根目录（绝对 POSIX 路径，可选）。
    #[serde(default)]
    pub remote_app_dir: String,
    /// 服务器编译产物上传暂存目录（绝对 POSIX 路径，默认 `/tmp`）。
    #[serde(default = "default_remote_upload_dir")]
    pub remote_upload_dir: String,
    /// 部署成功后是否保留远端暂存上传文件（默认 `false` 自动清理）。
    #[serde(default)]
    pub keep_uploaded_artifact: bool,
    /// 服务器端部署脚本绝对路径（可选）。
    #[serde(default)]
    pub remote_script: String,
    /// 服务器部署脚本参数模板，支持 `{env}`、`{target}`、`{artifact}`、`{remote_artifact}`、`{remote_staged}`、`{remote_app_dir}`、`{branch}`、`{commit}`、`{dry_run_flag}`。
    #[serde(default)]
    pub remote_script_args: Vec<String>,
    /// 可选自定义远端预检命令（留空执行默认 SSH/目录/脚本/sudo 预检）。
    #[serde(default)]
    pub preflight_cmd: Option<String>,
    /// 部署完成后可选 HTTP 健康检查地址（仅允许 `http://` 或 `https://`）。
    #[serde(default)]
    pub health_check_url: Option<String>,
    /// HTTP 健康检查超时秒数（默认 `120`）。
    #[serde(default = "default_health_timeout")]
    pub health_timeout_secs: u64,
    /// 远端快捷运维命令模板。
    #[serde(default)]
    pub remote_ops: RemoteOpsTemplates,
}

impl Default for ServerSshConfig {
    /// 返回不含敏感信息的默认服务器 SSH 配置。
    fn default() -> Self {
        Self {
            host: String::new(),
            port: default_ssh_port(),
            user: String::new(),
            auth_mode: SshAuthMode::Key,
            ssh_key_path: None,
            use_sudo: false,
            conf_prefix: String::new(),
            remote_app_dir: String::new(),
            remote_upload_dir: default_remote_upload_dir(),
            keep_uploaded_artifact: false,
            remote_script: String::new(),
            remote_script_args: Vec::new(),
            preflight_cmd: None,
            health_check_url: None,
            health_timeout_secs: default_health_timeout(),
            remote_ops: RemoteOpsTemplates::default(),
        }
    }
}

/// 仅存在于内存中的服务器敏感凭据。禁止派生 `Serialize` / `Deserialize`，避免误落盘。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct EnvServerCredentials {
    /// SSH 登录密码（仅密码模式使用）。
    pub ssh_password: Option<String>,
    /// 远端 `sudo` 密码（可选）。
    pub sudo_password: Option<String>,
    /// 从 `.conf` 读取的 SSH 私钥路径覆写（可选）。
    pub ssh_key_path: Option<String>,
}

impl fmt::Debug for EnvServerCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnvServerCredentials")
            .field("ssh_password", &self.ssh_password.as_deref().map(|_| "***"))
            .field(
                "sudo_password",
                &self.sudo_password.as_deref().map(|_| "***"),
            )
            .field("ssh_key_path", &self.ssh_key_path)
            .finish()
    }
}

/// 日志敏感词脱敏器，将所有已知凭据字面量替换为 `***`。
#[derive(Clone, Debug, Default)]
pub struct SecretScrubber {
    secrets: Vec<String>,
}

impl SecretScrubber {
    /// 构造脱敏器，自动忽略空串并按长度降序排列避免短串先截断长串。
    pub fn new(secrets: impl IntoIterator<Item = String>) -> Self {
        let mut list: Vec<String> = secrets.into_iter().filter(|s| !s.is_empty()).collect();
        list.sort_by_key(|s| std::cmp::Reverse(s.len()));
        list.dedup();
        Self { secrets: list }
    }

    /// 从内存凭据构造脱敏器。
    pub fn from_credentials(creds: &EnvServerCredentials) -> Self {
        let mut items = Vec::new();
        if let Some(p) = &creds.ssh_password
            && !p.is_empty()
        {
            items.push(p.clone());
        }
        if let Some(p) = &creds.sudo_password
            && !p.is_empty()
        {
            items.push(p.clone());
        }
        Self::new(items)
    }

    /// 将输入文本中出现的全部敏感凭据替换为 `***`，并叠加通用敏感键值/令牌模式脱敏兜底。
    pub fn scrub(&self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        let mut out = text.to_owned();
        for secret in &self.secrets {
            if out.contains(secret.as_str()) {
                out = out.replace(secret.as_str(), "***");
            }
        }
        crate::ai_agent::redact_secret_line(&out)
    }
}

/// 单字段安全展示字符上限，避免超长响应拖慢界面或泄漏大段内容。
pub(crate) const MAX_SAFE_FIELD_CHARS: usize = 32;
/// 安全 URL 展示最大字符长度。
const MAX_SAFE_URL_CHARS: usize = 120;
/// 持久化/回显公开输出中被隐藏值的统一占位文本（续跑时跳过，禁止回灌下游请求）。
pub(crate) const REDACTED_OUTPUT_PLACEHOLDER: &str = "[已隐藏]";

/// 判断 JSON 字段名、路径或查询参数名是否属于敏感信息类别（覆盖大小写、蛇形与驼峰变体）。
pub(crate) fn is_sensitive_field_name(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    for seg in low.split(['.', '[', ']', '/']) {
        if seg.is_empty() {
            continue;
        }
        if matches!(
            seg,
            "sig"
                | "sas"
                | "jwt"
                | "otp"
                | "pin"
                | "key"
                | "pwd"
                | "auth"
                | "sign"
                | "ticket"
                | "cookie"
                | "session"
                | "email"
                | "phone"
                | "mobile"
                | "idcard"
                | "token"
                | "secret"
                | "passwd"
                | "password"
                | "x-amz-signature"
                | "x-amz-credential"
                | "x-amz-security-token"
                | "x-goog-signature"
                | "x-goog-credential"
                | "x-obs-signature"
                | "x-oss-signature"
                | "ossaccesskeyid"
                | "awsaccesskeyid"
                | "googleaccessid"
        ) {
            return true;
        }
        for needle in [
            "password",
            "passwd",
            "secret",
            "token",
            "apikey",
            "api_key",
            "api-key",
            "accesskey",
            "access_key",
            "access-key",
            "privatekey",
            "private_key",
            "private-key",
            "credential",
            "signature",
            "authorization",
            "set-cookie",
            "cookie",
            "session",
            "bearer",
            "x-amz-",
            "x-goog-",
            "x-oss-",
            "x-obs-",
            "cert",
            "ssh",
            "key",
            "pwd",
        ] {
            if seg.contains(needle) {
                return true;
            }
        }
    }
    false
}

/// 将字符串截断到最多 `max_chars` 个 Unicode 字符并附省略号。
pub(crate) fn truncate_safe_chars(raw: &str, max_chars: usize) -> String {
    let mut chars = raw.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// 清理日志标签（字段路径、输出键、环境名、上传名等）：移除控制字符、脱敏并限制长度。
pub(crate) fn sanitize_log_label(raw: &str, max_chars: usize, scrubber: &SecretScrubber) -> String {
    let scrubbed = scrubber.scrub(raw.trim());
    let cleaned: String = scrubbed.chars().filter(|c| !c.is_control()).collect();
    if cleaned.is_empty() {
        return "[已隐藏]".into();
    }
    if scrubbed != raw.trim() {
        return REDACTED_OUTPUT_PLACEHOLDER.into();
    }
    truncate_safe_chars(&cleaned, max_chars)
}

/// 清理上传文件名（去除换行与控制字符、脱敏并限制长度）。
pub(crate) fn sanitize_upload_filename(raw: &str, scrubber: &SecretScrubber) -> String {
    let base = std::path::Path::new(raw)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let trimmed = base.trim();
    if trimmed.is_empty() {
        return "[未知文件]".into();
    }
    let scrubbed = scrubber.scrub(trimmed);
    let safe: String = scrubbed.chars().filter(|c| !c.is_control()).collect();
    if safe.is_empty()
        || scrubbed != trimmed
        || is_sensitive_field_name(&safe)
        || safe.contains(['=', ';', '@', '?', '&'])
    {
        return "[文件名已隐藏]".into();
    }
    truncate_safe_chars(&safe, 64)
}

/// 判断单个静态路径段是否安全可展示（拒绝控制字符、编码符、参数符及疑似凭据）。
fn is_safe_static_path_segment(seg: &str, scrubber: &SecretScrubber) -> bool {
    if seg.is_empty() || seg == "." || seg == ".." || seg.contains("${{") {
        return false;
    }
    if seg.chars().any(|c| c.is_control()) {
        return false;
    }
    if seg.contains(['%', '=', ';', '@', ':', '?', '&', '#', '\\']) {
        return false;
    }
    if scrubber.scrub(seg) != seg || is_sensitive_field_name(seg) {
        return false;
    }
    seg.len() <= 40
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// 从 URL 文本剥离协议、主机、查询串与片段，返回 `(路径, 是否含查询串)`。
fn extract_url_path_and_has_query(s: &str) -> (&str, bool) {
    let no_frag = s.split('#').next().unwrap_or(s);
    let after_auth = if let Some((_, rest)) = no_frag.split_once("://") {
        let cut = rest.find(['/', '?']).unwrap_or(rest.len());
        &rest[cut..]
    } else {
        no_frag
    };
    match after_auth.split_once('?') {
        Some((p, _)) => (p, true),
        None => (after_auth, false),
    }
}

/// 生成不含协议、主机、口令、查询串、片段及动态路径值的安全 HTTP URL 展示文本。
///
/// 传入可选 `raw_template` 时，仅当模板路径段为纯字面量才展示，包含 `${{ ... }}` 的段统一替换为 `[动态段]`。
pub(crate) fn safe_http_url_display(
    raw: &str,
    raw_template: Option<&str>,
    scrubber: &SecretScrubber,
) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "[地址已隐藏]".into();
    }
    let (resolved_path, has_query) = extract_url_path_and_has_query(trimmed);
    let tmpl_segs: Option<Vec<&str>> = raw_template.map(|tpl| {
        let (tp, _) = extract_url_path_and_has_query(tpl.trim());
        tp.split('/').filter(|s| !s.is_empty()).collect()
    });
    let safe_segs: Vec<String> = if let Some(ref tsegs) = tmpl_segs {
        // 模板存在时以模板段为准：任何包含表达式的段均输出 `[动态段]`，防止变量值泄漏进路径。
        tsegs
            .iter()
            .map(|seg| {
                if seg.contains("${{") {
                    "[动态段]".to_owned()
                } else if is_safe_static_path_segment(seg, scrubber) {
                    (*seg).to_owned()
                } else {
                    REDACTED_OUTPUT_PLACEHOLDER.to_owned()
                }
            })
            .collect()
    } else {
        resolved_path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|seg| {
                if is_safe_static_path_segment(seg, scrubber) {
                    seg.to_owned()
                } else {
                    REDACTED_OUTPUT_PLACEHOLDER.to_owned()
                }
            })
            .collect()
    };
    let path_part = if safe_segs.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", safe_segs.join("/"))
    };
    let query_suffix = if has_query { "?[参数已隐藏]" } else { "" };
    let combined = scrubber.scrub(&format!("{path_part}{query_suffix}"));
    truncate_safe_chars(&combined, MAX_SAFE_URL_CHARS)
}

/// 严格按正向白名单判断标量是否可安全展示（仅放行布尔、整数、版本号与大写枚举），未知值一律隐藏。
pub(crate) fn safe_scalar_display(
    field_name: &str,
    raw: &str,
    force_secret: bool,
    scrubber: &SecretScrubber,
) -> String {
    if force_secret || is_sensitive_field_name(field_name) {
        return REDACTED_OUTPUT_PLACEHOLDER.into();
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "空字符串".into();
    }
    if raw.chars().any(|c| c.is_control()) || scrubber.scrub(raw) != raw {
        return REDACTED_OUTPUT_PLACEHOLDER.into();
    }
    if trimmed.len() > MAX_SAFE_FIELD_CHARS {
        return "[已隐藏（超长值）]".into();
    }
    // 1. 布尔字面量
    if matches!(trimmed, "true" | "false") {
        return trimmed.to_owned();
    }
    // 2. 纯整数（业务码、状态码、数字 ID、versionCode 等，限 24 位内）
    let int_body = trimmed.strip_prefix('-').unwrap_or(trimmed);
    if !int_body.is_empty() && int_body.len() <= 24 && int_body.bytes().all(|b| b.is_ascii_digit())
    {
        return trimmed.to_owned();
    }
    // 3. 标准版本号（如 `1.4.96`、`v2.0.1`、`1.2.3-rc.1`）
    if is_safe_version_tag(trimmed) {
        return trimmed.to_owned();
    }
    // 4. 大写枚举 / 状态标识（如 `CLIENT_A`、`OBJECT_STORE`、`LOCAL`）
    if trimmed.len() <= 32
        && trimmed
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_uppercase())
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return trimmed.to_owned();
    }
    REDACTED_OUTPUT_PLACEHOLDER.into()
}

/// 判断字符串是否为标准版本号字面量（不含任意文本或凭据）。
fn is_safe_version_tag(s: &str) -> bool {
    let body = s.strip_prefix('v').unwrap_or(s);
    let (core, pre) = match body.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (body, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if !(2..=4).contains(&parts.len())
        || parts
            .iter()
            .any(|p| p.is_empty() || p.len() > 6 || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    match pre {
        None => true,
        Some(p) => {
            !p.is_empty()
                && p.len() <= 16
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.')
                && matches!(
                    p.split('.').next(),
                    Some("alpha" | "beta" | "rc" | "dev" | "snapshot")
                )
        }
    }
}

/// 对 HTTP 步骤产生的公开输出执行与 HTTP 日志一致的正向白名单脱敏（非 HTTP 步骤不调用）。
///
/// 无法确认安全的输出值（短凭据、带签名 URL、嵌套 JSON、自由文本等）统一替换为 `[已隐藏]`；
/// 内存中 `expr_ctx.step_outputs` 与同次运行 `job_outputs_pub` 仍保留原值供下游消费。
pub(crate) fn redact_http_public_outputs(
    raw: &std::collections::BTreeMap<String, String>,
    scrubber: &SecretScrubber,
) -> std::collections::BTreeMap<String, String> {
    raw.iter()
        .map(|(k, v)| {
            let safe = safe_scalar_display(k, v, false, scrubber);
            let final_val = if safe == "空字符串" {
                String::new()
            } else if safe == "[已隐藏（超长值）]" {
                REDACTED_OUTPUT_PLACEHOLDER.to_owned()
            } else {
                safe
            };
            (k.clone(), final_val)
        })
        .collect()
}

/// 为步骤输出徽章生成安全脱敏预览值（供战情步骤时间轴与 MCP 共享）。
pub fn safe_output_badge_value(key: &str, value: &str) -> String {
    let scrubber = SecretScrubber::default();
    let preview = safe_scalar_display(key, value, false, &scrubber);
    truncate_safe_chars(&preview, 28)
}

/// 规范化外部 `.conf` 的环境变量前缀（仅保留 `[A-Z0-9_]`，留空则由 `env_id` 大写生成）。
pub fn normalize_conf_prefix(prefix: &str, env_id: &str) -> String {
    let clean = |raw: &str| -> String {
        raw.trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect::<String>()
            .trim_matches('_')
            .to_owned()
    };
    let p = clean(prefix);
    if !p.is_empty() {
        return p;
    }
    let e = clean(env_id);
    if !e.is_empty() { e } else { "DEFAULT".into() }
}

/// 校验远端 POSIX 绝对路径（拒绝相对路径、`..`、空白与 shell 元字符）。
pub fn validate_posix_remote_path(path: &str, label: &str) -> io::Result<()> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label}不能为空"),
        ));
    }
    if !trimmed.starts_with('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label}必须为以 / 开头的绝对 POSIX 路径 · {trimmed}"),
        ));
    }
    if trimmed.contains('\0') || trimmed.contains('\n') || trimmed.contains('\r') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label}包含非法控制字符"),
        ));
    }
    if trimmed.split('/').any(|seg| seg == "..") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label}禁止包含 .. 路径穿越段 · {trimmed}"),
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '+' | '-'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label}包含非法字符（仅允许字母、数字及 /._+-）· {trimmed}"),
        ));
    }
    Ok(())
}

/// 严格校验服务器 SSH 与 CD 配置，拦截命令注入与参数污染。
pub fn validate_server_ssh_config(cfg: &ServerSshConfig) -> io::Result<()> {
    let host = cfg.host.trim();
    if host.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "服务器地址 host 不能为空",
        ));
    }
    if host.starts_with('-') || host.contains("..") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("服务器地址格式非法 · {host}"),
        ));
    }
    if !host
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("服务器地址包含非法字符 · {host}"),
        ));
    }
    if cfg.port == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SSH 端口必须大于 0",
        ));
    }
    let user = cfg.user.trim();
    if user.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SSH 用户名不能为空",
        ));
    }
    if user.starts_with('-')
        || !user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("SSH 用户名包含非法字符 · {user}"),
        ));
    }
    if let Some(key_path) = cfg
        .ssh_key_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && (key_path.starts_with('-')
            || key_path.contains('\0')
            || key_path.contains('\n')
            || key_path.contains('\r'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SSH 私钥路径非法",
        ));
    }
    validate_posix_remote_path(&cfg.remote_upload_dir, "远端上传目录")?;
    if !cfg.remote_app_dir.trim().is_empty() {
        validate_posix_remote_path(&cfg.remote_app_dir, "远端应用目录")?;
    }
    if !cfg.remote_script.trim().is_empty() {
        validate_posix_remote_path(&cfg.remote_script, "远端部署脚本")?;
    }
    for arg in &cfg.remote_script_args {
        if arg.contains('\0') || arg.contains('\n') || arg.contains('\r') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "远端部署脚本参数包含非法换行或空字符",
            ));
        }
    }
    if let Some(url) = cfg
        .health_check_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("健康检查 URL 仅支持 http:// 或 https:// · {url}"),
            ));
        }
        if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("健康检查 URL 包含空白或控制字符 · {url}"),
            ));
        }
    }
    let check_cmd_field = |val: Option<&str>, label: &str| -> io::Result<()> {
        if let Some(s) = val
            && (s.contains('\0') || s.contains('\n') || s.contains('\r'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{label} 包含非法换行或空字符"),
            ));
        }
        Ok(())
    };
    check_cmd_field(cfg.preflight_cmd.as_deref(), "远端预检命令")?;
    check_cmd_field(cfg.remote_ops.status_cmd.as_deref(), "远端状态命令")?;
    check_cmd_field(
        cfg.remote_ops.list_backups_cmd.as_deref(),
        "远端备份列表命令",
    )?;
    check_cmd_field(cfg.remote_ops.rollback_cmd.as_deref(), "远端回滚命令")?;
    check_cmd_field(
        cfg.remote_ops.service_logs_cmd.as_deref(),
        "远端服务日志命令",
    )?;
    Ok(())
}

/// 校验外部配置文件为常规文件且 Unix 权限严格等于 `0600`。
pub fn check_conf_0600(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("外部配置文件不存在 · {}", path.display()),
            )
        } else {
            e
        }
    })?;
    if !meta.file_type().is_file() {
        return Err(io::Error::other(format!(
            "外部配置文件须为常规文件（拒绝目录或符号链接）· {}",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(io::Error::other(format!(
                "外部配置文件权限须为 0600（当前 {:o}）· {}",
                mode,
                path.display()
            )));
        }
    }
    Ok(())
}

/// 将外部配置文件（非软链常规文件）权限收紧为 `0600`。
pub fn fix_conf_0600(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::other(format!(
            "外部配置文件须为常规文件（拒绝目录或符号链接）· {}",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// 去除单行 `KEY=VALUE` 的引号与行尾未引用注释。
fn parse_conf_value(raw: &str) -> String {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix('\'') {
        let mut out = String::new();
        let bytes = rest.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'\'' {
                // 兼容 POSIX 单引号转义 `'\''`
                if i + 3 < bytes.len()
                    && bytes[i + 1] == b'\\'
                    && bytes[i + 2] == b'\''
                    && bytes[i + 3] == b'\''
                {
                    out.push('\'');
                    i += 4;
                    continue;
                }
                break;
            }
            if let Some(ch) = rest[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
        return out;
    }
    if let Some(rest) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '"' => break,
                '\\' => match chars.next() {
                    Some(esc @ ('"' | '\\' | '$')) => out.push(esc),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => break,
                },
                other => out.push(other),
            }
        }
        return out;
    }
    // 无引号值：截断空白后出现的 `#` 行尾注释
    let mut prev_ws = false;
    for (idx, ch) in s.char_indices() {
        if ch == '#' && prev_ws {
            return s[..idx].trim_end().to_owned();
        }
        prev_ws = ch.is_whitespace();
    }
    s.to_owned()
}

/// 解析单行赋值语句，返回 `(键名, 解析后值)`。
fn parse_conf_line(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let body = trimmed
        .strip_prefix("export ")
        .map(str::trim_start)
        .unwrap_or(trimmed);
    let (key_raw, val_raw) = body.split_once('=')?;
    let key = key_raw.trim();
    if key.is_empty()
        || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        || key.starts_with(|c: char| c.is_ascii_digit())
    {
        return None;
    }
    Some((key.to_owned(), parse_conf_value(val_raw)))
}

/// 读取并解析 shell 风格外部 `.conf` 文件为有序键值表（不执行任何 shell，始终拒绝符号链接）。
pub fn read_external_conf(path: &Path, require_0600: bool) -> io::Result<BTreeMap<String, String>> {
    if require_0600 {
        check_conf_0600(path)?;
    } else {
        let meta = path.symlink_metadata().map_err(|_| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("外部配置文件不存在 · {}", path.display()),
            )
        })?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "外部配置文件必须是常规文件且禁止符号链接 · {}",
                    path.display()
                ),
            ));
        }
    }
    let content = fs::read_to_string(path)?;
    let mut map = BTreeMap::new();
    for line in content.lines() {
        if let Some((k, v)) = parse_conf_line(line) {
            map.insert(k, v);
        }
    }
    Ok(map)
}

/// 将字符串编码为安全的 POSIX 单引号字面量，并拒绝控制换行与 NUL。
fn encode_conf_single_quoted(value: &str) -> io::Result<String> {
    if value.contains('\n') || value.contains('\r') || value.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "配置值包含非法换行或空字符，无法安全写入 .conf",
        ));
    }
    Ok(format!("'{}'", value.replace('\'', "'\\''")))
}

/// 解析布尔文本（支持 `1`/`true`/`yes`/`on`）。
fn parse_bool(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// 简易切分空格参数（保留单/双引号内容，供 `_REMOTE_SCRIPT_ARGS` 读取）。
fn split_args_simple(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in raw.chars() {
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
    out
}

/// 按需为含空白或引号的参数添加单引号（与 [`split_args_simple`] 互逆）。
fn join_args_quoted(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if !arg.is_empty()
                && !arg
                    .chars()
                    .any(|c| c.is_whitespace() || c == '\'' || c == '"')
            {
                arg.clone()
            } else if !arg.contains('\'') {
                format!("'{arg}'")
            } else if !arg.contains('"') {
                format!("\"{arg}\"")
            } else {
                // 同时含单双引号时分段拼接，确保 `split_args_simple` 无损还原。
                let mut out = String::new();
                for ch in arg.chars() {
                    if ch == '\'' {
                        out.push_str("\"'\"");
                    } else {
                        out.push('\'');
                        out.push(ch);
                        out.push('\'');
                    }
                }
                out
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 从外部 `.conf` 读取指定前缀环境的服务器配置与内存凭据。
pub fn load_env_from_conf(
    path: &Path,
    prefix: &str,
    require_0600: bool,
) -> io::Result<(ServerSshConfig, EnvServerCredentials)> {
    let map = read_external_conf(path, require_0600)?;
    let p = normalize_conf_prefix(prefix, "");
    let get = |suffix: &str| -> Option<String> {
        let key = format!("{p}_{suffix}");
        map.get(&key)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let get_raw = |suffix: &str| -> Option<String> {
        let key = format!("{p}_{suffix}");
        map.get(&key).cloned().filter(|v| !v.is_empty())
    };

    let ssh_password = get_raw("SERVER_PASSWORD");
    let sudo_password = get_raw("SERVER_SUDO_PASSWORD");
    let ssh_key_path = get("SSH_KEY_PATH").or_else(|| {
        map.get("SSH_KEY_PATH")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    });

    let auth_mode = match get("SSH_AUTH_MODE")
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("password") => SshAuthMode::Password,
        Some("key") => SshAuthMode::Key,
        _ => {
            if ssh_password.is_some() {
                SshAuthMode::Password
            } else {
                SshAuthMode::Key
            }
        }
    };

    let port = get("SERVER_PORT")
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(default_ssh_port);

    let use_sudo = get("USE_SUDO")
        .map(|v| parse_bool(&v))
        .unwrap_or_else(|| sudo_password.is_some());

    let remote_script_args = get("REMOTE_SCRIPT_ARGS")
        .map(|raw| split_args_simple(&raw))
        .unwrap_or_default();

    let remote_app_dir = get("REMOTE_APP_DIR").unwrap_or_default();
    let remote_script = get("REMOTE_SCRIPT").unwrap_or_else(|| {
        if !remote_app_dir.trim().is_empty() {
            format!("{}/deploy.sh", remote_app_dir.trim_end_matches('/'))
        } else {
            String::new()
        }
    });

    let server = ServerSshConfig {
        host: get("SERVER_HOST").unwrap_or_default(),
        port,
        user: get("SERVER_USER").unwrap_or_default(),
        auth_mode,
        ssh_key_path: ssh_key_path.clone(),
        use_sudo,
        conf_prefix: p.clone(),
        remote_app_dir,
        remote_upload_dir: get("REMOTE_UPLOAD_DIR").unwrap_or_else(default_remote_upload_dir),
        keep_uploaded_artifact: get("KEEP_UPLOADED_ARTIFACT")
            .map(|v| parse_bool(&v))
            .unwrap_or(false),
        remote_script,
        remote_script_args,
        preflight_cmd: get("PREFLIGHT_CMD"),
        health_check_url: get("HEALTH_URL"),
        health_timeout_secs: get("HEALTH_TIMEOUT_SECS")
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&n| n > 0)
            .unwrap_or_else(default_health_timeout),
        remote_ops: RemoteOpsTemplates::default(),
    };

    let creds = EnvServerCredentials {
        ssh_password,
        sudo_password,
        ssh_key_path,
    };
    Ok((server, creds))
}

/// 将环境服务器配置与可选新凭据无损回写到外部 `.conf`，并在创建时即锁定 Unix `0600` 权限。
/// 保留原文件的注释、空行及其他环境前缀字段；当 `keep_existing_passwords_if_none` 为真且传入密码为空时，保留原密码行不动。
pub fn sync_env_to_conf(
    path: &Path,
    prefix: &str,
    server: &ServerSshConfig,
    creds: &EnvServerCredentials,
    keep_existing_passwords_if_none: bool,
) -> io::Result<()> {
    validate_server_ssh_config(server)?;
    let p = normalize_conf_prefix(prefix, &server.conf_prefix);
    let key = |suffix: &str| format!("{p}_{suffix}");

    let mut updates: BTreeMap<String, String> = BTreeMap::new();
    updates.insert(
        key("SERVER_HOST"),
        encode_conf_single_quoted(server.host.trim())?,
    );
    updates.insert(
        key("SERVER_PORT"),
        encode_conf_single_quoted(&server.port.to_string())?,
    );
    updates.insert(
        key("SERVER_USER"),
        encode_conf_single_quoted(server.user.trim())?,
    );
    let mode_str = match server.auth_mode {
        SshAuthMode::Key => "key",
        SshAuthMode::Password => "password",
    };
    updates.insert(key("SSH_AUTH_MODE"), encode_conf_single_quoted(mode_str)?);
    updates.insert(
        key("USE_SUDO"),
        encode_conf_single_quoted(if server.use_sudo { "true" } else { "false" })?,
    );
    updates.insert(
        key("REMOTE_UPLOAD_DIR"),
        encode_conf_single_quoted(server.remote_upload_dir.trim())?,
    );
    if !server.remote_app_dir.trim().is_empty() {
        updates.insert(
            key("REMOTE_APP_DIR"),
            encode_conf_single_quoted(server.remote_app_dir.trim())?,
        );
    }
    if !server.remote_script.trim().is_empty() {
        updates.insert(
            key("REMOTE_SCRIPT"),
            encode_conf_single_quoted(server.remote_script.trim())?,
        );
    }
    if !server.remote_script_args.is_empty() {
        updates.insert(
            key("REMOTE_SCRIPT_ARGS"),
            encode_conf_single_quoted(&join_args_quoted(&server.remote_script_args))?,
        );
    }
    if let Some(kp) = server
        .ssh_key_path
        .as_deref()
        .or(creds.ssh_key_path.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        updates.insert(key("SSH_KEY_PATH"), encode_conf_single_quoted(kp)?);
    }
    if let Some(url) = server
        .health_check_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        updates.insert(key("HEALTH_URL"), encode_conf_single_quoted(url)?);
    }
    updates.insert(
        key("KEEP_UPLOADED_ARTIFACT"),
        encode_conf_single_quoted(if server.keep_uploaded_artifact {
            "true"
        } else {
            "false"
        })?,
    );

    if let Some(pw) = creds.ssh_password.as_deref().filter(|s| !s.is_empty()) {
        updates.insert(key("SERVER_PASSWORD"), encode_conf_single_quoted(pw)?);
    } else if !keep_existing_passwords_if_none {
        updates.insert(key("SERVER_PASSWORD"), "''".into());
    }
    if let Some(spw) = creds.sudo_password.as_deref().filter(|s| !s.is_empty()) {
        updates.insert(key("SERVER_SUDO_PASSWORD"), encode_conf_single_quoted(spw)?);
    } else if !keep_existing_passwords_if_none {
        updates.insert(key("SERVER_SUDO_PASSWORD"), "''".into());
    }

    write_conf_updates(path, &updates)
}

/// 将任意环境变量键值对安全写入外部受控 `0600` `.conf` 文件（无损保留原注释与其他键，不落盘至 JSON）。
pub fn upsert_conf_entries(path: &Path, entries: &BTreeMap<String, String>) -> io::Result<()> {
    let mut updates: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in entries {
        let key = k.trim();
        let valid_key = !key.is_empty()
            && !key.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !valid_key {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("凭据键名非法（仅允许字母、数字与下划线且不能以数字开头）· {key}"),
            ));
        }
        updates.insert(key.to_owned(), encode_conf_single_quoted(v)?);
    }
    if updates.is_empty() {
        return Ok(());
    }
    write_conf_updates(path, &updates)
}

/// 原子回写已编码的 `.conf` 键值对，保持注释/空行/其他键不变并强制锁定 `0600` 权限。
fn write_conf_updates(path: &Path, updates: &BTreeMap<String, String>) -> io::Result<()> {
    let existing = if path.exists() {
        let meta = fs::symlink_metadata(path)?;
        if !meta.file_type().is_file() {
            return Err(io::Error::other(format!(
                "目标 .conf 不是常规文件 · {}",
                path.display()
            )));
        }
        fs::read_to_string(path)?
    } else {
        String::new()
    };

    let mut remaining = updates.clone();
    let mut lines_out: Vec<String> = Vec::new();
    for line in existing.lines() {
        if let Some((k, _)) = parse_conf_line(line)
            && let Some(encoded) = remaining.remove(&k)
        {
            lines_out.push(format!("{k}={encoded}"));
            continue;
        }
        lines_out.push(line.to_owned());
    }
    if !remaining.is_empty() {
        if let Some(last) = lines_out.last()
            && !last.trim().is_empty()
        {
            lines_out.push(String::new());
        }
        for (k, encoded) in remaining {
            lines_out.push(format!("{k}={encoded}"));
        }
    }
    let mut final_text = lines_out.join("\n");
    if !final_text.ends_with('\n') {
        final_text.push('\n');
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("deploy.conf");
    let mut temp = tempfile::Builder::new()
        .prefix(&format!(".{file_name}.tmp-"))
        .tempfile_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(final_text.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    fix_conf_0600(path)?;
    Ok(())
}

/// 面向界面的非敏感服务器部署目标预览（严禁包含任何明文密码字段）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvServerPreview {
    /// 合并后的非敏感服务器 SSH / CD 配置。
    pub server: ServerSshConfig,
    /// 若 `env.server` 为空、本预览由外部 `.conf` 自动水合而来则为 `true`。
    pub from_conf_fallback: bool,
    /// 关联的外部 `.conf` 文件路径。
    pub conf_path: Option<String>,
    /// 外部 `.conf` 文件是否存在。
    pub conf_exists: bool,
    /// 外部 `.conf` 文件权限是否为严格 `0600`。
    pub conf_is_0600: bool,
    /// 外部 `.conf` 中是否已配置 SSH 密码（仅布尔提示，不返回明文）。
    pub has_ssh_password: bool,
    /// 外部 `.conf` 中是否已配置 sudo 密码（仅布尔提示，不返回明文）。
    pub has_sudo_password: bool,
}

/// 解析指定部署环境的非敏感服务器部署目标预览（自动兼容仅配置 `config_path` 的场景）。
pub fn resolve_env_server_preview(env: &super::DeployEnv) -> Option<EnvServerPreview> {
    let conf_path = env
        .config_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut conf_exists = false;
    let mut conf_is_0600 = false;
    let mut has_ssh_password = false;
    let mut has_sudo_password = false;
    let mut from_conf: Option<ServerSshConfig> = None;

    if let Some(ref cp) = conf_path {
        let p = Path::new(cp);
        if p.is_file() {
            conf_exists = true;
            conf_is_0600 = check_conf_0600(p).is_ok();
            let prefix = env
                .server
                .as_ref()
                .map(|s| normalize_conf_prefix(&s.conf_prefix, &env.id))
                .unwrap_or_else(|| normalize_conf_prefix("", &env.id));
            if let Ok((loaded_srv, creds)) = load_env_from_conf(p, &prefix, false) {
                has_ssh_password = creds
                    .ssh_password
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());
                has_sudo_password = creds
                    .sudo_password
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());
                from_conf = Some(loaded_srv);
            }
        }
    }

    if let Some(ref explicit) = env.server
        && !explicit.host.trim().is_empty()
    {
        let mut merged = explicit.clone();
        if let Some(ref cf) = from_conf {
            if merged.remote_app_dir.trim().is_empty() && !cf.remote_app_dir.trim().is_empty() {
                merged.remote_app_dir = cf.remote_app_dir.clone();
            }
            if merged.remote_script.trim().is_empty() && !cf.remote_script.trim().is_empty() {
                merged.remote_script = cf.remote_script.clone();
            }
        }
        return Some(EnvServerPreview {
            server: merged,
            from_conf_fallback: false,
            conf_path,
            conf_exists,
            conf_is_0600,
            has_ssh_password,
            has_sudo_password,
        });
    }

    if let Some(cf) = from_conf
        && !cf.host.trim().is_empty()
    {
        return Some(EnvServerPreview {
            server: cf,
            from_conf_fallback: true,
            conf_path,
            conf_exists,
            conf_is_0600,
            has_ssh_password,
            has_sudo_password,
        });
    }

    None
}

/// 从外部 `.conf` 只读提取可选的构建工具路径（如 `MAVEN_BIN`、`NODE_BIN`、`JAVA_HOME/bin`）。
pub fn read_conf_tool_bins(path: &Path) -> Vec<std::path::PathBuf> {
    let Ok(map) = read_external_conf(path, false) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for key in ["MAVEN_BIN", "NODE_BIN", "PNPM_BIN", "NPM_BIN", "JAVA_BIN"] {
        if let Some(val) = map.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let p = std::path::PathBuf::from(val);
            if p.exists() {
                out.push(p);
            }
        }
    }
    for home_key in ["JAVA_HOME", "MAVEN_HOME", "M2_HOME"] {
        if let Some(val) = map
            .get(home_key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            let bin_dir = std::path::PathBuf::from(val).join("bin");
            if bin_dir.is_dir() {
                out.push(bin_dir);
            }
        }
    }
    out
}

#[cfg(test)]
mod batch1_tests {
    use super::*;

    #[test]
    fn join_args_quoted_roundtrips_with_split_args_simple() {
        let cases = vec![
            vec!["deploy".into(), "prod".into()],
            vec!["--msg".into(), "hello world".into(), "a'b".into()],
            vec!["both 'single' and \"double\"".into(), "".into()],
        ];
        for args in cases {
            let encoded = join_args_quoted(&args);
            let decoded = split_args_simple(&encoded);
            let expected: Vec<String> = args.into_iter().filter(|s| !s.is_empty()).collect();
            assert_eq!(decoded, expected, "encoded={encoded}");
        }
    }

    #[test]
    fn validate_server_ssh_config_rejects_newlines_in_remote_cmds() {
        let mut cfg = ServerSshConfig {
            host: "example.invalid".into(),
            user: "deploy".into(),
            remote_upload_dir: "/tmp".into(),
            preflight_cmd: Some("echo ok\nrm -rf /".into()),
            ..ServerSshConfig::default()
        };
        assert!(validate_server_ssh_config(&cfg).is_err());
        cfg.preflight_cmd = None;
        cfg.remote_ops.status_cmd = Some("status\r\nevil".into());
        assert!(validate_server_ssh_config(&cfg).is_err());
        cfg.remote_ops.status_cmd = Some("systemctl status app".into());
        assert!(validate_server_ssh_config(&cfg).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn check_conf_0600_rejects_symlink() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let real = dir.path().join("real.conf");
        fs::write(&real, "KEY=val\n")?;
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600))?;
        assert!(check_conf_0600(&real).is_ok());
        let link = dir.path().join("link.conf");
        std::os::unix::fs::symlink(&real, &link)?;
        assert!(check_conf_0600(&link).is_err());
        Ok(())
    }
}
