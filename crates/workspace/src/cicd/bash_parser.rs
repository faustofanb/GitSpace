//! 外部独立 Bash CI/CD 脚本的发现、100% 静态只读解析、配置路径建议与受控流式执行。
//! 解析过程绝不 `source` 或执行任何脚本，也绝不读取 `.conf` 中的凭据值；
//! `repos.lock` 类 URL 中的内嵌认证信息在返回前统一脱敏。

use super::{
    conf::SecretScrubber,
    logs::{RunLogWriter, prune_old_entries},
    now_stamp,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// 静态解析允许读取的单个脚本最大字节数（512 KiB）。
const MAX_SCRIPT_BYTES: u64 = 512 * 1024;
/// 自动发现外部 Bash 脚本的最大数量上限。
const MAX_DISCOVERED_SCRIPTS: usize = 40;

/// 外部 Bash 部署脚本的通用角色分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BashScriptRole {
    /// 同时覆盖构建与远端发布的全链路 CI/CD 脚本。
    FullCicd,
    /// 本地多目标打包/发布入口脚本。
    LocalDeploy,
    /// 面向单一已构建制品文件（如 JAR/ZIP）的上传发布脚本。
    ArtifactDeploy,
    /// 运行在目标服务器上的部署/重启/回滚脚本。
    ServerDeploy,
    /// 按锁定清单批量克隆/初始化仓库的辅助脚本。
    RepoInit,
    /// 其他辅助脚本。
    Helper,
}

impl BashScriptRole {
    /// 中文显示标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::FullCicd => "全链路 CI/CD",
            Self::LocalDeploy => "本地发布",
            Self::ArtifactDeploy => "单包发布",
            Self::ServerDeploy => "服务器 CD",
            Self::RepoInit => "仓库初始化",
            Self::Helper => "辅助脚本",
        }
    }
}

/// 从 Bash 脚本中静态提取的命令行参数标志。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BashScriptFlag {
    /// 参数标志名（如 `--dry-run`、`--env`）。
    pub flag: String,
    /// 是否接受后置参数值。
    pub takes_value: bool,
    /// 可选简短说明（来源于行内注释或 usage 文本）。
    #[serde(default)]
    pub description: Option<String>,
}

/// 从仓库锁定清单文件（如 `repos.lock.conf`）中静态提取的仓库条目（凭据已脱敏）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoLockEntry {
    /// 仓库标识键。
    pub key: String,
    /// 锁定分支名（可选）。
    #[serde(default)]
    pub branch: Option<String>,
    /// 目标相对目录（可选）。
    #[serde(default)]
    pub rel_dir: Option<String>,
    /// 脱敏后的远端地址提示（若含 `user:pass@` 已替换为 `***@`）。
    #[serde(default)]
    pub remote_hint: Option<String>,
}

/// 静态只读解析后的外部 Bash 部署脚本元数据。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedBashScript {
    /// 脚本绝对路径。
    pub path: PathBuf,
    /// 相对于工作区根目录的路径（若在工作区外则回退显示文件名或绝对路径）。
    pub rel_path: String,
    /// 脚本文件名。
    pub name: String,
    /// 是否具有可执行权限位（Unix）。
    pub executable: bool,
    /// 静态识别的角色分类。
    pub role: BashScriptRole,
    /// 头部摘要注释（可选）。
    #[serde(default)]
    pub description: Option<String>,
    /// 静态识别的环境标识列表。
    #[serde(default)]
    pub environments: Vec<String>,
    /// 静态识别的构建/部署目标列表。
    #[serde(default)]
    pub targets: Vec<String>,
    /// 静态识别的 CLI 参数标志。
    #[serde(default)]
    pub flags: Vec<BashScriptFlag>,
    /// 静态识别的服务器/脚本子命令。
    #[serde(default)]
    pub subcommands: Vec<String>,
    /// 引用的外部 `.conf` 配置文件路径（排除 `*.lock.conf`，绝不读取内容）。
    #[serde(default)]
    pub referenced_conf_files: Vec<String>,
    /// 引用的仓库锁定清单文件路径。
    #[serde(default)]
    pub referenced_lock_files: Vec<String>,
    /// 从已存在锁定清单静态解析出的仓库条目（凭据已脱敏）。
    #[serde(default)]
    pub lock_entries: Vec<RepoLockEntry>,
    /// 静态识别的日志目录路径。
    #[serde(default)]
    pub log_dirs: Vec<String>,
    /// 静态识别的产物目录路径。
    #[serde(default)]
    pub artifact_dirs: Vec<String>,
    /// 静态识别的独立部署仓库目录路径。
    #[serde(default)]
    pub deploy_repos_dirs: Vec<String>,
}

