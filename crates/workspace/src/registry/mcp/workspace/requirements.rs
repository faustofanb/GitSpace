//! 工作区级 MCP 需求管理、交接快照与附件工具。

#[derive(Default, Deserialize)]
struct RequirementListArgs {
    #[serde(default)]
    workspace: Option<String>,
}

#[derive(Default, Deserialize)]
struct RequirementGetArgs {
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    id: Option<String>,
}

#[derive(Default, Deserialize)]
struct RequirementHandoffGetArgs {
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    req_id: Option<String>,
    #[serde(default)]
    level: Option<String>,
}

use super::{
    MAX_DOC_READ_BYTES, WorkspaceMcpHandler,
    helpers::{
        ensure_single_h1, format_name, format_save_error, next_requirement_id, opt_str,
        opt_str_vec, parse_args, pick_repo, req_str, require_arg, session_doc_json,
        strip_leading_seq, truncate_utf8,
    },
};
use crate::{LocalRegistry, LocalWorkspace, registry::mcp::audit::record_workspace_event};
use gitspace_application::{
    Registry, WorkspaceRef,
    documents::{
        Library, create_document, create_file_document, save_raw, set_requirement_state,
        set_requirement_tags,
    },
    work::{
        Action as WorkAction, Proposal, ProposalSource, TaskInput,
        overview::{
            ArtifactsSummary, CicdLinkSummary, PlanDraftSummary, RequirementSummary, SummaryInput,
            WorktreeLiveStatus, build_requirement_summary, derive_delivery_signals,
        },
    },
};
use gitspace_domain::{
    documents::{
        DocKey, Draft, Kind, Workflow, is_sensitive_doc_name, matches_requirement_id,
        normalize_tags, parse_numeric_prefix, requirement_state_label, valid_extension,
    },
    trees::{SlugStyle, resolve_slug, safe_relative, slug_policy},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::Instant,
};
use uuid::Uuid;

/// 构造单个需求的 `RequirementSummary`（供 `requirement_list` 与 `requirement_get` 共用）。
#[allow(clippy::too_many_arguments)]
fn summarize_requirement(
    db: &LocalRegistry,
    entry: &WorkspaceRef,
    vault: &crate::registry::documents::LocalVault,
    page: &gitspace_application::documents::Page,
    all_wts: &[WorktreeLiveStatus],
    draft: Option<&Proposal>,
    include_cicd: bool,
) -> RequirementSummary {
    let doc = &page.document;
    let id = &doc.key.id;
    let st = doc.state.as_deref().unwrap_or("new");
    let is_managed = doc.project.is_some();
    let is_investigation = doc
        .project
        .as_ref()
        .is_some_and(|p| p.workflow == Workflow::Investigation);
    let has_closure = doc.project.as_ref().is_some_and(|p| p.closure.is_some());
    let approved = if is_managed {
        gitspace_application::work::WorkStore::approved(vault, page).unwrap_or(false)
    } else {
        false
    };
    let assigned_repos: Vec<String> = doc
        .project
        .as_ref()
        .map(|p| p.repositories.iter().map(|r| r.repo.clone()).collect())
        .unwrap_or_default();
    let finished_repos: BTreeSet<String> = doc
        .project
        .as_ref()
        .and_then(|p| p.delivery.as_ref())
        .map(|d| {
            d.repos
                .iter()
                .filter(|(_, l)| l.finish.is_some())
                .map(|(r, _)| r.clone())
                .collect()
        })
        .unwrap_or_default();
    let mut linked_wts: Vec<WorktreeLiveStatus> = all_wts
        .iter()
        .filter(|wt| {
            wt.owner_req_id.as_deref() == Some(id.as_str())
                || matches_requirement_id(id, &wt.branch, Path::new(&wt.path))
        })
        .cloned()
        .collect();
    for wt in &mut linked_wts {
        if finished_repos.contains(&wt.repo) {
            wt.has_finish = true;
        }
    }
    let managed_ready_repos = assigned_repos
        .iter()
        .filter(|repo| {
            finished_repos.contains(*repo)
                || linked_wts.iter().any(|w| &w.repo == *repo && w.is_managed)
        })
        .count();
    let artifacts = vault
        .inspect_requirement_artifacts(id)
        .map(|a| ArtifactsSummary {
            has_original: a.has_original,
            has_handoff: a.has_handoff,
            handoff_lines: a.handoff_lines,
            asset_count: a.assets.len(),
            extra_doc_count: a.extra_docs.len(),
        })
        .unwrap_or_default();
    let plan_draft = draft.map(|d| PlanDraftSummary {
        token: d.token,
        source: d.source,
        workflow: d.workflow,
        repo_count: d.tasks.len(),
        rationale: d.rationale.clone(),
        uncertainties: d.uncertainties.clone(),
    });
    let mut latest_cicd: Vec<CicdLinkSummary> = Vec::new();
    if include_cicd {
        let mut seen = BTreeSet::new();
        for wt in &linked_wts {
            for link in db.cicd_links_for_repo(entry.key, &wt.repo, &wt.branch, None, 2) {
                let dedup = (link.run_id.clone(), link.repo_rel.clone());
                if seen.insert(dedup) {
                    latest_cicd.push(link);
                }
            }
        }
    }
    let delivery_finished = is_managed
        && !assigned_repos.is_empty()
        && assigned_repos.iter().all(|r| finished_repos.contains(r));

    let validation_policy = crate::registry::trees::validation_policy_for_workspace(db, entry.key);
    let (machine, human, evidence_stale) = derive_delivery_signals(
        doc.project.as_ref().and_then(|p| p.delivery.as_ref()),
        &assigned_repos,
        &validation_policy,
        is_managed,
    );
    let open_notes = if is_managed {
        vault.count_open_notes(page)
    } else {
        0
    };

    build_requirement_summary(&SummaryInput {
        id,
        title: &doc.title,
        has_doc: true,
        is_managed,
        is_investigation,
        approved,
        has_closure,
        state: st,
        round: doc.round.unwrap_or(1),
        year: crate::LocalVault::extract_req_year(Some(&page.path), id),
        tags: &doc.tags,
        assigned_repos: &assigned_repos,
        managed_ready_repos,
        worktrees: &linked_wts,
        latest_cicd: &latest_cicd,
        artifacts,
        plan_draft,
        machine,
        human,
        validation_policy: &validation_policy,
        missing_checks: &[],
        open_notes,
        evidence_stale,
        delivery_finished,
    })
}

