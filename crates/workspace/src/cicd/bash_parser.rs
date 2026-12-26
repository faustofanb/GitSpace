//! 外部独立 Bash CI/CD 脚本的发现、100% 静态只读解析、配置路径建议与受控流式执行。
//! 解析过程绝不 `source` 或执行任何脚本，也绝不读取 `.conf` 中的凭据值；
//! `repos.lock` 类 URL 中的内嵌认证信息在返回前统一脱敏。

use super::{
    CicdTargetConfig, CicdWorkspaceConfig,
    conf::{SecretScrubber, load_env_from_conf, normalize_conf_prefix},
    logs::{RunLogWriter, prune_old_entries},
    now_stamp,
    toolchain::CicdToolchainConfig,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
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

/// 在 URL 路径段内拆分 `URL@BRANCH`（避免将 `https://user@host/...` 或 `git@host:...` 中的 `@` 误判为分支分隔符）。
fn split_url_and_branch(val: &str) -> (&str, Option<String>) {
    let path_start = if let Some(scheme_pos) = val.find("://") {
        let after_scheme = scheme_pos + 3;
        val[after_scheme..]
            .find('/')
            .map(|rel| after_scheme + rel + 1)
    } else {
        val.find(':').map(|colon_pos| colon_pos + 1)
    };
    let Some(start) = path_start else {
        return (val, None);
    };
    let suffix = &val[start..];
    if let Some(at_rel) = suffix.rfind('@') {
        let branch = &suffix[at_rel + 1..];
        if !branch.is_empty() && !branch.chars().any(char::is_whitespace) {
            return (&val[..start + at_rel], Some(branch.to_owned()));
        }
    }
    (val, None)
}

/// 剥离 Bash 单行中位于引号与转义之外的 `# ...` 行尾注释。
fn strip_unquoted_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            continue;
        }
        if b == b'#' && !in_single && !in_double {
            let prev_is_space = idx == 0 || bytes[idx - 1].is_ascii_whitespace();
            if prev_is_space {
                return line[..idx].trim_end();
            }
        }
    }
    line
}

