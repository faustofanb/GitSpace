//! 需求上下文自动交接适配器：结构化 `handoff-state` 锚点、实时过期检测、自动预填与 CAS 压缩写入。

use super::{LocalRegistry, documents::HandoffDigest, read_json, require_directory, write_json};
use crate::{LocalVault, LocalWorkspace, VaultStatus};
use gitspace_application::{
    Registry, WorkspaceRef,
    handoff::{HandoffRepoAnchor, HandoffStaleness, HandoffState, evaluate_staleness},
    sha256_hex,
};
use gitspace_domain::{WorkspaceKey, documents::matches_requirement_id};
use std::{io, path::PathBuf};

/// `handoff-state` 持久化入参（L1 `HandoffDigest` + L2 扩展字段 + 可选 CAS 版本）。
#[derive(Clone, Debug, Default)]
pub struct HandoffCompactV2Request {
    /// 第一层五段压缩内容（同时写入 `handoff.md`）。
    pub digest: HandoffDigest,
    /// 当前有效的业务规则清单。
    pub effective_rules: Vec<String>,
    /// 当前实际修改范围。
    pub modified_scope: Vec<String>,
    /// 已确认的业务结论。
    pub confirmed_conclusions: Vec<String>,
    /// 已否决的方案及原因。
    pub rejected_options: Vec<String>,
    /// 已执行的编译与测试结果。
    pub verified_results: Vec<String>,
    /// 尚未验证的内容。
    pub unverified_items: Vec<String>,
    /// 需要人工决定的事项。
    pub human_decisions_needed: Vec<String>,
    /// 可选并发 CAS 保护（传入当前 `handoff.md` 的 SHA-256，不匹配则拒绝覆盖）。
    pub expected_version: Option<String>,
}

impl LocalRegistry {
    fn handoff_state_dir(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("handoff-state")
    }

    fn handoff_state_path(&self, key: WorkspaceKey, req_id: &str) -> PathBuf {
        let fp = sha256_hex(format!("{}:{}", key.0, req_id.trim()).as_bytes());
        self.handoff_state_dir(key).join(format!("{fp}.json"))
    }

    fn handoff_lock_path(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("handoff.lock")
    }

    /// 读取结构化第二层交接状态（不存在时返回 `Ok(None)`）。
    pub fn load_handoff_state(
        &self,
        key: WorkspaceKey,
        req_id: &str,
    ) -> io::Result<Option<HandoffState>> {
        let path = self.handoff_state_path(key, req_id);
        match read_json::<HandoffState>(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Ok(state) => {
                if state.schema_version != 1 {
                    return Err(io::Error::other("交接状态版本不支持，请核对原文件"));
                }
                Ok(Some(state))
            }
            Err(e) => Err(e),
        }
    }