/// 基于外部 Bash 脚本解析结果生成的 GitSpace 配置路径建议。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BashScriptConfigSuggestion {
    /// 建议绑定的外部 `.conf` 配置文件路径。
    #[serde(default)]
    pub conf_path: Option<String>,
    /// 建议绑定的日志根目录。
    #[serde(default)]
    pub log_dir: Option<String>,
    /// 建议绑定的构建产物根目录。
    #[serde(default)]
    pub artifact_dir: Option<String>,
    /// 建议绑定的独立部署仓库根目录。
    #[serde(default)]
    pub deploy_repos_root: Option<String>,
    /// 识别出的环境标识列表。
    #[serde(default)]
    pub environments: Vec<String>,
    /// 识别出的目标列表。
    #[serde(default)]
    pub targets: Vec<String>,
}

/// 外部 Bash 脚本受控执行的最终结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BashScriptRunResult {
    /// 被执行的脚本路径。
    pub script_path: PathBuf,
    /// 实际传入的结构化参数列表。
    pub args: Vec<String>,
    /// 精确退出码。
    pub exit_code: i32,
    /// 是否退出码为 `0` 且未被取消。
    pub passed: bool,
    /// 是否被用户中止。
    pub cancelled: bool,
    /// 运行耗时（毫秒）。
    pub elapsed_ms: u64,
    /// 落盘运行日志文件路径。
    #[serde(default)]
    pub run_log_path: Option<String>,
    /// 截断且脱敏后的日志尾部（最多 1000 行）。
    #[serde(default)]
    pub log_tail: Vec<String>,
}

/// 对 URL 中的内嵌认证凭据（`scheme://user:pass@host`）执行脱敏。
fn redact_url_credentials(url: &str) -> String {
    let Some(scheme_pos) = url.find("://") else {
        return url.to_owned();
    };
    let after_scheme = &url[scheme_pos + 3..];
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    let Some(at_pos) = authority.rfind('@') else {
        return url.to_owned();
    };
    let prefix = &url[..scheme_pos + 3];
    let host_and_rest = &after_scheme[at_pos + 1..];
    format!("{prefix}***@{host_and_rest}")
}

/// 判断是否为 URL 提示文本。
fn looks_like_url(s: &str) -> bool {
    s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("ssh://")
        || s.starts_with("git@")
}

/// 静态解析仓库锁定清单文件（兼容 `KEY|URL|BRANCH|DIR`、`KEY URL BRANCH DIR`、`KEY=URL@BRANCH`）。
pub fn parse_repos_lock_file(path: &Path) -> io::Result<Vec<RepoLockEntry>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::other(format!(
            "仓库锁定清单须为常规文件 · {}",
            path.display()
        )));
    }
    if meta.len() > MAX_SCRIPT_BYTES {
        return Err(io::Error::other(format!(
            "仓库锁定清单超出大小上限 · {}",
            path.display()
        )));
    }
    let text = fs::read_to_string(path)?;
    let mut entries = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // 格式 1：KEY|URL|BRANCH|DIR
        if line.contains('|') {
            let parts: Vec<&str> = line.split('|').map(str::trim).collect();
            if parts.len() >= 2 && !parts[0].is_empty() {
                let remote = (!parts[1].is_empty()).then(|| redact_url_credentials(parts[1]));
                let branch = parts
                    .get(2)
                    .copied()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let rel_dir = parts
                    .get(3)
                    .copied()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                entries.push(RepoLockEntry {
                    key: parts[0].to_owned(),
                    branch,
                    rel_dir,
                    remote_hint: remote,
                });
                continue;
            }
        }
        // 格式 2：KEY=URL@BRANCH 或 KEY='BRANCH'
        if let Some((k_raw, v_raw)) = line.split_once('=') {
            let key = k_raw.trim();
            let val = v_raw.trim().trim_matches('\'').trim_matches('"');
            if !key.is_empty() && !val.is_empty() && !key.contains(' ') {
                if looks_like_url(val) {
                    let (url_part, branch_part) = if let Some((u, b)) = val.rsplit_once('@')
                        && !u.ends_with(':')
                        && !b.contains('/')
                    {
                        (u, Some(b.to_owned()))
                    } else {
                        (val, None)
                    };
                    entries.push(RepoLockEntry {
                        key: key.to_owned(),
                        branch: branch_part,
                        rel_dir: None,
                        remote_hint: Some(redact_url_credentials(url_part)),
                    });
                } else {
                    entries.push(RepoLockEntry {
                        key: key.to_owned(),
                        branch: Some(val.to_owned()),
                        rel_dir: None,
                        remote_hint: None,
                    });
                }
                continue;
            }
        }
        // 格式 3：KEY URL BRANCH [DIR]
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 && looks_like_url(parts[1]) {
            entries.push(RepoLockEntry {
                key: parts[0].to_owned(),
                branch: parts.get(2).copied().map(str::to_owned),
                rel_dir: parts.get(3).copied().map(str::to_owned),
                remote_hint: Some(redact_url_credentials(parts[1])),
            });
        }
    }
    Ok(entries)
}

