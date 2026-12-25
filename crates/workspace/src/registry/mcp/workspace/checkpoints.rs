//! 工作区级 MCP AI 编码检查点与需求业务版本工具处理器。

use super::{
    WorkspaceMcpHandler,
    helpers::{opt_str, req_str},
};
use crate::registry::mcp::audit::record_workspace_event;
use gitspace_application::{
    checkpoints::{CaptureCheckpointRequest, CheckpointDiffQuery, RepoCheckpointStatus},
    spec_versions::RecordSpecVersionRequest,
};
use gitspace_domain::{
    checkpoints::{CheckpointDiffMode, CheckpointSource},
    spec_versions::{ChangeSource, SpecChangeItem},
};
use serde_json::{Value, json};
use std::time::Instant;
use uuid::Uuid;

impl WorkspaceMcpHandler<'_> {
    pub(super) fn tool_checkpoint_create(
        &self,
        client: Uuid,
        args: &Value,
    ) -> Result<Value, String> {
        let started = Instant::now();
        let req_id = req_str(args, "req_id")?;
        let summary = req_str(args, "summary")?;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let request = CaptureCheckpointRequest {
                req_id: req_id.to_owned(),
                repo: opt_str(args, "repo").map(str::to_owned),
                worktree_path: None,
                is_initial: args
                    .get("is_initial")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                coding_round: args
                    .get("coding_round")
                    .and_then(Value::as_u64)
                    .map(|n| n as u32),
                source: CheckpointSource::Ai,
                summary: summary.to_owned(),
                idempotency_key: opt_str(args, "idempotency_key").map(str::to_owned),
            };
            let outcome = self
                .db
                .capture_checkpoint(&entry, &request)
                .map_err(|e| format!("创建检查点失败 · {e}"))?;
            let items: Vec<Value> = outcome
                .results
                .iter()
                .map(|r| match r {
                    RepoCheckpointStatus::Created { entry: cp } => json!({
                        "status": "created",
                        "checkpoint_id": cp.id.to_string(),
                        "repo": cp.repo,
                        "worktree_path": cp.worktree_path.display().to_string(),
                        "coding_round": cp.coding_round,
                        "is_initial": cp.is_initial,
                        "delivery_round": cp.delivery_round,
                        "spec_version": cp.spec_version,
                        "commit_oid": cp.commit_oid.as_str(),
                        "tree_oid": cp.tree_oid.as_str(),
                        "changed_file_count": cp.changed_files.len(),
                        "excluded_count": cp.excluded_paths.len(),
                        "excluded_paths": cp.excluded_paths,
                    }),
                    RepoCheckpointStatus::Reused { entry: cp, reason } => json!({
                        "status": "reused",
                        "reason": reason,
                        "checkpoint_id": cp.id.to_string(),
                        "repo": cp.repo,
                        "worktree_path": cp.worktree_path.display().to_string(),
                        "coding_round": cp.coding_round,
                        "tree_oid": cp.tree_oid.as_str(),
                    }),
                    RepoCheckpointStatus::Failed {
                        repo,
                        worktree_path,
                        error,
                    } => json!({
                        "status": "failed",
                        "repo": repo,
                        "worktree_path": worktree_path.as_ref().map(|p| p.display().to_string()),
                        "error": error,
                    }),
                })
                .collect();
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "req_id": outcome.req_id,
                "all_ok": outcome.all_ok(),
                "results": items,
            }))
        })();
        let audit_err = record_workspace_event(
            self.db,
            entry.key,
            client,
            "checkpoint_create",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        )
        .err();
        match (res, audit_err) {
            (Ok(mut payload), Some(e)) => {
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert(
                        "audit_warning".into(),
                        json!(format!("操作已落盘，但审计记录失败：{e}")),
                    );
                }
                Ok(payload)
            }
            (other, _) => other,
        }
    }

    pub(super) fn tool_checkpoint_list(&self, args: &Value) -> Result<Value, String> {
        let req_id = req_str(args, "req_id")?;
        let repo = opt_str(args, "repo");
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(30)
            .clamp(1, 100);
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let items = self
            .db
            .list_checkpoints(entry.key, Some(req_id), repo, limit)
            .map_err(|e| format!("查询检查点历史失败 · {e}"))?;
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "req_id": req_id,
            "total": items.len(),
            "checkpoints": items,
        }))
    }

    pub(super) fn tool_checkpoint_diff(&self, args: &Value) -> Result<Value, String> {
        let req_id = req_str(args, "req_id")?;
        let repo = req_str(args, "repo")?;
        let mode_raw = req_str(args, "mode")?;
        let parse_uuid = |key: &str| -> Result<Uuid, String> {
            let s = req_str(args, key)?;
            Uuid::parse_str(s.trim()).map_err(|_| format!("参数 {key} 不是合法 UUID：{s}"))
        };
        let mode = match mode_raw.trim() {
            "between" => CheckpointDiffMode::Between {
                from_id: parse_uuid("from_id")?,
                to_id: parse_uuid("to_id")?,
            },
            "from_initial" => CheckpointDiffMode::FromInitial {
                to_id: parse_uuid("to_id")?,
            },
            "to_worktree" => CheckpointDiffMode::ToWorktree {
                from_id: parse_uuid("from_id")?,
            },
            other => {
                return Err(format!(
                    "不支持的 mode：{other}（可选 between / from_initial / to_worktree）"
                ));
            }
        };
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let query = CheckpointDiffQuery {
            req_id: req_id.to_owned(),
            repo: repo.to_owned(),
            mode,
            include_patch: args
                .get("include_patch")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            file_path: opt_str(args, "file_path").map(str::to_owned),
        };
        let diff = self
            .db
            .diff_checkpoints(&entry, &query)
            .map_err(|e| format!("比较检查点差异失败 · {e}"))?;
        let changes: Vec<Value> = diff
            .changes
            .iter()
            .map(|c| {
                json!({
                    "code": c.code.to_string(),
                    "path": c.path.display().to_string(),
                    "previous": c.previous.as_ref().map(|p| p.display().to_string()),
                })
            })
            .collect();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "req_id": diff.req_id,
            "repo": diff.repo,
            "left_label": diff.left_label,
            "right_label": diff.right_label,
            "left_checkpoint_id": diff.left_checkpoint_id.map(|u| u.to_string()),
            "right_checkpoint_id": diff.right_checkpoint_id.map(|u| u.to_string()),
            "worktree_path": diff.worktree_path.display().to_string(),
            "changes": changes,
            "patch": diff.patch,
            "patch_truncated": diff.patch_truncated,
        }))
    }

    pub(super) fn tool_requirement_version_history(&self, args: &Value) -> Result<Value, String> {
        let req_id = req_str(args, "req_id")?;
        let include_snapshots = args
            .get("include_snapshots")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(50)
            .clamp(1, 200) as usize;
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let diff_from = args.get("diff_from").and_then(Value::as_u64);
        let diff_to = args.get("diff_to").and_then(Value::as_u64);
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let ledger = self
            .db
            .read_spec_versions(&entry, req_id)
            .map_err(|e| format!("读取需求业务版本失败 · {e}"))?;
        let effective = ledger.effective_view();
        let diff = match (diff_from, diff_to) {
            (Some(a), Some(b)) => Some(
                ledger
                    .diff_versions(a, b)
                    .ok_or_else(|| format!("未找到业务版本 v{a} 或 v{b}"))?,
            ),
            (None, None) => None,
            _ => return Err("diff_from 与 diff_to 需同时传入".into()),
        };
        const MAX_SNAPSHOT_BYTES: usize = 16 * 1024;
        let total_versions = ledger.versions.len();
        let versions: Vec<Value> = ledger
            .versions
            .iter()
            .skip(offset)
            .take(limit)
            .map(|v| {
                let mut obj = json!({
                    "spec_version": v.spec_version,
                    "created_at": v.created_at,
                    "source": v.source,
                    "delivery_round": v.delivery_round,
                    "coding_round": v.coding_round,
                    "summary": v.summary,
                    "reason": v.reason,
                    "doc_digest": v.doc_digest,
                    "original_digest": v.original_digest,
                    "changes": v.changes,
                });
                if include_snapshots {
                    let truncated = v.snapshot_body.len() > MAX_SNAPSHOT_BYTES;
                    let mut end = v.snapshot_body.len().min(MAX_SNAPSHOT_BYTES);
                    while end > 0 && !v.snapshot_body.is_char_boundary(end) {
                        end -= 1;
                    }
                    obj["snapshot_body"] = Value::String(v.snapshot_body[..end].to_owned());
                    obj["snapshot_truncated"] = Value::Bool(truncated);
                }
                obj
            })
            .collect();
        let has_more = offset.saturating_add(versions.len()) < total_versions;
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "req_id": req_id,
            "current_version": ledger.current_version,
            "total_versions": total_versions,
            "limit": limit,
            "offset": offset,
            "has_more": has_more,
            "effective_spec": effective,
            "versions": versions,
            "diff": diff,
        }))
    }

    pub(super) fn tool_requirement_version_record(
        &self,
        client: Uuid,
        args: &Value,
    ) -> Result<Value, String> {
        let started = Instant::now();
        let req_id = req_str(args, "req_id")?;
        let summary = req_str(args, "summary")?;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let changes: Vec<SpecChangeItem> = match opt_str(args, "changes_json") {
                Some(raw) if !raw.trim().is_empty() => {
                    serde_json::from_str(raw).map_err(|e| format!("changes_json 解析失败 · {e}"))?
                }
                _ => Vec::new(),
            };
            let request = RecordSpecVersionRequest {
                req_id: req_id.to_owned(),
                source: ChangeSource::Ai,
                summary: summary.to_owned(),
                reason: opt_str(args, "reason").unwrap_or_default().to_owned(),
                coding_round: args
                    .get("coding_round")
                    .and_then(Value::as_u64)
                    .map(|n| n as u32),
                changes,
            };
            let record = self
                .db
                .record_spec_version(&entry, &request)
                .map_err(|e| format!("记录需求业务版本失败 · {e}"))?;
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "req_id": req_id,
                "spec_version": record.spec_version,
                "delivery_round": record.delivery_round,
                "coding_round": record.coding_round,
                "summary": record.summary,
                "changes_count": record.changes.len(),
            }))
        })();
        let audit_err = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_version_record",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        )
        .err();
        match (res, audit_err) {
            (Ok(mut payload), Some(e)) => {
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert(
                        "audit_warning".into(),
                        json!(format!("操作已落盘，但审计记录失败：{e}")),
                    );
                }
                Ok(payload)
            }
            (other, _) => other,
        }
    }
}
