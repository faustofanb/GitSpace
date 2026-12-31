//! 工作区级常驻 MCP 适配器与 stdio 服务端。
//! 复用既有 `LocalRegistry`、`LocalVault`、`LocalWorkspace`、`gitspace_git::trees` 与审计日志，
//! 不开放自动提交、推送、强推、合并或删分支。

mod checkpoints;
mod cicd;
mod documents;
mod git;
mod helpers;
mod ops;
mod requirements;
#[cfg(test)]
mod tests;

use crate::{LocalRegistry, VaultStatus, registry::documents::LocalVault};
use gitspace_application::{
    Registry, WorkspaceRef,
    documents::Library,
    mcp::workspace::{WorkspaceHandler, WorkspaceSession},
    policy::{PolicyStore, Source},
};
use gitspace_domain::{
    WorkspaceKey,
    discovery::Evidence,
    documents::Kind,
    policy::{Effective, Policy},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::{self, BufRead, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{RwLock, mpsc},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// 单条输入 JSON-RPC 行上限（512 KiB）。
const MAX_INPUT_LINE: u64 = 512 * 1024;
/// 单条输出 JSON-RPC 帧上限（2 MiB）。
const MAX_OUTPUT_LINE: usize = 2 * 1024 * 1024;
/// 单篇文档返回正文上限（128 KiB）。
const MAX_DOC_READ_BYTES: usize = 128 * 1024;
/// `repo_status` 返回的最大变更条数。
const MAX_STATUS_CHANGES: usize = 200;
/// `ops_command_run` 返回的最大输出行数。
const MAX_OPS_OUTPUT_LINES: usize = 400;
/// `ops_command_run` 返回的最大输出字节数（64 KiB）。
const MAX_OPS_OUTPUT_BYTES: usize = 64 * 1024;
/// `ops_command_run` 默认超时秒数。
const DEFAULT_OPS_TIMEOUT_SECS: u64 = 180;
/// 握手后等待客户端回复 `roots/list` 的默认超时时长（防止不支持或挂起客户端阻塞会话）。
const ROOTS_LIST_TIMEOUT: Duration = Duration::from_millis(800);

/// 工作区级常驻 MCP 的访问作用域。默认 `ActiveOnly`，桌面端导出配置默认 `Pinned`。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WorkspaceMcpScope {
    /// 仅允许访问当前活动工作区（若仅登记了单个工作区则回退该区）；
    /// 支持在 `roots/list` 命中唯一工作区或首次携带合法 `workspace` 参数时自动收窄锁定本会话。
    #[default]
    ActiveOnly,
    /// 钉死单一工作区（支持 UUID、根路径或唯一目录名）。
    Pinned(String),
    /// 按客户端启动目录（cwd）自动隔离绑定到所属工作区。
    PinnedByCwd(String),
    /// 按 MCP 客户端 `roots/list` 自动绑定到所属工作区。
    PinnedByRoot(String),
    /// 按当前会话首次携带的合法 `workspace` 参数自动锁定到所属工作区。
    PinnedBySession(String),
    /// 显式多工作区兼容模式（仅 `--allow-multi-workspace` 开启）。
    MultiWorkspace,
}

impl WorkspaceMcpScope {
    /// 返回面向工具返回体与诊断的稳定作用域名称。
    pub fn mode_name(&self) -> &'static str {
        match self {
            Self::ActiveOnly => "active_only",
            Self::Pinned(_) => "pinned",
            Self::PinnedByCwd(_) => "pinned_by_cwd",
            Self::PinnedByRoot(_) => "pinned_by_root",
            Self::PinnedBySession(_) => "pinned_by_session",
            Self::MultiWorkspace => "multi_workspace",
        }
    }

    /// 若当前为单区钉死模式（显式或自动绑定），返回目标表达式。
    fn pinned_target(&self) -> Option<&str> {
        match self {
            Self::Pinned(target)
            | Self::PinnedByCwd(target)
            | Self::PinnedByRoot(target)
            | Self::PinnedBySession(target) => Some(target.as_str()),
            Self::ActiveOnly | Self::MultiWorkspace => None,
        }
    }
}

/// 将 RFC 8089 本地 `file://` URI 解码为本机绝对路径；拒绝远端 host、非法 UTF-8 及 NUL 字节。
pub(super) fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let trimmed = uri.trim();
    let prefix = trimmed.get(..7)?;
    if !prefix.eq_ignore_ascii_case("file://") {
        return None;
    }
    let rest = trimmed.get(7..)?;
    let without_frag = rest.split(['?', '#']).next()?;
    let slash_idx = without_frag.find('/')?;
    let authority = &without_frag[..slash_idx];
    if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let encoded_path = &without_frag[slash_idx..];
    let bytes = encoded_path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            decoded.push(val);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    if decoded.contains(&0) {
        return None;
    }
    let path_str = String::from_utf8(decoded).ok()?;
    #[cfg(windows)]
    let path_str = {
        let mut s = path_str;
        let b = s.as_bytes();
        if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            s.remove(0);
        }
        s
    };
    let path = PathBuf::from(path_str);
    path.is_absolute().then_some(path)
}

/// 尽量规范化本地路径：存在时直接 `canonicalize`，不存在或含 `..` 时先词法归一化再对最深存在祖先 `canonicalize`。
fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = path.canonicalize() {
        return canon;
    }
    let mut lexical = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => lexical.push(p.as_os_str()),
            Component::RootDir => lexical.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                lexical.pop();
            }
            Component::Normal(seg) => lexical.push(seg),
        }
    }
    let mut tail = Vec::new();
    let mut probe = lexical.as_path();
    while !probe.as_os_str().is_empty() {
        if let Ok(canon) = probe.canonicalize() {
            let mut out = canon;
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        let Some(name) = probe.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = probe.parent() else {
            break;
        };
        probe = parent;
    }
    lexical
}

/// 按规范化路径组件最长前缀匹配所属已登记工作区（兼容子目录、子仓与 `.worktrees/`）。
fn match_workspace_by_path<'a>(
    catalog: &'a gitspace_application::Catalog,
    raw_path: &Path,
) -> Option<&'a WorkspaceRef> {
    let target_canon = canonicalize_best_effort(raw_path);
    catalog
        .workspaces
        .iter()
        .filter_map(|entry| {
            let root_canon = canonicalize_best_effort(&entry.root.path);
            target_canon.starts_with(&root_canon).then_some((
                (
                    root_canon.components().count(),
                    root_canon.as_os_str().len(),
                ),
                entry,
            ))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, entry)| entry)
}

/// 根据启动目录匹配所属已登记工作区（按规范化路径最长前缀匹配，兼容子目录与 `.worktrees/`）。
pub fn detect_workspace_from_cwd(db: &LocalRegistry, cwd: &Path) -> Option<String> {
    let catalog = db.load().ok()?;
    match_workspace_by_path(&catalog, cwd).map(|entry| entry.key.0.to_string())
}