/// 静态展开路径文本中的 `$SCRIPT_DIR` / `${SCRIPT_DIR}` / `$ROOT_DIR` / `${ROOT_DIR}`。
fn expand_script_vars(raw: &str, script_dir: &Path, ws_root: &Path) -> String {
    let sdir = script_dir.display().to_string();
    let wdir = ws_root.display().to_string();
    let sdir = sdir.trim_end_matches('/');
    let wdir = wdir.trim_end_matches('/');
    raw.trim()
        .trim_matches('"')
        .trim_matches('\'')
        .replace("${SCRIPT_DIR}", sdir)
        .replace("$SCRIPT_DIR", sdir)
        .replace("${BASE_DIR}", sdir)
        .replace("$BASE_DIR", sdir)
        .replace("${ROOT_DIR}", wdir)
        .replace("$ROOT_DIR", wdir)
}

/// 清洗单段 shell 变量赋值的默认值表达式（支持 `${VAR:-default}`）。
fn extract_assigned_value(rhs: &str) -> Option<String> {
    let trimmed = rhs.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 截断行尾未引号注释
    let cleaned = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or_default().to_owned()
    } else if let Some(rest) = trimmed.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or_default().to_owned()
    } else {
        trimmed
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    if let Some(pos) = cleaned.find(":-") {
        let rest = &cleaned[pos + 2..];
        let end = rest.find('}').unwrap_or(rest.len());
        let def = rest[..end].trim().trim_matches('"').trim_matches('\'');
        return (!def.is_empty()).then(|| def.to_owned());
    }
    (!cleaned.is_empty()).then_some(cleaned)
}

/// 判断字符是否可作为 CLI flag 组成部分。
fn is_flag_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
}

/// 判断字符串是否为合法环境变量前缀（仅大写字母/数字/下划线）。
fn is_env_var_prefix(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// 静态提取头部摘要注释（跳过 shebang、`set -` 与分隔线）。
fn extract_header_description(text: &str) -> Option<String> {
    let mut parts = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if idx == 0 && line.starts_with("#!") {
            continue;
        }
        if line.is_empty() {
            if !parts.is_empty() {
                break;
            }
            continue;
        }
        if let Some(comment) = line.strip_prefix('#') {
            let body = comment.trim().trim_matches('=').trim_matches('-').trim();
            if !body.is_empty() {
                parts.push(body.to_owned());
                if parts.len() >= 2 {
                    break;
                }
            }
            continue;
        }
        if line.starts_with("set ") && parts.is_empty() {
            continue;
        }
        break;
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// 从一行中提取 `--flag` 标志及其是否接受值。
fn extract_flags_from_line(line: &str, next_line: &str) -> Vec<BashScriptFlag> {
    let mut out = Vec::new();
    let trimmed = line.trim();
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'-' && bytes[i + 1] == b'-' {
            let prev_ok = i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'_'
                    || bytes[i - 1] == b'-');
            if !prev_ok {
                i += 1;
                continue;
            }
            let start = i;
            let mut end = i + 2;
            while end < bytes.len() && is_flag_char(bytes[end] as char) {
                end += 1;
            }
            if end > start + 2 {
                let flag = &trimmed[start..end];
                if flag.len() >= 4 && !flag.ends_with('-') {
                    let tail = &trimmed[end..];
                    let takes_value = tail.starts_with('=')
                        || tail.starts_with(" <")
                        || tail.starts_with(" [")
                        || tail.starts_with(" VALUE")
                        || tail.starts_with(" DIR")
                        || tail.starts_with(" FILE")
                        || tail.starts_with(" PATH")
                        || trimmed.contains("shift 2")
                        || next_line.trim().starts_with("shift 2");
                    let description = if trimmed.starts_with('#') {
                        let desc = tail.trim_start_matches(['=', ' ', '\t']).trim();
                        (!desc.is_empty() && desc.len() <= 80).then(|| desc.to_owned())
                    } else {
                        None
                    };
                    out.push(BashScriptFlag {
                        flag: flag.to_owned(),
                        takes_value,
                        description,
                    });
                }
            }
            i = end;
            continue;
        }
        i += 1;
    }
    out
}