/// 检测单行引号外是否开启了 Heredoc（如 `<<EOF`、`<<'EOF'`、`<<-END`），返回 `(是否剥离前导 Tab, 结束标记)`。
fn detect_heredoc_start(line: &str) -> Option<(bool, String)> {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double && b == b'<' && bytes.get(i + 1) == Some(&b'<') {
            // 排除 `<<<` Here-String
            if bytes.get(i + 2) == Some(&b'<') {
                i += 3;
                continue;
            }
            let mut j = i + 2;
            let strip_tabs = bytes.get(j) == Some(&b'-');
            if strip_tabs {
                j += 1;
            }
            let rest = line[j..].trim_start();
            let raw_tok = rest.split_whitespace().next().unwrap_or("");
            let cleaned = raw_tok
                .trim_matches('\'')
                .trim_matches('"')
                .trim_start_matches('\\')
                .trim_end_matches(';');
            if !cleaned.is_empty()
                && cleaned
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
            {
                return Some((strip_tabs, cleaned.to_owned()));
            }
        }
        i += 1;
    }
    None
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
        let mut line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line == ")" || line == "(" {
            continue;
        }
        // 跳过 Bash 数组声明头，如 `REPOSITORY_LOCKS=(`
        if line.ends_with("=(") || line.ends_with("= (") {
            continue;
        }
        // 兼容 Bash 数组中的单/双引号条目，如 `'backend/app|https://...|main'`
        if let Some(unquoted) = line
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .or_else(|| line.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        {
            line = unquoted.trim();
        }
        // 格式 1：KEY|URL|BRANCH|DIR 或 REL_DIR|URL|BRANCH
        if line.contains('|') {
            let parts: Vec<&str> = line.split('|').map(str::trim).collect();
            if parts.len() >= 2 && !parts[0].is_empty() {
                let remote = (!parts[1].is_empty()).then(|| redact_url_credentials(parts[1]));
                let branch = parts
                    .get(2)
                    .copied()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let explicit_dir = parts
                    .get(3)
                    .copied()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let (key, rel_dir) = if explicit_dir.is_none() && parts[0].contains('/') {
                    let leaf = parts[0].rsplit('/').next().unwrap_or(parts[0]).to_owned();
                    (leaf, Some(parts[0].to_owned()))
                } else {
                    (parts[0].to_owned(), explicit_dir)
                };
                entries.push(RepoLockEntry {
                    key,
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
                    let (url_part, branch_part) = split_url_and_branch(val);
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

/// 静态提取 Bash 数组元素并保留脚本声明先后顺序（按首现去重）。
fn extract_bash_array_ordered(text: &str, var_names: &[&str]) -> Vec<String> {
    let mut items = Vec::new();
    let mut seen = BTreeSet::new();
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
                    && seen.insert(clean.to_owned())
                {
                    items.push(clean.to_owned());
                }
            }
        }
        i += 1;
    }
    items
}

/// 静态提取 Bash 数组元素（如 `TARGETS=(api web admin)` 或多行数组）。
fn extract_bash_arrays(text: &str, var_names: &[&str]) -> Vec<String> {
    let mut items = extract_bash_array_ordered(text, var_names);
    items.sort();
    items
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
    let mut heredoc_end: Option<(bool, String)> = None;
    for (idx, &line) in lines.iter().enumerate() {
        if let Some((strip_tabs, ref delim)) = heredoc_end {
            let candidate = if strip_tabs {
                line.trim_start_matches('\t').trim_end()
            } else {
                line.trim_end()
            };
            if candidate == delim.as_str() {
                heredoc_end = None;
            }
            continue;
        }
        let next_line = lines.get(idx + 1).copied().unwrap_or_default();
        let raw_trimmed = line.trim();
        if raw_trimmed.is_empty() || raw_trimmed.starts_with('#') {
            continue;
        }
        let code_line = strip_unquoted_comment(raw_trimmed);
        let trimmed = code_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(hd) = detect_heredoc_start(code_line) {
            heredoc_end = Some(hd);
        }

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
            "TARGET_KEYS",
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

/// 判断是否为应跳过的测试或隐藏脚本文件名。
fn is_ignored_script_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with('.')
        || !lower.ends_with(".sh")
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

/// 从工作区 `deploy/` 中的本地与服务端 Bash 脚本静态提取的通用 CD 调用蓝图。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ExtractedCdBlueprint {
    /// 识别到的非交互确认标志（如 `-y` 或 `--yes`）。
    non_interactive_flag: Option<String>,
    /// 远端脚本是否采用 `<模块> <动作>` 分层 CLI（如 `jar`/`frontend`/`service`）。
    modular_cli: bool,
    /// 单层非模块化远端脚本的默认参数模板（模块化脚本保持 `None`）。
    default_remote_args: Option<Vec<String>>,
    /// 后端 JAR 目标的远端脚本参数模板。
    jar_args_template: Option<Vec<String>>,
    /// 后端 JAR 目标的远端落盘路径模板（可选）。
    jar_dest_template: Option<String>,
    /// 前端 ZIP 目标的远端脚本参数模板。
    frontend_args_template: Option<Vec<String>>,
    /// 前端 ZIP 目标的远端落盘路径模板（可选）。
    frontend_dest_template: Option<String>,
    /// 从数组、`usage` 列表或 `case` 分支提取的前端项目键清单。
    frontend_projects: Vec<String>,
    /// 显式提取的仓库名/路径 → 部署项目键映射。
    repo_to_deploy_key: BTreeMap<String, String>,
    /// 从脚本目标数组保序提取的目标键列表（用于非破坏性回填 `deploy_order`）。
    ordered_target_keys: Vec<String>,
}

impl ExtractedCdBlueprint {
    /// 是否提取到了可安全回填到目标或环境的真实 CD 调用规则。
    fn has_actionable_rules(&self) -> bool {
        self.modular_cli
            || self.default_remote_args.is_some()
            || self.jar_args_template.is_some()
            || self.frontend_args_template.is_some()
            || self.jar_dest_template.is_some()
            || self.frontend_dest_template.is_some()
            || !self.ordered_target_keys.is_empty()
    }
}

/// 判断参数模板是否仍为旧版硬编码错误默认 `["deploy", "{target}", "{remote_artifact}"]`。
fn is_legacy_default_remote_args(args: &[String]) -> bool {
    args.len() == 3
        && args[0] == "deploy"
        && args[1] == "{target}"
        && args[2] == "{remote_artifact}"
}

/// 安全读取不超过解析上限的常规脚本正文。
fn read_script_text_bounded(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_SCRIPT_BYTES {
        return None;
    }
    let mut raw = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_SCRIPT_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    Some(String::from_utf8_lossy(&raw).into_owned())
}

/// 校验候选前端项目键格式并排除通用动作/服务关键词。
fn is_valid_project_key(raw: &str) -> bool {
    let tok = raw.trim().trim_matches(['"', '\'', '`', ',', ';']);
    if tok.len() < 2 || tok.len() > 32 {
        return false;
    }
    if !tok
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
    {
        return false;
    }
    !matches!(
        tok,
        "start"
            | "stop"
            | "restart"
            | "status"
            | "logs"
            | "app"
            | "nginx"
            | "deploy"
            | "rollback"
            | "list-backups"
            | "jar"
            | "frontend"
            | "backend"
            | "service"
            | "web"
            | "test"
            | "prod"
            | "production"
            | "dev"
            | "staging"
            | "uat"
            | "pre"
            | "help"
            | "all"
            | "none"
    )
}

/// 将字符串按常见分隔符拆分为小写分词列表，用于通用项目键匹配。
fn tokenize_identifier(raw: &str) -> Vec<String> {
    raw.split(['/', '-', '_', '.'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// 归一化标识符（去除 `-`/`_`/`/` 并转小写）。
fn normalize_identifier(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// 将脚本中常见的远端应用目录变量替换为 `{remote_app_dir}`。
fn replace_remote_app_dir_vars(raw: &str) -> String {
    let mut s = raw.to_owned();
    for var in [
        "${REMOTE_APP_DIR}",
        "$REMOTE_APP_DIR",
        "${APP_DIR}",
        "$APP_DIR",
        "${DEPLOY_DIR}",
        "$DEPLOY_DIR",
        "${REMOTE_DIR}",
        "$REMOTE_DIR",
    ] {
        s = s.replace(var, "{remote_app_dir}");
    }
    s
}

/// 规范化 `frontend/<占位>/temp/<zip>` 落盘路径模板。
fn extract_frontend_temp_dest_from_line(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let idx = lower.find("frontend/")?;
    let after = &line[idx + "frontend/".len()..];
    let (seg_raw, rest) = after.split_once('/')?;
    let rest_lower = rest.to_ascii_lowercase();
    if !rest_lower.starts_with("temp") {
        return None;
    }
    let after_temp = &rest["temp".len()..];
    if !after_temp.is_empty()
        && !after_temp.starts_with('/')
        && !after_temp.starts_with([' ', '"', '\'', ')'])
    {
        return None;
    }
    let seg_valid = seg_raw.starts_with('$')
        || seg_raw.starts_with('<')
        || seg_raw.starts_with('{')
        || is_valid_project_key(seg_raw);
    if !seg_valid {
        return None;
    }
    let file_name = if let Some(zip_pos) = rest_lower.find(".zip") {
        let before_zip = &rest[..zip_pos + 4];
        before_zip
            .rsplit('/')
            .next()
            .filter(|n| {
                n.ends_with(".zip")
                    && n.len() <= 48
                    && n.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            })
            .unwrap_or("dist.zip")
    } else if let Some(zip_pos) = lower.find(".zip") {
        let slice = &line[..zip_pos + 4];
        slice
            .rsplit(['/', ' ', '"', '\'', '='])
            .next()
            .filter(|n| {
                n.ends_with(".zip")
                    && n.len() <= 48
                    && n.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            })
            .unwrap_or("dist.zip")
    } else {
        "dist.zip"
    };
    Some(format!(
        "{{remote_app_dir}}/frontend/{{target}}/temp/{file_name}"
    ))
}

/// 从本地 `scp` 行静态提取 JAR 远端落盘路径模板。
fn extract_jar_dest_from_scp_line(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.starts_with('#') || !trimmed.to_ascii_lowercase().contains("scp ") {
        return None;
    }
    for tok in trimmed.split_whitespace() {
        let clean = tok.trim_matches(['"', '\'', ';', ')']);
        let Some((_, remote_part)) = clean.split_once(':') else {
            continue;
        };
        let lower_rem = remote_part.to_ascii_lowercase();
        if !lower_rem.contains("temp_jar") && !lower_rem.ends_with(".jar") {
            continue;
        }
        let normalized = replace_remote_app_dir_vars(remote_part);
        if !normalized.starts_with("{remote_app_dir}") && !normalized.starts_with('/') {
            continue;
        }
        let result = if normalized.ends_with('/') {
            format!("{normalized}{{artifact_name}}")
        } else if normalized.contains('$') {
            let parent = normalized
                .rsplit_once('/')
                .map(|(p, _)| p)
                .unwrap_or("{remote_app_dir}");
            if parent.contains('$') {
                continue;
            }
            format!("{parent}/{{artifact_name}}")
        } else {
            normalized
        };
        if !result.contains('$') {
            return Some(result);
        }
    }
    None
}

/// 静态解析 `usage` / 注释行中的 `:` 后 `|` 分隔前端项目列表。
fn extract_project_list_from_line(line: &str, out: &mut BTreeSet<String>) {
    let clean = line.trim().trim_start_matches('#').trim();
    let lower = clean.to_ascii_lowercase();
    let has_label = clean.contains("项目列表")
        || clean.contains("前端项目")
        || lower.contains("projects:")
        || lower.contains("projects：")
        || lower.contains("targets:")
        || lower.contains("targets：");
    if !has_label || !clean.contains('|') {
        return;
    }
    let after_colon = clean
        .split_once(':')
        .or_else(|| clean.split_once('：'))
        .map(|(_, rhs)| rhs)
        .unwrap_or(clean);
    for raw in after_colon.split('|') {
        let tok = raw
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .trim_matches(['"', '\'', '`', ',', ';', ')', '(', ']', '[']);
        if is_valid_project_key(tok) {
            out.insert(tok.to_owned());
        }
    }
}

/// 静态解析脚本中的显式仓库名 → 前端部署键映射（关联数组、管道数组、`case` 分支）。
fn extract_repo_key_mappings(
    text: &str,
    known_projects: &BTreeSet<String>,
    map: &mut BTreeMap<String, String>,
) {
    let lines: Vec<&str> = text.lines().collect();
    let mut in_project_case = false;
    let mut current_patterns: Vec<String> = Vec::new();
    for raw in &lines {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // 1. Bash 关联数组条目：`[demo-web]="pc"` 或 `["demo-web"]=mes_pad`
        if let Some(after_lb) = trimmed.strip_prefix('[')
            && let Some((k_raw, v_raw)) = after_lb.split_once("]=")
        {
            let k = k_raw.trim().trim_matches(['"', '\'']);
            let v = v_raw
                .trim()
                .trim_matches(['"', '\'', ';', ')'])
                .split_whitespace()
                .next()
                .unwrap_or_default();
            if !k.is_empty() && !k.contains('$') && is_valid_project_key(v) {
                map.insert(k.to_owned(), v.to_owned());
            }
            continue;
        }
        // 2. 管道分隔映射：`'pc|frontend/demo-web|...'` 或 `'frontend/demo-web|pc|...'`
        let unquoted = trimmed.trim_matches(['\'', '"', ',']).trim();
        if unquoted.contains('|') && !unquoted.contains("case ") && !unquoted.contains(";;") {
            let parts: Vec<&str> = unquoted.split('|').map(str::trim).collect();
            if parts.len() >= 2
                && !parts[0].contains(' ')
                && !parts[1].contains(' ')
                && !parts[0].contains('$')
                && !parts[1].contains('$')
            {
                let (p0, p1) = (parts[0], parts[1]);
                let p0_is_proj = is_valid_project_key(p0)
                    && (known_projects.contains(p0) || (!p0.contains('/') && p1.contains('/')));
                let p1_is_proj = is_valid_project_key(p1)
                    && (known_projects.contains(p1) || (!p1.contains('/') && p0.contains('/')));
                if p0_is_proj && !p1_is_proj && p1.contains('/') {
                    let leaf = p1.rsplit('/').next().unwrap_or(p1);
                    map.entry(p1.to_owned()).or_insert_with(|| p0.to_owned());
                    map.entry(leaf.to_owned()).or_insert_with(|| p0.to_owned());
                } else if p1_is_proj && !p0_is_proj && p0.contains('/') {
                    let leaf = p0.rsplit('/').next().unwrap_or(p0);
                    map.entry(p0.to_owned()).or_insert_with(|| p1.to_owned());
                    map.entry(leaf.to_owned()).or_insert_with(|| p1.to_owned());
                }
            }
        }
        // 3. `case` 映射块：`demo-mes-pad)` 后跟 `PROJECT=mes_pad` 或 `frontend deploy mes_pad`
        if trimmed.starts_with("case ") {
            in_project_case = true;
            current_patterns.clear();
            continue;
        }
        if trimmed == "esac" {
            in_project_case = false;
            current_patterns.clear();
            continue;
        }
        if in_project_case {
            if let Some((pat_raw, rest)) = trimmed.split_once(')') {
                if !pat_raw.contains('$') && !pat_raw.contains('(') && pat_raw.len() <= 64 {
                    current_patterns = pat_raw
                        .split('|')
                        .map(|s| s.trim().trim_matches(['"', '\'']).to_owned())
                        .filter(|s| !s.is_empty() && *s != "*")
                        .collect();
                }
                if !rest.trim().is_empty() {
                    record_case_mapping_target(rest.trim(), &current_patterns, map);
                }
            } else {
                record_case_mapping_target(trimmed, &current_patterns, map);
            }
            if trimmed.ends_with(";;") {
                current_patterns.clear();
            }
        }
    }
}

/// 从 `case` 分支体中提取目标项目键赋值或 `frontend deploy <key>` 调用。
fn record_case_mapping_target(stmt: &str, patterns: &[String], map: &mut BTreeMap<String, String>) {
    if patterns.is_empty() {
        return;
    }
    let body = stmt.trim_end_matches(";;").trim();
    let assigned = [
        "PROJECT=",
        "FRONTEND_PROJECT=",
        "TARGET_KEY=",
        "DEPLOY_KEY=",
    ]
    .iter()
    .find_map(|prefix| body.strip_prefix(prefix))
    .map(|rhs| {
        rhs.trim()
            .trim_matches(['"', '\''])
            .split_whitespace()
            .next()
            .unwrap_or_default()
    });
    let invoked = body
        .find("frontend deploy ")
        .or_else(|| body.find("web deploy "))
        .and_then(|pos| {
            body[pos..]
                .split_whitespace()
                .nth(2)
                .map(|t| t.trim_matches(['"', '\'']))
        });
    if let Some(val) = assigned.or(invoked)
        && !val.contains('$')
        && is_valid_project_key(val)
    {
        for pat in patterns {
            let leaf = pat.rsplit('/').next().unwrap_or(pat);
            map.entry(pat.clone()).or_insert_with(|| val.to_owned());
            map.entry(leaf.to_owned()).or_insert_with(|| val.to_owned());
        }
    }
}

/// 从一组已发现的外部 Bash 部署脚本中通用静态提取 CD 部署蓝图。
fn extract_cd_blueprint_from_scripts(scripts: &[ParsedBashScript]) -> ExtractedCdBlueprint {
    let mut bp = ExtractedCdBlueprint::default();
    let mut projects: BTreeSet<String> = BTreeSet::new();
    let mut non_interactive: Option<String> = None;
    let mut jar_mod: Option<&'static str> = None;
    let mut jar_supports_path = false;
    let mut jar_called_without_path = false;
    let mut frontend_mod: Option<&'static str> = None;
    let mut frontend_supports_path = false;
    let mut has_top_level_deploy_branch = false;
    let mut single_level_deploy_usage = false;
    let mut raw_texts: Vec<(BashScriptRole, String)> = Vec::new();

    for sc in scripts {
        let Some(text) = read_script_text_bounded(&sc.path) else {
            continue;
        };
        if bp.ordered_target_keys.is_empty() {
            let ordered = extract_bash_array_ordered(
                &text,
                &[
                    "TARGET_KEYS",
                    "TARGETS",
                    "ALL_TARGETS",
                    "MODULES",
                    "SERVICES",
                ],
            );
            if ordered.len() >= 2 {
                bp.ordered_target_keys = ordered;
            }
        }
        // 提取项目数组变量
        for arr_item in extract_bash_arrays(
            &text,
            &[
                "FRONTEND_PROJECTS",
                "WEB_PROJECTS",
                "PROJECTS",
                "VALID_PROJECTS",
                "FRONTEND_TARGETS",
                "FE_TARGETS",
            ],
        ) {
            if is_valid_project_key(&arr_item) {
                projects.insert(arr_item);
            }
        }
        let mut in_frontend_ctx = false;
        for raw in text.lines() {
            let trimmed = raw.trim();
            let lower = trimmed.to_ascii_lowercase();
            // 1. 识别非交互标志 `-y` / `--yes`
            if non_interactive.is_none()
                && (lower.contains("[-y]")
                    || trimmed.starts_with("-y)")
                    || trimmed.starts_with("-y|")
                    || lower.contains("deploy.sh -y")
                    || lower.contains("deploy.sh\" -y")
                    || lower.contains("getopts") && trimmed.contains('y'))
            {
                non_interactive = Some("-y".into());
            } else if non_interactive.is_none()
                && (lower.contains("[--yes]") || trimmed.starts_with("--yes)"))
            {
                non_interactive = Some("--yes".into());
            }
            // 2. 识别 JAR / Frontend 模块及调用签名
            if lower.contains("jar deploy") || lower.contains("backend deploy") {
                if jar_mod.is_none() {
                    jar_mod = Some(if lower.contains("jar deploy") {
                        "jar"
                    } else {
                        "backend"
                    });
                }
                if lower.contains("jar deploy [")
                    || lower.contains("jar deploy <")
                    || lower.contains("jar deploy \"$")
                    || lower.contains("jar deploy $")
                    || lower.contains("backend deploy [")
                    || lower.contains("backend deploy <")
                    || lower.contains("backend deploy \"$")
                {
                    jar_supports_path = true;
                } else if !trimmed.starts_with('#')
                    && (lower.contains("ssh ") || lower.contains("deploy.sh"))
                {
                    jar_called_without_path = true;
                }
            }
            if lower.contains("frontend deploy") || lower.contains("web deploy") {
                if frontend_mod.is_none() {
                    frontend_mod = Some(if lower.contains("frontend deploy") {
                        "frontend"
                    } else {
                        "web"
                    });
                }
                if lower.contains("frontend deploy <")
                    && (lower.matches('[').count() > 0 || lower.matches('<').count() >= 2)
                {
                    frontend_supports_path = true;
                }
            }
            // 3. 识别 `case` 顶层分支（仅针对服务器 CD 脚本避免误判）
            if sc.role == BashScriptRole::ServerDeploy
                && !trimmed.starts_with('#')
                && let Some((pat_raw, _)) = trimmed.split_once(')')
                && !pat_raw.contains('$')
                && !pat_raw.contains('(')
                && pat_raw.len() <= 40
            {
                for tok in pat_raw
                    .split('|')
                    .map(|s| s.trim().trim_matches(['"', '\'']))
                {
                    match tok {
                        "jar" if jar_mod.is_none() => jar_mod = Some("jar"),
                        "backend" if jar_mod.is_none() => jar_mod = Some("backend"),
                        "frontend" if frontend_mod.is_none() => frontend_mod = Some("frontend"),
                        "web" if frontend_mod.is_none() => frontend_mod = Some("web"),
                        "deploy" => has_top_level_deploy_branch = true,
                        _ => {}
                    }
                    if in_frontend_ctx && is_valid_project_key(tok) {
                        projects.insert(tok.to_owned());
                    }
                }
            }
            if lower.contains("frontend") || lower.contains("project") {
                in_frontend_ctx = true;
            } else if trimmed == "esac" {
                in_frontend_ctx = false;
            }
            // 4. 识别单层 `deploy <target> <artifact>` 用法
            if sc.role == BashScriptRole::ServerDeploy
                && lower.contains("deploy ")
                && !lower.contains("jar deploy")
                && !lower.contains("frontend deploy")
                && !lower.contains("backend deploy")
                && !lower.contains("web deploy")
                && (lower.contains("<target>")
                    || lower.contains("<模块>")
                    || lower.contains("<service>"))
                && (lower.contains("<artifact>")
                    || lower.contains("<jar>")
                    || lower.contains("<path>")
                    || lower.contains("artifact"))
            {
                single_level_deploy_usage = true;
            }
            // 5. 提取前端 `frontend/<proj>/temp/*.zip` 落盘约定
            if bp.frontend_dest_template.is_none()
                && let Some(dest) = extract_frontend_temp_dest_from_line(trimmed)
            {
                bp.frontend_dest_template = Some(dest);
            }
            // 6. 提取 JAR `scp ... temp_jar/...` 落盘约定
            if bp.jar_dest_template.is_none()
                && let Some(dest) = extract_jar_dest_from_scp_line(trimmed)
            {
                bp.jar_dest_template = Some(dest);
            }
            // 7. 提取 usage / 注释里的项目列表
            extract_project_list_from_line(trimmed, &mut projects);
        }
        raw_texts.push((sc.role, text));
    }

    for (_, text) in &raw_texts {
        extract_repo_key_mappings(text, &projects, &mut bp.repo_to_deploy_key);
    }

    bp.non_interactive_flag = non_interactive;
    bp.frontend_projects = projects.into_iter().collect();

    let has_server_module = jar_mod.is_some() || frontend_mod.is_some();
    bp.modular_cli = has_server_module && !has_top_level_deploy_branch;

    if let Some(jmod) = jar_mod {
        let mut args = Vec::new();
        if let Some(ref fl) = bp.non_interactive_flag {
            args.push(fl.clone());
        }
        args.push(jmod.to_owned());
        args.push("deploy".into());
        if !(jar_called_without_path && bp.jar_dest_template.is_some())
            && (jar_supports_path || bp.jar_dest_template.is_none())
        {
            args.push("{remote_artifact}".into());
        }
        bp.jar_args_template = Some(args);
    }
    if let Some(fmod) = frontend_mod {
        let mut args = Vec::new();
        if let Some(ref fl) = bp.non_interactive_flag {
            args.push(fl.clone());
        }
        args.push(fmod.to_owned());
        args.push("deploy".into());
        args.push("{target}".into());
        // 当存在 `frontend/<proj>/temp/dist.zip` 约定，远端脚本从 temp/ 解压而非接收 zip 文件作目录参数
        if bp.frontend_dest_template.is_none() && frontend_supports_path {
            args.push("{remote_artifact}".into());
        }
        bp.frontend_args_template = Some(args);
    }
    if !bp.modular_cli && (has_top_level_deploy_branch || single_level_deploy_usage) {
        let mut args = Vec::new();
        if let Some(ref fl) = bp.non_interactive_flag {
            args.push(fl.clone());
        }
        args.push("deploy".into());
        args.push("{target}".into());
        args.push("{remote_artifact}".into());
        bp.default_remote_args = Some(args);
    }
    bp
}

/// 判断目标是否为 JVM JAR/WAR 后端构建目标。
fn is_jar_target(t: &CicdTargetConfig) -> bool {
    let art = t.artifact_path.trim().to_ascii_lowercase();
    if art.ends_with(".jar") || art.ends_with(".war") {
        return true;
    }
    let bin = t
        .build_cmd
        .first()
        .and_then(|s| Path::new(s).file_name().and_then(|n| n.to_str()))
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(bin.as_str(), "mvn" | "mvnw" | "gradle" | "gradlew")
}

/// 判断目标是否为前端静态产物或 ZIP 包构建目标。
fn is_frontend_target(t: &CicdTargetConfig) -> bool {
    if is_jar_target(t) {
        return false;
    }
    let art = t.artifact_path.trim().to_ascii_lowercase();
    let bin = t
        .build_cmd
        .first()
        .and_then(|s| Path::new(s).file_name().and_then(|n| n.to_str()))
        .unwrap_or_default()
        .to_ascii_lowercase();
    t.package_as_zip
        || art.contains("dist")
        || art.contains("build")
        || art.contains("out")
        || art.contains("unpackage")
        || art.ends_with(".zip")
        || matches!(bin.as_str(), "pnpm" | "npm" | "yarn" | "vite")
}

/// 将仓库目标泛型匹配至前端部署项目键（优先显式映射，次选精确/最长后缀/唯一子序列，最后 web→pc）。
fn match_frontend_project_key(t: &CicdTargetConfig, bp: &ExtractedCdBlueprint) -> Option<String> {
    let repo_leaf = Path::new(&t.repo_rel)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&t.repo_rel);
    for key in [t.repo_rel.as_str(), repo_leaf, t.id.as_str()] {
        if let Some(mapped) = bp.repo_to_deploy_key.get(key) {
            return Some(mapped.clone());
        }
    }
    if bp.frontend_projects.is_empty() {
        return None;
    }
    let norm_leaf = normalize_identifier(repo_leaf);
    let norm_id = normalize_identifier(&t.id);
    if let Some(exact) = bp
        .frontend_projects
        .iter()
        .find(|p| {
            let np = normalize_identifier(p);
            np == norm_leaf || np == norm_id
        })
        .cloned()
    {
        return Some(exact);
    }

    let tokens = tokenize_identifier(repo_leaf);
    // 最长连续后缀 token 匹配
    let mut best_suffix: Option<(usize, &str)> = None;
    let mut suffix_tied = false;
    for proj in &bp.frontend_projects {
        let ptoks = tokenize_identifier(proj);
        if !ptoks.is_empty() && tokens.ends_with(&ptoks) {
            let len = ptoks.len();
            match best_suffix {
                None => {
                    best_suffix = Some((len, proj.as_str()));
                    suffix_tied = false;
                }
                Some((blen, _)) if len > blen => {
                    best_suffix = Some((len, proj.as_str()));
                    suffix_tied = false;
                }
                Some((blen, _)) if len == blen => {
                    suffix_tied = true;
                }
                _ => {}
            }
        }
    }
    if let Some((_, proj)) = best_suffix
        && !suffix_tied
    {
        return Some(proj.to_owned());
    }

    // 唯一最长连续子序列匹配（至少 2 个 token）
    let mut best_sub: Option<(usize, &str)> = None;
    let mut sub_tied = false;
    for proj in &bp.frontend_projects {
        let ptoks = tokenize_identifier(proj);
        if ptoks.len() < 2 || ptoks.len() > tokens.len() {
            continue;
        }
        if tokens.windows(ptoks.len()).any(|w| w == ptoks.as_slice()) {
            let len = ptoks.len();
            match best_sub {
                None => {
                    best_sub = Some((len, proj.as_str()));
                    sub_tied = false;
                }
                Some((blen, _)) if len > blen => {
                    best_sub = Some((len, proj.as_str()));
                    sub_tied = false;
                }
                Some((blen, _)) if len == blen => {
                    sub_tied = true;
                }
                _ => {}
            }
        }
    }
    if let Some((_, proj)) = best_sub
        && !sub_tied
    {
        return Some(proj.to_owned());
    }

    // 通用 web → pc 兜底（不含 pad / pda / mobile / app 且清单包含 pc）
    let is_web_pc = tokens.iter().any(|tk| tk == "web")
        && !tokens
            .iter()
            .any(|tk| matches!(tk.as_str(), "pad" | "pda" | "mobile" | "app"));
    if is_web_pc && bp.frontend_projects.iter().any(|p| p == "pc") {
        return Some("pc".into());
    }
    None
}

/// 将提取到的 CD 蓝图非破坏性地应用到单个环境（仅修补空值或旧版错误默认）。
fn apply_blueprint_to_env(env: &mut super::DeployEnv, bp: &ExtractedCdBlueprint) -> bool {
    let Some(ref mut srv) = env.server else {
        return false;
    };
    if srv.remote_script.trim().is_empty() {
        return false;
    }
    let needs_fix =
        srv.remote_script_args.is_empty() || is_legacy_default_remote_args(&srv.remote_script_args);
    if !needs_fix {
        return false;
    }
    if bp.modular_cli {
        if !srv.remote_script_args.is_empty() {
            srv.remote_script_args.clear();
            return true;
        }
        return false;
    }
    if let Some(ref def_args) = bp.default_remote_args {
        if srv.remote_script_args != *def_args {
            srv.remote_script_args = def_args.clone();
            return true;
        }
        return false;
    }
    if srv.remote_script_args.is_empty() {
        srv.remote_script_args = vec![
            "deploy".into(),
            "{target}".into(),
            "{remote_artifact}".into(),
        ];
        return true;
    }
    false
}

/// 将提取到的 CD 蓝图非破坏性地应用到单个目标（保留用户手写非默认覆写）。
fn apply_blueprint_to_target(t: &mut CicdTargetConfig, bp: &ExtractedCdBlueprint) -> bool {
    let mut changed = false;
    let can_replace_args = t.remote_script_args_override.is_empty()
        || is_legacy_default_remote_args(&t.remote_script_args_override);
    let can_replace_dest = t
        .remote_dest_path
        .as_deref()
        .is_none_or(|s| s.trim().is_empty());

    if is_jar_target(t) {
        if can_replace_args
            && let Some(ref tpl) = bp.jar_args_template
            && t.remote_script_args_override != *tpl
        {
            t.remote_script_args_override = tpl.clone();
            changed = true;
        }
        if can_replace_dest && let Some(ref dest) = bp.jar_dest_template {
            t.remote_dest_path = Some(dest.clone());
            changed = true;
        }
    } else if is_frontend_target(t) {
        let repo_leaf = Path::new(&t.repo_rel)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&t.repo_rel);
        let key_is_default = t.deploy_target_key.trim().is_empty()
            || t.deploy_target_key == t.id
            || t.deploy_target_key == repo_leaf;
        if key_is_default
            && let Some(mapped) = match_frontend_project_key(t, bp)
            && t.deploy_target_key != mapped
        {
            t.deploy_target_key = mapped;
            changed = true;
        }
        if can_replace_args
            && let Some(ref tpl) = bp.frontend_args_template
            && t.remote_script_args_override != *tpl
        {
            t.remote_script_args_override = tpl.clone();
            changed = true;
        }
        if can_replace_dest && let Some(ref dest) = bp.frontend_dest_template {
            t.remote_dest_path = Some(dest.clone());
            changed = true;
        }
    }
    if t.deploy_order == 0 && !bp.ordered_target_keys.is_empty() {
        let key_lower = t.deploy_target_key.trim().to_ascii_lowercase();
        let pos = bp
            .ordered_target_keys
            .iter()
            .position(|k| k.eq_ignore_ascii_case(&key_lower))
            .or_else(|| {
                if is_jar_target(t) {
                    bp.ordered_target_keys.iter().position(|k| {
                        let lk = k.to_ascii_lowercase();
                        matches!(lk.as_str(), "backend" | "jar" | "server" | "api")
                    })
                } else {
                    None
                }
            });
        if let Some(i) = pos {
            t.deploy_order = ((i + 1) * 10) as i32;
            changed = true;
        }
    }
    changed
}

/// 在工作区加载/对齐时，若 `deploy/` 存在可解析 CD 蓝图，非破坏性地修复旧默认 CD 参数。
pub(crate) fn backfill_cd_rules_from_deploy_dir(
    workspace_root: &Path,
    cfg: &mut CicdWorkspaceConfig,
) -> usize {
    let scripts = discover_bash_deploy_scripts(workspace_root, &cfg.external_bash_scripts);
    let bp = extract_cd_blueprint_from_scripts(&scripts);
    if !bp.has_actionable_rules() {
        return 0;
    }
    let mut updated = 0usize;
    for env in &mut cfg.environments {
        if apply_blueprint_to_env(env, &bp) {
            updated += 1;
        }
    }
    for t in &mut cfg.targets {
        if apply_blueprint_to_target(t, &bp) {
            updated += 1;
        }
    }
    updated
}

/// 在工作区常规目录与用户自定义路径中发现并静态解析外部 Bash 部署脚本。
pub fn discover_bash_deploy_scripts(
    workspace_root: &Path,
    extra_paths: &[String],
) -> Vec<ParsedBashScript> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for rel in [
        "deploy",
        "deploy/shell",
        "deploy/server",
        "deploy/scripts",
        "scripts/deploy",
        "scripts",
    ] {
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

/// 判断参数列表中是否仅包含只读/预演/仅构建等非线上变更参数（拒绝将 `status` 埋在变更子命令之后绕过拦截）。
fn is_safe_under_manual_protection(args: &[String]) -> bool {
    if args.is_empty() {
        return false;
    }
    let first = args[0].as_str();
    if matches!(first, "--help" | "-h") {
        return true;
    }
    let has_mutating_verb = args.iter().any(|a| {
        matches!(
            a.as_str(),
            "rollback" | "apply" | "push" | "publish" | "release"
        )
    });
    if args
        .iter()
        .any(|a| matches!(a.as_str(), "--dry-run" | "-n" | "--build-only"))
        && !has_mutating_verb
    {
        return true;
    }
    let mut saw_deploy_verb = false;
    let mut positional: Vec<&str> = Vec::new();
    for a in args {
        if a == "--" {
            break;
        }
        if a.starts_with('-') {
            continue;
        }
        if matches!(
            a.as_str(),
            "deploy" | "release" | "rollback" | "publish" | "push" | "restart" | "stop" | "start"
        ) {
            saw_deploy_verb = true;
            break;
        }
        positional.push(a.as_str());
    }
    if saw_deploy_verb || positional.is_empty() {
        return false;
    }
    matches!(positional[0], "status" | "list-backups")
        && positional
            .iter()
            .skip(1)
            .all(|p| !matches!(*p, "deploy" | "release" | "rollback"))
        || (positional.len() >= 2
            && matches!(positional[1], "status" | "list-backups")
            && positional.len() == 2)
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
    execute_external_bash_script_with_toolchain(
        script_path,
        args,
        cwd,
        log_root,
        keep_logs,
        manual_protected,
        scrubber,
        &CicdToolchainConfig::default(),
        cancel,
        on_line,
    )
}

/// 受控流式执行外部独立 Bash 脚本（使用工作区自定义工具链与目录级 `mise` 环境）。
#[allow(clippy::too_many_arguments)]
pub fn execute_external_bash_script_with_toolchain(
    script_path: &Path,
    args: &[String],
    cwd: &Path,
    log_root: &Path,
    keep_logs: usize,
    manual_protected: bool,
    scrubber: &SecretScrubber,
    toolchain: &CicdToolchainConfig,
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
    let (effective_path, tool_env) =
        super::toolchain::build_effective_toolchain_env_for_dir(toolchain, &[], Some(cwd));
    let mut cmd = Command::new("/bin/bash");
    cmd.arg("--")
        .arg(script_path)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in tool_env {
        cmd.env(k, v);
    }
    cmd.env("PATH", effective_path);

    super::configure_child_process_group(&mut cmd);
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

/// 新建外部 Bash 部署脚本的可选模板类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BashScriptTemplate {
    /// 通用本地多目标打包发布脚本模板。
    LocalDeploy,
    /// 通用目标服务器部署/回滚/状态脚本模板。
    ServerDeploy,
    /// 极简空白 Bash 脚本模板。
    Blank,
}

impl BashScriptTemplate {
    /// 中文显示标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::LocalDeploy => "本地发布模板",
            Self::ServerDeploy => "服务器 CD 模板",
            Self::Blank => "空白脚本",
        }
    }

    /// 返回通用无客户硬编码的模板正文。
    fn body(self) -> &'static str {
        match self {
            Self::LocalDeploy => {
                "#!/usr/bin/env bash\n# 通用本地发布脚本（支持 --dry-run 预演）\nset -euo pipefail\n\nENV=\"${1:-test}\"\nTARGET=\"${2:-all}\"\nARTIFACT=\"${3:-}\"\nDRY_RUN=0\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    --dry-run|-n) DRY_RUN=1 ;;\n  esac\ndone\n\necho \"[deploy] env=$ENV target=$TARGET artifact=$ARTIFACT dry_run=$DRY_RUN\"\nif [ \"$DRY_RUN\" -eq 1 ]; then\n  echo \"[deploy] 预演完成\"\n  exit 0\nfi\n\n# 在此处补充上传或部署步骤\necho \"[deploy] TODO: 实现实际发布逻辑\"\n"
            }
            Self::ServerDeploy => {
                "#!/usr/bin/env bash\n# 通用服务器部署脚本（deploy / rollback / list-backups / status / service logs）\nset -euo pipefail\n\nCMD=\"${1:-status}\"\nshift || true\n\ncase \"$CMD\" in\n  deploy)\n    echo \"[server] deploy args=$*\"\n    ;;\n  rollback)\n    echo \"[server] rollback version=${1:-previous}\"\n    ;;\n  list-backups)\n    echo \"[server] list-backups\"\n    ;;\n  status)\n    echo \"[server] status ok\"\n    ;;\n  service)\n    echo \"[server] service logs\"\n    ;;\n  *)\n    echo \"用法: $0 {deploy|rollback|list-backups|status|service logs}\" >&2\n    exit 2\n    ;;\nesac\n"
            }
            Self::Blank => {
                "#!/usr/bin/env bash\n# 自定义部署辅助脚本\nset -euo pipefail\n\necho \"hello from $(basename \"$0\")\"\n"
            }
        }
    }
}

/// 安全读取外部 Bash 脚本正文（仅限常规非软链文件且不超过 `512 KiB`）。
pub fn read_bash_script_content(path: &Path) -> io::Result<String> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::other(format!(
            "脚本须为常规文件（拒绝目录或符号链接）· {}",
            path.display()
        )));
    }
    if meta.len() > MAX_SCRIPT_BYTES {
        return Err(io::Error::other(format!(
            "脚本体积超出编辑上限（{} B）· {}",
            MAX_SCRIPT_BYTES,
            path.display()
        )));
    }
    let bytes = fs::read(path)?;
    String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "脚本文件不是有效 UTF-8 文本"))
}