/// 解析 stdio 常驻 MCP 的生效作用域：仅在默认 `ActiveOnly` 且 `cwd` 命中已登记工作区时自动收窄为 `PinnedByCwd`。
pub fn resolve_stdio_scope(
    db: &LocalRegistry,
    requested: WorkspaceMcpScope,
    cwd: Option<&Path>,
) -> WorkspaceMcpScope {
    if requested == WorkspaceMcpScope::ActiveOnly
        && let Some(dir) = cwd
        && let Some(id) = detect_workspace_from_cwd(db, dir)
    {
        return WorkspaceMcpScope::PinnedByCwd(id);
    }
    requested
}

/// 基于 `LocalRegistry` 的工作区级工具分派实现（支持线程安全的会话级自动绑定）。
struct WorkspaceMcpHandler<'a> {
    db: &'a LocalRegistry,
    base_scope: WorkspaceMcpScope,
    scope: RwLock<WorkspaceMcpScope>,
}

impl<'a> WorkspaceMcpHandler<'a> {
    /// 以指定初始作用域构造分派器。
    pub(super) fn new(db: &'a LocalRegistry, scope: WorkspaceMcpScope) -> Self {
        Self {
            db,
            base_scope: scope.clone(),
            scope: RwLock::new(scope),
        }
    }

    /// 读取当前生效作用域快照。
    fn current_scope(&self) -> WorkspaceMcpScope {
        self.scope.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 仅当初始作用域为未钉死且当前仍为 `ActiveOnly` 时，允许通过 MCP `roots/list` 动态绑定工作区。
    fn accepts_root_binding(&self) -> bool {
        self.base_scope == WorkspaceMcpScope::ActiveOnly
            && self.current_scope() == WorkspaceMcpScope::ActiveOnly
    }

    /// 当前是否仍处于尚未被 `roots` 或首次参数锁定的 `ActiveOnly` 状态。
    fn is_unpinned_active_only(&self) -> bool {
        self.base_scope == WorkspaceMcpScope::ActiveOnly
            && self.current_scope() == WorkspaceMcpScope::ActiveOnly
    }

    /// 根据客户端返回的 `roots/list` URI 列表绑定工作区（会话已钉死后禁止经 `roots/list_changed` 跳区）。
    /// 同一工作区的多个子目录去重后视为唯一命中；0 个或多个不同工作区不猜测。
    fn apply_client_roots(&self, uris: &[String]) {
        if !self.accepts_root_binding() {
            return;
        }
        let Ok(catalog) = self.db.load() else {
            return;
        };
        let matched: BTreeSet<WorkspaceKey> = uris
            .iter()
            .filter_map(|u| file_uri_to_path(u))
            .filter_map(|p| match_workspace_by_path(&catalog, &p))
            .map(|entry| entry.key)
            .collect();
        let mut guard = self.scope.write().unwrap_or_else(|e| e.into_inner());
        if *guard != WorkspaceMcpScope::ActiveOnly {
            return;
        }
        if matched.len() == 1
            && let Some(only) = matched.iter().next()
        {
            *guard = WorkspaceMcpScope::PinnedByRoot(only.0.to_string());
        }
    }

    /// 判断 `entry` 是否匹配当前单区钉死目标表达式（仅匹配 UUID 或规范绝对路径，避免同名目录歧义）。
    fn matches_scope_target(entry: &WorkspaceRef, target: &str) -> bool {
        let q = target.trim();
        if q.is_empty() {
            return false;
        }
        if let Ok(uuid) = Uuid::parse_str(q)
            && entry.key.0 == uuid
        {
            return true;
        }
        let q_path = Path::new(q);
        if !q_path.is_absolute() {
            return false;
        }
        if entry.root.path == q_path {
            return true;
        }
        if let (Ok(qc), Ok(ec)) = (q_path.canonicalize(), entry.root.path.canonicalize())
            && qc == ec
        {
            return true;
        }
        false
    }

    /// 返回面向脱敏诊断的工作区短名（绝不拼接或暴露本机完整绝对路径）。
    fn workspace_short_name(path: &Path) -> String {
        path.file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "当前工作区".into())
    }

    /// 脱敏描述当前锁定的工作区目标（命中登记返回 `「短名」（UUID）`，未命中且为绝对路径时仅取目录末段）。
    fn describe_locked_workspace(catalog: &gitspace_application::Catalog, target: &str) -> String {
        if let Some(entry) = catalog
            .workspaces
            .iter()
            .find(|w| Self::matches_scope_target(w, target))
        {
            return format!(
                "「{}」（{}）",
                Self::workspace_short_name(&entry.root.path),
                entry.key.0
            );
        }
        let target_path = Path::new(target);
        if target_path.is_absolute() {
            format!("「{}」", Self::workspace_short_name(target_path))
        } else {
            format!("「{}」", target.trim())
        }
    }

    /// 集中生成面向客户端与 AI 的作用域拒访说明（保留既有关键字并补齐常驻进程复用场景指引）。
    fn scope_rejection_message(
        scope: &WorkspaceMcpScope,
        catalog: &gitspace_application::Catalog,
    ) -> String {
        match scope {
            WorkspaceMcpScope::MultiWorkspace => String::new(),
            WorkspaceMcpScope::Pinned(target) => {
                let locked = Self::describe_locked_workspace(catalog, target);
                format!(
                    "超出当前 MCP 会话钉死的工作区{locked}范围，跨客户访问已拒绝（请在目标工作区单独配置 --workspace-key，或在 GitSpace「设置 → MCP 与运维自动化 → 导出默认作用域模式」切至「多工作区」并重新导出/重启 MCP 服务）"
                )
            }
            WorkspaceMcpScope::PinnedByCwd(target) => {
                let locked = Self::describe_locked_workspace(catalog, target);
                format!(
                    "当前 MCP 会话已按客户端工作目录自动隔离绑定到工作区{locked}，跨工作区访问已拒绝（如需跨区请在目标工作区启动，或在 GitSpace「设置 → MCP 与运维自动化」将导出模式切至「多工作区」（附加 --allow-multi-workspace）并重启 MCP 服务）"
                )
            }
            WorkspaceMcpScope::PinnedByRoot(target) => {
                let locked = Self::describe_locked_workspace(catalog, target);
                format!(
                    "当前 MCP 会话已按客户端 roots 自动隔离绑定到工作区{locked}，跨工作区访问已拒绝（如需切换请变更客户端工作区根并重启会话，或在 GitSpace「设置 → MCP 与运维自动化」切至「多工作区」（附加 --allow-multi-workspace）并重启 MCP 服务）"
                )
            }
            WorkspaceMcpScope::PinnedBySession(target) => {
                let locked = Self::describe_locked_workspace(catalog, target);
                format!(
                    "当前 MCP 会话已按首次调用的 workspace 参数自动锁定到工作区{locked}，跨工作区访问已拒绝（若客户端宿主跨对话复用同一常驻 MCP 进程，仅新建对话不会解除锁定；请重启 MCP 服务、按工作区分别配置 --workspace-key，或在 GitSpace「设置 → MCP 与运维自动化 → 导出默认作用域模式」切至「多工作区」（附加 --allow-multi-workspace）后重新同步配置并重启 MCP 服务）"
                )
            }
            WorkspaceMcpScope::ActiveOnly => {
                "当前 MCP 会话处于单活动工作区隔离模式（进程工作目录未命中已登记工作区，已跟随桌面端当前活动工作区；请传入目标工作区绝对路径或使用 --workspace-key / --allow-multi-workspace）".into()
            }
        }
    }