    /// 采集需求当前关联仓库与工作树的实时锚点（只读，零副作用）。
    pub fn collect_live_handoff_anchors(
        &self,
        entry: &WorkspaceRef,
        req_id: &str,
    ) -> (Vec<HandoffRepoAnchor>, Vec<String>) {
        let Ok(profile) = self.read(entry) else {
            return (Vec::new(), Vec::new());
        };
        let Ok(catalog) = self.load() else {
            return (Vec::new(), Vec::new());
        };
        let port = LocalWorkspace::new(self.clone(), catalog);
        let latest_cps = self
            .latest_checkpoints_by_repo(entry.key, req_id)
            .unwrap_or_default();

        let mut anchors = Vec::new();
        let mut modified_scope = Vec::new();
        for co in &profile.repositories {
            let repo_rel = co.relative_path.display().to_string();
            let opts = port.repo_checkout_options(co).unwrap_or_default();
            for opt in opts {
                if opt.is_primary || !matches_requirement_id(req_id, &opt.branch, &opt.path) {
                    continue;
                }
                let status_res =
                    gitspace_git::inspect_linked(&opt.path).and_then(|(_, git_dir)| {
                        gitspace_git::history::read_status(&opt.path, &git_dir)
                    });
                let (head_oid, branch, dirty_fp) = match status_res {
                    Ok(st) => {
                        let oid = gitspace_git::inspect_checkout_brief(&opt.path)
                            .ok()
                            .and_then(|(o, _)| o);
                        let mut summary_lines: Vec<String> = st
                            .changes
                            .iter()
                            .map(|c| {
                                let p = c.path.display().to_string();
                                modified_scope.push(format!("{repo_rel}: {} {p}", c.code));
                                format!("{:?}:{}:{p}", c.side, c.code)
                            })
                            .collect();
                        summary_lines.sort();
                        let fp = sha256_hex(summary_lines.join("\n").as_bytes());
                        (
                            oid,
                            if opt.branch.is_empty() {
                                None
                            } else {
                                Some(opt.branch.clone())
                            },
                            fp,
                        )
                    }
                    Err(_) => (None, Some(opt.branch.clone()), "unknown".to_owned()),
                };
                let cp = latest_cps.iter().find(|c| c.repo == repo_rel);
                anchors.push(HandoffRepoAnchor {
                    repo: repo_rel.clone(),
                    branch,
                    worktree_path: opt.path,
                    head_oid,
                    dirty_fingerprint: dirty_fp,
                    latest_checkpoint_id: cp.map(|c| c.id),
                    coding_round: cp.map(|c| c.coding_round),
                });
            }
        }
        modified_scope.truncate(64);
        (anchors, modified_scope)
    }

    /// 基于已预加载的文档摘要、版本、检查点与活跃工作树列表评估交接过期状态（零全库扫描与重复工作树列举）。
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_handoff_staleness_from_live(
        stored: Option<&HandoffState>,
        has_handoff_md: bool,
        doc_digest: &str,
        orig_digest: Option<&str>,
        spec_ver: Option<u64>,
        linked_worktrees: &[(String, String, PathBuf)],
        checkpoints: &[gitspace_domain::checkpoints::CheckpointEntry],
        wt_probe_cache: &mut std::collections::HashMap<
            PathBuf,
            (Option<gitspace_domain::history::Oid>, String),
        >,
    ) -> HandoffStaleness {
        if stored.is_none() {
            return evaluate_staleness(
                None,
                has_handoff_md,
                doc_digest,
                orig_digest,
                spec_ver,
                &[],
            );
        }
        let mut anchors = Vec::with_capacity(linked_worktrees.len());
        for (repo_rel, branch, wt_path) in linked_worktrees {
            let (head_oid, dirty_fp) = wt_probe_cache
                .entry(wt_path.clone())
                .or_insert_with(|| {
                    let status_res =
                        gitspace_git::inspect_linked(wt_path).and_then(|(_, git_dir)| {
                            gitspace_git::history::read_status(wt_path, &git_dir)
                        });
                    match status_res {
                        Ok(st) => {
                            let oid = gitspace_git::inspect_checkout_brief(wt_path)
                                .ok()
                                .and_then(|(o, _)| o);
                            let mut summary_lines: Vec<String> = st
                                .changes
                                .iter()
                                .map(|c| {
                                    let p = c.path.display().to_string();
                                    format!("{:?}:{}:{p}", c.side, c.code)
                                })
                                .collect();
                            summary_lines.sort();
                            let fp = sha256_hex(summary_lines.join("\n").as_bytes());
                            (oid, fp)
                        }
                        Err(_) => (None, "unknown".to_owned()),
                    }
                })
                .clone();
            let cp = checkpoints.iter().rev().find(|c| c.repo == *repo_rel);
            anchors.push(HandoffRepoAnchor {
                repo: repo_rel.clone(),
                branch: (!branch.is_empty()).then(|| branch.clone()),
                worktree_path: wt_path.clone(),
                head_oid,
                dirty_fingerprint: dirty_fp,
                latest_checkpoint_id: cp.map(|c| c.id),
                coding_round: cp.map(|c| c.coding_round),
            });
        }
        evaluate_staleness(
            stored,
            has_handoff_md,
            doc_digest,
            orig_digest,
            spec_ver,
            &anchors,
        )
    }

