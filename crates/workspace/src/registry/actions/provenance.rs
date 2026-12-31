//! 进行中 Git 操作归属登记、只读归属标注与冲突策略守卫。

use super::*;

/// 单个检出由 GitSpace 发起或用户确认接管的进行中操作归属登记（存放在应用数据目录，绝不写入仓库或 `.git`）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct OpProvenanceEntry {
    operation: String,
    #[serde(default)]
    kind: Option<gitspace_domain::history::GitOperationKind>,
    #[serde(default)]
    head_oid: Option<String>,
    #[serde(default)]
    source_oid: Option<String>,
    #[serde(default)]
    taken_over: bool,
    started_at: u64,
}

/// 工作区级 Git 进行中操作归属文件。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct OpProvenanceFile {
    schema_version: u32,
    #[serde(default)]
    entries: BTreeMap<PathBuf, OpProvenanceEntry>,
}

/// 规范化 `git_dir` 路径作为归属登记键。
pub(in crate::registry) fn canonical_git_dir(git_dir: &Path) -> PathBuf {
    git_dir
        .canonicalize()
        .unwrap_or_else(|_| git_dir.to_path_buf())
}

/// 判断已登记的操作类型与实际观测到的 Git 进行中操作类型是否兼容。
pub(super) fn compatible_kind(
    recorded: gitspace_domain::history::GitOperationKind,
    active: gitspace_domain::history::GitOperationKind,
) -> bool {
    use gitspace_domain::history::GitOperationKind::*;
    match recorded {
        Rebase | RebaseApply => matches!(active, Rebase | RebaseApply),
        Merge => active == Merge,
        CherryPick => matches!(active, CherryPick | Sequencer),
        Revert => matches!(active, Revert | Sequencer),
        Sequencer => matches!(active, Sequencer | CherryPick | Revert),
        Bisect => active == Bisect,
    }
}

/// 判断归属记录（含历史中文标签记录）与当前 `.git` 中观测到的进行中操作类型是否兼容。
pub(super) fn compatible_provenance(
    git_dir: &Path,
    entry: &OpProvenanceEntry,
    active_kind: gitspace_domain::history::GitOperationKind,
) -> bool {
    use gitspace_domain::history::GitOperationKind::*;
    if let Some(recorded_kind) = entry.kind {
        // 单次操作来源稳定。序列执行和变基可能推进提交，不以第一笔来源判断整个序列。
        if matches!(active_kind, CherryPick | Revert | Merge)
            && !git_dir.join("sequencer").is_dir()
            && let Some(expected) = entry.source_oid.as_deref()
            && gitspace_git::history::single_operation_source(git_dir, active_kind)
                .as_ref()
                .map(Oid::as_str)
                != Some(expected)
        {
            return false;
        }
        return compatible_kind(recorded_kind, active_kind);
    }
    match entry.operation.trim() {
        "pull" | "拉取" => matches!(active_kind, Rebase | RebaseApply | Merge),
        other => gitspace_domain::history::GitOperationKind::from_legacy_label(other)
            .is_some_and(|k| compatible_kind(k, active_kind)),
    }
}

/// 将稳定操作枚举映射为用于策略白名单校验的 `GitAction`。
pub(super) fn operation_kind_to_git_action(
    git_dir: &Path,
    kind: gitspace_domain::history::GitOperationKind,
) -> gitspace_domain::history::GitAction {
    use gitspace_domain::history::GitOperationKind::*;
    match kind {
        Rebase | RebaseApply => gitspace_domain::history::GitAction::Rebase,
        Merge => gitspace_domain::history::GitAction::Merge,
        Revert => gitspace_domain::history::GitAction::Revert,
        CherryPick => gitspace_domain::history::GitAction::Pick,
        Sequencer => {
            let todo = git_dir.join("sequencer/todo");
            let is_revert = std::fs::read_to_string(&todo)
                .ok()
                .and_then(|txt| {
                    txt.lines()
                        .map(str::trim)
                        .find(|l| !l.is_empty() && !l.starts_with('#'))
                        .map(|l| l == "revert" || l.starts_with("revert "))
                })
                .unwrap_or(false);
            if is_revert {
                gitspace_domain::history::GitAction::Revert
            } else {
                Pick
            }
        }
        Bisect => Switch,
    }
}