/// 静态提取 Bash 数组元素（如 `TARGETS=(api web admin)` 或多行数组）。
fn extract_bash_arrays(text: &str, var_names: &[&str]) -> Vec<String> {
    let mut items = BTreeSet::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        let matched = var_names.iter().find_map(|name| {
            let prefix = format!("{name}=(");
            trimmed.strip_prefix(&prefix)
        });
        if let Some(after) = matched {
            let mut buf = String::from(after);
            let mut close_pos = buf.find(')');
            while close_pos.is_none() && i + 1 < lines.len() {
                i += 1;
                buf.push(' ');
                buf.push_str(lines[i].trim());
                close_pos = buf.find(')');
            }
            let inner = match close_pos {
                Some(p) => &buf[..p],
                None => &buf,
            };
            for tok in inner.split_whitespace() {
                let clean = tok.trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';'));
                if !clean.is_empty()
                    && !clean.starts_with('#')
                    && !clean.starts_with('$')
                    && clean
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                {
                    items.insert(clean.to_owned());
                }
            }
        }
        i += 1;
    }
    items.into_iter().collect()
}

/// 静态识别常见的脚本路径/文件引用。
fn extract_referenced_file(
    line: &str,
    ext: &str,
    script_dir: &Path,
    ws_root: &Path,
) -> Vec<String> {
    let mut found = Vec::new();
    for raw_tok in line.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '=' | ';' | '(' | ')' | '{' | '}' | ',')
    }) {
        let tok = raw_tok.trim();
        if tok.is_empty() || tok.starts_with('#') || !tok.ends_with(ext) {
            continue;
        }
        if tok.contains('*') || tok.contains('?') {
            continue;
        }
        // 处理带 `$SCRIPT_DIR/` 的路径或字面路径
        let expanded = expand_script_vars(tok, script_dir, ws_root);
        if expanded.contains('$') {
            continue;
        }
        let resolved = if Path::new(&expanded).is_absolute() {
            PathBuf::from(expanded)
        } else {
            script_dir.join(expanded)
        };
        found.push(resolved.display().to_string());
    }
    found
}