    /// 校验解析出的工作区符合给定 MCP 作用域隔离边界。
    fn ensure_in_scope_for(
        scope: &WorkspaceMcpScope,
        entry: &WorkspaceRef,
        active: Option<WorkspaceKey>,
        catalog: &gitspace_application::Catalog,
    ) -> Result<(), String> {
        let total_workspaces = catalog.workspaces.len();
        let allowed = match scope {
            WorkspaceMcpScope::MultiWorkspace => true,
            WorkspaceMcpScope::Pinned(target)
            | WorkspaceMcpScope::PinnedByCwd(target)
            | WorkspaceMcpScope::PinnedByRoot(target)
            | WorkspaceMcpScope::PinnedBySession(target) => {
                Self::matches_scope_target(entry, target)
            }
            WorkspaceMcpScope::ActiveOnly => {
                active == Some(entry.key) || (active.is_none() && total_workspaces == 1)
            }
        };
        if allowed {
            Ok(())
        } else {
            Err(Self::scope_rejection_message(scope, catalog))
        }
    }

    /// 在已登记目录中解析显式 `workspace` 参数（支持 UUID、`file://` URI、根路径、绝对子路径/工作树路径及唯一目录名）。
    fn find_workspace_in_catalog<'b>(
        catalog: &'b gitspace_application::Catalog,
        q: &str,
    ) -> Result<&'b WorkspaceRef, String> {
        if let Ok(uuid) = Uuid::parse_str(q)
            && let Some(entry) = catalog.workspaces.iter().find(|w| w.key.0 == uuid)
        {
            return Ok(entry);
        }
        if q.get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
            && let Some(uri_path) = file_uri_to_path(q)
            && let Some(entry) = match_workspace_by_path(catalog, &uri_path)
        {
            return Ok(entry);
        }
        let q_path = Path::new(q);
        let q_canon = q_path.canonicalize().ok();
        if let Some(entry) = catalog.workspaces.iter().find(|w| {
            w.root.path == q_path
                || q_canon
                    .as_ref()
                    .is_some_and(|c| w.root.path.canonicalize().ok().as_ref() == Some(c))
        }) {
            return Ok(entry);
        }
        // 仅对绝对路径执行最长前缀归属，避免简短相对目录名误匹配当前进程 cwd。
        if q_path.is_absolute()
            && let Some(entry) = match_workspace_by_path(catalog, q_path)
        {
            return Ok(entry);
        }
        let exact: Vec<&WorkspaceRef> = catalog
            .workspaces
            .iter()
            .filter(|w| w.root.path.file_name().and_then(|s| s.to_str()) == Some(q))
            .collect();
        if exact.len() == 1 {
            return Ok(exact[0]);
        }
        if exact.len() > 1 {
            return Err(format!(
                "工作区名 '{q}' 存在多个匹配，请改用 UUID 或完整路径"
            ));
        }
        let q_lower = q.to_lowercase();
        let ci: Vec<&WorkspaceRef> = catalog
            .workspaces
            .iter()
            .filter(|w| {
                w.root
                    .path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.to_lowercase() == q_lower)
            })
            .collect();
        if ci.len() == 1 {
            return Ok(ci[0]);
        }
        if ci.len() > 1 {
            return Err(format!(
                "工作区名 '{q}' 存在多个匹配，请改用 UUID 或完整路径"
            ));
        }
        Err(format!("未找到已登记的工作区：{q}"))
    }

    pub(super) fn resolve_workspace(
        &self,
        spec: Option<&str>,
    ) -> Result<(WorkspaceRef, Option<WorkspaceKey>), String> {
        let catalog = self
            .db
            .load()
            .map_err(|e| format!("读取工作区目录失败 · {e}"))?;
        if catalog.workspaces.is_empty() {
            return Err("当前尚未登记任何工作区，请先在 GitSpace 桌面端添加并登记工作区".into());
        }
        let active = self.db.effective_active_workspace(&catalog);
        let query = spec.map(str::trim).filter(|s| !s.is_empty());
        let Some(q) = query else {
            let scope = self.current_scope();
            if let Some(target) = scope.pinned_target() {
                let matched: Vec<&WorkspaceRef> = catalog
                    .workspaces
                    .iter()
                    .filter(|w| Self::matches_scope_target(w, target))
                    .collect();
                return match matched.as_slice() {
                    [only] => Ok(((*only).clone(), active)),
                    [] => Err(format!("钉死的工作区未登记：{target}")),
                    _ => Err(format!("钉死的工作区 '{target}' 存在多个匹配，请改用 UUID")),
                };
            }
            if let Some(key) = active
                && let Some(entry) = catalog.workspaces.iter().find(|w| w.key == key)
            {
                if scope == WorkspaceMcpScope::ActiveOnly {
                    let mut guard = self.scope.write().unwrap_or_else(|e| e.into_inner());
                    if *guard == WorkspaceMcpScope::ActiveOnly {
                        *guard = WorkspaceMcpScope::PinnedBySession(entry.key.0.to_string());
                    }
                }
                return Ok((entry.clone(), active));
            }
            if catalog.workspaces.len() == 1 {
                let entry = &catalog.workspaces[0];
                if scope == WorkspaceMcpScope::ActiveOnly {
                    let mut guard = self.scope.write().unwrap_or_else(|e| e.into_inner());
                    if *guard == WorkspaceMcpScope::ActiveOnly {
                        *guard = WorkspaceMcpScope::PinnedBySession(entry.key.0.to_string());
                    }
                }
                return Ok((entry.clone(), active));
            }
            return Err(
                "存在多个已登记工作区，请先调用 workspace_list 并传入 workspace 参数".into(),
            );
        };
        let current = self.current_scope();
        let entry = match Self::find_workspace_in_catalog(&catalog, q) {
            Ok(e) => e,
            Err(err) => {
                if current.pinned_target().is_some() {
                    return Err(Self::scope_rejection_message(&current, &catalog));
                }
                return Err(err);
            }
        };
        if current == WorkspaceMcpScope::ActiveOnly {
            let mut guard = self.scope.write().unwrap_or_else(|e| e.into_inner());
            if *guard == WorkspaceMcpScope::ActiveOnly {
                *guard = WorkspaceMcpScope::PinnedBySession(entry.key.0.to_string());
            } else {
                Self::ensure_in_scope_for(&guard, entry, active, &catalog)?;
            }
        } else {
            Self::ensure_in_scope_for(&current, entry, active, &catalog)?;
        }
        Ok((entry.clone(), active))
    }

    pub(super) fn load_effective_policy(
        &self,
        entry: &WorkspaceRef,
        repo_rel: &str,
    ) -> Result<(Policy, Effective), String> {
        self.resolve_effective_policy(
            entry,
            repo_rel,
            None,
            gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
        )
    }

    /// 统一按含全局默认层的四级已激活策略求值（Fail-Closed：绝不回退至未审批草稿；默认使用 `DEFAULT_PROJECT_CEILING`）。
    pub(super) fn resolve_effective_policy(
        &self,
        entry: &WorkspaceRef,
        repo_rel: &str,
        req_overrides: Option<&BTreeMap<String, gitspace_domain::discovery::Override>>,
        _ceiling: &[gitspace_domain::policy::Operation],
    ) -> Result<(Policy, Effective), String> {
        let policy = PolicyStore::inputs(self.db, entry.key, Source::Active)
            .map_err(|e| format!("读取已激活策略失败 · {e}"))?
            .active;
        let global = self
            .db
            .load_global_policy_layer()
            .map_err(|e| format!("读取全局策略层失败 · {e}"))?;
        let effective = policy.resolve_with_global(
            Some(&global),
            repo_rel,
            req_overrides,
            &Evidence::default(),
            gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
        )?;
        Ok((policy, effective))
    }

    /// 集中校验 MCP 只读权限（`Operation::McpRead`）。
    pub(super) fn ensure_mcp_read_allowed(
        &self,
        entry: &WorkspaceRef,
        repo_rel: &str,
    ) -> Result<(), String> {
        let (_, eff) = self.resolve_effective_policy(
            entry,
            repo_rel,
            None,
            gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
        )?;
        let perms_conflicted = eff
            .fields
            .get("permissions")
            .is_some_and(|f| f.conflict.is_some());
        if perms_conflicted
            || !eff
                .allowed
                .contains(&gitspace_domain::policy::Operation::McpRead)
        {
            return Err("当前已激活策略不允许通过 MCP 读取工作区内容（需 mcp_read 权限）".into());
        }
        Ok(())
    }

    /// 集中校验 MCP 修改权限（`Operation::McpEdit`）与人工验收保护门禁。
    pub(super) fn ensure_mcp_edit_allowed(
        &self,
        entry: &WorkspaceRef,
        repo_rel: &str,
    ) -> Result<(), String> {
        if self
            .db
            .manual(entry.key)
            .map_err(|e| format!("读取人工验收保护状态失败 · {e}"))?
        {
            return Err("当前工作区处于人工验收保护期，禁止通过 MCP 执行写操作".into());
        }
        let (_, eff) = self.resolve_effective_policy(
            entry,
            repo_rel,
            None,
            gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
        )?;
        let perms_conflicted = eff
            .fields
            .get("permissions")
            .is_some_and(|f| f.conflict.is_some());
        if perms_conflicted
            || !eff
                .allowed
                .contains(&gitspace_domain::policy::Operation::McpEdit)
        {
            return Err("当前已激活策略不允许通过 MCP 修改工作区内容（需 mcp_edit 权限）".into());
        }
        Ok(())
    }

    pub(super) fn open_vault_only(&self, entry: &WorkspaceRef) -> Result<LocalVault, String> {
        match self
            .db
            .scoped(entry.clone())
            .inspect_vault(entry)
            .map_err(|e| format!("检查文档库失败 · {e}"))?
        {
            VaultStatus::Ready(v) => Ok(v),
            VaultStatus::Proposed(plan) => Err(format!(
                "工作区文档库尚未初始化（建议路径：{}），请先在 GitSpace 桌面端确认文档根",
                plan.path().display()
            )),
        }
    }

    /// 进程内 `Shelf` 与 `FileStamp`/目录时间戳快速缓存，命中时免除 `vault-index.lock` 与写事务。
    pub(super) fn open_vault_shelf(
        &self,
        entry: &WorkspaceRef,
    ) -> Result<(LocalVault, crate::Shelf), String> {
        let vault = self.open_vault_only(entry)?;
        let cache_key = (vault.data().to_path_buf(), entry.key);
        let now = std::time::Instant::now();
        if let Ok(guard) = mcp_shelf_cache().lock()
            && let Some((cached_at, shelf, dir_stamps)) = guard.get(&cache_key)
            && now.duration_since(*cached_at) < std::time::Duration::from_secs(2)
            && dir_stamps_unchanged(dir_stamps)
            && shelf_stamps_unchanged(shelf)
        {
            return Ok((vault, shelf.clone()));
        }
        let dir_stamps = collect_vault_dir_stamps(vault.root());
        let shelf = vault
            .refresh(None, false)
            .map_err(|e| format!("扫描文档库失败 · {e}"))?;
        if let Some(stamps) = dir_stamps
            && let Ok(mut guard) = mcp_shelf_cache().lock()
        {
            if guard.len() >= 16 {
                guard.retain(|_, (t, _, _)| {
                    now.duration_since(*t) < std::time::Duration::from_secs(10)
                });
            }
            guard.insert(cache_key, (now, shelf.clone(), stamps));
        }
        Ok((vault, shelf))
    }

    pub(super) fn open_vault_and_library(
        &self,
        entry: &WorkspaceRef,
    ) -> Result<(LocalVault, std::sync::Arc<Library>), String> {
        let (vault, shelf) = self.open_vault_shelf(entry)?;
        Ok((vault, shelf.library))
    }

    pub(super) fn read_profile(
        &self,
        entry: &WorkspaceRef,
    ) -> Result<gitspace_application::Registration, String> {
        self.db
            .read(entry)
            .map_err(|e| format!("读取工作区登记信息失败 · {e}"))
    }

    pub(super) fn tool_workspace_list(&self) -> Result<Value, String> {
        let catalog = self
            .db
            .load()
            .map_err(|e| format!("读取工作区目录失败 · {e}"))?;
        let active = self.db.effective_active_workspace(&catalog);
        let scope = self.current_scope();
        let mut items = Vec::with_capacity(catalog.workspaces.len());
        for entry in &catalog.workspaces {
            if Self::ensure_in_scope_for(&scope, entry, active, &catalog).is_err() {
                continue;
            }
            let scoped = self.db.scoped(entry.clone());
            let repo_count = scoped
                .read(entry)
                .map(|p| p.repositories.len())
                .unwrap_or(0);
            let vault_ready = matches!(scoped.inspect_vault(entry), Ok(VaultStatus::Ready(_)));
            let name = Self::workspace_short_name(&entry.root.path);
            items.push(json!({
                "id": entry.key.0.to_string(),
                "name": name,
                "root_path": entry.root.path.display().to_string(),
                "active": active == Some(entry.key),
                "repo_count": repo_count,
                "vault_ready": vault_ready,
            }));
        }
        let mut payload = json!({
            "workspaces": items,
            "total": items.len(),
            "scope_mode": scope.mode_name(),
        });
        if let Some(target) = scope.pinned_target()
            && let Some(obj) = payload.as_object_mut()
        {
            if let Some(locked_entry) = catalog
                .workspaces
                .iter()
                .find(|w| Self::matches_scope_target(w, target))
            {
                obj.insert(
                    "locked_workspace".into(),
                    json!({
                        "id": locked_entry.key.0.to_string(),
                        "name": Self::workspace_short_name(&locked_entry.root.path),
                    }),
                );
            }
            obj.insert(
                "scope_hint".into(),
                json!(
                    "当前常驻 MCP 会话已锁定单一工作区；若宿主客户端跨工作区复用同一 MCP 进程，请重启 MCP 服务，或在 GitSpace「设置 → MCP 与运维自动化 → 导出默认作用域模式」切至「多工作区（--allow-multi-workspace）」后重新同步配置并重启 MCP 服务。"
                ),
            );
        }
        Ok(payload)
    }

    pub(super) fn tool_workspace_overview(&self, args: &Value) -> Result<Value, String> {
        let (entry, active) = self.resolve_workspace(helpers::opt_str(args, "workspace"))?;
        let profile = self.read_profile(&entry)?;
        let ws_name = entry
            .root
            .path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| entry.root.path.display().to_string());
        let repos: Vec<Value> = profile
            .repositories
            .iter()
            .map(|co| {
                let rel = co.relative_path.display().to_string();
                let abs = entry.root.path.join(&co.relative_path);
                let display = if rel.is_empty() || rel == "." {
                    ws_name.clone()
                } else {
                    rel.clone()
                };
                json!({
                    "repo": rel,
                    "display_name": display,
                    "path": abs.display().to_string(),
                })
            })
            .collect();
        let (require_manual_project_approval, approval_policy_source, approval_policy_error) =
            match self.db.effective_manual_project_approval(entry.key) {
                Ok((flag, src)) => (flag, src, None),
                Err(e) => (
                    true,
                    format!("策略异常（已保护）：{e}"),
                    Some(e.to_string()),
                ),
            };
        let (workflow_mode, workflow_mode_source, workflow_mode_error) =
            match self.db.effective_workflow_mode(entry.key) {
                Ok((mode, src)) => (mode, src, None),
                Err(e) => (
                    gitspace_domain::policy::WorkflowMode::Lite,
                    format!("策略异常：{e}"),
                    Some(e.to_string()),
                ),
            };
        let (vault_ready, vault_root, req_counts, unified_counts, doc_counts) =
            match self.db.scoped(entry.clone()).inspect_vault(&entry) {
                Ok(VaultStatus::Ready(vault)) => {
                    let mut req_states: BTreeMap<String, usize> = BTreeMap::new();
                    let mut kinds: BTreeMap<&'static str, usize> = BTreeMap::new();
                    let mut unified = gitspace_domain::documents::RequirementCounts::default();
                    if let Ok(sources) = vault.collect(None, None) {
                        let lib = Library::assemble(entry.key, &sources);
                        let drafts = vault.notebook().map(|nb| nb.drafts).unwrap_or_default();
                        let all_wts = self.collect_all_worktrees_live(&entry);
                        let mut wt_counts: BTreeMap<String, usize> = BTreeMap::new();
                        let mut worktree_only_ids = std::collections::BTreeSet::new();
                        for page in lib.pages.values() {
                            match page.document.kind {
                                Kind::Requirement => {
                                    let id = &page.document.key.id;
                                    *kinds.entry("requirement").or_default() += 1;
                                    let st =
                                        page.document.state.clone().unwrap_or_else(|| "new".into());
                                    *req_states.entry(st).or_default() += 1;
                                    let cnt = all_wts
                                        .iter()
                                        .filter(|wt| {
                                            wt.owner_req_id.as_deref() == Some(id.as_str())
                                            || gitspace_domain::documents::matches_requirement_id(
                                                id,
                                                &wt.branch,
                                                Path::new(&wt.path),
                                            )
                                        })
                                        .count();
                                    if cnt > 0 {
                                        wt_counts.insert(id.clone(), cnt);
                                    }
                                }
                                Kind::Knowledge => *kinds.entry("knowledge").or_default() += 1,
                                Kind::Project => *kinds.entry("project").or_default() += 1,
                            }
                        }
                        for wt in &all_wts {
                            if let Some(id) = wt.owner_req_id.clone().or_else(|| {
                                helpers::extract_req_id(&wt.branch, Path::new(&wt.path))
                            }) && !lib.pages.contains_key(&id)
                            {
                                worktree_only_ids.insert(id);
                            }
                        }
                        unified = gitspace_application::work::count_requirements(
                            &lib.pages,
                            &drafts,
                            &wt_counts,
                            &worktree_only_ids,
                        );
                    }
                    (
                        true,
                        Some(vault.root().display().to_string()),
                        json!(req_states),
                        json!(unified),
                        json!(kinds),
                    )
                }
                _ => (false, None, json!({}), json!({}), json!({})),
            };
        let mut overview = json!({
            "id": entry.key.0.to_string(),
            "name": ws_name,
            "root_path": entry.root.path.display().to_string(),
            "active": active == Some(entry.key),
            "repos": repos,
            "vault_ready": vault_ready,
            "vault_root": vault_root,
            "require_manual_project_approval": require_manual_project_approval,
            "approval_policy_source": approval_policy_source,
            "workflow_mode": workflow_mode.key(),
            "workflow_mode_source": workflow_mode_source,
            "requirement_states": req_counts,
            "requirement_counts": unified_counts,
            "document_counts": doc_counts,
        });
        let workspace_prompt = self
            .resolve_effective_policy(&entry, ".", None, &[])
            .ok()
            .and_then(|(_, eff)| eff.mcp_prompt());
        if let Some(prompt) = workspace_prompt
            && let Some(obj) = overview.as_object_mut()
        {
            obj.insert("workspace_prompt".into(), json!(prompt));
        }
        if let Some(err) = approval_policy_error
            && let Some(obj) = overview.as_object_mut()
        {
            obj.insert("approval_policy_error".into(), json!(err));
        }
        if let Some(err) = workflow_mode_error
            && let Some(obj) = overview.as_object_mut()
        {
            obj.insert("workflow_mode_error".into(), json!(err));
        }
        Ok(overview)
    }
}