impl LocalWorkspace {
    /// 操作归属登记文件路径（按检出分片存于应用数据目录，避免多仓并发覆盖，绝不写入仓库或 `.git`）。
    pub(super) fn provenance_path(&self, co: &CheckoutIdentity) -> PathBuf {
        let key = Fingerprint::of(&canonical_git_dir(&co.git_dir))
            .map(|fp| fp.0)
            .unwrap_or_else(|_| "default".to_owned());
        self.registry
            .folder(co.repo.workspace)
            .join(format!("git-op-provenance-{key}.json"))
    }

    /// 登记本检出由 GitSpace 发起或用户接管的进行中操作归属（兼容历史字段）。
    pub(super) fn record_op_provenance_entry(
        &self,
        co: &CheckoutIdentity,
        operation_key: &str,
        kind: Option<gitspace_domain::history::GitOperationKind>,
        head_oid: Option<&str>,
        source_oid: Option<&str>,
        taken_over: bool,
    ) -> io::Result<()> {
        let path = self.provenance_path(co);
        let mut file = match read_json::<OpProvenanceFile>(&path) {
            Ok(v) if v.schema_version == 1 => v,
            Ok(_) | Err(_) => OpProvenanceFile {
                schema_version: 1,
                entries: BTreeMap::new(),
            },
        };
        let started_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        file.entries.retain(|git_dir, _| git_dir.exists());
        const MAX_PROVENANCE_ENTRIES: usize = 128;
        file.entries.insert(
            canonical_git_dir(&co.git_dir),
            OpProvenanceEntry {
                operation: operation_key.to_owned(),
                kind,
                head_oid: head_oid.map(str::to_owned),
                source_oid: source_oid.map(str::to_owned),
                taken_over,
                started_at,
            },
        );
        if file.entries.len() > MAX_PROVENANCE_ENTRIES {
            let mut order: Vec<(u64, PathBuf)> = file
                .entries
                .iter()
                .map(|(p, e)| (e.started_at, p.clone()))
                .collect();
            order.sort_unstable_by_key(|row| std::cmp::Reverse(row.0));
            for (_, p) in order.into_iter().skip(MAX_PROVENANCE_ENTRIES) {
                file.entries.remove(&p);
            }
        }
        write_json(&path, &file, true)
    }

    /// 供单测兼容登记本检出操作归属。
    #[cfg(test)]
    pub(super) fn record_op_provenance(
        &self,
        co: &CheckoutIdentity,
        action_label: &str,
    ) -> io::Result<()> {
        let kind = gitspace_domain::history::GitOperationKind::from_legacy_label(action_label);
        self.record_op_provenance_entry(co, action_label, kind, None, None, false)
    }

    /// 读取本检出当前记录的操作归属条目。
    pub(super) fn provenance_entry(&self, co: &CheckoutIdentity) -> Option<OpProvenanceEntry> {
        let path = self.provenance_path(co);
        let file = read_json::<OpProvenanceFile>(&path).ok()?;
        if file.schema_version != 1 {
            return None;
        }
        let key = canonical_git_dir(&co.git_dir);
        file.entries.get(&key).cloned()
    }

    /// 清理本检出已结束的进行中操作归属登记（静默容错）。
    pub(super) fn clear_op_provenance(&self, co: &CheckoutIdentity) {
        let path = self.provenance_path(co);
        let Ok(mut file) = read_json::<OpProvenanceFile>(&path) else {
            return;
        };
        if file.schema_version != 1 {
            return;
        }
        let key = canonical_git_dir(&co.git_dir);
        if file.entries.remove(&key).is_some() {
            let _ = write_json(&path, &file, true);
        }
    }

    /// 核对当前检测到的进行中操作类型是否归属 GitSpace 或已由用户确认接管（锁文件恒返回 `false`）。
    pub(crate) fn is_op_kind_owned_by_gitspace(
        &self,
        co: &CheckoutIdentity,
        active_kind: gitspace_domain::history::GitOperationKind,
    ) -> bool {
        self.provenance_entry(co)
            .is_some_and(|entry| compatible_provenance(&co.git_dir, &entry, active_kind))
    }