/// 原子保存外部 Bash 脚本正文，保留原 Unix 权限位（或按需添加可执行位）。
pub fn save_bash_script_content(
    path: &Path,
    content: &str,
    make_executable: bool,
) -> io::Result<()> {
    let existing_mode = if path.exists() {
        let meta = fs::symlink_metadata(path)?;
        if !meta.file_type().is_file() {
            return Err(io::Error::other(format!(
                "目标不是常规文件（拒绝目录或符号链接）· {}",
                path.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            Some(meta.permissions().mode() & 0o777)
        }
        #[cfg(not(unix))]
        {
            None
        }
    } else {
        None
    };

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("script.sh");
    let mut temp = tempfile::Builder::new()
        .prefix(&format!(".{fname}.tmp-"))
        .tempfile_in(parent)?;
    {
        use std::io::Write;
        temp.write_all(content.as_bytes())?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let target_mode = match (existing_mode, make_executable) {
            (Some(m), true) => m | 0o111,
            (Some(m), false) => m,
            (None, _) => 0o755,
        };
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(target_mode))?;
    }
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// 从通用模板创建新的外部 Bash 脚本（自动补 `.sh` 后缀，拒绝 `..` 与覆盖已有文件）。
pub fn create_bash_script_from_template(
    workspace_root: &Path,
    rel_or_abs_path: &str,
    template: BashScriptTemplate,
) -> io::Result<PathBuf> {
    let trimmed = rel_or_abs_path.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "脚本路径不能为空",
        ));
    }
    if trimmed.contains('\0') || trimmed.contains('\n') || trimmed.contains('\r') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "脚本路径包含非法控制字符",
        ));
    }
    let normalized = if trimmed.ends_with(".sh") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.sh")
    };
    let candidate = PathBuf::from(&normalized);
    if candidate
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "脚本路径禁止包含 .. 路径穿越段",
        ));
    }
    let ws_canon = workspace_root.canonicalize()?;
    let target = if candidate.is_absolute() {
        candidate
    } else {
        ws_canon.join(candidate)
    };
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "脚本路径缺少父目录"))?;
    // 在 create_dir_all 之前先校验最深已存在祖先目录位于工作区边界内且无越界软链。
    let mut existing = parent;
    while !existing.exists() {
        existing = existing.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::PermissionDenied, "脚本路径超出工作区边界")
        })?;
    }
    if existing.symlink_metadata()?.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("脚本父目录包含符号链接，已拒绝创建 · {}", target.display()),
        ));
    }
    let existing_canon = existing.canonicalize()?;
    if !existing_canon.starts_with(&ws_canon) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "脚本路径超出当前工作区边界，已拒绝创建 · {}",
                target.display()
            ),
        ));
    }
    if !parent.exists() {
        fs::create_dir_all(parent)?;
    }
    let parent_canon = parent.canonicalize()?;
    if !parent_canon.starts_with(&ws_canon) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "脚本路径超出当前工作区边界，已拒绝创建 · {}",
                target.display()
            ),
        ));
    }
    let file_name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "脚本路径缺少文件名"))?;
    let safe_target = parent_canon.join(file_name);
    if safe_target.symlink_metadata().is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("脚本文件已存在 · {}", safe_target.display()),
        ));
    }
    save_bash_script_content(&safe_target, template.body(), true)?;
    Ok(safe_target.canonicalize().unwrap_or(safe_target))
}