    /// 评估指定需求 `handoff.md` 是否已因工作树变动、新检查点或需求版本变更而过期。
    pub fn evaluate_handoff_staleness(
        &self,
        entry: &WorkspaceRef,
        req_id: &str,
    ) -> HandoffStaleness {
        let vault: LocalVault = match self.inspect_vault(entry) {
            Ok(VaultStatus::Ready(v)) => v,
            _ => return HandoffStaleness::default(),
        };
        let has_md = vault
            .inspect_requirement_artifacts(req_id)
            .is_ok_and(|a| a.has_handoff);
        let stored = self.load_handoff_state(entry.key, req_id).ok().flatten();
        if stored.is_none() && !has_md {
            return HandoffStaleness::default();
        }
        let (_, doc_digest, _, orig_digest) = self
            .read_requirement_digests(entry, req_id)
            .unwrap_or_else(|_| (String::new(), String::new(), 1, None));
        let spec_ver = self
            .load_spec_version_ledger(entry.key, req_id)
            .ok()
            .flatten()
            .map(|l| l.current_version);
        let (live_repos, _) = self.collect_live_handoff_anchors(entry, req_id);
        evaluate_staleness(
            stored.as_ref(),
            has_md,
            &doc_digest,
            orig_digest.as_deref(),
            spec_ver,
            &live_repos,
        )
    }

    /// 从当前工作树、最新检查点与需求有效规则自动预填交接草稿（供桌面端按钮与 MCP 复用）。
    pub fn prefill_handoff_state(
        &self,
        entry: &WorkspaceRef,
        req_id: &str,
    ) -> io::Result<HandoffState> {
        let (_, doc_digest, delivery_round, orig_digest) =
            self.read_requirement_digests(entry, req_id)?;
        let ledger = self.read_spec_versions(entry, req_id)?;
        let view = ledger.effective_view();
        let (anchors, modified_scope) = self.collect_live_handoff_anchors(entry, req_id);
        let existing = self
            .load_handoff_state(entry.key, req_id)?
            .unwrap_or(HandoffState {
                schema_version: 1,
                req_id: req_id.trim().to_owned(),
                updated_at: String::new(),
                handoff_md_digest: String::new(),
                spec_version: Some(view.current_version),
                delivery_round,
                doc_digest: doc_digest.clone(),
                original_digest: orig_digest.clone(),
                goal: String::new(),
                effective_rules: Vec::new(),
                completed: Vec::new(),
                modified_scope: Vec::new(),
                decisions: Vec::new(),
                confirmed_conclusions: Vec::new(),
                rejected_options: Vec::new(),
                repos: Vec::new(),
                verified_results: Vec::new(),
                unverified_items: Vec::new(),
                blockers_or_risks: Vec::new(),
                next_actions: Vec::new(),
                human_decisions_needed: Vec::new(),
                evidence_refs: Vec::new(),
            });
        let effective_rules: Vec<String> = view
            .active_items
            .iter()
            .map(|i| format!("{}: {}", i.item_id, i.summary))
            .collect();
        let rejected_options: Vec<String> = view
            .rejected_options
            .iter()
            .map(|i| format!("{}: {}（{}）", i.item_id, i.summary, i.reason))
            .collect();
        let now = jiff::Zoned::now()
            .strftime("%Y-%m-%dT%H:%M:%S%:z")
            .to_string();
        Ok(HandoffState {
            schema_version: 1,
            req_id: req_id.trim().to_owned(),
            updated_at: now,
            handoff_md_digest: existing.handoff_md_digest,
            spec_version: Some(view.current_version),
            delivery_round,
            doc_digest,
            original_digest: orig_digest,
            goal: existing.goal,
            effective_rules: if effective_rules.is_empty() {
                existing.effective_rules
            } else {
                effective_rules
            },
            completed: existing.completed,
            modified_scope,
            decisions: existing.decisions,
            confirmed_conclusions: existing.confirmed_conclusions,
            rejected_options: if rejected_options.is_empty() {
                existing.rejected_options
            } else {
                rejected_options
            },
            repos: anchors,
            verified_results: existing.verified_results,
            unverified_items: existing.unverified_items,
            blockers_or_risks: existing.blockers_or_risks,
            next_actions: existing.next_actions,
            human_decisions_needed: existing.human_decisions_needed,
            evidence_refs: existing.evidence_refs,
        })
    }