impl WorkspaceHandler for WorkspaceMcpHandler<'_> {
    fn invoke(&self, client: Uuid, name: &str, args: &Value) -> Result<Value, String> {
        let is_write = WorkspaceSession::is_write_tool(name);
        if !matches!(name, "workspace_list" | "workflow_guide_get") {
            let (entry, _) = self.resolve_workspace(helpers::opt_str(args, "workspace"))?;
            let raw_repo = helpers::opt_str(args, "repo")
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let repo_rel_owned = self
                .db
                .read(&entry)
                .ok()
                .and_then(|reg| {
                    if let Ok(co) = helpers::pick_repo(&reg.repositories, raw_repo) {
                        return Some(co.relative_path.display().to_string());
                    }
                    let want = raw_repo?;
                    let mut matches = reg.repositories.iter().filter(|co| {
                        co.relative_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n == want)
                    });
                    let first = matches.next()?;
                    if matches.next().is_some() {
                        return None;
                    }
                    Some(first.relative_path.display().to_string())
                })
                .or_else(|| raw_repo.map(str::to_owned));
            let repo_rel = repo_rel_owned.as_deref().unwrap_or(".");
            self.ensure_mcp_read_allowed(&entry, repo_rel)?;
            if is_write {
                if name != "ops_command_run" {
                    self.ensure_mcp_edit_allowed(&entry, repo_rel)?;
                }
                super::audit::check_workspace_audit_writable(self.db, entry.key)
                    .map_err(|e| e.to_string())?;
            }
        }
        let mut result = match name {
            "workspace_list" => self.tool_workspace_list(),
            "workspace_overview" => self.tool_workspace_overview(args),
            "workspace_refresh" => self.tool_workspace_refresh(args),
            "requirement_list" => self.tool_requirement_list(args),
            "requirement_get" => self.tool_requirement_get(args),
            "requirement_create" => self.tool_requirement_create(client, args),
            "requirement_set_state" => self.tool_requirement_set_state(client, args),
            "requirement_start" => self.tool_requirement_start(client, args),
            "requirement_set_tags" => self.tool_requirement_set_tags(client, args),
            "requirement_plan_draft" => self.tool_requirement_plan_draft(client, args),
            "doc_config_get" => self.tool_doc_config_get(args),
            "requirement_doc_list" => self.tool_requirement_doc_list(args),
            "requirement_doc_upsert" => self.tool_requirement_doc_upsert(client, args),
            "doc_search" => self.tool_doc_search(args),
            "doc_read" => self.tool_doc_read(args),
            "doc_upsert" => self.tool_doc_upsert(client, args),
            "worktree_list" => self.tool_worktree_list(args),
            "worktree_create" => self.tool_worktree_create(client, args),
            "repo_status" => self.tool_repo_status(args),
            "ops_command_list" => self.tool_ops_command_list(args),
            "ops_command_upsert" => self.tool_ops_command_upsert(client, args),
            "ops_command_set_state" => self.tool_ops_command_set_state(client, args),
            "ops_command_run" => self.tool_ops_command_run(client, args),
            "requirement_handoff_get" => self.tool_requirement_handoff_get(args),
            "requirement_handoff_compact" => self.tool_requirement_handoff_compact(client, args),
            "requirement_version_history" => self.tool_requirement_version_history(args),
            "requirement_version_record" => self.tool_requirement_version_record(client, args),
            "checkpoint_create" => self.tool_checkpoint_create(client, args),
            "checkpoint_list" => self.tool_checkpoint_list(args),
            "checkpoint_diff" => self.tool_checkpoint_diff(args),
            "requirement_asset_attach" => self.tool_requirement_asset_attach(client, args),
            "git_sync_status" => self.tool_git_sync_status(args),
            "git_diff_summary" => self.tool_git_diff_summary(args),
            "git_log_recent" => self.tool_git_log_recent(args),
            "cicd_change_plan"
            | "cicd_change_apply"
            | "cicd_execution_plan"
            | "cicd_run_get"
            | "cicd_resume_plan" => self.tool_cicd_detail(client, name, args),
            "cicd_status" => self.tool_cicd_status(args),
            "cicd_run_logs" => self.tool_cicd_run_logs(args),
            _ => Err(format!("未知工具：{name}")),
        };
        if is_write {
            invalidate_mcp_shelf_cache();
        }
        if let Ok(ref val) = result {
            let scopes: Option<&[&str]> = match name {
                "worktree_create" => {
                    if val["lifecycle_transitioned"].as_bool() == Some(true) {
                        Some(&["work", "documents", "git", "ops"])
                    } else {
                        Some(&["work", "git", "ops"])
                    }
                }
                "requirement_start" => {
                    (val["transitioned"].as_bool() == Some(true)).then_some(&["work", "documents"])
                }
                "checkpoint_create" => Some(&["work", "git"]),
                "cicd_change_apply" => Some(&["ops"]),
                "ops_command_run" => Some(&["git", "ops"]),
                "ops_command_upsert" | "ops_command_set_state" => Some(&["ops", "git"]),
                "requirement_create"
                | "requirement_set_state"
                | "requirement_set_tags"
                | "requirement_plan_draft"
                | "requirement_doc_upsert"
                | "requirement_handoff_compact"
                | "requirement_version_record"
                | "requirement_asset_attach" => Some(&["work", "documents"]),
                // `doc_upsert` 已在处理器内部携变更路径发出刷新信号，避免二次递增覆盖 `paths`。
                _ => None,
            };
            if let Some(scopes) = scopes
                && let Some(ws_str) = val["workspace"].as_str()
                && let Ok(uuid) = Uuid::parse_str(ws_str)
            {
                let repo_hint = helpers::opt_str(args, "repo").or_else(|| val["repo"].as_str());
                let doc_paths: Vec<&str> = if scopes.contains(&"documents") {
                    ["path", "original_path", "requirement_path"]
                        .into_iter()
                        .filter_map(|k| val[k].as_str())
                        .filter(|s| !s.trim().is_empty())
                        .collect()
                } else {
                    Vec::new()
                };
                if let Err(err) = self.db.emit_refresh_signal_with_paths(
                    WorkspaceKey(uuid),
                    scopes,
                    repo_hint,
                    Some(name),
                    &doc_paths,
                ) && let Ok(Value::Object(ref mut map)) = result
                {
                    map.insert(
                        "refresh_warning".into(),
                        json!(format!(
                            "刷新信号写入失败，桌面端将在后续扫描时补偿 · {err}"
                        )),
                    );
                }
            }
        }
        result
    }
}