impl WorkspaceMcpHandler<'_> {
    pub(super) fn tool_requirement_list(&self, args: &Value) -> Result<Value, String> {
        let params: RequirementListArgs = parse_args(args)?;
        let (entry, _) = self.resolve_workspace(params.workspace.as_deref())?;
        let (vault, library) = self.open_vault_and_library(&entry)?;
        let state_filter = opt_str(args, "state")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let tag_filter = opt_str(args, "tag")
            .map(|s| s.trim().trim_start_matches('#').to_lowercase())
            .filter(|s| !s.is_empty());
        let repo_filter = opt_str(args, "repo")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let year_filter = opt_str(args, "year")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let has_worktree = args.get("has_worktree").and_then(Value::as_bool);
        let only_triage = args
            .get("only_triage")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let query = opt_str(args, "query")
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty());

        let all_wts = self.collect_all_worktrees_live(&entry);
        let drafts_by_id: BTreeMap<String, Proposal> = vault
            .notebook()
            .map(|book| {
                book.drafts
                    .into_values()
                    .filter(|d| d.action == WorkAction::Adopt)
                    .map(|d| (d.id.clone(), d))
                    .collect()
            })
            .unwrap_or_default();

        let mut available_tags_map: BTreeMap<String, (String, usize)> = BTreeMap::new();
        let mut items = Vec::new();
        for page in library.pages.values() {
            let doc = &page.document;
            if doc.kind != Kind::Requirement {
                continue;
            }
            for tag in &doc.tags {
                let folded = tag.to_lowercase();
                available_tags_map
                    .entry(folded)
                    .and_modify(|(_, c)| *c += 1)
                    .or_insert_with(|| (tag.clone(), 1));
            }
            let st = doc.state.as_deref().unwrap_or("new");
            if let Some(want) = state_filter
                && st != want
            {
                continue;
            }
            if let Some(ref want_tag) = tag_filter
                && !doc.tags.iter().any(|t| t.to_lowercase() == *want_tag)
            {
                continue;
            }
            if let Some(ref q) = query
                && !doc.key.id.to_lowercase().contains(q)
                && !doc.title.to_lowercase().contains(q)
                && !doc.tags.iter().any(|t| t.to_lowercase().contains(q))
            {
                continue;
            }
            let summary = summarize_requirement(
                self.db,
                &entry,
                &vault,
                page,
                &all_wts,
                drafts_by_id.get(&doc.key.id),
                false,
            );
            if let Some(want_year) = year_filter
                && summary.year.as_deref() != Some(want_year)
            {
                continue;
            }
            if let Some(want_repo) = repo_filter {
                let hit_assigned = summary.assigned_repos.iter().any(|r| r == want_repo);
                let hit_wt = summary.worktrees.iter().any(|w| w.repo == want_repo);
                if !hit_assigned && !hit_wt {
                    continue;
                }
            }
            if let Some(want_wt) = has_worktree
                && (!summary.worktrees.is_empty()) != want_wt
            {
                continue;
            }
            if only_triage
                && summary.governance != gitspace_domain::documents::GovernanceMode::Triage
            {
                continue;
            }
            items.push(json!({
                "id": doc.key.id,
                "title": doc.title,
                "slug": doc.slug,
                "tags": doc.tags,
                "state": st,
                "state_label": requirement_state_label(st),
                "round": doc.round.unwrap_or(1),
                "year": summary.year,
                "managed": doc.project.is_some(),
                "governance_mode": summary.governance.key(),
                "governance_label": summary.governance.label(),
                "assigned_repos": summary.assigned_repos,
                "worktree_count": summary.worktrees.len(),
                "idle_worktree_count": summary.idle_worktree_count,
                "has_handoff": summary.artifacts.has_handoff,
                "has_plan_draft": summary.plan_draft.is_some(),
                "drift_count": summary.drift_warnings.len(),
                "path": page.path.display().to_string(),
            }));
        }
        items.sort_by(|a, b| {
            let ai = a["id"].as_str().unwrap_or("");
            let bi = b["id"].as_str().unwrap_or("");
            bi.cmp(ai)
        });
        let available_tags: BTreeMap<String, usize> = available_tags_map.into_values().collect();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "requirements": items,
            "available_tags": available_tags,
            "total": items.len(),
        }))
    }

    pub(super) fn tool_requirement_get(&self, args: &Value) -> Result<Value, String> {
        let params: RequirementGetArgs = parse_args(args)?;
        let id = require_arg(params.id, "id")?;
        let (entry, _) = self.resolve_workspace(params.workspace.as_deref())?;
        let (vault, library) = self.open_vault_and_library(&entry)?;
        let layout = gitspace_application::documents::DocumentStore::layout(&vault).clone();
        let page = library
            .find(&DocKey {
                workspace: entry.key,
                id: id.to_owned(),
            })
            .filter(|p| p.document.kind == Kind::Requirement)
            .ok_or_else(|| format!("未找到需求：{id}"))?;
        let all_wts = self.collect_all_worktrees_live(&entry);
        let draft = vault.notebook().ok().and_then(|book| {
            book.drafts
                .into_values()
                .find(|d| d.action == WorkAction::Adopt && d.id == id)
        });
        let summary = summarize_requirement(
            self.db,
            &entry,
            &vault,
            page,
            &all_wts,
            draft.as_ref(),
            true,
        );
        let linked_wts = self.worktrees_json_from_live(&summary.worktrees);
        let body = truncate_utf8(page.body(), MAX_DOC_READ_BYTES);
        let req_dir = page.path.parent().map(|p| p.display().to_string());
        let next_seq = library.next_session_seq(&id, &layout);
        let docs: Vec<Value> = library
            .requirement_docs(&id)
            .into_iter()
            .map(|p| session_doc_json(&vault, &p, &id))
            .collect();
        let my_tags: std::collections::BTreeSet<String> = page
            .document
            .tags
            .iter()
            .map(|t| t.to_lowercase())
            .collect();
        let mut related: Vec<(usize, Value)> = Vec::new();
        if !my_tags.is_empty() {
            for other in library.pages.values() {
                let od = &other.document;
                if od.kind != Kind::Requirement || od.key.id == page.document.key.id {
                    continue;
                }
                let shared: Vec<String> = od
                    .tags
                    .iter()
                    .filter(|t| my_tags.contains(&t.to_lowercase()))
                    .cloned()
                    .collect();
                if !shared.is_empty() {
                    related.push((
                        shared.len(),
                        json!({
                            "id": od.key.id,
                            "title": od.title,
                            "state": od.state.as_deref().unwrap_or("new"),
                            "shared_tags": shared,
                        }),
                    ));
                }
            }
            related.sort_by(|a, b| {
                b.0.cmp(&a.0).then_with(|| {
                    let ai = a.1["id"].as_str().unwrap_or("");
                    let bi = b.1["id"].as_str().unwrap_or("");
                    bi.cmp(ai)
                })
            });
            related.truncate(5);
        }
        let related_by_tags: Vec<Value> = related.into_iter().map(|(_, v)| v).collect();
        let st = page.document.state.as_deref().unwrap_or("new");
        let spec_ledger = self.db.read_spec_versions(&entry, &id).ok();
        let effective_spec = spec_ledger.as_ref().map(|l| l.effective_view());
        let spec_version = spec_ledger.as_ref().map(|l| l.current_version);
        let latest_checkpoints: Vec<Value> = self
            .db
            .latest_checkpoints_by_repo(entry.key, &id)
            .unwrap_or_default()
            .into_iter()
            .map(|c| {
                json!({
                    "id": c.id.to_string(),
                    "repo": c.repo,
                    "coding_round": c.coding_round,
                    "is_initial": c.is_initial,
                    "source": c.source,
                    "summary": c.summary,
                    "created_at": c.created_at,
                    "changed_file_count": c.changed_files.len(),
                })
            })
            .collect();
        let handoff_staleness = self.db.evaluate_handoff_staleness(&entry, &id);
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "id": page.document.key.id,
            "title": page.document.title,
            "slug": page.document.slug,
            "tags": page.document.tags,
            "related_by_tags": related_by_tags,
            "state": st,
            "state_label": requirement_state_label(st),
            "round": page.document.round.unwrap_or(1),
            "spec_version": spec_version,
            "effective_spec": effective_spec,
            "latest_checkpoints": latest_checkpoints,
            "handoff_staleness": handoff_staleness,
            "managed": page.document.project.is_some(),
            "governance_mode": summary.governance.key(),
            "governance_label": summary.governance.label(),
            "stages": summary.ledger.stages,
            "dod_summary": summary.dod,
            "drift_warnings": summary.drift_warnings,
            "plan_draft": summary.plan_draft,
            "latest_cicd": summary.latest_cicd,
            "artifacts": summary.artifacts,
            "path": page.path.display().to_string(),
            "disk_path": vault.disk_path(page).display().to_string(),
            "req_dir": req_dir,
            "next_seq": next_seq,
            "next_prefix": layout.session_docs.format_prefix(next_seq),
            "documents": docs,
            "worktrees": linked_wts,
            "body": body.0,
            "truncated": body.1,
        }))
    }

    pub(super) fn tool_requirement_create(
        &self,
        client: Uuid,
        args: &Value,
    ) -> Result<Value, String> {
        let started = Instant::now();
        let title = req_str(args, "title")?;
        let raw_body = req_str(args, "body")?;
        let workflow = opt_str(args, "workflow").unwrap_or("development");
        let mut repos = opt_str_vec(args, "repos");
        if !matches!(workflow, "development" | "investigation" | "lightweight")
            || (workflow != "development" && !repos.is_empty())
        {
            return Err(
                "workflow 仅支持 development、investigation 或 lightweight，只有研发可指定 repos"
                    .into(),
            );
        }
        let original = opt_str(args, "original_text").filter(|s| !s.trim().is_empty());
        let images: Vec<PathBuf> = opt_str_vec(args, "image_paths")
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let want_state = opt_str(args, "state")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("new");
        if !matches!(want_state, "new" | "active" | "review" | "done") {
            return Err(format!("不支持的需求状态：{want_state}"));
        }
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let (vault, library) = self.open_vault_and_library(&entry)?;
            let layout = gitspace_application::documents::DocumentStore::layout(&vault).clone();
            let (_, effective) = self.load_effective_policy(&entry, ".")?;
            let (style, max_chars) = slug_policy(&effective)?;
            let explicit_slug = opt_str(args, "slug")
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let draft_slug = if style != SlugStyle::DocSlug || explicit_slug.is_some() {
                Some(resolve_slug(
                    explicit_slug,
                    None,
                    Some(title),
                    style,
                    max_chars,
                )?)
            } else {
                None
            };
            let id = match opt_str(args, "id").map(str::trim).filter(|s| !s.is_empty()) {
                Some(custom) => custom.to_owned(),
                None => next_requirement_id(&library, &layout),
            };
            let tags = normalize_tags(
                args.get("tags")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            );
            let body = ensure_single_h1(title, raw_body);
            let draft = Draft {
                id: id.clone(),
                kind: Kind::Requirement,
                title: title.to_owned(),
                slug: draft_slug,
                tags,
                body,
            };
            if workflow == "development" && repos.is_empty() {
                let profile = self.read_profile(&entry)?;
                if let [only] = profile.repositories.as_slice() {
                    repos.push(only.relative_path.display().to_string());
                }
            }
            let mut intake = vault.clone();
            intake.separate_intake = true;
            let created = create_document(&intake, &draft).map_err(format_save_error)?;
            // 正文已持久化。分步返回归档与分工失败，调用方可按编号补救，不重复创建。
            let snapshot = format!("> 首版正文快照（未单独提供用户原话）\n\n{raw_body}");
            let source = if original.is_some() {
                "original_text"
            } else {
                "body_snapshot"
            };
            let archive = match vault.append_original_requirement(
                &id,
                Some(original.unwrap_or(&snapshot)),
                &images,
            ) {
                Ok((path, names)) => {
                    json!({"status":"saved", "path":path, "source":source, "images":names})
                }
                // 单张截图路径过期也不能丢掉已收到的原话。
                Err(e) if !images.is_empty() => match vault.append_original_requirement(
                    &id,
                    Some(original.unwrap_or(&snapshot)),
                    &[],
                ) {
                    Ok((path, _)) => {
                        json!({"status":"images_pending","source":source,"path":path,"images":[],"error":e.to_string(),
                        "next_step":"文字已存档，仅用 requirement_asset_attach 追加有效图片"})
                    }
                    Err(archive_error) => {
                        json!({"status":"failed","source":source,"error":archive_error.to_string(),
                        "next_step":"请按已创建的编号调用 requirement_asset_attach 补录原话和有效图片，不要重复创建"})
                    }
                },
                Err(e) => {
                    json!({"status":"failed", "source":source, "error":e.to_string(), "next_step":"请按已创建的编号调用 requirement_asset_attach 补录原话和有效图片，不要重复创建"})
                }
            };
            let final_page = if want_state != "new" {
                set_requirement_state(&vault, created, want_state).map_err(|err| {
                    format!(
                        "需求 {id} 已创建，状态更新失败，请先查询记录，不要重复创建 · {}",
                        format_save_error(err)
                    )
                })?
            } else {
                created
            };
            let mut created_docs = Vec::new();
            let mut next_seq = layout.session_docs.start_index;
            if layout.session_docs.enabled
                && let Some(req_dir) = final_page.path.parent()
            {
                for slot in &layout.session_docs.slots {
                    if !slot.auto_create {
                        continue;
                    }
                    let seq = slot.seq.unwrap_or(next_seq);
                    let ext = slot
                        .extension
                        .trim()
                        .trim_start_matches('.')
                        .to_ascii_lowercase();
                    if let Ok(filename) = layout.session_docs.format_filename(seq, &slot.name, &ext)
                    {
                        let rel = req_dir.join(&filename);
                        let content = if ext == "md" || ext == "markdown" {
                            ensure_single_h1(&slot.name, &slot.template)
                        } else {
                            slot.template.clone()
                        };
                        if let Ok(sub) = create_file_document(&vault, rel, content) {
                            created_docs.push(session_doc_json(
                                &vault,
                                &sub,
                                &final_page.document.key.id,
                            ));
                            next_seq = next_seq.max(seq.saturating_add(1));
                        }
                    }
                }
            }
            let plan = match workflow {
                "lightweight" => json!({"status":"lightweight"}),
                _ if want_state == "done" => json!({"status":"already_done", "next_step":"历史完成记录仅归档，不创建待审草案"}),
                _ => self.save_intake_plan(client, &json!({
                    "workspace":entry.key.0.to_string(), "req_id":id, "workflow":workflow, "repos":repos,
                }), true).unwrap_or_else(|e|json!({"status":"failed","error":e,"next_step":"按已创建的需求编号调用 requirement_plan_draft 重试"})),
            };
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "id": final_page.document.key.id,
                "archive": archive,
                "plan": plan,
                "title": final_page.document.title,
                "slug": final_page.document.slug,
                "tags": final_page.document.tags,
                "state": final_page.document.state.as_deref().unwrap_or(want_state),
                "path": final_page.path.display().to_string(),
                "disk_path": vault.disk_path(&final_page).display().to_string(),
                "req_dir": final_page.path.parent().map(|p| p.display().to_string()),
                "next_seq": next_seq,
                "created_docs": created_docs,
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_create",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    pub(super) fn tool_requirement_set_state(
        &self,
        client: Uuid,
        args: &Value,
    ) -> Result<Value, String> {
        let started = Instant::now();
        let id = req_str(args, "id")?;
        let next_state = req_str(args, "state")?;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let (vault, library) = self.open_vault_and_library(&entry)?;
            let page = library
                .find(&DocKey {
                    workspace: entry.key,
                    id: id.to_owned(),
                })
                .filter(|p| p.document.kind == Kind::Requirement)
                .cloned()
                .ok_or_else(|| format!("未找到需求：{id}"))?;
            let prev = page.document.state.clone().unwrap_or_else(|| "new".into());
            let updated =
                set_requirement_state(&vault, page, next_state).map_err(format_save_error)?;
            let mut payload = json!({
                "workspace": entry.key.0.to_string(),
                "id": updated.document.key.id,
                "previous_state": prev,
                "state": updated.document.state.as_deref().unwrap_or(next_state),
                "state_label": requirement_state_label(updated.document.state.as_deref().unwrap_or(next_state)),
                "path": updated.path.display().to_string(),
            });
            if next_state == "done" {
                let remaining = self.find_req_worktrees_live(&entry, id);
                if !remaining.is_empty() {
                    let reminders: Vec<Value> = remaining
                        .into_iter()
                        .map(|wt| {
                            let hint = if wt.dirty_count > 0 || wt.untracked_count > 0 {
                                "存在未提交或未跟踪改动，请核实后再清理"
                            } else if wt.is_idle_zero_diff {
                                "零改动闲置工作树，建议预览并安全移除（保留分支）"
                            } else {
                                "存在本地提交，确认已合入或保留后再清理"
                            };
                            json!({
                                "repo": wt.repo,
                                "branch": wt.branch,
                                "path": wt.path,
                                "dirty_count": wt.dirty_count,
                                "untracked_count": wt.untracked_count,
                                "is_idle_zero_diff": wt.is_idle_zero_diff,
                                "hint": hint,
                            })
                        })
                        .collect();
                    payload["cleanup_reminders"] = json!(reminders);
                }
            }
            Ok(payload)
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_set_state",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    pub(super) fn tool_requirement_set_tags(
        &self,
        client: Uuid,
        args: &Value,
    ) -> Result<Value, String> {
        let started = Instant::now();
        let id = req_str(args, "id")?;
        let raw_tags = args
            .get("tags")
            .and_then(Value::as_array)
            .ok_or_else(|| "参数 tags 必须是字符串数组（传空数组可清空全部标签）".to_owned())?;
        let tags = normalize_tags(raw_tags.iter().filter_map(Value::as_str).map(str::to_owned));
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let (vault, library) = self.open_vault_and_library(&entry)?;
            let page = library
                .find(&DocKey {
                    workspace: entry.key,
                    id: id.to_owned(),
                })
                .filter(|p| p.document.kind == Kind::Requirement)
                .cloned()
                .ok_or_else(|| format!("未找到需求：{id}"))?;
            let prev = page.document.tags.clone();
            let updated = set_requirement_tags(&vault, page, &tags).map_err(format_save_error)?;
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "id": updated.document.key.id,
                "previous_tags": prev,
                "tags": updated.document.tags,
                "path": updated.path.display().to_string(),
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_set_tags",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    /// 显式提交立项草案时要求完整分工。
    pub(super) fn tool_requirement_plan_draft(
        &self,
        client: Uuid,
        args: &Value,
    ) -> Result<Value, String> {
        self.save_intake_plan(client, args, false)
    }

    /// 新建阶段允许无分工的待分诊草稿，正式研发立项仍由领域层强制校验仓库。
    fn save_intake_plan(
        &self,
        client: Uuid,
        args: &Value,
        creating: bool,
    ) -> Result<Value, String> {
        let started = Instant::now();
        let req_id = req_str(args, "req_id")?;
        let raw_repos: Vec<String> = match args.get("repos") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(arr)) => arr
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
            Some(_) => return Err("参数 repos 必须是字符串数组".to_owned()),
        };
        let workflow = match opt_str(args, "workflow")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("development")
        {
            "development" => Workflow::Development,
            "investigation" => Workflow::Investigation,
            other => {
                return Err(format!(
                    "不支持的 workflow：{other}（仅允许 development / investigation）"
                ));
            }
        };
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let (vault, library) = self.open_vault_and_library(&entry)?;
            let profile = self.read_profile(&entry)?;
            let page = library
                .pages
                .get(req_id)
                .ok_or_else(|| format!("未找到需求：{req_id}"))?;
            let mut draft = Proposal::from_page(page).map_err(|e| e.to_string())?;
            if draft.action != WorkAction::Adopt {
                return Err(format!("需求 {req_id} 已立项或不可提交立项草案"));
            }
            draft.workflow = workflow;
            draft.source = ProposalSource::ExternalMcp;
            draft.rationale = opt_str(args, "rationale")
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            draft.uncertainties = opt_str_vec(args, "uncertainties")
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            let rationale_out = draft.rationale.clone();
            draft.tasks.clear();
            let mut repos_out = Vec::with_capacity(raw_repos.len());
            for raw in &raw_repos {
                let (repo_query, desc) = if let Some((l, r)) = raw.split_once(':') {
                    (l.trim(), r.trim())
                } else if let Some((l, r)) = raw.split_once('：') {
                    (l.trim(), r.trim())
                } else {
                    (raw.trim(), "")
                };
                if repo_query.is_empty() {
                    return Err(format!("无效的分工条目：{raw}"));
                }
                let co = pick_repo(&profile.repositories, Some(repo_query))?;
                let repo_rel = co.relative_path.display().to_string();
                if draft.tasks.contains_key(&repo_rel) {
                    return Err(format!("分工仓重复：{repo_rel}"));
                }
                let mut task =
                    TaskInput::for_checkout(co).map_err(|e| format!("构造仓库身份失败 · {e}"))?;
                task.item = if desc.is_empty() {
                    format!("{} · {repo_rel} 实现", page.document.title)
                } else {
                    desc.to_owned()
                };
                repos_out.push(json!({
                    "repo": repo_rel,
                    "item": task.item,
                }));
                draft.tasks.insert(repo_rel, task);
            }
            let needs_repos = workflow == Workflow::Development && draft.tasks.is_empty();
            if needs_repos {
                if !creating {
                    return Err("研发立项草案至少需指定一个已登记仓库".into());
                }
                draft
                    .uncertainties
                    .push("待核实分工仓库。请在审核前补充仓库与任务。".into());
            }
            let mut book = vault
                .notebook()
                .map_err(|e| format!("读取立项草稿本失败 · {e}"))?;
            let existing_token = book
                .drafts
                .values()
                .find(|d| d.action == WorkAction::Adopt && d.id == req_id)
                .map(|d| d.token);
            let action_label = if let Some(tok) = existing_token {
                draft.token = tok;
                "updated"
            } else {
                "created"
            };
            if creating && existing_token.is_some() {
                return Err("已有待审草稿，请先核对分工，未覆盖".into());
            }
            let uncertainties_out = draft.uncertainties.clone();
            let draft_token = draft.token;
            book.drafts.insert(draft_token, draft);
            vault
                .save_notebook(book)
                .map_err(|e| format!("保存立项草案失败 · {e}"))?;
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "req_id": &req_id,
                "draft_token": draft_token.to_string(),
                "action": action_label,
                "workflow": match workflow {
                    Workflow::Development => "development",
                    Workflow::Investigation => "investigation",
                },
                "repos": repos_out,
                "source": "external_mcp",
                "rationale": rationale_out,
                "uncertainties": uncertainties_out,
                "status": if needs_repos {"needs_repos"} else {"draft_pending_human_confirmation"},
                "next_step": if needs_repos {"请用 workspace_overview 核实仓库后调用 requirement_plan_draft 补充分工"} else {"请在 GitSpace 桌面端「需求」页核对「审核立项草案」并点击确认立项，随后即可进入受管任务树流程。"},
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_plan_draft",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    pub(super) fn tool_requirement_doc_list(&self, args: &Value) -> Result<Value, String> {
        let req_id = req_str(args, "req_id")?;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let (vault, library) = self.open_vault_and_library(&entry)?;
        let layout = gitspace_application::documents::DocumentStore::layout(&vault).clone();
        let req_page = library
            .find(&DocKey {
                workspace: entry.key,
                id: req_id.to_owned(),
            })
            .filter(|p| p.document.kind == Kind::Requirement)
            .ok_or_else(|| format!("未找到需求：{req_id}"))?;
        let req_dir = req_page
            .path
            .parent()
            .ok_or_else(|| format!("需求 {req_id} 缺少独立目录"))?;
        let next_seq = library.next_session_seq(req_id, &layout);
        let docs: Vec<Value> = library
            .requirement_docs(req_id)
            .into_iter()
            .map(|p| session_doc_json(&vault, &p, req_id))
            .collect();
        Ok(json!({
            "workspace": entry.key.0.to_string(),
            "req_id": &req_id,
            "req_title": req_page.document.title,
            "req_dir": req_dir.display().to_string(),
            "disk_dir": vault.root().join(req_dir).display().to_string(),
            "next_seq": next_seq,
            "next_prefix": layout.session_docs.format_prefix(next_seq),
            "session_docs": layout.session_docs,
            "documents": docs,
            "total": docs.len(),
        }))
    }

    pub(super) fn tool_requirement_doc_upsert(
        &self,
        client: Uuid,
        args: &Value,
    ) -> Result<Value, String> {
        let started = Instant::now();
        let req_id = req_str(args, "req_id")?;
        let name = req_str(args, "name")?;
        let content = req_str(args, "content")?;
        let ext_raw = opt_str(args, "extension")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("md");
        let ext = ext_raw.trim_start_matches('.').to_ascii_lowercase();
        let explicit_seq = args.get("seq").and_then(Value::as_u64).map(|n| n as u16);
        let title_arg = opt_str(args, "title")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let subdir = opt_str(args, "subdir")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let link_from_primary = args
            .get("link_from_primary")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = self.upsert_requirement_doc_inner(
            &entry,
            req_id,
            name,
            content,
            &ext,
            explicit_seq,
            title_arg,
            subdir,
            link_from_primary,
            None,
            None,
            None,
        );
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_doc_upsert",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn upsert_requirement_doc_inner(
        &self,
        entry: &WorkspaceRef,
        req_id: &str,
        name: &str,
        content: &str,
        ext: &str,
        explicit_seq: Option<u16>,
        title_arg: Option<&str>,
        subdir: Option<&str>,
        link_from_primary: bool,
        expected_version: Option<&str>,
        tags: Option<&[String]>,
        aliases: Option<&[String]>,
    ) -> Result<Value, String> {
        let (vault, library) = self.open_vault_and_library(entry)?;
        let layout = gitspace_application::documents::DocumentStore::layout(&vault).clone();
        if !valid_extension(ext) {
            return Err(format!("不支持的文件扩展名：{ext}"));
        }
        let is_md = matches!(ext, "md" | "markdown");
        if !is_md
            && (!layout.enable_script_docs
                || !layout
                    .effective_script_extensions()
                    .iter()
                    .any(|e| e == ext))
        {
            return Err(format!(
                "扩展名 .{ext} 未在文档库脚本支持列表中启用（可用 doc_config_get 查看）"
            ));
        }
        let req_page = library
            .find(&DocKey {
                workspace: entry.key,
                id: req_id.to_owned(),
            })
            .filter(|p| p.document.kind == Kind::Requirement)
            .cloned()
            .ok_or_else(|| format!("未找到需求：{req_id}"))?;
        if !req_page.document.write_policy.is_writable() {
            return Err(req_page.document.write_policy.reason_text().into());
        }
        let req_dir = req_page
            .path
            .parent()
            .ok_or_else(|| format!("需求 {req_id} 缺少独立目录"))?
            .to_path_buf();
        let mut target_dir = req_dir.clone();
        if let Some(sub) = subdir {
            if !safe_relative(sub) || sub.split('/').any(|s| s.starts_with('.')) {
                return Err(format!("子目录路径不合法：{sub}"));
            }
            target_dir = target_dir.join(sub);
        }
        let existing_docs = library.requirement_docs(req_id);
        let name_clean = name
            .trim()
            .strip_suffix(&format!(".{ext}"))
            .unwrap_or(name.trim());
        let name_no_prefix = strip_leading_seq(name_clean);
        let matched = existing_docs.iter().find(|p| {
            if p.document.key.id == req_id && p.document.kind == Kind::Requirement {
                return false;
            }
            if p.path.parent() != Some(target_dir.as_path()) {
                return false;
            }
            let Some(fname) = p.path.file_name().and_then(|s| s.to_str()) else {
                return false;
            };
            let f_ext = p
                .path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if f_ext != ext {
                return false;
            }
            let f_stem = p.path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            fname == name.trim()
                || f_stem == name_clean
                || (explicit_seq.is_none() && strip_leading_seq(f_stem) == name_no_prefix)
                || (explicit_seq.is_some()
                    && parse_numeric_prefix(fname).map(|n| n as u16) == explicit_seq
                    && strip_leading_seq(f_stem) == name_no_prefix)
        });
        let mut final_body = if is_md {
            if content.trim_start().starts_with("---\n")
                || content.trim_start().starts_with("---\r\n")
            {
                if content.ends_with('\n') {
                    content.to_owned()
                } else {
                    format!("{content}\n")
                }
            } else {
                let heading = title_arg.unwrap_or(name_no_prefix);
                ensure_single_h1(heading, content)
            }
        } else {
            content.to_owned()
        };
        if is_md && (tags.is_some() || aliases.is_some()) {
            let patch = gitspace_domain::documents::FrontmatterPatch {
                tags: tags.map(|s| s.to_vec()),
                aliases: aliases.map(|s| s.to_vec()),
                ..gitspace_domain::documents::FrontmatterPatch::default()
            };
            final_body = gitspace_domain::documents::Document::patch_frontmatter(
                &final_body,
                &layout,
                &patch,
            )?;
        }
        let (action, saved_page) = if let Some(existing) = matched {
            if let Some(want_ver) = expected_version
                && existing.version.0 != want_ver
            {
                return Err("expected_version 与当前磁盘版本不一致，已拒绝覆盖".into());
            }
            let updated =
                save_raw(&vault, existing.clone(), final_body).map_err(format_save_error)?;
            ("updated", updated)
        } else {
            if expected_version.is_some() {
                return Err("目标需求子文档不存在，传入 expected_version 时拒绝静默新建".into());
            }
            let seq = explicit_seq.unwrap_or_else(|| library.next_session_seq(req_id, &layout));
            let filename = layout.session_docs.format_filename(seq, name, ext)?;
            let rel_path = target_dir.join(&filename);
            if is_sensitive_doc_name(&rel_path) {
                return Err("敏感文件名禁止写入需求目录".into());
            }
            let created =
                create_file_document(&vault, rel_path, final_body).map_err(format_save_error)?;
            ("created", created)
        };
        let mut linked = false;
        if link_from_primary && req_page.document.state.as_deref() != Some("done") {
            let wiki = saved_page.wiki();
            let target_rel = saved_page.path.display().to_string();
            let already = req_page.raw.contains(&target_rel)
                || req_page
                    .path
                    .with_extension("")
                    .to_str()
                    .is_some_and(|no_ext| req_page.raw.contains(no_ext));
            if !already {
                let mut next_raw = req_page.raw.to_string();
                if !next_raw.ends_with('\n') {
                    next_raw.push('\n');
                }
                next_raw.push_str(&format!("\n- {wiki}\n"));
                if save_raw(&vault, req_page, next_raw).is_ok() {
                    linked = true;
                }
            }
        }
        let next_seq = {
            let sources = vault
                .collect(None, None)
                .map_err(|e| format!("回读文档库失败 · {e}"))?;
            Library::assemble(entry.key, &sources).next_session_seq(req_id, &layout)
        };
        Ok(json!({
            "action": action,
            "workspace": entry.key.0.to_string(),
            "req_id": &req_id,
            "id": saved_page.document.key.id,
            "title": saved_page.document.title,
            "extension": ext,
            "format": format_name(&saved_page.document.format),
            "path": saved_page.path.display().to_string(),
            "disk_path": vault.disk_path(&saved_page).display().to_string(),
            "version": saved_page.version.0,
            "wiki_link": saved_page.wiki(),
            "linked_from_primary": linked,
            "next_seq": next_seq,
        }))
    }

    pub(super) fn collect_all_worktrees_live(
        &self,
        entry: &WorkspaceRef,
    ) -> Vec<WorktreeLiveStatus> {
        let scoped = self.db.scoped(entry.clone());
        let (Ok(profile), Ok(catalog)) = (scoped.read(entry), scoped.load()) else {
            return vec![];
        };
        let port = LocalWorkspace::new(scoped, catalog);
        let mut out = Vec::new();
        for co in &profile.repositories {
            let Ok(opts) = port.repo_checkout_options(co) else {
                continue;
            };
            let journal =
                gitspace_application::trees::TreePort::journal(&port, co).unwrap_or_default();
            for opt in opts {
                if opt.is_primary {
                    continue;
                }
                out.push(port.inspect_worktree_live_status(co, &opt, &journal));
            }
        }
        out
    }

    pub(super) fn find_req_worktrees_live(
        &self,
        entry: &WorkspaceRef,
        req_id: &str,
    ) -> Vec<WorktreeLiveStatus> {
        self.collect_all_worktrees_live(entry)
            .into_iter()
            .filter(|wt| {
                wt.owner_req_id.as_deref() == Some(req_id)
                    || matches_requirement_id(req_id, &wt.branch, Path::new(&wt.path))
            })
            .collect()
    }

    pub(super) fn worktrees_json_from_live(&self, wts: &[WorktreeLiveStatus]) -> Vec<Value> {
        wts.iter()
            .map(|wt| {
                json!({
                    "repo": wt.repo,
                    "branch": wt.branch,
                    "path": wt.path,
                    "binding_kind": if wt.is_managed { "managed" } else { "linked_observed" },
                    "is_claimed": wt.is_claimed,
                    "ahead": wt.ahead,
                    "behind": wt.behind,
                    "dirty_count": wt.dirty_count,
                    "untracked_count": wt.untracked_count,
                    "is_idle_zero_diff": wt.is_idle_zero_diff,
                    "latest_commit_short": wt.latest_commit_short,
                    "latest_commit_subject": wt.latest_commit_subject,
                    "error": wt.error,
                })
            })
            .collect()
    }

    pub(super) fn tool_requirement_handoff_get(&self, args: &Value) -> Result<Value, String> {
        let params: RequirementHandoffGetArgs = parse_args(args)?;
        let req_id = require_arg(params.req_id, "req_id")?;
        let tier = match params.level.as_deref() {
            Some(raw) => gitspace_application::handoff::HandoffTier::parse(raw)
                .ok_or_else(|| format!("不支持的 level：{raw}（可选 summary / detail / full）"))?,
            None => gitspace_application::handoff::HandoffTier::Summary,
        };
        let (entry, _) = self.resolve_workspace(params.workspace.as_deref())?;
        let (vault, _) = self.open_vault_and_library(&entry)?;
        let artifacts = vault
            .inspect_requirement_artifacts(&req_id)
            .map_err(|e| format!("检查需求产物失败 · {e}"))?;
        let content = vault
            .read_requirement_handoff(&req_id)
            .map_err(|e| format!("读取 handoff.md 失败 · {e}"))?;
        let handoff_version = content
            .as_deref()
            .map(|s| gitspace_application::sha256_hex(s.as_bytes()));
        let staleness = self.db.evaluate_handoff_staleness(&entry, &req_id);
        let spec_ledger = self.db.read_spec_versions(&entry, &req_id).ok();
        let latest_checkpoints = self
            .db
            .latest_checkpoints_by_repo(entry.key, &req_id)
            .unwrap_or_default();
        let mut resp = json!({
            "workspace": entry.key.0.to_string(),
            "req_id": &req_id,
            "level": tier,
            "exists": content.is_some(),
            "handoff_version": handoff_version,
            "handoff_lines": artifacts.handoff_lines,
            "content": content,
            "staleness": staleness,
            "spec_version": spec_ledger.as_ref().map(|l| l.current_version),
            "latest_checkpoints": latest_checkpoints.iter().map(|c| json!({
                "id": c.id.to_string(),
                "repo": c.repo,
                "coding_round": c.coding_round,
                "is_initial": c.is_initial,
                "summary": c.summary,
                "created_at": c.created_at,
                "changed_file_count": c.changed_files.len(),
            })).collect::<Vec<_>>(),
            "artifacts": {
                "has_original": artifacts.has_original,
                "has_handoff": artifacts.has_handoff,
                "assets": artifacts.assets,
                "extra_docs": artifacts.extra_docs,
            },
        });
        if matches!(
            tier,
            gitspace_application::handoff::HandoffTier::Detail
                | gitspace_application::handoff::HandoffTier::Full
        ) {
            let state = self
                .db
                .load_handoff_state(entry.key, &req_id)
                .ok()
                .flatten();
            resp["handoff_state"] = serde_json::to_value(state).unwrap_or(Value::Null);
            resp["effective_spec"] = spec_ledger
                .as_ref()
                .map(|l| serde_json::to_value(l.effective_view()).unwrap_or(Value::Null))
                .unwrap_or(Value::Null);
        }
        if tier == gitspace_application::handoff::HandoffTier::Full {
            let orig_excerpt = vault
                .resolve_requirement_dir(&req_id)
                .ok()
                .and_then(|d| fs::read_to_string(d.join("原始需求.md")).ok())
                .map(|s| truncate_utf8(&s, 8192).0);
            let recent_versions: Vec<Value> = spec_ledger
                .as_ref()
                .map(|l| {
                    l.versions
                        .iter()
                        .rev()
                        .take(5)
                        .map(|v| {
                            json!({
                                "spec_version": v.spec_version,
                                "created_at": v.created_at,
                                "summary": v.summary,
                                "reason": v.reason,
                                "changes": v.changes,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            resp["original_excerpt"] = orig_excerpt.map_or(Value::Null, Value::String);
            resp["recent_spec_versions"] = Value::Array(recent_versions);
            resp["recent_checkpoints"] = self
                .db
                .list_checkpoints(entry.key, Some(&req_id), None, 10)
                .map(|list| serde_json::to_value(list).unwrap_or(Value::Null))
                .unwrap_or(Value::Null);
        }
        Ok(resp)
    }

    pub(super) fn tool_requirement_handoff_compact(
        &self,
        client: Uuid,
        args: &Value,
    ) -> Result<Value, String> {
        let started = Instant::now();
        let req_id = req_str(args, "req_id")?;
        let goal = req_str(args, "goal")?;
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let digest = crate::HandoffDigest {
                req_id: req_id.to_owned(),
                updated_at: String::new(),
                goal: goal.to_owned(),
                completed: opt_str_vec(args, "completed"),
                decisions: opt_str_vec(args, "decisions"),
                blockers_or_risks: opt_str_vec(args, "blockers_or_risks"),
                next_actions: opt_str_vec(args, "next_actions"),
                evidence_refs: opt_str_vec(args, "evidence_refs"),
            };
            let req = crate::HandoffCompactV2Request {
                digest,
                effective_rules: opt_str_vec(args, "effective_rules"),
                modified_scope: opt_str_vec(args, "modified_scope"),
                confirmed_conclusions: opt_str_vec(args, "confirmed_conclusions"),
                rejected_options: opt_str_vec(args, "rejected_options"),
                verified_results: opt_str_vec(args, "verified_results"),
                unverified_items: opt_str_vec(args, "unverified_items"),
                human_decisions_needed: opt_str_vec(args, "human_decisions_needed"),
                expected_version: opt_str(args, "expected_version").map(str::to_owned),
            };
            let (path, state) = self
                .db
                .compact_requirement_handoff_v2(&entry, req_id, &req)
                .map_err(|e| format!("写入 handoff.md 失败 · {e}"))?;
            let line_count = fs::read_to_string(&path)
                .map(|s| s.lines().count())
                .unwrap_or(0);
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "req_id": &req_id,
                "path": path.display().to_string(),
                "handoff_version": state.handoff_md_digest,
                "handoff_lines": line_count,
                "max_lines": crate::registry::documents::MAX_HANDOFF_LINES,
                "spec_version": state.spec_version,
                "delivery_round": state.delivery_round,
                "repo_anchors": state.repos.len(),
            }))
        })();
        record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_handoff_compact",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        )
        .map_err(|e| format!("记录交接审计失败 · {e}"))?;
        res
    }

    pub(super) fn tool_requirement_asset_attach(
        &self,
        client: Uuid,
        args: &Value,
    ) -> Result<Value, String> {
        let started = Instant::now();
        let req_id = req_str(args, "req_id")?;
        let text = opt_str(args, "text");
        let image_paths: Vec<PathBuf> = opt_str_vec(args, "image_paths")
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let (entry, _) = self.resolve_workspace(opt_str(args, "workspace"))?;
        let res = (|| -> Result<Value, String> {
            let (vault, _) = self.open_vault_and_library(&entry)?;
            let (orig_path, saved_assets) = vault
                .append_original_requirement(req_id, text, &image_paths)
                .map_err(|e| format!("附加原始需求或图片失败 · {e}"))?;
            Ok(json!({
                "workspace": entry.key.0.to_string(),
                "req_id": &req_id,
                "original_path": orig_path.display().to_string(),
                "saved_assets": saved_assets,
            }))
        })();
        let _ = record_workspace_event(
            self.db,
            entry.key,
            client,
            "requirement_asset_attach",
            if res.is_ok() { "ok" } else { "error" },
            started.elapsed().as_millis(),
        );
        res
    }
}
