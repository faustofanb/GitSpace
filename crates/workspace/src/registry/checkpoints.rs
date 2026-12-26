//! 工作区级 AI 编码检查点台账与独立影子裸库适配器。
//!
//! 持久化位置（全部位于 `<ws_dir>/`，对业务仓库 `.git/` 零写入）：
//! - `checkpoints-ledger.json`（`schema_version: 1`，锁 `checkpoints.lock`）
//! - `checkpoints/<sha256(common_dir)>.git`（按物理仓库共享的影子裸库）
//! - `checkpoints/idx-<sha256(git_dir)>`（按工作树独立的影子索引，维持热 stat 缓存）

use super::{LocalRegistry, read_json, require_directory, write_json};
use crate::{LocalWorkspace, VaultStatus, identity};
use gitspace_application::{
    Registry, WorkspaceRef,
    checkpoints::{
        CaptureCheckpointOutcome, CaptureCheckpointRequest, CheckpointDiffQuery,
        CheckpointDiffResult, RepoCheckpointStatus,
    },
    documents::Library,
    review::Sides,
    sha256_hex,
};
use gitspace_domain::{
    CheckoutIdentity, WorkspaceKey,
    checkpoints::{
        CheckpointDiffMode, CheckpointEntry, CheckpointFileChange, CheckpointLedger,
        DEFAULT_MAX_CHECKPOINT_FILE_BYTES,
    },
    documents::{DocKey, matches_requirement_id},
    history::{Change, Side},
};
use gitspace_git::checkpoints as git_cp;
use std::{
    io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// 单个检查点对比返回统一补丁的默认最大字节数（64 KiB）。
const MAX_PATCH_BYTES: usize = 64 * 1024;
/// 单个检查点 blob 对比上限（2 MiB，与桌面 Diff 视图一致）。
const MAX_COMPARE_BLOB_BYTES: u64 = 2 * 1024 * 1024;

impl LocalRegistry {
    /// 检查点台账 JSON 文件路径。
    fn checkpoints_ledger_path(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("checkpoints-ledger.json")
    }

    /// 检查点台账短时互斥锁路径（仅保护 JSON 台账读写，不跨 Git 快照持有）。
    fn checkpoints_lock_path(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("checkpoints.lock")
    }

    /// 检查点影子裸库与索引存放目录。
    fn checkpoints_dir(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("checkpoints")
    }

    /// 按工作树隔离的检查点快照锁路径（锁序固定为 `_wt_lock -> checkpoints.lock`）。
    fn checkpoints_wt_lock_path(&self, key: WorkspaceKey, wt_id: &str) -> PathBuf {
        self.checkpoints_dir(key).join(format!("wt-{wt_id}.lock"))
    }

    /// 影子裸库按物理仓库 `common_dir` 指纹隔离。
    fn shadow_git_dir(&self, key: WorkspaceKey, common_dir: &Path) -> PathBuf {
        let fp = sha256_hex(common_dir.to_string_lossy().as_bytes());
        self.checkpoints_dir(key).join(format!("{fp}.git"))
    }

    /// 影子索引按具体工作树 `git_dir` 指纹隔离。
    fn shadow_index_path(&self, key: WorkspaceKey, git_dir: &Path) -> PathBuf {
        let fp = sha256_hex(git_dir.to_string_lossy().as_bytes());
        self.checkpoints_dir(key).join(format!("idx-{fp}"))
    }

    /// 稳定工作树指纹（SHA-256 of canonical `git_dir`）。
    pub(crate) fn worktree_fingerprint(git_dir: &Path) -> String {
        let canon = git_dir
            .canonicalize()
            .unwrap_or_else(|_| git_dir.to_path_buf());
        sha256_hex(canon.to_string_lossy().as_bytes())
    }

    /// 读取检查点台账（不存在时返回空台账）。
    pub fn load_checkpoint_ledger(&self, key: WorkspaceKey) -> io::Result<CheckpointLedger> {
        let dir = self.folder(key);
        require_directory(&dir)?;
        let ledger: CheckpointLedger = match read_json(&self.checkpoints_ledger_path(key)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(CheckpointLedger::default()),
            r => r?,
        };
        if ledger.schema_version != 1 {
            return Err(io::Error::other("检查点台账版本不支持，请核对原文件"));
        }
        Ok(ledger)
    }

    /// 查询检查点历史（最新在前，可按需求与仓库筛选）。
    pub fn list_checkpoints(
        &self,
        key: WorkspaceKey,
        req_id: Option<&str>,
        repo: Option<&str>,
        limit: usize,
    ) -> io::Result<Vec<CheckpointEntry>> {
        let ledger = self.load_checkpoint_ledger(key)?;
        let cap = limit.clamp(1, 200);
        let rows = ledger
            .entries
            .into_iter()
            .rev()
            .filter(|e| req_id.is_none_or(|id| e.req_id == id))
            .filter(|e| repo.is_none_or(|r| e.repo == r))
            .take(cap)
            .collect();
        Ok(rows)
    }

    /// 读取某需求各仓库最新一条检查点（供概览与交接锚点复用）。
    pub fn latest_checkpoints_by_repo(
        &self,
        key: WorkspaceKey,
        req_id: &str,
    ) -> io::Result<Vec<CheckpointEntry>> {
        let ledger = self.load_checkpoint_ledger(key)?;
        Ok(ledger.latest_by_repo(req_id).into_iter().cloned().collect())
    }

    /// 解析目标工作树 `(repo_rel, worktree_path, git_dir, common_dir)`。
    fn resolve_checkpoint_targets(
        &self,
        entry: &WorkspaceRef,
        req_id: &str,
        repo_filter: Option<&str>,
        explicit_wt: Option<&Path>,
    ) -> io::Result<Vec<(String, PathBuf, PathBuf, PathBuf)>> {
        let profile = self.read(entry)?;
        let catalog = self.load()?;
        let port = LocalWorkspace::new(self.clone(), catalog);
        let mut out = Vec::new();
        for co in &profile.repositories {
            let repo_rel = co.relative_path.display().to_string();
            if let Some(filter) = repo_filter
                && filter != repo_rel
            {
                continue;
            }
            if let Some(wt_path) = explicit_wt {
                let canon_wt = wt_path.canonicalize()?;
                let (common_dir, git_dir) = gitspace_git::inspect_linked(&canon_wt)?;
                let canon_common = common_dir.canonicalize()?;
                if identity(&canon_common)? == co.repo.common {
                    out.push((repo_rel, canon_wt, git_dir, canon_common));
                    return Ok(out);
                }
                continue;
            }
            let opts = port.repo_checkout_options(co).unwrap_or_default();
            // 优先匹配归属于该需求的工作树（排除模板树）。
            let matched: Vec<_> = opts
                .into_iter()
                .filter(|opt| {
                    !opt.is_primary && matches_requirement_id(req_id, &opt.branch, &opt.path)
                })
                .collect();
            for opt in matched {
                if let Ok(canon_wt) = opt.path.canonicalize()
                    && let Ok((common_dir, git_dir)) = gitspace_git::inspect_linked(&canon_wt)
                    && let Ok(canon_common) = common_dir.canonicalize()
                {
                    out.push((repo_rel.clone(), canon_wt, git_dir, canon_common));
                }
            }
            // 若显式指定了单个仓库且未找到对应需求工作树，允许对主检出拍摄快照（方便单仓快速检查点）。
            if repo_filter.is_some()
                && out.is_empty()
                && let Ok(root) = port.checkout_root(co)
                && let Ok(canon_wt) = root.canonicalize()
                && let Ok(canon_common) = co.repo.common.path.canonicalize()
            {
                let git_dir = co.git_dir.clone();
                out.push((repo_rel, canon_wt, git_dir, canon_common));
            }
        }
        Ok(out)
    }

    /// 读取指定需求的交付轮次与当前业务版本（无需求文档时返回 `(1, None)`）。
    fn requirement_context(&self, entry: &WorkspaceRef, req_id: &str) -> (u64, Option<u64>) {
        let delivery_round = match self.inspect_vault(entry) {
            Ok(VaultStatus::Ready(vault)) => vault
                .collect(None, None)
                .ok()
                .and_then(|srcs| {
                    Library::assemble(entry.key, &srcs)
                        .find(&DocKey {
                            workspace: entry.key,
                            id: req_id.to_owned(),
                        })
                        .and_then(|p| p.document.round)
                })
                .unwrap_or(1),
            _ => 1,
        };
        let spec_version = self
            .load_spec_version_ledger(entry.key, req_id)
            .ok()
            .flatten()
            .map(|l| l.current_version);
        (delivery_round, spec_version)
    }

    /// 创建编码检查点（支持单仓与多仓；部分仓库失败不丢弃已成功结果；具备幂等保护）。
    pub fn capture_checkpoint(
        &self,
        entry: &WorkspaceRef,
        req: &CaptureCheckpointRequest,
    ) -> io::Result<CaptureCheckpointOutcome> {
        let req_id = req.req_id.trim();
        if req_id.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "req_id 不能为空",
            ));
        }
        let targets = self.resolve_checkpoint_targets(
            entry,
            req_id,
            req.repo.as_deref(),
            req.worktree_path.as_deref(),
        )?;
        if targets.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("未找到需求 {req_id} 对应的已登记仓库或工作树"),
            ));
        }
        let (delivery_round, spec_version) = self.requirement_context(entry, req_id);
        let dir = self.folder(entry.key);
        require_directory(&dir)?;
        std::fs::create_dir_all(self.checkpoints_dir(entry.key))?;
        let mut results = Vec::with_capacity(targets.len());

        for (repo_rel, wt_path, git_dir, common_dir) in targets {
            let wt_id = Self::worktree_fingerprint(&git_dir);
            // 仅按具体工作树串行化 Git 快照；台账锁仅在读写 JSON 时短时持有，避免阻塞其他仓库。
            let _wt_lock =
                LocalRegistry::exclusive(&self.checkpoints_wt_lock_path(entry.key, &wt_id))?;
            let (prev_entry, coding_round, reused_hit) = {
                let _ledger_lock =
                    LocalRegistry::exclusive(&self.checkpoints_lock_path(entry.key))?;
                let ledger = self.load_checkpoint_ledger(entry.key)?;
                let hit = req
                    .idempotency_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .and_then(|idem| {
                        ledger
                            .entries
                            .iter()
                            .rev()
                            .find(|e| {
                                e.req_id == req_id
                                    && e.repo == repo_rel
                                    && e.worktree_id == wt_id
                                    && e.idempotency_key.as_deref() == Some(idem)
                            })
                            .cloned()
                            .map(|entry| (entry, format!("幂等键 {idem} 已存在检查点")))
                    });
                let prev = ledger.latest_for(req_id, &repo_rel, &wt_id).cloned();
                let round = req.coding_round.unwrap_or_else(|| {
                    ledger.next_coding_round(req_id, &repo_rel, &wt_id, req.is_initial)
                });
                (prev, round, hit)
            };
            if let Some((hit, reason)) = reused_hit {
                results.push(RepoCheckpointStatus::Reused { entry: hit, reason });
                continue;
            }
            let is_initial = req.is_initial || coding_round == 0;
            let now = jiff::Zoned::now()
                .strftime("%Y-%m-%dT%H:%M:%S%:z")
                .to_string();
            let shadow_git = self.shadow_git_dir(entry.key, &common_dir);
            let shadow_idx = self.shadow_index_path(entry.key, &git_dir);
            let ref_name = format!("refs/checkpoints/{wt_id}/latest");
            let summary = if req.summary.trim().is_empty() {
                if is_initial {
                    "初始状态基线".to_owned()
                } else {
                    format!("编码轮次 #{coding_round}")
                }
            } else {
                req.summary.trim().to_owned()
            };

            let snap_res = git_cp::capture_worktree_snapshot(
                &wt_path,
                &shadow_git,
                &shadow_idx,
                &ref_name,
                prev_entry.as_ref().map(|e| &e.commit_oid),
                prev_entry.as_ref().map(|e| &e.tree_oid),
                &format!("[{req_id}] CP #{coding_round} {summary}"),
                &now,
                DEFAULT_MAX_CHECKPOINT_FILE_BYTES,
                None,
            );
            let snap = match snap_res {
                Ok(s) => s,
                Err(err) => {
                    results.push(RepoCheckpointStatus::Failed {
                        repo: repo_rel,
                        worktree_path: Some(wt_path),
                        error: err.to_string(),
                    });
                    continue;
                }
            };

            // 初始基线不将全仓 tracked 文件写入 JSON 台账（差异查询直接读影子库）；后续轮次最多保留 256 条摘要。
            let changed_files = if prev_entry.is_none() {
                Vec::new()
            } else {
                git_cp::diff_checkpoint_commits(
                    &shadow_git,
                    prev_entry.as_ref().map(|e| &e.commit_oid),
                    &snap.commit_oid,
                    None,
                )
                .map(|changes| {
                    changes
                        .into_iter()
                        .take(256)
                        .map(|c| CheckpointFileChange {
                            code: c.code,
                            path: c.path,
                            previous: c.previous,
                        })
                        .collect()
                })
                .unwrap_or_default()
            };

            let (base_head_oid, base_branch) = gitspace_git::inspect_linked(&wt_path)
                .ok()
                .and_then(|_| gitspace_git::inspect_checkout_brief(&wt_path).ok())
                .unwrap_or((None, None));

            let outcome_item = {
                let _ledger_lock =
                    LocalRegistry::exclusive(&self.checkpoints_lock_path(entry.key))?;
                let mut ledger = self.load_checkpoint_ledger(entry.key)?;
                if let Some(hit) = ledger.find_idempotent(
                    req_id,
                    &repo_rel,
                    &wt_id,
                    coding_round,
                    &snap.tree_oid,
                    req.idempotency_key.as_deref(),
                ) {
                    RepoCheckpointStatus::Reused {
                        entry: hit.clone(),
                        reason: format!("轮次 #{coding_round} 快照内容未变化，复用已有检查点"),
                    }
                } else if snap.reused_tree
                    && let Some(prev) = ledger.latest_for(req_id, &repo_rel, &wt_id).cloned()
                    && req.coding_round.is_none()
                {
                    RepoCheckpointStatus::Reused {
                        entry: prev,
                        reason: "工作树与上一检查点内容完全一致，未产生重复提交".into(),
                    }
                } else {
                    let parent_id = ledger.latest_for(req_id, &repo_rel, &wt_id).map(|e| e.id);
                    let cp = CheckpointEntry {
                        id: Uuid::new_v4(),
                        workspace: entry.key,
                        req_id: req_id.to_owned(),
                        repo: repo_rel,
                        worktree_path: wt_path,
                        worktree_id: wt_id,
                        coding_round,
                        is_initial,
                        delivery_round,
                        spec_version,
                        created_at: now,
                        source: req.source,
                        summary,
                        base_head_oid,
                        base_branch,
                        commit_oid: snap.commit_oid,
                        tree_oid: snap.tree_oid,
                        parent_checkpoint_id: parent_id,
                        idempotency_key: req
                            .idempotency_key
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
                        changed_files,
                        excluded_paths: snap.excluded_paths,
                    };
                    ledger.entries.push(cp.clone());
                    // 单仓最多保留 200 条检查点台账记录（优先淘汰最旧的非初始记录），防止台账无限膨胀。
                    const MAX_CHECKPOINTS_PER_REPO: usize = 200;
                    let repo_key = cp.repo.as_str();
                    let repo_count = ledger.entries.iter().filter(|e| e.repo == repo_key).count();
                    if repo_count > MAX_CHECKPOINTS_PER_REPO {
                        let mut to_drop = repo_count - MAX_CHECKPOINTS_PER_REPO;
                        let mut next = Vec::with_capacity(ledger.entries.len());
                        for e in ledger.entries.drain(..) {
                            if to_drop > 0
                                && e.repo == repo_key
                                && e.coding_round != 0
                                && e.id != cp.id
                            {
                                to_drop -= 1;
                                continue;
                            }
                            next.push(e);
                        }
                        if to_drop > 0 {
                            let mut kept = Vec::with_capacity(next.len());
                            for e in next {
                                if to_drop > 0 && e.repo == repo_key && e.id != cp.id {
                                    to_drop -= 1;
                                    continue;
                                }
                                kept.push(e);
                            }
                            ledger.entries = kept;
                        } else {
                            ledger.entries = next;
                        }
                    }
                    write_json(&self.checkpoints_ledger_path(entry.key), &ledger, true)?;
                    RepoCheckpointStatus::Created { entry: cp }
                }
            };
            results.push(outcome_item);
        }

        Ok(CaptureCheckpointOutcome {
            req_id: req_id.to_owned(),
            results,
        })
    }

    /// 比较检查点差异（支持任意两轮、初始基线到指定轮、指定轮到当前工作树）。
    pub fn diff_checkpoints(
        &self,
        entry: &WorkspaceRef,
        query: &CheckpointDiffQuery,
    ) -> io::Result<CheckpointDiffResult> {
        let ledger = self.load_checkpoint_ledger(entry.key)?;
        let find_cp = |id: Uuid| -> io::Result<&CheckpointEntry> {
            ledger
                .entries
                .iter()
                .find(|e| e.id == id && e.req_id == query.req_id && e.repo == query.repo)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, format!("未找到检查点 {id}"))
                })
        };
        let label_of = |e: &CheckpointEntry| -> String {
            if e.is_initial || e.coding_round == 0 {
                format!("CP #{} (初始)", e.coding_round)
            } else {
                format!("CP #{}", e.coding_round)
            }
        };

        let (left_cp, right_cp_opt, wt_path, shadow_git, left_label, right_label, changes) =
            match &query.mode {
                CheckpointDiffMode::Between { from_id, to_id } => {
                    let from = find_cp(*from_id)?;
                    let to = find_cp(*to_id)?;
                    let shadow_git =
                        self.shadow_git_for_entry(entry, &from.repo, &from.worktree_path)?;
                    let changes = git_cp::diff_checkpoint_commits(
                        &shadow_git,
                        Some(&from.commit_oid),
                        &to.commit_oid,
                        None,
                    )?;
                    (
                        Some(from.id),
                        Some(to.id),
                        to.worktree_path.clone(),
                        shadow_git,
                        label_of(from),
                        label_of(to),
                        changes,
                    )
                }
                CheckpointDiffMode::FromInitial { to_id } => {
                    let to = find_cp(*to_id)?;
                    let init = ledger
                        .initial_for(&to.req_id, &to.repo, &to.worktree_id)
                        .ok_or_else(|| io::Error::other("缺少初始检查点"))?;
                    let shadow_git =
                        self.shadow_git_for_entry(entry, &to.repo, &to.worktree_path)?;
                    let changes = git_cp::diff_checkpoint_commits(
                        &shadow_git,
                        Some(&init.commit_oid),
                        &to.commit_oid,
                        None,
                    )?;
                    (
                        Some(init.id),
                        Some(to.id),
                        to.worktree_path.clone(),
                        shadow_git,
                        label_of(init),
                        label_of(to),
                        changes,
                    )
                }
                CheckpointDiffMode::ToWorktree { from_id } => {
                    let from = find_cp(*from_id)?;
                    let shadow_git =
                        self.shadow_git_for_entry(entry, &from.repo, &from.worktree_path)?;
                    let changes = git_cp::diff_checkpoint_to_worktree(
                        &from.worktree_path,
                        &shadow_git,
                        &from.commit_oid,
                        DEFAULT_MAX_CHECKPOINT_FILE_BYTES,
                        None,
                    )?;
                    (
                        Some(from.id),
                        None,
                        from.worktree_path.clone(),
                        shadow_git,
                        label_of(from),
                        "当前工作树".to_owned(),
                        changes,
                    )
                }
            };

        let mut patch = None;
        let mut patch_truncated = false;
        if query.include_patch {
            let mut combined = String::new();
            for ch in &changes {
                if let Some(want) = query.file_path.as_deref()
                    && ch.path.display().to_string() != want
                {
                    continue;
                }
                let remaining = MAX_PATCH_BYTES.saturating_sub(combined.len());
                if remaining == 0 {
                    patch_truncated = true;
                    break;
                }
                let (text, trunc) = git_cp::diff_checkpoint_unified_patch(
                    &wt_path,
                    &shadow_git,
                    ch,
                    MAX_COMPARE_BLOB_BYTES,
                    remaining,
                    None,
                )?;
                combined.push_str(&text);
                if !combined.ends_with('\n') && !text.is_empty() {
                    combined.push('\n');
                }
                if trunc {
                    patch_truncated = true;
                    break;
                }
            }
            patch = Some(combined);
        }

        Ok(CheckpointDiffResult {
            req_id: query.req_id.clone(),
            repo: query.repo.clone(),
            left_label,
            right_label,
            left_checkpoint_id: left_cp,
            right_checkpoint_id: right_cp_opt,
            worktree_path: wt_path,
            changes,
            patch,
            patch_truncated,
        })
    }

    /// 供桌面端 `Patch::read_pair` 直接复用：读取检查点差异的单文件左右两侧字节。
    pub fn read_checkpoint_sides(
        &self,
        entry: &WorkspaceRef,
        repo: &str,
        worktree_path: &Path,
        change: &Change,
    ) -> io::Result<Sides> {
        let shadow_git = self.shadow_git_for_entry(entry, repo, worktree_path)?;
        let raw = git_cp::read_checkpoint_sides(
            worktree_path,
            &shadow_git,
            change,
            MAX_COMPARE_BLOB_BYTES,
            None,
        )?;
        let (left, right) = if raw.oversize {
            (vec![], vec![])
        } else {
            (raw.left, raw.right)
        };
        Ok(Sides {
            left,
            right,
            ordinary: false,
            fallback: raw.fallback,
        })
    }

    fn shadow_git_for_entry(
        &self,
        entry: &WorkspaceRef,
        repo: &str,
        _worktree_path: &Path,
    ) -> io::Result<PathBuf> {
        let profile = self.read(entry)?;
        let co: &CheckoutIdentity = profile
            .repositories
            .iter()
            .find(|c| c.relative_path.display().to_string() == repo)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("未登记仓库：{repo}"))
            })?;
        let canon_common = co.repo.common.path.canonicalize()?;
        Ok(self.shadow_git_dir(entry.key, &canon_common))
    }

    /// 检查单文件变化是否来自影子库对比请求。
    pub fn is_checkpoint_side(side: &Side) -> bool {
        matches!(side, Side::Commit { .. } | Side::TreeToWorking { .. })
    }
}