impl WorkspaceMcpHandler<'_> {
    fn tool_workspace_refresh(&self, args: &Value) -> Result<Value, String> {
        let (entry, _) = self.resolve_workspace(helpers::opt_str(args, "workspace"))?;
        let mut scopes: Vec<&str> = Vec::new();
        if let Some(raw_arr) = args.get("scopes") {
            let arr = raw_arr
                .as_array()
                .ok_or_else(|| "参数 scopes 必须是字符串数组".to_owned())?;
            for item in arr {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .ok_or_else(|| "参数 scopes 元素必须是字符串".to_owned())?;
                if !matches!(s, "git" | "work" | "documents" | "ops" | "all") {
                    return Err(format!(
                        "不支持的刷新范围 '{s}'，仅允许 git / work / documents / ops / all"
                    ));
                }
                if !scopes.contains(&s) {
                    scopes.push(s);
                }
            }
        }
        if scopes.is_empty() {
            scopes.push("git");
        }
        let repo = helpers::opt_str(args, "repo")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let reason = helpers::opt_str(args, "reason")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let sig = self
            .db
            .emit_refresh_signal(entry.key, &scopes, repo, reason)
            .map_err(|e| format!("写入刷新信号失败 · {e}"))?;
        invalidate_mcp_shelf_cache();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "seq": sig.seq,
            "updated_at_ms": sig.updated_at_ms,
            "scopes": sig.scopes,
            "repo": sig.repo,
            "reason": sig.reason,
            "notified": true,
        }))
    }
}