    /// 原子写入第一层 `handoff.md`（支持 `expected_version` CAS）与第二层结构化 `handoff-state`。
    pub fn compact_requirement_handoff_v2(
        &self,
        entry: &WorkspaceRef,
        req_id: &str,
        req: &HandoffCompactV2Request,
    ) -> io::Result<(PathBuf, HandoffState)> {
        let vault: LocalVault = match self.inspect_vault(entry)? {
            VaultStatus::Ready(v) => v,
            _ => return Err(io::Error::other("请先确认文档根")),
        };
        let dir = self.folder(entry.key);
        require_directory(&dir)?;
        // 锁外预先收集 Git/检查点实时锚点，避免持有工作区锁或交接锁期间执行子进程。
        let (anchors, auto_scope) = self.collect_live_handoff_anchors(entry, req_id);
        let spec_version = self
            .load_spec_version_ledger(entry.key, req_id)
            .ok()
            .flatten()
            .map(|l| l.current_version);
        // 固定锁序：`workspace.lock -> handoff.lock`，在锁内完成 expected_version CAS 检查与原子写入。
        let _ws_lock = self.lock_workspace(entry.key)?;
        let _lock = LocalRegistry::exclusive(&self.handoff_lock_path(entry.key))?;
        let current_md = vault.read_requirement_handoff(req_id)?;
        if let Some(expected) = req.expected_version.as_deref().map(str::trim) {
            let actual = current_md
                .as_deref()
                .map(|s| sha256_hex(s.as_bytes()))
                .unwrap_or_default();
            if actual != expected {
                return Err(io::Error::other(
                    "expected_version 与当前 handoff.md 摘要不一致，已拒绝覆盖",
                ));
            }
        }
        let path = vault.compact_requirement_handoff_locked(req_id, &req.digest)?;
        let written_md = vault.read_requirement_handoff(req_id)?.unwrap_or_default();
        let handoff_md_digest = sha256_hex(written_md.as_bytes());
        let (_, doc_digest, delivery_round, original_digest) =
            self.read_requirement_digests(entry, req_id)?;
        let now = jiff::Zoned::now()
            .strftime("%Y-%m-%dT%H:%M:%S%:z")
            .to_string();
        let state = HandoffState {
            schema_version: 1,
            req_id: req_id.trim().to_owned(),
            updated_at: now,
            handoff_md_digest,
            spec_version,
            delivery_round,
            doc_digest,
            original_digest,
            goal: req.digest.goal.trim().to_owned(),
            effective_rules: req.effective_rules.clone(),
            completed: req.digest.completed.clone(),
            modified_scope: if req.modified_scope.is_empty() {
                auto_scope
            } else {
                req.modified_scope.clone()
            },
            decisions: req.digest.decisions.clone(),
            confirmed_conclusions: req.confirmed_conclusions.clone(),
            rejected_options: req.rejected_options.clone(),
            repos: anchors,
            verified_results: req.verified_results.clone(),
            unverified_items: req.unverified_items.clone(),
            blockers_or_risks: req.digest.blockers_or_risks.clone(),
            next_actions: req.digest.next_actions.clone(),
            human_decisions_needed: req.human_decisions_needed.clone(),
            evidence_refs: req.digest.evidence_refs.clone(),
        };
        let state_dir = self.handoff_state_dir(entry.key);
        std::fs::create_dir_all(&state_dir)?;
        write_json(&self.handoff_state_path(entry.key, req_id), &state, true)?;
        Ok((path, state))
    }
}