/// 从工作区 `deploy/` 目录提取配置的变更摘要。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigExtractSummary {
    /// 填充了非密服务器配置的环境数量。
    pub environments_updated: usize,
    /// 填充了分支/目录/打包建议的目标数量。
    pub targets_updated: usize,
    /// 提取并填充了远端 CD 参数/落盘路径/部署键的目标数量。
    pub cd_targets_updated: usize,
    /// 是否更新了日志/产物/部署仓库根目录。
    pub dirs_updated: bool,
    /// 发现并关联的外部 `.conf` 路径（若有）。
    pub conf_path: Option<String>,
    /// 发现并解析的锁定仓库条目数。
    pub lock_entries_found: usize,
}

/// 从工作区 `deploy/` 中的 `.conf`、Bash 脚本与锁定清单自动提取非密 CI/CD 配置（绝不写入密码）。
pub fn extract_cicd_config_from_deploy_dir(
    workspace_root: &Path,
    cfg: &mut CicdWorkspaceConfig,
    repo_current_branches: &std::collections::BTreeMap<String, String>,
) -> ConfigExtractSummary {
    let mut summary = ConfigExtractSummary::default();
    let scripts = discover_bash_deploy_scripts(workspace_root, &cfg.external_bash_scripts);
    let blueprint = extract_cd_blueprint_from_scripts(&scripts);

    // 1. 探测候选 `.conf`（优先环境已配置的 config_path，次选脚本引用，兜底 deploy/deploy.conf）
    let mut conf_candidate: Option<PathBuf> = cfg
        .environments
        .iter()
        .find_map(|e| {
            e.config_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .filter(|p| p.is_file());
    if conf_candidate.is_none() {
        for sc in &scripts {
            if let Some(p) = sc
                .referenced_conf_files
                .iter()
                .map(PathBuf::from)
                .find(|p| p.is_file())
            {
                conf_candidate = Some(p);
                break;
            }
        }
    }
    if conf_candidate.is_none() {
        let def = workspace_root.join("deploy").join("deploy.conf");
        if def.is_file() {
            conf_candidate = Some(def);
        }
    }
    if let Some(ref cp) = conf_candidate {
        summary.conf_path = Some(cp.display().to_string());
    }

    // 2. 为各环境补齐非密 `ServerSshConfig`（严禁写入任何密码）
    let local_script_fallback = {
        let p = workspace_root.join("deploy").join("deploy-local.sh");
        p.is_file().then(|| p.display().to_string())
    };
    for env in &mut cfg.environments {
        let mut changed = false;
        if env
            .config_path
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
            && let Some(ref cp) = conf_candidate
        {
            env.config_path = Some(cp.display().to_string());
            changed = true;
        }
        if env
            .deploy_script
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
            && let Some(ref ls) = local_script_fallback
        {
            env.deploy_script = Some(ls.clone());
            changed = true;
        }
        if env.server.as_ref().is_none_or(|s| s.host.trim().is_empty())
            && let Some(cp_str) = env.config_path.as_deref()
        {
            let prefix = normalize_conf_prefix("", &env.id);
            if let Ok((srv, _creds)) = load_env_from_conf(Path::new(cp_str), &prefix, false)
                && !srv.host.trim().is_empty()
            {
                env.server = Some(srv);
                changed = true;
            }
        }
        if apply_blueprint_to_env(env, &blueprint) {
            changed = true;
        }
        if changed {
            summary.environments_updated += 1;
        }
    }

    // 3. 提取默认日志/产物/独立部署仓库目录
    let deploy_dir = workspace_root.join("deploy");
    if cfg.log_dir.as_deref().is_none_or(|s| s.trim().is_empty()) {
        let picked = scripts
            .iter()
            .find_map(|s| s.log_dirs.first().cloned())
            .or_else(|| {
                let d = deploy_dir.join("logs");
                d.is_dir().then(|| d.display().to_string())
            });
        if let Some(ld) = picked {
            cfg.log_dir = Some(ld);
            summary.dirs_updated = true;
        }
    }
    if cfg
        .artifact_dir
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
    {
        let picked = scripts
            .iter()
            .find_map(|s| s.artifact_dirs.first().cloned())
            .or_else(|| {
                let d = deploy_dir.join("artifacts");
                d.is_dir().then(|| d.display().to_string())
            });
        if let Some(ad) = picked {
            cfg.artifact_dir = Some(ad);
            summary.dirs_updated = true;
        }
    }
    if cfg
        .deploy_repos_root
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
    {
        let picked = scripts
            .iter()
            .find_map(|s| s.deploy_repos_dirs.first().cloned())
            .or_else(|| {
                let d = deploy_dir.join("repos");
                d.is_dir().then(|| d.display().to_string())
            });
        if let Some(dr) = picked {
            cfg.deploy_repos_root = Some(dr);
            summary.dirs_updated = true;
        }
    }

    // 4. 汇总锁定清单条目（`deploy/repos.lock.conf` + 脚本引用的 lock 文件）
    let mut lock_entries: Vec<RepoLockEntry> = Vec::new();
    let default_lock = deploy_dir.join("repos.lock.conf");
    if default_lock.is_file()
        && let Ok(list) = parse_repos_lock_file(&default_lock)
    {
        lock_entries.extend(list);
    }
    for sc in &scripts {
        for e in &sc.lock_entries {
            if !lock_entries
                .iter()
                .any(|x| x.key == e.key && x.branch == e.branch && x.rel_dir == e.rel_dir)
            {
                lock_entries.push(e.clone());
            }
        }
    }
    summary.lock_entries_found = lock_entries.len();

    // 5. 为各仓库目标补齐开发分支、存在的独立部署目录、目录打 ZIP 与缓存开关
    let repos_root = cfg.deploy_repos_root.as_deref().map(PathBuf::from);
    for t in &mut cfg.targets {
        let mut t_changed = false;
        let cur_br = repo_current_branches
            .get(&t.repo_rel)
            .map(String::as_str)
            .filter(|s| !s.is_empty() && *s != "当前" && *s != "游离");
        let matched_lock = lock_entries
            .iter()
            .find(|e| cur_br.is_some() && e.branch.as_deref() == cur_br)
            .or_else(|| {
                let repo_leaf = Path::new(&t.repo_rel)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&t.repo_rel);
                lock_entries.iter().find(|e| e.key == repo_leaf)
            });

        if t.dev_branch.as_deref().is_none_or(|s| s.trim().is_empty())
            && let Some(br) = matched_lock
                .and_then(|e| e.branch.clone())
                .or_else(|| cur_br.map(str::to_owned))
        {
            t.dev_branch = Some(br);
            t_changed = true;
        }
        if t.reusable_deploy_dir
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
            && let Some(ref root) = repos_root
            && let Some(rel) = matched_lock.and_then(|e| e.rel_dir.as_deref())
        {
            let candidate = root.join(rel);
            if candidate.join(".git").exists() {
                t.reusable_deploy_dir = Some(candidate.display().to_string());
                t_changed = true;
            }
        }
        let art = t.artifact_path.trim();
        let is_dir_artifact = !art.is_empty()
            && !art.contains('*')
            && !art.ends_with(".jar")
            && !art.ends_with(".zip")
            && !art.ends_with(".war")
            && !art.ends_with(".tar.gz");
        if is_dir_artifact && !t.package_as_zip {
            t.package_as_zip = true;
            t.forbid_symlinks = true;
            t_changed = true;
        }
        if !t.use_build_cache && !t.build_cmd.is_empty() {
            t.use_build_cache = true;
            t_changed = true;
        }
        if apply_blueprint_to_target(t, &blueprint) {
            summary.cd_targets_updated += 1;
            t_changed = true;
        }
        if t_changed {
            summary.targets_updated += 1;
        }
    }

    summary
}

#[cfg(test)]
mod batch1_tests {
    use super::is_safe_under_manual_protection;

    fn args(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn manual_protection_blocks_mutating_commands_with_status_tail() {
        assert!(is_safe_under_manual_protection(&args(&["status"])));
        assert!(is_safe_under_manual_protection(&args(&["list-backups"])));
        assert!(is_safe_under_manual_protection(&args(&["prod", "status"])));
        assert!(is_safe_under_manual_protection(&args(&["--help"])));
        assert!(is_safe_under_manual_protection(&args(&[
            "--dry-run",
            "deploy"
        ])));
        assert!(!is_safe_under_manual_protection(&args(&[])));
        assert!(!is_safe_under_manual_protection(&args(&[
            "deploy", "prod", "status"
        ])));
        assert!(!is_safe_under_manual_protection(&args(&[
            "rollback",
            "--dry-run"
        ])));
        assert!(!is_safe_under_manual_protection(&args(&[
            "release",
            "list-backups"
        ])));
    }
}
