//! 工作区级需求业务版本台账适配器（持久化于 `.gitspace-local/<uid>/spec-versions/<fp>.json`）。
//!
//! 关键不变量：
//! - 绝不改写 `原始需求.md`，也不向 `需求.md` Frontmatter 或 `Project` 注入新字段（保持 `Decision.scope` 稳定）。
//! - 首次读取或记录时懒初始化 `v1` 基线快照。

use super::{LocalRegistry, read_json, read_regular, require_directory, write_json};
use crate::{LocalVault, VaultStatus};
use gitspace_application::{
    WorkspaceRef,
    documents::{DocumentStore, Library},
    sha256_hex,
    spec_versions::{RecordSpecVersionRequest, SpecVersionSummary},
};
use gitspace_domain::{
    WorkspaceKey,
    documents::DocKey,
    spec_versions::{SpecVersionDiff, SpecVersionLedger, SpecVersionRecord},
};
use std::{io, path::PathBuf};

/// `原始需求.md` 摘要读取上限（4 MiB）。
const MAX_DOC_BYTES: u64 = 4 * 1024 * 1024;

impl LocalRegistry {
    fn spec_versions_dir(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("spec-versions")
    }

    fn spec_version_path(&self, key: WorkspaceKey, req_id: &str) -> PathBuf {
        let fp = sha256_hex(format!("{}:{}", key.0, req_id.trim()).as_bytes());
        self.spec_versions_dir(key).join(format!("{fp}.json"))
    }

    fn spec_versions_lock_path(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("spec-versions.lock")
    }

    /// 仅读取磁盘已存在的台账（不存在返回 `Ok(None)`，不触发懒建档）。
    pub fn load_spec_version_ledger(
        &self,
        key: WorkspaceKey,
        req_id: &str,
    ) -> io::Result<Option<SpecVersionLedger>> {
        let path = self.spec_version_path(key, req_id);
        match read_json::<SpecVersionLedger>(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Ok(ledger) => {
                if ledger.schema_version != 1 {
                    return Err(io::Error::other("需求版本台账版本不支持，请核对原文件"));
                }
                Ok(Some(ledger))
            }
            Err(e) => Err(e),
        }
    }