type McpShelfCacheKey = (std::path::PathBuf, WorkspaceKey);
type McpShelfCacheEntry = (
    std::time::Instant,
    crate::Shelf,
    Vec<(std::path::PathBuf, i128)>,
);
type McpShelfCacheMap = BTreeMap<McpShelfCacheKey, McpShelfCacheEntry>;

fn mcp_shelf_cache() -> &'static std::sync::Mutex<McpShelfCacheMap> {
    static SHELF_CACHE: std::sync::OnceLock<std::sync::Mutex<McpShelfCacheMap>> =
        std::sync::OnceLock::new();
    SHELF_CACHE.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()))
}

/// 主动清空 MCP 进程内文档库 `Shelf` 缓存（写操作或显式刷新后调用）。
pub(super) fn invalidate_mcp_shelf_cache() {
    if let Ok(mut guard) = mcp_shelf_cache().lock() {
        guard.clear();
    }
}

/// 递归采集文档库目录的 `mtime_ns` 快照（跳过 `.git`/`node_modules`/`target`，最多 256 个目录）。
/// 用于探测缓存期间外部新增或删除文档文件。
fn collect_vault_dir_stamps(root: &Path) -> Option<Vec<(std::path::PathBuf, i128)>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if out.len() >= 256 {
            return None;
        }
        let meta = dir.symlink_metadata().ok()?;
        if !meta.is_dir() {
            continue;
        }
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i128);
        out.push((dir.clone(), mtime_ns));
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return None;
        };
        for ent in entries.flatten() {
            let name = ent.file_name();
            if matches!(
                name.to_str(),
                Some(".git" | "node_modules" | "target" | ".worktree" | ".worktrees")
            ) {
                continue;
            }
            if ent.file_type().is_ok_and(|ft| ft.is_dir()) {
                stack.push(ent.path());
            }
        }
    }
    Some(out)
}