/// 静态只读解析单个外部 Bash 部署脚本。
pub fn parse_bash_deploy_script(
    workspace_root: &Path,
    script_path: &Path,
) -> io::Result<ParsedBashScript> {
    let meta = fs::symlink_metadata(script_path)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::other(format!(
            "脚本须为常规文件（拒绝目录或符号链接）· {}",
            script_path.display()
        )));
    }
    if meta.len() > MAX_SCRIPT_BYTES {
        return Err(io::Error::other(format!(
            "脚本体积超出静态解析上限（{} B）· {}",
            MAX_SCRIPT_BYTES,
            script_path.display()
        )));
    }
    let mut raw_bytes = Vec::new();
    File::open(script_path)?
        .take(MAX_SCRIPT_BYTES + 1)
        .read_to_end(&mut raw_bytes)?;
    let text = String::from_utf8_lossy(&raw_bytes).into_owned();
    let lower = text.to_ascii_lowercase();

    let script_dir = script_path.parent().unwrap_or(workspace_root);
    let canon_ws = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let canon_script = script_path
        .canonicalize()
        .unwrap_or_else(|_| script_path.to_path_buf());
    let rel_path = canon_script
        .strip_prefix(&canon_ws)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| script_path.display().to_string());
    let name = script_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("script.sh")
        .to_owned();

    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    };
    #[cfg(not(unix))]
    let executable = false;

    let description = extract_header_description(&text);

    let mut flag_map: std::collections::BTreeMap<String, BashScriptFlag> =
        std::collections::BTreeMap::new();
    let mut envs = BTreeSet::new();
    let mut subcmds = BTreeSet::new();
    let mut conf_files = BTreeSet::new();
    let mut lock_files = BTreeSet::new();
    let mut log_dirs = BTreeSet::new();
    let mut artifact_dirs = BTreeSet::new();
    let mut deploy_repos_dirs = BTreeSet::new();

    let known_envs = ["dev", "test", "staging", "uat", "pre", "prod", "production"];
    let known_subcmds = [
        "deploy",
        "rollback",
        "list-backups",
        "status",
        "service",
        "restart",
        "logs",
        "health",
    ];

    let lines: Vec<&str> = text.lines().collect();
    for (idx, &line) in lines.iter().enumerate() {
        let next_line = lines.get(idx + 1).copied().unwrap_or_default();
        let trimmed = line.trim();

        for fl in extract_flags_from_line(trimmed, next_line) {
            flag_map
                .entry(fl.flag.clone())
                .and_modify(|existing| {
                    existing.takes_value |= fl.takes_value;
                    if existing.description.is_none() {
                        existing.description = fl.description.clone();
                    }
                })
                .or_insert(fl);
        }

        // 从 `<ENV>_SERVER_HOST` 等变量引用识别环境名
        if let Some(pos) = trimmed.find("_SERVER_HOST") {
            let before = &trimmed[..pos];
            let prefix: String = before
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            if is_env_var_prefix(&prefix) {
                envs.insert(prefix.to_ascii_lowercase());
            }
        }

        // 从 `case` 模式分支识别常见环境与服务器子命令（兼容单行 `case ... in a|b)` 与多行写法）
        if let Some((pat_raw, _)) = trimmed.split_once(')') {
            let pat = if pat_raw.starts_with("case ")
                && let Some((_, after_in)) = pat_raw.split_once(" in ")
            {
                after_in.trim()
            } else {
                pat_raw
            };
            if !pat.contains('$') && !pat.contains('(') && pat.len() <= 48 {
                for tok in pat.split('|').map(|s| s.trim().trim_matches(['"', '\''])) {
                    if known_envs.contains(&tok) {
                        envs.insert(tok.to_owned());
                    }
                    if known_subcmds.contains(&tok) {
                        subcmds.insert(tok.to_owned());
                    }
                }
            }
        }

        // 静态提取 `.conf` 与锁定清单引用
        if !trimmed.starts_with('#') {
            for f in extract_referenced_file(trimmed, ".conf", script_dir, workspace_root) {
                if f.to_ascii_lowercase().contains("lock.conf") {
                    lock_files.insert(f);
                } else {
                    conf_files.insert(f);
                }
            }
            for f in extract_referenced_file(trimmed, ".lock", script_dir, workspace_root) {
                lock_files.insert(f);
            }

            // 静态提取默认目录变量赋值（仅展开 $SCRIPT_DIR 等已知安全变量）
            if let Some((lhs, rhs)) = trimmed.split_once('=') {
                let var = lhs
                    .trim()
                    .strip_prefix("readonly ")
                    .or_else(|| lhs.trim().strip_prefix("export "))
                    .or_else(|| lhs.trim().strip_prefix("local "))
                    .unwrap_or(lhs.trim())
                    .trim();
                if let Some(val_raw) = extract_assigned_value(rhs) {
                    let expanded = expand_script_vars(&val_raw, script_dir, workspace_root);
                    if !expanded.contains('$') && !expanded.is_empty() {
                        if matches!(
                            var,
                            "LOG_DIR" | "BUILD_LOG_DIR" | "LOGS_DIR" | "DEPLOY_LOG_DIR"
                        ) {
                            log_dirs.insert(expanded);
                        } else if matches!(
                            var,
                            "ARTIFACT_DIR" | "DIST_DIR" | "OUT_DIR" | "ARTIFACTS_DIR"
                        ) {
                            artifact_dirs.insert(expanded);
                        } else if matches!(var, "REPOS_DIR" | "DEPLOY_REPOS_DIR" | "WORK_REPOS_DIR")
                        {
                            deploy_repos_dirs.insert(expanded);
                        }
                    }
                }
            }
        }
    }

    let targets = extract_bash_arrays(
        &text,
        &[
            "TARGETS",
            "ALL_TARGETS",
            "MODULES",
            "ALL_MODULES",
            "SERVICES",
        ],
    );

    // 解析已存在的锁定清单文件（脱敏 URL 凭据）
    let mut lock_entries = Vec::new();
    for lf in &lock_files {
        let lp = Path::new(lf);
        if lp.is_file()
            && let Ok(parsed) = parse_repos_lock_file(lp)
        {
            lock_entries.extend(parsed);
        }
    }

    // 根据通用能力特征判定脚本角色
    let has_server_markers = text.contains("systemctl")
        || text.contains("nginx")
        || text.contains("flock")
        || (subcmds.contains("rollback") && subcmds.contains("list-backups"));
    let has_ssh_or_scp =
        lower.contains("ssh ") || lower.contains("scp ") || lower.contains("rsync ");
    let has_build_markers = flag_map.contains_key("--build-only")
        || flag_map.contains_key("--deploy-only")
        || lower.contains("mvn ")
        || lower.contains("npm run")
        || lower.contains("pnpm run");
    let role = if has_server_markers {
        BashScriptRole::ServerDeploy
    } else if (text.contains("git clone") && !lock_files.is_empty())
        || name.to_ascii_lowercase().contains("init-repo")
    {
        BashScriptRole::RepoInit
    } else if flag_map.contains_key("--build-only")
        || flag_map.contains_key("--deploy-only")
        || (has_build_markers && has_ssh_or_scp)
    {
        BashScriptRole::FullCicd
    } else if has_ssh_or_scp
        && (lower.contains(".jar") || lower.contains(".zip") || lower.contains("artifact"))
    {
        BashScriptRole::ArtifactDeploy
    } else if lower.contains("deploy") || has_ssh_or_scp || !conf_files.is_empty() {
        BashScriptRole::LocalDeploy
    } else {
        BashScriptRole::Helper
    };

    Ok(ParsedBashScript {
        path: canon_script,
        rel_path,
        name,
        executable,
        role,
        description,
        environments: envs.into_iter().collect(),
        targets,
        flags: flag_map.into_values().collect(),
        subcommands: subcmds.into_iter().collect(),
        referenced_conf_files: conf_files.into_iter().collect(),
        referenced_lock_files: lock_files.into_iter().collect(),
        lock_entries,
        log_dirs: log_dirs.into_iter().collect(),
        artifact_dirs: artifact_dirs.into_iter().collect(),
        deploy_repos_dirs: deploy_repos_dirs.into_iter().collect(),
    })
}