    /// 核对当前检测到的进行中操作状态标签是否确由 GitSpace 发起（`index.lock` 恒视为外部占用）。
    pub(crate) fn is_op_owned_by_gitspace(&self, co: &CheckoutIdentity, active_op: &str) -> bool {
        if active_op == "索引被锁定" {
            return false;
        }
        let Some(kind) = gitspace_domain::history::GitOperationKind::from_legacy_label(active_op)
        else {
            return false;
        };
        self.is_op_kind_owned_by_gitspace(co, kind)
    }

    /// 按归属记录为 `Status` 标注 `operation_external` 与 `taken_over`（存在锁文件时绝不清理归属记录）。
    pub(crate) fn annotate_operation_ownership(
        &self,
        co: &CheckoutIdentity,
        status: &mut gitspace_domain::history::Status,
    ) {
        let has_lock = status
            .operation_detail
            .as_ref()
            .and_then(|d| d.lock.as_ref())
            .is_some()
            || status.operation.as_deref() == Some("索引被锁定");
        if let Some(kind) = status.operation_kind {
            if has_lock {
                status.operation_external = true;
                return;
            }
            if let Some(entry) = self.provenance_entry(co)
                && compatible_provenance(&co.git_dir, &entry, kind)
            {
                status.operation_external = false;
                if let Some(detail) = status.operation_detail.as_mut() {
                    detail.taken_over = entry.taken_over;
                }
            } else {
                status.operation_external = true;
            }
            return;
        }
        if has_lock {
            status.operation_external = true;
            return;
        }
        match status.operation.as_deref() {
            None => {
                // 只读快照路径禁止无锁改写磁盘归属记录；清理仅在持锁写事务中执行。
                status.operation_external = false;
            }
            Some(op) => {
                status.operation_external = !self.is_op_owned_by_gitspace(co, op);
            }
        }
    }

    /// 解析当前检出所属物理仓主登记的相对路径名、全局默认层与活动策略。
    pub(super) fn checkout_policy_context(
        &self,
        co: &CheckoutIdentity,
    ) -> io::Result<(
        String,
        gitspace_domain::discovery::Layer,
        gitspace_domain::policy::Policy,
    )> {
        let entry = self.catalog.find(co.repo.workspace)?;
        let profile = self.registry.read(entry)?;
        let primary_co = profile
            .repositories
            .into_iter()
            .find(|r| r.repo == co.repo)
            .ok_or_else(|| io::Error::other("所选仓尚未在本区登记"))?;
        let primary_name = primary_co
            .relative_path
            .to_str()
            .ok_or_else(|| io::Error::other("仓名无法表示"))?
            .to_owned();
        let inputs = self.registry.inputs(co.repo.workspace, Source::Active)?;
        Ok((primary_name, inputs.global, inputs.active))
    }

    /// 冲突写入锁内归属守卫：必须在持有 `repo_lock` 后核对外部锁与进行中操作归属。
    pub(super) fn check_conflict_write_policy_with_mode(
        &self,
        co: &CheckoutIdentity,
        pure_git: bool,
    ) -> io::Result<()> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前工作区与目标仓库不符"));
        }
        if self.registry.manual(co.repo.workspace)? {
            return Err(io::Error::other(
                "当前工作区处于人工验收保护期，已阻止改写冲突文件",
            ));
        }
        if pure_git {
            return Ok(());
        }
        let (primary_name, global_layer, active_policy) = self.checkout_policy_context(co)?;
        active_policy
            .allows_git_action_with_global(Some(&global_layer), &primary_name, Stage)
            .map_err(io::Error::other)?;
        Ok(())
    }

    /// 冲突写入锁内归属守卫：必须在持有 `repo_lock` 后核对外部锁与进行中操作归属。
    pub(super) fn check_conflict_op_ownership(&self, co: &CheckoutIdentity) -> io::Result<()> {
        let root = self.checkout_root(co)?;
        if let Some(lock) = gitspace_git::history::detect_lock_info(&root, &co.git_dir)? {
            return Err(io::Error::other(format!(
                "仓库存在锁文件（{}），请确认没有其他 Git 进程在运行后再处理",
                lock.file_name
            )));
        }
        if let Some(kind) = gitspace_git::history::active_operation_kind(&co.git_dir)?
            && !self.is_op_kind_owned_by_gitspace(co, kind)
        {
            return Err(io::Error::other(format!(
                "检测到未接管的外部 Git 操作（{}），请先在变更页确认接管或在原外部工具中处理",
                kind.label()
            )));
        }
        Ok(())
    }
}