fn dir_stamps_unchanged(stamps: &[(std::path::PathBuf, i128)]) -> bool {
    for (path, expected_ns) in stamps {
        let Ok(meta) = path.symlink_metadata() else {
            return false;
        };
        if !meta.is_dir() {
            return false;
        }
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i128);
        if mtime_ns != *expected_ns {
            return false;
        }
    }
    true
}

/// 判断 JSON-RPC 请求是否可安全与其他只读请求并发执行。
fn is_readonly_mcp_request(msg: &Value) -> bool {
    match msg.get("method").and_then(Value::as_str) {
        Some("tools/list") | Some("resources/list") => true,
        Some("tools/call") => msg
            .get("params")
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .is_some_and(|n| !WorkspaceSession::is_write_tool(n)),
        _ => false,
    }
}

/// 有序响应写出缓冲区（并发只读请求按 `seq` 顺序立即刷新连续完成的响应）。
struct OrderedMcpOut<W: Write> {
    next_seq: u64,
    pending: BTreeMap<u64, Option<Value>>,
    out: W,
}

impl<W: Write> OrderedMcpOut<W> {
    fn complete(&mut self, seq: u64, resp: Option<Value>) -> io::Result<()> {
        self.pending.insert(seq, resp);
        while let Some(item) = self.pending.remove(&self.next_seq) {
            self.next_seq += 1;
            if let Some(val) = item {
                write_mcp_reply_unlocked(&mut self.out, &val)?;
            }
        }
        Ok(())
    }
}

/// 写出单条 JSON-RPC 响应并立即 flush（调用方须已持有输出互斥锁）。
fn write_mcp_reply_unlocked(out: &mut impl Write, resp: &Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(resp)?;
    if bytes.len() > MAX_OUTPUT_LINE {
        bytes = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": resp["id"],
            "error": { "code": -32000, "message": "Response exceeds size limit" },
        }))?;
    }
    bytes.push(b'\n');
    out.write_all(&bytes)?;
    out.flush()
}

/// 核验已缓存 `Shelf` 中全部文件的 `(size, mtime_ns)` 与磁盘一致（零正文读取）。
fn shelf_stamps_unchanged(shelf: &crate::Shelf) -> bool {
    for (path, stamp) in &shelf.stamps {
        let Ok(meta) = path.symlink_metadata() else {
            return false;
        };
        if !meta.is_file() || meta.len() != stamp.size {
            return false;
        }
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i128);
        if mtime_ns != stamp.modified_ns {
            return false;
        }
    }
    true
}

/// 读线程向主循环投递的 JSON-RPC 原始输入帧或终止状态。
enum ReaderMsg {
    Line(Vec<u8>),
    Eof,
    Err(io::Error),
}

/// 启动工作区级 MCP JSON-RPC 服务循环（默认 `ActiveOnly` 隔离；支持 MCP `roots/list`、首次参数锁区、只读并发 ≤4、写与控制请求因果屏障）。
pub fn serve_workspace(
    db: &LocalRegistry,
    input: impl BufRead + Send,
    out: impl Write + Send,
) -> io::Result<()> {
    serve_workspace_with_scope(db, WorkspaceMcpScope::ActiveOnly, input, out)
}

/// 以显式多工作区兼容模式启动 MCP 服务循环。
pub fn serve_workspace_multi(
    db: &LocalRegistry,
    input: impl BufRead + Send,
    out: impl Write + Send,
) -> io::Result<()> {
    serve_workspace_with_scope(db, WorkspaceMcpScope::MultiWorkspace, input, out)
}

/// 按指定工作区作用域启动工作区级 MCP JSON-RPC 服务循环。
pub fn serve_workspace_with_scope(
    db: &LocalRegistry,
    scope: WorkspaceMcpScope,
    input: impl BufRead + Send,
    out: impl Write + Send,
) -> io::Result<()> {
    serve_workspace_with_scope_and_timeout(db, scope, input, out, ROOTS_LIST_TIMEOUT)
}