/// 判断是否为应跳过的测试脚本文件名。
fn is_ignored_script_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !lower.ends_with(".sh")
        || lower.starts_with("test-")
        || lower.ends_with("_test.sh")
        || lower.ends_with(".test.sh")
}

/// 扫描单个目录直属的 `.sh` 脚本（仅常规文件）。
fn collect_scripts_in_dir(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if matches!(
            name.as_str(),
            ".git" | "node_modules" | "target" | "dist" | "repos" | ".worktrees"
        ) {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&path)
            && meta.file_type().is_file()
            && !is_ignored_script_name(&name)
        {
            out.push(path);
        }
    }
}

/// 在工作区常规目录与用户自定义路径中发现并静态解析外部 Bash 部署脚本。
pub fn discover_bash_deploy_scripts(
    workspace_root: &Path,
    extra_paths: &[String],
) -> Vec<ParsedBashScript> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for rel in ["deploy", "deploy/shell", "scripts/deploy", "scripts"] {
        let dir = workspace_root.join(rel);
        if dir.is_dir() {
            collect_scripts_in_dir(&dir, &mut candidates);
        }
    }
    for raw in extra_paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = PathBuf::from(trimmed);
        let resolved = if p.is_absolute() {
            p
        } else {
            workspace_root.join(p)
        };
        if resolved.is_dir() {
            collect_scripts_in_dir(&resolved, &mut candidates);
        } else if resolved.is_file() {
            candidates.push(resolved);
        }
    }

    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut parsed: Vec<ParsedBashScript> = Vec::new();
    for path in candidates {
        if parsed.len() >= MAX_DISCOVERED_SCRIPTS {
            break;
        }
        let canon = path.canonicalize().unwrap_or_else(|_| path.clone());
        if !seen.insert(canon.clone()) {
            continue;
        }
        if let Ok(info) = parse_bash_deploy_script(workspace_root, &canon) {
            parsed.push(info);
        }
    }
    parsed.sort_by(|a, b| {
        a.role
            .cmp(&b.role)
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    parsed
}

/// 基于静态解析结果生成可套用到 GitSpace 工作区与环境的路径建议。
pub fn suggest_config_from_bash_script(script: &ParsedBashScript) -> BashScriptConfigSuggestion {
    let conf_path = script
        .referenced_conf_files
        .iter()
        .find(|p| Path::new(p).is_file())
        .or_else(|| script.referenced_conf_files.first())
        .cloned();
    BashScriptConfigSuggestion {
        conf_path,
        log_dir: script.log_dirs.first().cloned(),
        artifact_dir: script.artifact_dirs.first().cloned(),
        deploy_repos_root: script.deploy_repos_dirs.first().cloned(),
        environments: script.environments.clone(),
        targets: script.targets.clone(),
    }
}

/// 判断参数列表中是否仅包含只读/预演/仅构建等非线上变更参数。
fn is_safe_under_manual_protection(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--dry-run" | "-n" | "--build-only" | "--help" | "-h" | "status" | "list-backups"
        )
    })
}

