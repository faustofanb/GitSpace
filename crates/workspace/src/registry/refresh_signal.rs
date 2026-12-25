//! 工作区级外部轻量刷新信号（`<workspace_uid>/refresh-signal.json`）的读写与原子合并逻辑。

use super::*;

/// 单条带单调序号的外部刷新路径记录（有界环形缓冲，防止连续写覆盖路径）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshPathEvent {
    /// 发出该路径变更的刷新序号。
    pub seq: u64,
    /// 文档相对路径。
    pub path: String,
}

/// 外部工具（如 MCP 客户端）向桌面端发送的轻量工作区刷新信号（存储于 `<workspace_uid>/refresh-signal.json`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRefreshSignal {
    /// 信号结构版本（当前固定为 `1`）。
    pub schema_version: u32,
    /// 工作区内单调递增的信号序号。
    pub seq: u64,
    /// 写入时间戳（Unix 毫秒）。
    pub updated_at_ms: u64,
    /// 建议刷新的视图范围（`git` / `work` / `documents` / `ops` / `all`）。
    #[serde(default)]
    pub scopes: Vec<String>,
    /// 各刷新范围最近一次被触达的单调序号（合并写入时保留其他范围历史序号不丢失）。
    #[serde(default)]
    pub scope_seqs: BTreeMap<String, u64>,
    /// 最近变更路径的有界环形记录（最多保留 64 条）。
    #[serde(default)]
    pub recent_paths: Vec<RefreshPathEvent>,
    /// 可选目标仓库相对路径或工作树路径提示。
    #[serde(default)]
    pub repo: Option<String>,
    /// 可选简短触发原因。
    #[serde(default)]
    pub reason: Option<String>,
    /// 可选发生变更的文档相对路径列表（供桌面端精准增量刷新）。
    #[serde(default)]
    pub paths: Vec<String>,
}

impl LocalRegistry {
    /// 读取指定工作区最新的外部刷新信号；目录或文件缺失、版本不兼容时返回 `Ok(None)`。
    pub fn load_refresh_signal(
        &self,
        key: WorkspaceKey,
    ) -> io::Result<Option<WorkspaceRefreshSignal>> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.folder(key);
        if require_directory(&dir).is_err() {
            return Ok(None);
        }
        match read_json::<WorkspaceRefreshSignal>(&dir.join("refresh-signal.json")) {
            Ok(sig) if sig.schema_version == 1 => Ok(Some(sig)),
            Ok(_) => Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// 原子递增并写入指定工作区的外部刷新信号（写入应用数据目录，不污染业务仓库）。
    pub fn emit_refresh_signal(
        &self,
        key: WorkspaceKey,
        scopes: &[&str],
        repo: Option<&str>,
        reason: Option<&str>,
    ) -> io::Result<WorkspaceRefreshSignal> {
        self.emit_refresh_signal_with_paths(key, scopes, repo, reason, &[])
    }

    /// 原子递增并写入带变更文档相对路径清单的外部刷新信号，供桌面端增量刷新或触发编辑态警示。
    pub fn emit_refresh_signal_with_paths(
        &self,
        key: WorkspaceKey,
        scopes: &[&str],
        repo: Option<&str>,
        reason: Option<&str>,
        paths: &[&str],
    ) -> io::Result<WorkspaceRefreshSignal> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let _guard = self.lock_refresh_signal(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let prev = match read_json::<WorkspaceRefreshSignal>(&dir.join("refresh-signal.json")) {
            Ok(sig) if sig.schema_version == 1 => Some(sig),
            _ => None,
        };
        let prev_seq = prev.as_ref().map_or(0, |s| s.seq);
        let new_seq = prev_seq.saturating_add(1);
        let mut normalized_scopes: Vec<String> = Vec::new();
        for s in scopes {
            let trimmed = s.trim();
            if !trimmed.is_empty() && !normalized_scopes.iter().any(|x| x == trimmed) {
                normalized_scopes.push(trimmed.to_owned());
            }
        }
        if normalized_scopes.is_empty() {
            normalized_scopes.push("git".to_owned());
        }
        let mut scope_seqs = prev
            .as_ref()
            .map(|s| s.scope_seqs.clone())
            .unwrap_or_default();
        for s in &normalized_scopes {
            if s == "all" {
                for target in ["git", "work", "documents", "ops", "all"] {
                    scope_seqs.insert(target.to_owned(), new_seq);
                }
            } else {
                scope_seqs.insert(s.clone(), new_seq);
            }
        }
        let normalized_paths: Vec<String> = paths
            .iter()
            .map(|p| p.trim())
            .filter(|p| !p.is_empty() && p.len() <= 240)
            .take(64)
            .map(ToOwned::to_owned)
            .collect();
        let mut recent_paths = prev.map(|s| s.recent_paths).unwrap_or_default();
        for p in &normalized_paths {
            recent_paths.push(RefreshPathEvent {
                seq: new_seq,
                path: p.clone(),
            });
        }
        if recent_paths.len() > 64 {
            let drop_n = recent_paths.len() - 64;
            recent_paths.drain(0..drop_n);
        }
        let updated_at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let sig = WorkspaceRefreshSignal {
            schema_version: 1,
            seq: new_seq,
            updated_at_ms,
            scopes: normalized_scopes,
            scope_seqs,
            recent_paths,
            repo: repo
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            reason: reason
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            paths: normalized_paths,
        };
        write_json(&dir.join("refresh-signal.json"), &sig, true)?;
        Ok(sig)
    }
}