    /// 读取指定需求的 `需求.md` 正文、SHA-256、交付轮次与 `原始需求.md` SHA-256（优先单文件直读，避免全库扫描）。
    pub(crate) fn read_requirement_digests(
        &self,
        entry: &WorkspaceRef,
        req_id: &str,
    ) -> io::Result<(String, String, u64, Option<String>)> {
        let vault: LocalVault = match self.inspect_vault(entry)? {
            VaultStatus::Ready(v) => v,
            _ => return Err(io::Error::other("请先确认文档根")),
        };
        let req_id_trim = req_id.trim();
        let req_dir = match vault.resolve_requirement_dir(req_id_trim) {
            Ok(d) => Some(d),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if let Some(dir) = &req_dir {
            let doc_path = dir.join(&vault.layout().primary);
            if doc_path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                let raw_bytes = read_regular(&doc_path, MAX_DOC_BYTES)?;
                let raw_text = String::from_utf8(raw_bytes)
                    .map_err(|_| io::Error::other("需求主文档不是有效的 UTF-8"))?;
                let root_canon = vault.root().canonicalize()?;
                let rel_path = doc_path
                    .strip_prefix(&root_canon)
                    .map(PathBuf::from)
                    .or_else(|_| {
                        doc_path
                            .canonicalize()
                            .ok()
                            .and_then(|c| c.strip_prefix(&root_canon).ok().map(PathBuf::from))
                            .ok_or(())
                    })
                    .or_else(|_| doc_path.strip_prefix(vault.root()).map(PathBuf::from))
                    .unwrap_or_else(|_| PathBuf::from(&vault.layout().primary));
                let page = gitspace_application::documents::Page::parse(
                    entry.key,
                    vault.layout(),
                    rel_path,
                    raw_text.into(),
                )
                .map_err(io::Error::other)?;
                if page.document.key.id == req_id_trim {
                    let body = page.body().to_owned();
                    let doc_digest = sha256_hex(body.as_bytes());
                    let delivery_round = page.document.round.unwrap_or(1);
                    let original_digest = read_regular(&dir.join("原始需求.md"), MAX_DOC_BYTES)
                        .ok()
                        .map(|bytes| sha256_hex(&bytes));
                    return Ok((body, doc_digest, delivery_round, original_digest));
                }
            }
        }
        let srcs = vault.collect(None, None)?;
        let lib = Library::assemble(entry.key, &srcs);
        let page = lib
            .find(&DocKey {
                workspace: entry.key,
                id: req_id_trim.to_owned(),
            })
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("未找到需求：{req_id}"))
            })?;
        let body = page.body().to_owned();
        let doc_digest = sha256_hex(body.as_bytes());
        let delivery_round = page.document.round.unwrap_or(1);
        let original_digest = req_dir
            .as_ref()
            .and_then(|dir| read_regular(&dir.join("原始需求.md"), MAX_DOC_BYTES).ok())
            .map(|bytes| sha256_hex(&bytes));
        Ok((body, doc_digest, delivery_round, original_digest))
    }

    /// 读取需求业务版本台账；若尚无台账则在内存中构造 `v1` 基线快照返回（不写盘）。
    pub fn read_spec_versions(
        &self,
        entry: &WorkspaceRef,
        req_id: &str,
    ) -> io::Result<SpecVersionLedger> {
        if let Some(existing) = self.load_spec_version_ledger(entry.key, req_id)? {
            return Ok(existing);
        }
        let (body, doc_digest, delivery_round, original_digest) =
            self.read_requirement_digests(entry, req_id)?;
        let now = jiff::Zoned::now()
            .strftime("%Y-%m-%dT%H:%M:%S%:z")
            .to_string();
        Ok(SpecVersionLedger::seed_initial(
            req_id.trim(),
            now,
            delivery_round,
            doc_digest,
            original_digest,
            body,
        ))
    }

    /// 生成轻量需求版本摘要（用于 `requirement_get` 与桌面顶栏徽章）。
    pub fn spec_version_summary(
        &self,
        entry: &WorkspaceRef,
        req_id: &str,
    ) -> io::Result<SpecVersionSummary> {
        let ledger = self.read_spec_versions(entry, req_id)?;
        let view = ledger.effective_view();
        let (_, _, _, live_orig) = self
            .read_requirement_digests(entry, req_id)
            .unwrap_or_else(|_| (String::new(), String::new(), 1, None));
        let orig_appended = match (
            ledger.latest().and_then(|v| v.original_digest.as_deref()),
            live_orig.as_deref(),
        ) {
            (Some(old), Some(cur)) => old != cur,
            (None, Some(_)) => ledger.versions.len() > 1,
            _ => false,
        };
        Ok(SpecVersionSummary {
            current_version: view.current_version,
            active_count: view.active_items.len(),
            pending_confirm_count: view.pending_confirm_items.len(),
            obsolete_count: view.obsolete_items.len(),
            rejected_count: view.rejected_options.len(),
            original_appended_after_spec: orig_appended,
        })
    }

    /// 记录一条新的需求业务版本（懒初始化 `v1` 基线后追加 `v2`+）。
    pub fn record_spec_version(
        &self,
        entry: &WorkspaceRef,
        req: &RecordSpecVersionRequest,
    ) -> io::Result<SpecVersionRecord> {
        let req_id = req.req_id.trim();
        if req_id.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "req_id 不能为空",
            ));
        }
        if req.summary.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "变更概要 summary 不能为空",
            ));
        }
        let dir = self.folder(entry.key);
        require_directory(&dir)?;
        let _lock = LocalRegistry::exclusive(&self.spec_versions_lock_path(entry.key))?;
        let (body, doc_digest, delivery_round, original_digest) =
            self.read_requirement_digests(entry, req_id)?;
        let now = jiff::Zoned::now()
            .strftime("%Y-%m-%dT%H:%M:%S%:z")
            .to_string();
        let mut ledger = match self.load_spec_version_ledger(entry.key, req_id)? {
            Some(l) => l,
            None => SpecVersionLedger::seed_initial(
                req_id,
                &now,
                delivery_round,
                &doc_digest,
                original_digest.clone(),
                &body,
            ),
        };
        let record = ledger.append_version(gitspace_domain::spec_versions::NewSpecVersion {
            created_at: now,
            source: req.source,
            delivery_round,
            coding_round: req.coding_round,
            summary: req.summary.trim().to_owned(),
            reason: req.reason.trim().to_owned(),
            doc_digest,
            original_digest,
            snapshot_body: body,
            changes: req.changes.clone(),
        });
        // 保留 v1 基线与最近 9 个版本的完整正文快照（共 10 份），避免基线对比退化为全量新增。
        const MAX_FULL_SPEC_SNAPSHOTS: usize = 10;
        let len = ledger.versions.len();
        if len > MAX_FULL_SPEC_SNAPSHOTS {
            let recent_start = len - (MAX_FULL_SPEC_SNAPSHOTS - 1);
            for old in &mut ledger.versions[1..recent_start] {
                old.snapshot_body.clear();
            }
        }
        let sv_dir = self.spec_versions_dir(entry.key);
        std::fs::create_dir_all(&sv_dir)?;
        write_json(&self.spec_version_path(entry.key, req_id), &ledger, true)?;
        Ok(record)
    }

    /// 比较指定需求的任意两个业务版本。
    pub fn diff_spec_versions(
        &self,
        entry: &WorkspaceRef,
        req_id: &str,
        from_version: u64,
        to_version: u64,
    ) -> io::Result<SpecVersionDiff> {
        let ledger = self.read_spec_versions(entry, req_id)?;
        ledger
            .diff_versions(from_version, to_version)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("未找到版本 v{from_version} 或 v{to_version}"),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity;
    use gitspace_application::Registry;
    use gitspace_domain::spec_versions::ChangeSource;
    use std::fs;
    use uuid::Uuid;

    #[test]
    fn record_spec_version_keeps_full_snapshot_on_latest_10_only() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let data_dir = tmp.path().join("data");
        let ws_dir = tmp.path().join("ws");
        fs::create_dir_all(&ws_dir)?;
        let ws_canon = ws_dir.canonicalize()?;
        let git_dir = ws_canon.join(".git");
        fs::create_dir_all(&git_dir)?;

        let db = LocalRegistry::at(data_dir);
        let ws_key = WorkspaceKey::fresh();
        let entry = WorkspaceRef {
            key: ws_key,
            root: identity(&ws_canon)?,
            version: Uuid::new_v4(),
        };
        let co = gitspace_domain::CheckoutIdentity {
            repo: gitspace_domain::RepoKey {
                workspace: ws_key,
                common: identity(&git_dir)?,
            },
            git_dir,
            relative_path: PathBuf::from("."),
        };
        let profile = gitspace_application::Registration {
            workspace: entry.clone(),
            repositories: vec![co],
        };
        let before = db.load()?;
        let mut next = before.clone();
        next.active = Some(ws_key);
        next.workspaces.push(entry.clone());
        db.publish(&before, &next, Some(&profile))?;
        let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
            return Err(io::Error::other("expected proposed vault"));
        };
        let _vault = db.enable_vault(plan)?;

        let req_dir = ws_canon.join(".gitspace-vault/需求/2026/REQ-SV-1__版本测试");
        fs::create_dir_all(&req_dir)?;
        let req_file = req_dir.join("需求.md");
        fs::write(
            &req_file,
            format!(
                "---\nschema_version: 1\nid: REQ-SV-1\nworkspace: \"{}\"\ntitle: 版本测试\nslug: 版本测试\nstate: new\nround: 1\nacceptance: pending\n---\n# 版本测试\n\n初始正文\n",
                ws_key.0
            ),
        )?;

        for i in 1..=12u32 {
            let _ = db.record_spec_version(
                &entry,
                &RecordSpecVersionRequest {
                    req_id: "REQ-SV-1".into(),
                    source: ChangeSource::Human,
                    summary: format!("变更 {i}"),
                    reason: "测试快照上限".into(),
                    coding_round: Some(i),
                    changes: vec![],
                },
            )?;
        }

        let ledger = db
            .load_spec_version_ledger(ws_key, "REQ-SV-1")?
            .ok_or_else(|| io::Error::other("missing spec version ledger"))?;
        assert_eq!(ledger.versions.len(), 13); // v1 seed + 12 appended
        assert!(
            !ledger.versions[0].snapshot_body.is_empty(),
            "expected v1 baseline snapshot_body retained"
        );
        let recent_start = ledger.versions.len() - 9;
        for old in &ledger.versions[1..recent_start] {
            assert!(
                old.snapshot_body.is_empty(),
                "expected old middle version v{} snapshot_body cleared",
                old.spec_version
            );
        }
        for recent in &ledger.versions[recent_start..] {
            assert!(
                !recent.snapshot_body.is_empty(),
                "expected recent version v{} snapshot_body retained",
                recent.spec_version
            );
        }
        Ok(())
    }
}