/// 受控流式执行外部独立 Bash 脚本（不经 `bash -c` 拼接，全量输出经 [`SecretScrubber`] 脱敏）。
#[allow(clippy::too_many_arguments)]
pub fn execute_external_bash_script(
    script_path: &Path,
    args: &[String],
    cwd: &Path,
    log_root: &Path,
    keep_logs: usize,
    manual_protected: bool,
    scrubber: &SecretScrubber,
    cancel: &Arc<AtomicBool>,
    on_line: &(dyn Fn(String) + Send + Sync),
) -> io::Result<BashScriptRunResult> {
    let meta = fs::symlink_metadata(script_path)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("外部脚本不存在或不是常规文件 · {}", script_path.display()),
        ));
    }
    for arg in args {
        if arg.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "脚本参数包含非法空字符",
            ));
        }
    }
    if manual_protected && !is_safe_under_manual_protection(args) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "当前处于人工验收保护期，仅允许携带 --dry-run / --build-only / --help / status / list-backups 运行外部脚本",
        ));
    }

    let (stamp, _) = now_stamp();
    let run_id = format!("bash-{}", stamp.trim_start_matches("run-"));
    let _ = prune_old_entries(log_root, keep_logs.max(1), "bash-");
    let writer = RunLogWriter::create(log_root, &run_id).ok().map(Arc::new);
    let run_log_path = writer
        .as_ref()
        .map(|w| w.run_log_path.display().to_string());

    let started = Instant::now();
    let mut cmd = Command::new("/bin/bash");
    cmd.arg(script_path)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::other(format!("无法启动外部 Bash 脚本 · {e}")))?;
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
    let mut drained = 0usize;
    let mut cancelled = false;
    let emit = |raw: &str, tail: &mut Vec<String>| {
        let safe = scrubber.scrub(raw);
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
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            let _ = child.kill();
            let st = child.wait()?;
            break st;
        }
        if let Ok(g) = buf.lock() {
            while drained < g.len() {
                emit(&g[drained], &mut log_tail);
                drained += 1;
            }
        }
        if let Some(st) = child.try_wait()? {
            break st;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    for h in handles {
        let _ = h.join();
    }
    if let Ok(g) = buf.lock() {
        while drained < g.len() {
            emit(&g[drained], &mut log_tail);
            drained += 1;
        }
    }

    let exit_code = status.code().unwrap_or(-1);
    let passed = !cancelled && exit_code == 0;
    Ok(BashScriptRunResult {
        script_path: script_path.to_path_buf(),
        args: args.to_vec(),
        exit_code,
        passed,
        cancelled,
        elapsed_ms: started.elapsed().as_millis() as u64,
        run_log_path,
        log_tail,
    })
}