/// 按指定作用域及 `roots/list` 等待超时启动 MCP 服务循环（供单测缩短超时时长）。
fn serve_workspace_with_scope_and_timeout(
    db: &LocalRegistry,
    scope: WorkspaceMcpScope,
    mut input: impl BufRead + Send,
    out: impl Write + Send,
    roots_timeout: Duration,
) -> io::Result<()> {
    const MAX_IN_FLIGHT: usize = 4;
    let mut session = WorkspaceSession::new();
    let handler = WorkspaceMcpHandler::new(db, scope);
    let out_state = std::sync::Mutex::new(OrderedMcpOut {
        next_seq: 0,
        pending: BTreeMap::new(),
        out,
    });
    let slots = (std::sync::Mutex::new(0usize), std::sync::Condvar::new());
    let (tx, rx) = mpsc::sync_channel::<ReaderMsg>(32);
    let mut buffered: VecDeque<Vec<u8>> = VecDeque::new();
    let mut eof = false;
    let mut roots_probed = false;
    let mut seq = 0u64;
    let mut first_err: Option<io::Error> = None;
    let err_slot = std::sync::Mutex::new(None::<io::Error>);
    std::thread::scope(|tscope| {
        tscope.spawn(move || {
            let mut raw = Vec::new();
            loop {
                raw.clear();
                match (&mut input)
                    .take(MAX_INPUT_LINE)
                    .read_until(b'\n', &mut raw)
                {
                    Ok(0) => {
                        let _ = tx.send(ReaderMsg::Eof);
                        break;
                    }
                    Ok(_) if !raw.ends_with(b"\n") => {
                        let _ = tx.send(ReaderMsg::Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "MCP 输入行超过上限或缺少换行符",
                        )));
                        break;
                    }
                    Ok(_) => {
                        if tx.send(ReaderMsg::Line(raw.clone())).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(ReaderMsg::Err(e));
                        break;
                    }
                }
            }
        });

        let wait_in_flight_zero = || {
            let mut active = slots.0.lock().unwrap_or_else(|e| e.into_inner());
            while *active > 0 {
                active = slots.1.wait(active).unwrap_or_else(|e| e.into_inner());
            }
        };

        let probe_client_roots =
            |session: &mut WorkspaceSession,
             seq: &mut u64,
             buffered: &mut VecDeque<Vec<u8>>,
             eof: &mut bool,
             first_err: &mut Option<io::Error>| {
                if !handler.accepts_root_binding() {
                    return;
                }
                let (_, req) = session.build_roots_list_request();
                let req_seq = *seq;
                *seq += 1;
                {
                    let mut st = out_state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Err(e) = st.complete(req_seq, Some(req)) {
                        *first_err = Some(e);
                        return;
                    }
                }
                let deadline = Instant::now() + roots_timeout;
                loop {
                    let now = Instant::now();
                    let Some(remaining) = deadline.checked_duration_since(now) else {
                        break;
                    };
                    if remaining.is_zero() {
                        break;
                    }
                    match rx.recv_timeout(remaining) {
                        Ok(ReaderMsg::Line(line)) => {
                            let trimmed = line.trim_ascii();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if let Ok(val) = serde_json::from_slice::<Value>(trimmed)
                                && WorkspaceSession::is_server_response(&val)
                            {
                                if let Some(res) = session.parse_roots_response(&val) {
                                    if let Ok(uris) = res {
                                        handler.apply_client_roots(&uris);
                                    }
                                    break;
                                }
                                // 忽略过期或无关服务端响应 ID，继续等待当前挂起请求。
                                continue;
                            }
                            buffered.push_back(line);
                        }
                        Ok(ReaderMsg::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                            *eof = true;
                            break;
                        }
                        Ok(ReaderMsg::Err(e)) => {
                            *first_err = Some(e);
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                    }
                }
            };

        loop {
            if first_err.is_some() {
                break;
            }
            let buf = if let Some(queued) = buffered.pop_front() {
                queued
            } else if eof {
                break;
            } else {
                match rx.recv() {
                    Ok(ReaderMsg::Line(line)) => line,
                    Ok(ReaderMsg::Eof) | Err(_) => {
                        eof = true;
                        continue;
                    }
                    Ok(ReaderMsg::Err(e)) => {
                        first_err = Some(e);
                        break;
                    }
                }
            };
            let trimmed = buf.trim_ascii();
            if trimmed.is_empty() {
                continue;
            }
            let my_seq = seq;
            seq += 1;
            let msg = match serde_json::from_slice::<Value>(trimmed) {
                Ok(msg) => msg,
                Err(_) => {
                    let err_resp = json!({
                        "jsonrpc": "2.0",
                        "id": null,
                        "error": { "code": -32700, "message": "Parse error" },
                    });
                    let mut st = out_state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Err(e) = st.complete(my_seq, Some(err_resp)) {
                        first_err = Some(e);
                        break;
                    }
                    continue;
                }
            };
            let is_server_resp = WorkspaceSession::is_server_response(&msg);
            let is_initialized = WorkspaceSession::is_initialized_notification(&msg);
            let is_roots_changed = WorkspaceSession::is_roots_list_changed_notification(&msg);
            let is_tools_call = msg.get("method").and_then(Value::as_str) == Some("tools/call");
            let needs_roots_probe = handler.accepts_root_binding()
                && session.client_supports_roots()
                && !roots_probed
                && is_tools_call;
            let tool_name = msg
                .get("params")
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str);
            let might_auto_pin = handler.is_unpinned_active_only()
                && is_tools_call
                && !matches!(tool_name, Some("workspace_list" | "workflow_guide_get"));
            let use_barrier = !is_readonly_mcp_request(&msg)
                || is_server_resp
                || needs_roots_probe
                || might_auto_pin;

            if use_barrier {
                // 因果屏障：等待此前全部在途只读请求完成后，再串行执行控制/写入/锁区请求并清空文档缓存。
                wait_in_flight_zero();
                if is_server_resp {
                    if let Some(Ok(uris)) = session.parse_roots_response(&msg) {
                        handler.apply_client_roots(&uris);
                    }
                    let mut st = out_state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Err(e) = st.complete(my_seq, None) {
                        first_err = Some(e);
                        break;
                    }
                    continue;
                }
                if needs_roots_probe {
                    // 先释放当前 `my_seq` 槽位，确保 `probe_client_roots` 的 `roots/list` 能立即刷出而不被 `OrderedMcpOut` 挂起。
                    {
                        let mut st = out_state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Err(e) = st.complete(my_seq, None) {
                            first_err = Some(e);
                            break;
                        }
                    }
                    roots_probed = true;
                    probe_client_roots(
                        &mut session,
                        &mut seq,
                        &mut buffered,
                        &mut eof,
                        &mut first_err,
                    );
                    if first_err.is_some() {
                        break;
                    }
                    let call_seq = seq;
                    seq += 1;
                    let resp = session.handle(&msg, &handler);
                    let mut st = out_state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Err(e) = st.complete(call_seq, resp) {
                        first_err = Some(e);
                        break;
                    }
                    continue;
                }
                let resp = session.handle(&msg, &handler);
                if !is_readonly_mcp_request(&msg) {
                    invalidate_mcp_shelf_cache();
                }
                {
                    let mut st = out_state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Err(e) = st.complete(my_seq, resp) {
                        first_err = Some(e);
                        break;
                    }
                }
                if handler.accepts_root_binding()
                    && session.client_supports_roots()
                    && (is_initialized || is_roots_changed)
                {
                    roots_probed = true;
                    probe_client_roots(
                        &mut session,
                        &mut seq,
                        &mut buffered,
                        &mut eof,
                        &mut first_err,
                    );
                }
                continue;
            }
            // 只读请求有界并发派发（≤4），消除慢只读查询队头阻塞，响应按原始 `seq` 有序写出。
            {
                let mut active = slots.0.lock().unwrap_or_else(|e| e.into_inner());
                while *active >= MAX_IN_FLIGHT {
                    active = slots.1.wait(active).unwrap_or_else(|e| e.into_inner());
                }
                *active += 1;
            }
            let mut session_copy = session.clone();
            let handler_ref = &handler;
            let out_ref = &out_state;
            let slots_ref = &slots;
            let err_ref = &err_slot;
            tscope.spawn(move || {
                let resp = session_copy.handle(&msg, handler_ref);
                {
                    let mut st = out_ref.lock().unwrap_or_else(|e| e.into_inner());
                    if let Err(e) = st.complete(my_seq, resp)
                        && let Ok(mut slot) = err_ref.lock()
                        && slot.is_none()
                    {
                        *slot = Some(e);
                    }
                }
                let mut active = slots_ref.0.lock().unwrap_or_else(|e| e.into_inner());
                *active = active.saturating_sub(1);
                slots_ref.1.notify_all();
            });
        }
        drop(rx);
    });
    if let Some(e) = first_err {
        return Err(e);
    }
    if let Ok(mut slot) = err_slot.lock()
        && let Some(e) = slot.take()
    {
        return Err(e);
    }
    Ok(())
}

/// 无窗口常驻工作区级 MCP 标准输入输出入口（`--mcp-workspace`，默认 `ActiveOnly`）。
pub fn workspace_stdio() -> io::Result<()> {
    workspace_stdio_with_scope(WorkspaceMcpScope::ActiveOnly)
}

/// 按指定作用域启动无窗口工作区级 MCP 标准输入输出入口（默认 `ActiveOnly` 时自动按进程 `cwd` 隔离绑定）。
pub fn workspace_stdio_with_scope(scope: WorkspaceMcpScope) -> io::Result<()> {
    let db = LocalRegistry::for_user()?;
    let cwd = std::env::current_dir().ok();
    let effective_scope = resolve_stdio_scope(&db, scope, cwd.as_deref());
    serve_workspace_with_scope(
        &db,
        effective_scope,
        io::BufReader::new(io::stdin()),
        io::stdout(),
    )
}
