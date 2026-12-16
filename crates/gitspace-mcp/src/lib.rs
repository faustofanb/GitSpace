#![recursion_limit = "256"]

//! Local MCP (Model Context Protocol, JSON-RPC 2.0 over stdio) server for GitSpace.
//!
//! Supports Tools (built-in code indexing is opt-in,
//! lightweight requirement/worktree workflow, knowledge FTS5 & portrait generation,
//! workspace init & main-repo guard hooks), Prompts (`prompts/list`, `prompts/get`),
//! and Resources (`resources/list`, `resources/read`) so Antigravity / Codex / Claude Code
//! can run the complete multi-repo engineering lifecycle without Praxis.
//! Destructive Git mutations (`commit`, `push`, `reset --hard`, discard) are intentionally never exposed.

mod notes;

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use gitspace_codegraph::{
    CodeGraphStore, analyze_symbol_impact, build_project_overview, default_codegraph_db_path,
    explore_codebase, list_rest_endpoints, list_sql_tables, render_impact_mermaid_markdown,
    render_overview_mermaid_markdown, search_symbols,
};
use gitspace_knowledge::{KnowledgeStore, default_knowledge_db_path};
use gitspace_plugin_api::{
    BUILTIN_CODEGRAPH_DEFAULT, LifecycleHookEvent, PLUGIN_CODEGRAPH, PLUGIN_KNOWLEDGE, PLUGIN_WORKFLOW, builtin_plugins,
    call_external_plugin_tool, discover_external_plugins, dispatch_lifecycle_hook,
    index_plugins_by_sanitized_id, parse_namespaced_tool, probe_external_plugin_tools,
};
use gitspace_review::{
    AnnotationSeverity, AnnotationStatus, NewAnnotation, ReviewScope, ReviewStore,
    aggregate_task_review_with_keywords, build_ai_review_brief, evaluate_commit_readiness,
    read_annotation_context, run_static_risk_audit,
};
use gitspace_turns::{TurnRepoInput, TurnSource, TurnStore};
use gitspace_workflow::{
    CreateRequirementInput, RegisterArtifactInput, UpdateRequirementInput, WorkflowStore,
    collect_legacy_praxis_ids, create_worktrees_for_requirement, default_workflow_db_path,
    list_merged_requirements, preview_worktrees,
};
use gitspace_workspace::{
    GitSpaceSettings, GuardHookAction, InitWorkspaceRequest, TaskAggregationMode,
    TaskAggregationRule, WorkspaceConfig, audit_workspace_hygiene,
    compute_release_matrix_with_prefix, discover_workspaces, init_workspace_manifest,
    list_file_history, manage_main_repo_guard_hooks, read_praxis_snapshot, run_custom_command,
    scan_workspace, scan_workspace_with_rules, search_workspace_commits, sync_local_templates,
};
use serde_json::{Value, json};

/// Runtime configuration for the local GitSpace MCP server.
#[derive(Debug, Clone)]
pub struct McpConfig {
    pub workspace_root: PathBuf,
    pub db_path: PathBuf,
}

impl McpConfig {
    pub fn from_env() -> Self {
        let workspace_root = std::env::var("GITSPACE_WORKSPACE_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let db_path = std::env::var("GITSPACE_DB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| default_db_path());
        Self {
            workspace_root,
            db_path,
        }
    }
}

/// Default per-user SQLite database location shared between GUI and MCP server.
pub fn default_db_path() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("GitSpace")
            .join("gitspace.db");
    }
    PathBuf::from(".gitspace.db")
}

/// Stateful MCP server handler backed by shared SQLite and workspace discovery.
pub struct McpServer {
    config: McpConfig,
}

impl McpServer {
    pub fn new(config: McpConfig) -> Self {
        Self { config }
    }

    /// Run the JSON-RPC 2.0 line-delimited stdio loop until EOF.
    pub fn serve_stdio<R: BufRead, W: Write>(&self, reader: R, mut writer: W) -> Result<()> {
        for line_res in reader.lines() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let req: Value = match serde_json::from_str(trimmed) {
                Ok(v) => v,
                Err(e) => {
                    let err = json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": format!("parse error: {e}") }
                    });
                    writeln!(writer, "{err}")?;
                    writer.flush()?;
                    continue;
                }
            };

            if let Some(resp) = self.handle_request(&req) {
                writeln!(writer, "{resp}")?;
                writer.flush()?;
            }
        }
        Ok(())
    }

    /// Dispatch a single MCP JSON-RPC 2.0 message. Returns `None` for notifications.
    pub fn handle_request(&self, req: &Value) -> Option<Value> {
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let id = req.get("id").cloned();

        if method.starts_with("notifications/") || id.is_none() {
            return None;
        }
        let id = id.unwrap();

        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {
                    "tools": { "listChanged": false },
                    "prompts": { "listChanged": false },
                    "resources": { "subscribe": false, "listChanged": false }
                },
                "serverInfo": {
                    "name": "gitspace-mcp",
                    "version": env!("CARGO_PKG_VERSION")
                }
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": self.all_tool_definitions() })),
            "tools/call" => {
                let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                match self.call_tool(name, &args) {
                    Ok(payload) => {
                        let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
                        Ok(json!({
                            "content": [{ "type": "text", "text": text }],
                            "structuredContent": payload,
                            "isError": false
                        }))
                    }
                    Err(e) => Ok(json!({
                        "content": [{ "type": "text", "text": format!("error: {e}") }],
                        "isError": true
                    })),
                }
            }
            "prompts/list" => Ok(json!({ "prompts": self.visible_definitions(prompt_definitions()) })),
            "prompts/get" => {
                let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                self.get_prompt(name, &args)
            }
            "resources/list" => Ok(json!({ "resources": self.visible_definitions(resource_definitions()) })),
            "resources/read" => {
                let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                self.read_resource(uri)
            }
            other => Err(anyhow!("method not found: {other}")),
        };

        Some(match result {
            Ok(val) => json!({ "jsonrpc": "2.0", "id": id, "result": val }),
            Err(e) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": e.to_string() }
            }),
        })
    }

    /// Render a dynamic MCP Prompt backed by live workspace/review/audit data.
    pub fn get_prompt(&self, name: &str, args: &Value) -> Result<Value> {
        match name {
            "fix_review_annotations" => {
                let brief = self.call_tool("review_build_ai_brief", args)?;
                let md = brief.get("markdown").and_then(Value::as_str).unwrap_or("");
                Ok(json!({
                    "description": "修复人工在 GitSpace GUI 中标记的代码审阅批注，并通过 turn_complete_rework 原子留档",
                    "messages": [
                        {
                            "role": "user",
                            "content": { "type": "text", "text": md }
                        }
                    ]
                }))
            }
            "pre_review_risk_checklist" => {
                let audit = self.call_tool("review_risk_audit", args)?;
                let summary = self.call_tool("review_task_summary", args)?;
                let text = format!(
                    "请根据以下 GitSpace 静态风险审计与跨仓文件汇总，生成一份简明人工终审检查清单（先列严重/警告高危项，再按子仓说明核对点，勿执行 git commit）：\n\n## 风险审计\n{}\n\n## 变更汇总\n{}",
                    serde_json::to_string_pretty(&audit).unwrap_or_default(),
                    serde_json::to_string_pretty(&summary).unwrap_or_default(),
                );
                Ok(json!({
                    "description": "基于静态风险扫描与跨仓变更汇总生成人工终审清单",
                    "messages": [
                        {
                            "role": "user",
                            "content": { "type": "text", "text": text }
                        }
                    ]
                }))
            }
            "pre_signoff_audit" => {
                let praxis_ctx = self.call_tool("praxis_requirement_context", args).ok();
                let readiness = self.call_tool("review_signoff_readiness", args)?;
                let release = self.call_tool("branch_release_matrix", args).ok();
                let text = format!(
                    "请基于以下 Praxis 需求上下文、提交前就绪度体检与跨分支投递矩阵，给出一份可直接用于人工终审签收的中文结论（包含：需求约束是否满足、阻塞项与警告项、各子仓建议提交说明、是否建议现在人工提交；严禁自行执行 git commit 或 git push）：\n\n## Praxis 需求上下文\n{}\n\n## 提交前就绪度\n{}\n\n## 发布投递矩阵\n{}",
                    praxis_ctx
                        .as_ref()
                        .and_then(|v| serde_json::to_string_pretty(v).ok())
                        .unwrap_or_else(|| "（未检测到 Praxis 需求记录）".to_string()),
                    serde_json::to_string_pretty(&readiness).unwrap_or_default(),
                    release
                        .as_ref()
                        .and_then(|v| serde_json::to_string_pretty(v).ok())
                        .unwrap_or_else(|| "（无）".to_string()),
                );
                Ok(json!({
                    "description": "结合 Praxis 需求上下文、风险体检与发布矩阵生成终审签收建议",
                    "messages": [
                        {
                            "role": "user",
                            "content": { "type": "text", "text": text }
                        }
                    ]
                }))
            }
            "explore_feature_flow" => {
                let explored = self.call_tool("codegraph_explore", args)?;
                let md = explored
                    .get("markdown_context")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let query = args.get("query").and_then(Value::as_str).unwrap_or("");
                let text = format!(
                    "以下是由 GitSpace 多仓代码知识图谱针对 `{query}` 一次性检索得到的跨仓真实源码切片、调用路径与 REST/SQL 桥接关系，请直接据此分析并定位修改边界：\n\n{md}"
                );
                Ok(json!({
                    "description": "利用内置多仓 CodeGraph 一次性获取某功能/接口的前后端调用链路与源码上下文",
                    "messages": [
                        {
                            "role": "user",
                            "content": { "type": "text", "text": text }
                        }
                    ]
                }))
            }
            other => Err(anyhow!("unknown prompt: {other}")),
        }
    }

    /// Read a built-in GitSpace MCP Resource.
    pub fn read_resource(&self, uri: &str) -> Result<Value> {
        let payload = match uri {
            "gitspace://workspaces" => self.call_tool("workspace_list", &json!({}))?,
            "gitspace://config" => serde_json::to_value(self.load_settings())?,
            "gitspace://praxis_requirements" => {
                let settings = self.load_settings();
                let workspaces = discover_workspaces(&self.config.workspace_root).unwrap_or_default();
                let mut per_ws = Vec::new();
                for ws in workspaces {
                    let snap = read_praxis_snapshot(
                        &ws.root_dir,
                        &settings.aggregation_rule.praxis_db_rel_path,
                    );
                    if !snap.available {
                        continue;
                    }
                    let mut reqs: Vec<_> = snap
                        .requirements
                        .values()
                        .filter(|r| r.status != "cancelled" && !r.worktrees.is_empty())
                        .collect();
                    reqs.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                    per_ws.push(json!({
                        "workspace_id": ws.id,
                        "workspace_name": ws.name,
                        "total_requirements": snap.requirements.len(),
                        "active_bound_requirements": reqs.into_iter().take(30).map(|r| json!({
                            "requirement_id": r.requirement_id,
                            "short_name": r.short_name,
                            "status": r.status,
                            "status_label_zh": r.status_label_zh(),
                            "acceptance_label_zh": r.acceptance_label_zh(),
                            "domains": r.domains,
                            "worktree_count": r.worktrees.len(),
                            "updated_at": r.updated_at,
                        })).collect::<Vec<_>>()
                    }));
                }
                json!({ "workspaces": per_ws })
            }
            "gitspace://project_overview" => {
                self.require_builtin_graph()?;
                let workspaces = discover_workspaces(&self.config.workspace_root).unwrap_or_default();
                let mut overviews = Vec::new();
                for ws in workspaces {
                    let db_path = self.codegraph_db_path(&ws);
                    if let Ok(mut store) = CodeGraphStore::open(&db_path) {
                        if let Ok(ov) = build_project_overview(&mut store, &ws, true) {
                            overviews.push(ov);
                        }
                    }
                }
                json!({ "workspaces": overviews })
            }
            "gitspace://status" => {
                let turns = TurnStore::open(&self.config.db_path)
                    .and_then(|s| s.total_turn_count())
                    .unwrap_or(0);
                let (total_anns, open_anns) = ReviewStore::open(&self.config.db_path)
                    .and_then(|s| s.total_annotation_count())
                    .unwrap_or((0, 0));
                json!({
                    "workspace_root": self.config.workspace_root,
                    "db_path": self.config.db_path,
                    "total_turns": turns,
                    "total_annotations": total_anns,
                    "open_annotations": open_anns,
                    "safety_policy": "commit/push/reset/discard permanently disabled via MCP"
                })
            }
            other => return Err(anyhow!("unknown resource uri: {other}")),
        };
        Ok(json!({
            "contents": [
                {
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
                }
            ]
        }))
    }

    /// Execute an allowlisted GitSpace MCP tool.
    pub fn call_tool(&self, name: &str, args: &Value) -> Result<Value> {
        // Guard direct calls from cached clients as well as discovery.
        if uses_builtin_graph(name) {
            self.require_builtin_graph()?;
        }
        match name {
            "workspace_list" => {
                let root = args
                    .get("root_dir")
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.config.workspace_root.clone());
                let list = discover_workspaces(&root)?;
                let summary: Vec<Value> = list
                    .iter()
                    .map(|ws| {
                        json!({
                            "id": ws.id,
                            "name": ws.name,
                            "root_dir": ws.root_dir,
                            "repo_count": ws.repositories.len(),
                            "repos": ws.repositories.iter().map(|r| json!({
                                "id": r.id,
                                "name": r.name,
                                "default_branch": r.default_branch,
                                "template_branches": r.template_branches,
                                "release_branches": r.release_branches,
                                "typecheck_commands": r.typecheck_commands
                            })).collect::<Vec<_>>()
                        })
                    })
                    .collect();
                Ok(json!({ "workspaces": summary }))
            }
            "workspace_overview" => {
                let ws = self.resolve_workspace(args)?;
                let mut rule = self.load_settings().aggregation_rule;
                if let Some(mode_str) = args.get("aggregation_mode").and_then(Value::as_str) {
                    rule.mode = match mode_str {
                        "praxis_only" => TaskAggregationMode::PraxisOnly,
                        "worktree_dir" => TaskAggregationMode::WorktreeDir,
                        "branch_pattern" => TaskAggregationMode::BranchPattern,
                        _ => TaskAggregationMode::PraxisFirst,
                    };
                }
                let overview = scan_workspace_with_rules(&ws, &rule)?;
                Ok(serde_json::to_value(overview)?)
            }
            "workspace_hygiene_audit" => {
                let ws = self.resolve_workspace(args)?;
                let report = audit_workspace_hygiene(&ws)?;
                Ok(serde_json::to_value(report)?)
            }
            "praxis_list_requirements" => {
                let ws = self.resolve_workspace(args)?;
                let settings = self.load_settings();
                let snap = read_praxis_snapshot(
                    &ws.root_dir,
                    &settings.aggregation_rule.praxis_db_rel_path,
                );
                let status_filter = args.get("status").and_then(Value::as_str);
                let only_with_wt = args
                    .get("only_with_worktrees")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                let mut rows: Vec<_> = snap
                    .requirements
                    .values()
                    .filter(|r| status_filter.map(|s| r.status == s).unwrap_or(r.status != "cancelled"))
                    .filter(|r| !only_with_wt || !r.worktrees.is_empty())
                    .collect();
                rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                let items: Vec<Value> = rows
                    .into_iter()
                    .take(limit)
                    .map(|r| {
                        json!({
                            "requirement_id": r.requirement_id,
                            "short_name": r.short_name,
                            "status": r.status,
                            "status_label_zh": r.status_label_zh(),
                            "manual_acceptance_status": r.manual_acceptance_status,
                            "acceptance_label_zh": r.acceptance_label_zh(),
                            "domains": r.domains,
                            "worktree_count": r.worktrees.len(),
                            "plan_steps_count": r.plan_steps.len(),
                            "active_constraints_count": r.active_constraints.len(),
                            "updated_at": r.updated_at
                        })
                    })
                    .collect();
                Ok(json!({
                    "workspace_id": ws.id,
                    "praxis_db_detected": snap.available,
                    "total_in_db": snap.requirements.len(),
                    "requirements": items
                }))
            }
            "praxis_requirement_context" => {
                let ws = self.resolve_workspace(args)?;
                let req_id = require_str(args, "req_id")?;
                let settings = self.load_settings();
                let snap = read_praxis_snapshot(
                    &ws.root_dir,
                    &settings.aggregation_rule.praxis_db_rel_path,
                );
                if !snap.available {
                    return Err(anyhow!(
                        "praxis database not found at {}",
                        snap.db_path.display()
                    ));
                }
                let req = snap
                    .requirements
                    .get(req_id)
                    .or_else(|| {
                        snap.requirements
                            .values()
                            .find(|r| r.requirement_id.contains(req_id) || r.short_name.contains(req_id))
                    })
                    .ok_or_else(|| anyhow!("requirement '{req_id}' not found in {}", ws.id))?;
                Ok(json!({
                    "workspace_id": ws.id,
                    "requirement_id": req.requirement_id,
                    "short_name": req.short_name,
                    "status": req.status,
                    "status_label_zh": req.status_label_zh(),
                    "manual_acceptance_status": req.manual_acceptance_status,
                    "acceptance_label_zh": req.acceptance_label_zh(),
                    "domains": req.domains,
                    "systems": req.systems,
                    "original_request": req.original_request,
                    "plan_steps": req.plan_steps,
                    "active_constraints": req.active_constraints,
                    "artifact_count": req.artifact_count,
                    "worktrees": req.worktrees,
                    "created_at": req.created_at,
                    "updated_at": req.updated_at
                }))
            }
            "review_signoff_readiness" => {
                let (ws, bundle) = self.load_task_bundle(args)?;
                let review_store = ReviewStore::open(&self.config.db_path)?;
                let annotations = review_store.list_annotations(&ws.id, &bundle.req_id, None)?;
                let audit = run_static_risk_audit(&bundle);
                let readiness = evaluate_commit_readiness(&bundle, &annotations, &audit);
                Ok(serde_json::to_value(readiness)?)
            }
            "workspace_run_typecheck" => {
                let ws = self.resolve_workspace(args)?;
                let repo_id = require_str(args, "repo_id")?;
                let repo = ws
                    .find_repo(repo_id)
                    .ok_or_else(|| anyhow!("repo '{repo_id}' not found in {}", ws.id))?;
                if repo.typecheck_commands.is_empty() {
                    return Err(anyhow!(
                        "repo '{repo_id}' has no typecheck_commands declared in praxis.toml"
                    ));
                }
                let target_dir = if let Some(req_id) = args.get("req_id").and_then(Value::as_str) {
                    let overview = scan_workspace(&ws)?;
                    overview
                        .active_tasks
                        .iter()
                        .find(|t| t.req_id == req_id || t.task_key.contains(req_id))
                        .and_then(|t| t.repos.iter().find(|r| r.repo_id == repo.id))
                        .map(|r| r.worktree_path.clone())
                        .ok_or_else(|| {
                            anyhow!("linked worktree for repo '{repo_id}' under '{req_id}' not found")
                        })?
                } else {
                    repo.abs_path.clone()
                };
                let mut results = Vec::new();
                let mut all_ok = true;
                for cmd in &repo.typecheck_commands {
                    let outcome = run_custom_command(&repo.id, &target_dir, cmd);
                    all_ok &= outcome.ok;
                    results.push(json!({
                        "command": cmd,
                        "ok": outcome.ok,
                        "output": outcome.message
                    }));
                    if !outcome.ok {
                        break;
                    }
                }
                Ok(json!({
                    "workspace_id": ws.id,
                    "repo_id": repo.id,
                    "target_dir": target_dir,
                    "ok": all_ok,
                    "results": results
                }))
            }
            "review_task_summary" => {
                let (ws, mut bundle) = self.load_task_bundle(args)?;
                let include_diffs = args.get("include_diffs").and_then(Value::as_bool).unwrap_or(false);
                if !include_diffs {
                    for g in &mut bundle.groups {
                        for f in &mut g.files {
                            f.unified_diff.clear();
                        }
                    }
                }
                let _ = ws;
                Ok(serde_json::to_value(bundle)?)
            }
            "review_get_file_diff" => {
                let (_ws, bundle) = self.load_task_bundle(args)?;
                let repo_id = require_str(args, "repo_id")?;
                let file_path = require_str(args, "file_path")?;
                let found = bundle
                    .groups
                    .into_iter()
                    .flat_map(|g| g.files.into_iter())
                    .find(|f| f.repo_id == repo_id && f.rel_path == file_path)
                    .ok_or_else(|| anyhow!("file '{file_path}' not in active diff for repo '{repo_id}'"))?;
                Ok(serde_json::to_value(found)?)
            }
            "review_risk_audit" => {
                let (_ws, bundle) = self.load_task_bundle(args)?;
                let report = run_static_risk_audit(&bundle);
                Ok(serde_json::to_value(report)?)
            }
            "review_build_ai_brief" => {
                let (ws, bundle) = self.load_task_bundle(args)?;
                let review_store = ReviewStore::open(&self.config.db_path)?;
                let annotations = review_store.list_annotations(&ws.id, &bundle.req_id, None)?;
                let audit = run_static_risk_audit(&bundle);
                let latest_turn = TurnStore::open(&self.config.db_path)
                    .ok()
                    .and_then(|ts| ts.latest_turn(&ws.id, &bundle.req_id).ok().flatten())
                    .map(|t| format!("Turn #{} ({}): {}", t.turn_number, t.source.as_str(), t.summary));
                let markdown = build_ai_review_brief(
                    &bundle,
                    &annotations,
                    &audit,
                    latest_turn.as_deref(),
                );
                Ok(json!({
                    "workspace_id": ws.id,
                    "req_id": bundle.req_id,
                    "open_annotations": annotations.iter().filter(|a| a.status == AnnotationStatus::Open).count(),
                    "addressed_annotations": annotations.iter().filter(|a| a.status == AnnotationStatus::Addressed).count(),
                    "audit_counts": {
                        "critical": audit.critical_count,
                        "warning": audit.warning_count,
                        "info": audit.info_count
                    },
                    "markdown": markdown
                }))
            }
            "review_verify_addressed" => {
                let (ws, bundle) = self.load_task_bundle(args)?;
                let review_store = ReviewStore::open(&self.config.db_path)?;
                let addressed = review_store.list_annotations(&ws.id, &bundle.req_id, Some(AnnotationStatus::Addressed))?;
                let turn_store = TurnStore::open(&self.config.db_path)?;
                let mut items = Vec::new();
                for ann in addressed {
                    let live_context = bundle
                        .groups
                        .iter()
                        .flat_map(|g| g.files.iter())
                        .find(|f| f.repo_id == ann.repo_id && f.rel_path == ann.file_path)
                        .map(|f| read_annotation_context(Path::new(&f.worktree_path), &f.rel_path, ann.line_start, ann.line_end))
                        .unwrap_or_default();
                    let turn_diff_excerpt = ann.addressed_in_turn.and_then(|tn| {
                        let from = (tn - 1).max(0);
                        turn_store
                            .diff_between_turns(&ws.id, &bundle.req_id, from, Some(tn), Some(&ann.repo_id))
                            .ok()
                            .and_then(|mut v| v.pop())
                            .map(|d| d.unified_diff.chars().take(2400).collect::<String>())
                    });
                    items.push(json!({
                        "annotation": ann,
                        "live_context": live_context,
                        "turn_diff_excerpt": turn_diff_excerpt
                    }));
                }
                Ok(json!({
                    "workspace_id": ws.id,
                    "req_id": bundle.req_id,
                    "addressed_items": items
                }))
            }
            "review_list_annotations" => {
                let workspace_id = require_str(args, "workspace_id")?;
                let req_id = require_str(args, "req_id")?;
                let status = args.get("status").and_then(Value::as_str).map(AnnotationStatus::parse);
                let store = ReviewStore::open(&self.config.db_path)?;
                let list = store.list_annotations(workspace_id, req_id, status)?;
                Ok(json!({ "annotations": list }))
            }
            "review_add_annotation" => {
                let store = ReviewStore::open(&self.config.db_path)?;
                let ann = store.add_annotation(NewAnnotation {
                    workspace_id: require_str(args, "workspace_id")?.to_string(),
                    req_id: require_str(args, "req_id")?.to_string(),
                    repo_id: require_str(args, "repo_id")?.to_string(),
                    file_path: require_str(args, "file_path")?.to_string(),
                    line_start: args.get("line_start").and_then(Value::as_u64).unwrap_or(1) as usize,
                    line_end: args.get("line_end").and_then(Value::as_u64).unwrap_or(1) as usize,
                    side: args.get("side").and_then(Value::as_str).unwrap_or("new").to_string(),
                    severity: args
                        .get("severity")
                        .and_then(Value::as_str)
                        .map(AnnotationSeverity::parse)
                        .unwrap_or(AnnotationSeverity::Warning),
                    body: require_str(args, "body")?.to_string(),
                    code_snippet: args.get("code_snippet").and_then(Value::as_str).unwrap_or("").to_string(),
                })?;
                Ok(serde_json::to_value(ann)?)
            }
            "review_mark_addressed" => {
                let annotation_id = require_str(args, "annotation_id")?;
                let note = args.get("note").and_then(Value::as_str).unwrap_or("addressed by AI");
                let turn_number = args.get("turn_number").and_then(Value::as_i64);
                let store = ReviewStore::open(&self.config.db_path)?;
                store.mark_addressed(annotation_id, note, turn_number)?;
                Ok(json!({ "annotation_id": annotation_id, "status": "addressed" }))
            }
            "review_export_prompt" => {
                let workspace_id = require_str(args, "workspace_id")?;
                let req_id = require_str(args, "req_id")?;
                let store = ReviewStore::open(&self.config.db_path)?;
                let markdown = store.export_ai_feedback_markdown(workspace_id, req_id)?;
                Ok(json!({ "markdown": markdown }))
            }
            "turn_checkpoint" => {
                let (ws, task_req_id, inputs) = self.resolve_turn_inputs(args)?;
                let summary = require_str(args, "summary")?;
                let agent_name = args.get("agent_name").and_then(Value::as_str);
                let skip_if_unchanged = args.get("skip_if_unchanged").and_then(Value::as_bool).unwrap_or(true);
                let resolved_ids: Vec<String> = args
                    .get("resolved_annotation_ids")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                let store = TurnStore::open(&self.config.db_path)?;
                let record = store.checkpoint_turn(
                    &ws.id,
                    &task_req_id,
                    TurnSource::Mcp,
                    agent_name,
                    summary,
                    &resolved_ids,
                    &inputs,
                    skip_if_unchanged,
                )?;
                Ok(serde_json::to_value(record)?)
            }
            "turn_complete_rework" => {
                let (ws, task_req_id, inputs) = self.resolve_turn_inputs(args)?;
                let summary = require_str(args, "summary")?;
                let agent_name = args.get("agent_name").and_then(Value::as_str).or(Some("ai-agent"));
                let addressed_arr = args
                    .get("addressed")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut ann_ids = Vec::new();
                let mut ann_notes: Vec<(String, String)> = Vec::new();
                for item in &addressed_arr {
                    if let Some(aid) = item.get("annotation_id").and_then(Value::as_str) {
                        let note = item.get("note").and_then(Value::as_str).unwrap_or("fixed").to_string();
                        ann_ids.push(aid.to_string());
                        ann_notes.push((aid.to_string(), note));
                    }
                }
                let turn_store = TurnStore::open(&self.config.db_path)?;
                let record = turn_store.checkpoint_turn(
                    &ws.id,
                    &task_req_id,
                    TurnSource::Mcp,
                    agent_name,
                    summary,
                    &ann_ids,
                    &inputs,
                    false,
                )?;
                let review_store = ReviewStore::open(&self.config.db_path)?;
                let mut marked_count = 0usize;
                for (aid, note) in &ann_notes {
                    if review_store.mark_addressed(aid, note, Some(record.turn_number)).is_ok() {
                        marked_count += 1;
                    }
                }
                let from_turn = (record.turn_number - 1).max(0);
                let inc_diffs = turn_store
                    .diff_between_turns(&ws.id, &task_req_id, from_turn, Some(record.turn_number), None)
                    .unwrap_or_default();
                let inc_summary: Vec<Value> = inc_diffs
                    .iter()
                    .map(|d| json!({
                        "repo_id": d.repo_id,
                        "files_changed": d.files_changed,
                        "insertions": d.insertions,
                        "deletions": d.deletions,
                        "files": d.file_stats
                    }))
                    .collect();
                Ok(json!({
                    "turn": record,
                    "marked_addressed_count": marked_count,
                    "incremental_summary": inc_summary
                }))
            }
            "turn_list" => {
                let workspace_id = require_str(args, "workspace_id")?;
                let req_id = require_str(args, "req_id")?;
                let store = TurnStore::open(&self.config.db_path)?;
                let turns = store.list_turns(workspace_id, req_id)?;
                Ok(json!({ "turns": turns }))
            }
            "turn_diff" => {
                let workspace_id = require_str(args, "workspace_id")?;
                let req_id = require_str(args, "req_id")?;
                let from_turn = args.get("from_turn").and_then(Value::as_i64).unwrap_or(0);
                let to_turn = args.get("to_turn").and_then(Value::as_i64);
                let repo_filter = args.get("repo_id").and_then(Value::as_str);
                let store = TurnStore::open(&self.config.db_path)?;
                let diffs = store.diff_between_turns(workspace_id, req_id, from_turn, to_turn, repo_filter)?;
                Ok(json!({ "diffs": diffs }))
            }
            "turn_diff_working_tree" => {
                let (ws, task_req_id, inputs) = self.resolve_turn_inputs(args)?;
                let from_turn = args.get("from_turn").and_then(Value::as_i64);
                let store = TurnStore::open(&self.config.db_path)?;
                let diffs = store.diff_turn_to_working_tree(&ws.id, &task_req_id, from_turn, &inputs)?;
                Ok(json!({ "diffs": diffs }))
            }
            "branch_release_matrix" => {
                let settings = self.load_settings();
                let ws = self.resolve_workspace(args)?;
                let req_id = require_str(args, "req_id")?;
                let matrix = compute_release_matrix_with_prefix(
                    &ws,
                    req_id,
                    Some(&settings.workflow_rule.branch_prefix),
                )?;
                Ok(serde_json::to_value(matrix)?)
            }
            "workspace_init" => {
                let target_dir = args
                    .get("workspace_dir")
                    .or_else(|| args.get("workspace_root"))
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.config.workspace_root.clone());
                let req = InitWorkspaceRequest {
                    workspace_id: args
                        .get("workspace_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    workspace_name: args
                        .get("workspace_name")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    domains: json_str_vec(args.get("domains")),
                    force: args.get("force").and_then(Value::as_bool).unwrap_or(false),
                    create_dirs: args
                        .get("create_dirs")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                };
                let outcome = init_workspace_manifest(&target_dir, &req)?;
                Ok(serde_json::to_value(outcome)?)
            }
            "workspace_guard_hooks" => {
                let ws = self.resolve_workspace(args)?;
                let action = match args
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("status")
                {
                    "install" => GuardHookAction::Install,
                    "remove" | "uninstall" => GuardHookAction::Remove,
                    _ => GuardHookAction::Status,
                };
                let repo_filter = args.get("repo_id").and_then(Value::as_str);
                let outcomes = manage_main_repo_guard_hooks(&ws, action, repo_filter)?;
                Ok(json!({ "workspace_id": ws.id, "action": action, "outcomes": outcomes }))
            }
            "template_sync" => {
                let ws = self.resolve_workspace(args)?;
                let repo_filter = args.get("repo_id").and_then(Value::as_str);
                let fetch_remote = args.get("fetch_remote").and_then(Value::as_bool).unwrap_or(true);
                let outcomes = sync_local_templates(&ws, repo_filter, fetch_remote)?;
                Ok(json!({ "outcomes": outcomes }))
            }
            "workspace_search_history" => {
                let ws = self.resolve_workspace(args)?;
                let query = require_str(args, "query")?;
                let limit = args.get("limit_per_repo").and_then(Value::as_u64).unwrap_or(15) as usize;
                let hits = search_workspace_commits(&ws, query, limit);
                Ok(json!({ "hits": hits }))
            }
            "file_history" => {
                let ws = self.resolve_workspace(args)?;
                let repo_id = require_str(args, "repo_id")?;
                let file_path = require_str(args, "file_path")?;
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
                let repo = ws
                    .find_repo(repo_id)
                    .ok_or_else(|| anyhow!("repo '{repo_id}' not found in {}", ws.id))?;
                let entries = list_file_history(&repo.abs_path, file_path, limit)?;
                Ok(json!({ "history": entries }))
            }
            "codegraph_explore" => {
                let ws = self.resolve_workspace(args)?;
                let query = require_str(args, "query")?;
                let repo_id = args.get("repo_id").and_then(Value::as_str);
                let max_files = args.get("max_files").and_then(Value::as_u64).unwrap_or(8) as usize;
                let mut store = CodeGraphStore::open(&self.codegraph_db_path(&ws))?;
                let result = explore_codebase(&mut store, &ws, query, repo_id, max_files)?;
                Ok(serde_json::to_value(result)?)
            }
            "codegraph_project_overview" => {
                let ws = self.resolve_workspace(args)?;
                let auto_index = args
                    .get("auto_index")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let mut store = CodeGraphStore::open(&self.codegraph_db_path(&ws))?;
                let overview = build_project_overview(&mut store, &ws, auto_index)?;
                Ok(serde_json::to_value(overview)?)
            }
            "codegraph_symbol_search" => {
                let ws = self.resolve_workspace(args)?;
                let query = require_str(args, "query")?;
                let repo_id = args.get("repo_id").and_then(Value::as_str);
                let kind = args.get("kind").and_then(Value::as_str);
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(30) as usize;
                let mut store = CodeGraphStore::open(&self.codegraph_db_path(&ws))?;
                let hits = search_symbols(&mut store, &ws, query, repo_id, kind, limit)?;
                Ok(json!({
                    "workspace_id": ws.id,
                    "query": query,
                    "count": hits.len(),
                    "symbols": hits
                }))
            }
            "codegraph_impact" => {
                let ws = self.resolve_workspace(args)?;
                let target = require_str(args, "target")?;
                let repo_id = args.get("repo_id").and_then(Value::as_str);
                let mut store = CodeGraphStore::open(&self.codegraph_db_path(&ws))?;
                let report = analyze_symbol_impact(&mut store, &ws, target, repo_id)?;
                let mermaid_markdown = render_impact_mermaid_markdown(&report);
                let mut val = serde_json::to_value(report)?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("mermaid_markdown".to_string(), json!(mermaid_markdown));
                }
                Ok(val)
            }
            "codegraph_rebuild_index" => {
                let ws = self.resolve_workspace(args)?;
                let repo_id = args.get("repo_id").and_then(Value::as_str);
                let full_rebuild = args
                    .get("full_rebuild")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mut store = CodeGraphStore::open(&self.codegraph_db_path(&ws))?;
                let stats = store.index_workspace(&ws, repo_id, full_rebuild)?;
                Ok(serde_json::to_value(stats)?)
            }
            "codegraph_endpoints" => {
                let ws = self.resolve_workspace(args)?;
                let query = args.get("query").and_then(Value::as_str);
                let repo_id = args.get("repo_id").and_then(Value::as_str);
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(60) as usize;
                let mut store = CodeGraphStore::open(&self.codegraph_db_path(&ws))?;
                if store.stats(&ws.id, Some(&ws)).total_files == 0 {
                    let _ = store.index_workspace(&ws, repo_id, false);
                }
                let mut endpoints = list_rest_endpoints(&store, query, limit.saturating_mul(2).max(60));
                if let Some(rid) = repo_id {
                    endpoints.retain(|e| e.repo_id == rid);
                }
                endpoints.truncate(limit);
                Ok(json!({
                    "workspace_id": ws.id,
                    "query": query,
                    "repo_id": repo_id,
                    "count": endpoints.len(),
                    "endpoints": endpoints
                }))
            }
            "codegraph_tables" => {
                let ws = self.resolve_workspace(args)?;
                let query = args.get("query").and_then(Value::as_str);
                let repo_id = args.get("repo_id").and_then(Value::as_str);
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(80) as usize;
                let mut store = CodeGraphStore::open(&self.codegraph_db_path(&ws))?;
                if store.stats(&ws.id, Some(&ws)).total_files == 0 {
                    let _ = store.index_workspace(&ws, repo_id, false);
                }
                let mut tables = list_sql_tables(&store, query, limit.saturating_mul(2).max(80));
                if let Some(rid) = repo_id {
                    tables.retain(|t| t.repo_id == rid);
                }
                tables.truncate(limit);
                Ok(json!({
                    "workspace_id": ws.id,
                    "query": query,
                    "repo_id": repo_id,
                    "count": tables.len(),
                    "tables": tables
                }))
            }
            // === GitSpace v2 Plugin: Workflow (Praxis Replacement) ===
            "workflow_list_requirements" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_WORKFLOW, true) {
                    return Err(anyhow!("plugin `{PLUGIN_WORKFLOW}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let query = args.get("query").and_then(Value::as_str);
                let status = args
                    .get("status")
                    .and_then(Value::as_str)
                    .or_else(|| if query.is_some() { None } else { Some("with_worktrees") });
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(80) as usize;
                let store = WorkflowStore::open(&self.workflow_db_path(&ws))?;
                let list = list_merged_requirements(
                    &store,
                    &ws,
                    &settings.workflow_rule,
                    &settings.aggregation_rule.praxis_db_rel_path,
                    status,
                    query,
                    limit,
                )?;
                Ok(json!({ "workspace_id": ws.id, "count": list.len(), "requirements": list }))
            }
            "workflow_get_requirement" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_WORKFLOW, true) {
                    return Err(anyhow!("plugin `{PLUGIN_WORKFLOW}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let req_id = require_str(args, "req_id")?;
                let store = WorkflowStore::open(&self.workflow_db_path(&ws))?;
                let list = list_merged_requirements(
                    &store,
                    &ws,
                    &settings.workflow_rule,
                    &settings.aggregation_rule.praxis_db_rel_path,
                    None,
                    Some(req_id),
                    50,
                )?;
                let req = list
                    .into_iter()
                    .find(|r| r.req_id == req_id)
                    .ok_or_else(|| anyhow!("requirement `{req_id}` not found in {}", ws.id))?;
                Ok(serde_json::to_value(req)?)
            }
            "workflow_create_requirement" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_WORKFLOW, true) {
                    return Err(anyhow!("plugin `{PLUGIN_WORKFLOW}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let short_name = require_str(args, "short_name")?.to_string();
                let title = args.get("title").and_then(Value::as_str).map(str::to_string);
                let description = args
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let req_id = args.get("req_id").and_then(Value::as_str).map(str::to_string);
                let status = args.get("status").and_then(Value::as_str).map(str::to_string);
                let domains = json_str_vec(args.get("domains"));
                let constraints = json_str_vec(args.get("constraints"));
                let plan_steps = json_str_vec(args.get("plan_steps"));

                let plugins = self.discover_plugins_for(Some(&ws.root_dir), &settings);
                let hook_outcomes = dispatch_lifecycle_hook(
                    &plugins,
                    LifecycleHookEvent::RequirementCreated,
                    &json!({ "workspace_id": ws.id, "short_name": short_name, "title": title }),
                );
                if let Some(blocked) = hook_outcomes.iter().find(|h| h.fail_closed && !h.ok) {
                    return Err(anyhow!(
                        "blocked by plugin `{}`: {}",
                        blocked.plugin_id,
                        blocked.stderr
                    ));
                }

                let legacy_ids = collect_legacy_praxis_ids(&ws, &settings.aggregation_rule.praxis_db_rel_path);
                let store = WorkflowStore::open(&self.workflow_db_path(&ws))?;
                let created = store.create_requirement(
                    &ws.id,
                    &settings.workflow_rule,
                    &legacy_ids,
                    CreateRequirementInput {
                        req_id,
                        short_name,
                        title,
                        description,
                        status,
                        systems: vec![ws.id.clone()],
                        domains,
                        constraints,
                        plan_steps,
                    },
                )?;
                Ok(json!({ "requirement": created, "hooks": hook_outcomes }))
            }
            "workflow_update_requirement" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_WORKFLOW, true) {
                    return Err(anyhow!("plugin `{PLUGIN_WORKFLOW}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let req_id = require_str(args, "req_id")?.to_string();
                let store = WorkflowStore::open(&self.workflow_db_path(&ws))?;
                // Auto-import if updating a legacy Praxis requirement for the first time.
                if store.get_native_requirement(&req_id)?.is_none() {
                    let _ = store.import_from_praxis(
                        &ws,
                        &settings.aggregation_rule.praxis_db_rel_path,
                        Some(&req_id),
                    );
                }
                let updated = store.update_requirement(UpdateRequirementInput {
                    req_id,
                    title: args.get("title").and_then(Value::as_str).map(str::to_string),
                    status: args.get("status").and_then(Value::as_str).map(str::to_string),
                    description: args.get("description").and_then(Value::as_str).map(str::to_string),
                    domains: args.get("domains").map(|v| json_str_vec(Some(v))),
                    constraints: args.get("constraints").map(|v| json_str_vec(Some(v))),
                    plan_steps: args.get("plan_steps").map(|v| json_str_vec(Some(v))),
                    acceptance_status: args
                        .get("acceptance_status")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    acceptance_note: args
                        .get("acceptance_note")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    event_note: args.get("note").and_then(Value::as_str).map(str::to_string),
                })?;
                let plugins = self.discover_plugins_for(Some(&ws.root_dir), &settings);
                let _ = dispatch_lifecycle_hook(
                    &plugins,
                    LifecycleHookEvent::RequirementUpdated,
                    &serde_json::to_value(&updated).unwrap_or_else(|_| json!({})),
                );
                Ok(serde_json::to_value(updated)?)
            }
            "workflow_preview_worktrees" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_WORKFLOW, true) {
                    return Err(anyhow!("plugin `{PLUGIN_WORKFLOW}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let req_id = require_str(args, "req_id")?;
                let repo_ids = json_str_vec(args.get("repo_ids"));
                if repo_ids.is_empty() {
                    return Err(anyhow!("missing non-empty 'repo_ids' array"));
                }
                let store = WorkflowStore::open(&self.workflow_db_path(&ws))?;
                let short_name = match args.get("short_name").and_then(Value::as_str) {
                    Some(s) if !s.trim().is_empty() => s.to_string(),
                    _ => list_merged_requirements(
                        &store,
                        &ws,
                        &settings.workflow_rule,
                        &settings.aggregation_rule.praxis_db_rel_path,
                        None,
                        Some(req_id),
                        20,
                    )?
                    .into_iter()
                    .find(|r| r.req_id == req_id)
                    .map(|r| r.short_name)
                    .ok_or_else(|| anyhow!("requirement `{req_id}` not found; pass short_name or create requirement first"))?,
                };
                let plan = preview_worktrees(&ws, req_id, &short_name, &repo_ids, &settings.workflow_rule)?;
                Ok(serde_json::to_value(plan)?)
            }
            "workflow_create_worktrees" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_WORKFLOW, true) {
                    return Err(anyhow!("plugin `{PLUGIN_WORKFLOW}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let req_id = require_str(args, "req_id")?;
                let repo_ids = json_str_vec(args.get("repo_ids"));
                if repo_ids.is_empty() {
                    return Err(anyhow!("missing non-empty 'repo_ids' array"));
                }
                let sync_template = args.get("sync_template").and_then(Value::as_bool);
                let run_setup = args.get("run_setup").and_then(Value::as_bool);
                let store = WorkflowStore::open(&self.workflow_db_path(&ws))?;
                let outcomes = create_worktrees_for_requirement(
                    &store,
                    &ws,
                    req_id,
                    &repo_ids,
                    &settings.workflow_rule,
                    &settings.aggregation_rule.praxis_db_rel_path,
                    sync_template,
                    run_setup,
                )?;
                let plugins = self.discover_plugins_for(Some(&ws.root_dir), &settings);
                let _ = dispatch_lifecycle_hook(
                    &plugins,
                    LifecycleHookEvent::WorktreeCreated,
                    &json!({ "workspace_id": ws.id, "req_id": req_id, "outcomes": outcomes }),
                );
                Ok(json!({ "workspace_id": ws.id, "req_id": req_id, "outcomes": outcomes }))
            }
            "workflow_register_artifact" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_WORKFLOW, true) {
                    return Err(anyhow!("plugin `{PLUGIN_WORKFLOW}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let req_id = require_str(args, "req_id")?.to_string();
                let rel_path = require_str(args, "rel_path")?.to_string();
                let kind = args
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("evidence")
                    .to_string();
                let summary = args
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let store = WorkflowStore::open(&self.workflow_db_path(&ws))?;
                let art = store.register_artifact(RegisterArtifactInput {
                    req_id,
                    kind,
                    rel_path,
                    summary,
                })?;
                Ok(serde_json::to_value(art)?)
            }
            "workflow_import_from_praxis" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_WORKFLOW, true) {
                    return Err(anyhow!("plugin `{PLUGIN_WORKFLOW}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let only_req_id = args.get("req_id").and_then(Value::as_str);
                let store = WorkflowStore::open(&self.workflow_db_path(&ws))?;
                let report = store.import_from_praxis(
                    &ws,
                    &settings.aggregation_rule.praxis_db_rel_path,
                    only_req_id,
                )?;
                Ok(serde_json::to_value(report)?)
            }
            // === GitSpace v2 Plugin: Knowledge Hub ===
            "knowledge_list_docs" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_KNOWLEDGE, true) {
                    return Err(anyhow!("plugin `{PLUGIN_KNOWLEDGE}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let category = args.get("category").and_then(Value::as_str);
                let query = args.get("query").and_then(Value::as_str);
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
                let mut store = KnowledgeStore::open(&self.knowledge_db_path(&ws))?;
                if store.needs_inventory()? || store.stats(&ws.id)?.total_docs == 0 {
                    store.index_workspace(&ws, false)?;
                }
                let docs = store.list_docs(&ws.id, category, query, limit)?;
                let stats = store.stats(&ws.id)?;
                Ok(json!({ "workspace_id": ws.id, "stats": stats, "docs": docs }))
            }
            "knowledge_search" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_KNOWLEDGE, true) {
                    return Err(anyhow!("plugin `{PLUGIN_KNOWLEDGE}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let query = require_str(args, "query")?;
                let category = args.get("category").and_then(Value::as_str);
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
                let mut store = KnowledgeStore::open(&self.knowledge_db_path(&ws))?;
                if store.needs_inventory()? || store.stats(&ws.id)?.total_docs == 0 {
                    store.index_workspace(&ws, false)?;
                }
                let hits = store.search(&ws.id, query, category, limit)?;
                Ok(json!({ "workspace_id": ws.id, "query": query, "count": hits.len(), "hits": hits }))
            }
            "knowledge_read_doc" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_KNOWLEDGE, true) {
                    return Err(anyhow!("plugin `{PLUGIN_KNOWLEDGE}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let rel_path = require_str(args, "rel_path")?;
                let start_line = args.get("start_line").and_then(Value::as_u64).map(|v| v as usize);
                let max_lines = args.get("max_lines").and_then(Value::as_u64).map(|v| v as usize);
                let store = KnowledgeStore::open(&self.knowledge_db_path(&ws))?;
                let doc = store.read_doc(&ws, rel_path, start_line, max_lines)?;
                Ok(serde_json::to_value(doc)?)
            }
            "knowledge_upsert_doc" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_KNOWLEDGE, true) {
                    return Err(anyhow!("plugin `{PLUGIN_KNOWLEDGE}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let mut store = KnowledgeStore::open(&self.knowledge_db_path(&ws))?;
                let meta = if args.get("req_id").is_some() || args.get("kind").is_some() {
                    if !settings.is_plugin_enabled(PLUGIN_WORKFLOW, true) {
                        return Err(anyhow!("plugin `{PLUGIN_WORKFLOW}` is disabled in settings"));
                    }
                    let workflow = WorkflowStore::open(&self.workflow_db_path(&ws))?;
                    notes::save(&mut store, &workflow, &ws, args)?
                } else {
                    let rel_path = require_str(args, "rel_path")?;
                    let content = require_str(args, "content")?;
                    let expected = args.get("expected_sha256").and_then(Value::as_str);
                    store.save_doc(&ws, rel_path, content, expected)?
                };
                let plugins = self.discover_plugins_for(Some(&ws.root_dir), &settings);
                let _ = dispatch_lifecycle_hook(
                    &plugins,
                    LifecycleHookEvent::KnowledgeUpdated,
                    &serde_json::to_value(&meta).unwrap_or_else(|_| json!({})),
                );
                Ok(serde_json::to_value(meta)?)
            }
            "knowledge_rebuild_index" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_KNOWLEDGE, true) {
                    return Err(anyhow!("plugin `{PLUGIN_KNOWLEDGE}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let full_rebuild = args
                    .get("full_rebuild")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mut store = KnowledgeStore::open(&self.knowledge_db_path(&ws))?;
                let stats = store.index_workspace(&ws, full_rebuild)?;
                Ok(serde_json::to_value(stats)?)
            }
            "knowledge_generate_portrait" => {
                let settings = self.load_settings();
                if !settings.is_plugin_enabled(PLUGIN_KNOWLEDGE, true) {
                    return Err(anyhow!("plugin `{PLUGIN_KNOWLEDGE}` is disabled in settings"));
                }
                let ws = self.resolve_workspace(args)?;
                let repo_filter = args.get("repo_id").and_then(Value::as_str);
                let rel_path = args
                    .get("rel_path")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        if let Some(rid) = repo_filter {
                            format!("knowledge/系统画像/{}/{rid}.md", ws.id)
                        } else {
                            format!("knowledge/系统画像/{}/系统总览.md", ws.id)
                        }
                    });
                let mut cg_store = CodeGraphStore::open(&self.codegraph_db_path(&ws))?;
                let overview = build_project_overview(&mut cg_store, &ws, true)?;
                let mermaid = render_overview_mermaid_markdown(&overview);

                let mut md = String::new();
                if let Some(rid) = repo_filter {
                    let repo_sum = overview
                        .repositories
                        .iter()
                        .find(|r| r.repo_id == rid)
                        .ok_or_else(|| anyhow!("repository `{rid}` not found in {}", ws.id))?;
                    let endpoints = list_rest_endpoints(&cg_store, None, 120)
                        .into_iter()
                        .filter(|e| e.repo_id == rid)
                        .take(50)
                        .collect::<Vec<_>>();
                    let tables = list_sql_tables(&cg_store, None, 120)
                        .into_iter()
                        .filter(|t| t.repo_id == rid)
                        .take(50)
                        .collect::<Vec<_>>();
                    md.push_str(&format!(
                        "# {} — {} (`{}`) 系统画像\n\n",
                        ws.name, repo_sum.name, repo_sum.repo_id
                    ));
                    md.push_str(&format!(
                        "- 路径：`{}` | 类型：`{}` | 文件数：{} | 符号数：{} | 接口数：{}\n",
                        repo_sum.path,
                        repo_sum.kind,
                        repo_sum.file_count,
                        repo_sum.symbol_count,
                        repo_sum.endpoint_count
                    ));
                    if let Some(ref db) = repo_sum.default_branch {
                        md.push_str(&format!("- 本地模板分支：`{db}`\n"));
                    }
                    if !repo_sum.template_branches.is_empty() {
                        md.push_str(&format!(
                            "- 上游模板分支：{}\n",
                            repo_sum.template_branches.join(", ")
                        ));
                    }
                    if !repo_sum.top_modules.is_empty() {
                        md.push_str("\n## 核心模块分布\n\n");
                        for (m, cnt) in &repo_sum.top_modules {
                            md.push_str(&format!("- `{m}`：{cnt} 个源文件\n"));
                        }
                    }
                    if !endpoints.is_empty() {
                        md.push_str("\n## REST 接口摘要\n\n");
                        for ep in &endpoints {
                            let route = ep.route_path.as_deref().unwrap_or("");
                            md.push_str(&format!(
                                "- `{route}` → `{}` (`{}:{}`)\n",
                                ep.qualified_name, ep.rel_path, ep.start_line
                            ));
                        }
                    }
                    if !tables.is_empty() {
                        md.push_str("\n## 关联数据表摘要\n\n");
                        for tb in &tables {
                            md.push_str(&format!(
                                "- `{}`（引用 {} 次，`{}`）\n",
                                tb.table_name, tb.ref_count, tb.rel_path
                            ));
                        }
                    }
                } else {
                    md.push_str(&overview.markdown_summary);
                    if !mermaid.trim().is_empty() {
                        md.push_str("\n\n## 架构拓扑图\n\n");
                        md.push_str(&mermaid);
                        md.push('\n');
                    }
                }

                let mut kn_store = KnowledgeStore::open(&self.knowledge_db_path(&ws))?;
                let meta = kn_store.upsert_doc(&ws, &rel_path, &md)?;
                Ok(json!({
                    "workspace_id": ws.id,
                    "repo_id": repo_filter,
                    "doc": meta,
                    "stats": overview.stats,
                    "bytes": md.len()
                }))
            }
            // === GitSpace v2 Plugin Host ===
            "plugins_list" => {
                let settings = self.load_settings();
                let ws_root = self.resolve_workspace(args).ok().map(|w| w.root_dir);
                let builtin: Vec<Value> = builtin_plugins()
                    .into_iter()
                    .map(|p| {
                        let enabled = settings.is_plugin_enabled(p.id, p.default_enabled);
                        json!({
                            "id": p.id,
                            "name_zh": p.name_zh,
                            "description_zh": p.description_zh,
                            "version": p.version,
                            "enabled": enabled,
                            "provides_ui": p.provides_ui,
                            "provides_mcp": p.provides_mcp
                        })
                    })
                    .collect();
                let external = self.discover_plugins_for(ws_root.as_deref(), &settings);
                Ok(json!({ "builtin_plugins": builtin, "external_plugins": external }))
            }
            unknown => {
                if let Some((plugin_seg, raw_tool)) = parse_namespaced_tool(unknown) {
                    let settings = self.load_settings();
                    let ws_root = self.resolve_workspace(args).ok().map(|w| w.root_dir);
                    let plugins = self.discover_plugins_for(ws_root.as_deref(), &settings);
                    let by_seg = index_plugins_by_sanitized_id(&plugins);
                    if let Some(plugin) = by_seg.get(plugin_seg) {
                        return call_external_plugin_tool(plugin, raw_tool, args.clone());
                    }
                }
                Err(anyhow!("unknown or disallowed tool: {unknown}"))
            }
        }
    }

    /// Refuse graph-dependent operations before opening any workspace graph store.
    fn require_builtin_graph(&self) -> Result<()> {
        if !self.load_settings().is_plugin_enabled(PLUGIN_CODEGRAPH, BUILTIN_CODEGRAPH_DEFAULT) {
            return Err(anyhow!("GitSpace 内置代码图谱已停用，请使用独立 CodeGraph 并指定实际仓库 projectPath"));
        }
        Ok(())
    }

    /// Hide graph tools, the portrait generator, prompt and overview resource together.
    fn visible_definitions(&self, mut definitions: Value) -> Value {
        if self.require_builtin_graph().is_err() {
            if let Some(items) = definitions.as_array_mut() {
                items.retain(|item| {
                    let id = item.get("uri").or_else(|| item.get("name"));
                    !uses_builtin_graph(id.and_then(Value::as_str).unwrap_or_default())
                });
            }
        }
        definitions
    }

    fn all_tool_definitions(&self) -> Value {
        let mut defs = self.visible_definitions(tool_definitions())
            .as_array()
            .cloned()
            .unwrap_or_default();
        let settings = self.load_settings();
        let plugins = self.discover_plugins_for(Some(&self.config.workspace_root), &settings);
        for plugin in plugins.iter().filter(|p| p.enabled) {
            if let Ok(specs) = probe_external_plugin_tools(plugin) {
                for spec in specs {
                    defs.push(json!({
                        "name": spec.namespaced_name,
                        "description": spec.description,
                        "inputSchema": spec.input_schema
                    }));
                }
            }
        }
        Value::Array(defs)
    }

    fn discover_plugins_for(
        &self,
        ws_root: Option<&Path>,
        settings: &GitSpaceSettings,
    ) -> Vec<gitspace_plugin_api::ExternalPluginRecord> {
        discover_external_plugins(
            ws_root,
            &settings.external_plugin_dirs,
            &settings.enabled_plugins,
        )
    }

    fn workflow_db_path(&self, ws: &WorkspaceConfig) -> PathBuf {
        if self.config.db_path == default_db_path() {
            default_workflow_db_path(&ws.id, &ws.root_dir)
        } else if let Some(parent) = self.config.db_path.parent() {
            parent.join(format!("workflow-{}.db", ws.id))
        } else {
            default_workflow_db_path(&ws.id, &ws.root_dir)
        }
    }

    fn knowledge_db_path(&self, ws: &WorkspaceConfig) -> PathBuf {
        if self.config.db_path == default_db_path() {
            default_knowledge_db_path(&ws.id, &ws.root_dir)
        } else if let Some(parent) = self.config.db_path.parent() {
            parent.join(format!("knowledge-{}.db", ws.id))
        } else {
            default_knowledge_db_path(&ws.id, &ws.root_dir)
        }
    }

    fn codegraph_db_path(&self, ws: &WorkspaceConfig) -> PathBuf {
        if self.config.db_path == default_db_path() {
            default_codegraph_db_path(&ws.id, &ws.root_dir)
        } else if let Some(parent) = self.config.db_path.parent() {
            parent.join(format!("codegraph-{}.db", ws.id))
        } else {
            default_codegraph_db_path(&ws.id, &ws.root_dir)
        }
    }

    fn load_settings(&self) -> GitSpaceSettings {
        if self.config.db_path == default_db_path() {
            GitSpaceSettings::load_default()
        } else if let Some(parent) = self.config.db_path.parent() {
            GitSpaceSettings::load_from(&parent.join("config.json"))
        } else {
            GitSpaceSettings::default()
        }
    }

    fn load_task_bundle(&self, args: &Value) -> Result<(WorkspaceConfig, gitspace_review::TaskReviewBundle)> {
        let ws = self.resolve_workspace(args)?;
        let req_id = require_str(args, "req_id")?;
        let scope = match args.get("scope").and_then(Value::as_str) {
            Some("net_against_template") => ReviewScope::NetAgainstTemplate,
            Some("staged_only") => ReviewScope::StagedOnly,
            _ => ReviewScope::WorkingTree,
        };
        let exclude_local = args
            .get("exclude_local_files")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let settings = self.load_settings();
        let overview = scan_workspace_with_rules(&ws, &settings.aggregation_rule)?;
        let task_opt = overview
            .active_tasks
            .iter()
            .find(|t| t.req_id == req_id || t.task_key.contains(req_id))
            .cloned();
        let task = match task_opt {
            Some(t) => t,
            None => {
                let fallback = scan_workspace_with_rules(&ws, &TaskAggregationRule::default())?;
                fallback
                    .active_tasks
                    .into_iter()
                    .find(|t| t.req_id == req_id || t.task_key.contains(req_id))
                    .ok_or_else(|| anyhow!("active task '{req_id}' not found in {}", ws.id))?
            }
        };
        let store = ReviewStore::open(&self.config.db_path)?;
        let bundle = aggregate_task_review_with_keywords(
            &ws.id,
            &task,
            scope,
            exclude_local,
            &settings.extra_risk_keywords,
            Some(&store),
        )?;
        Ok((ws, bundle))
    }

    fn resolve_turn_inputs(&self, args: &Value) -> Result<(WorkspaceConfig, String, Vec<TurnRepoInput>)> {
        let ws = self.resolve_workspace(args)?;
        let req_id = require_str(args, "req_id")?;
        let repo_filter = args.get("repo_id").and_then(Value::as_str);
        let settings = self.load_settings();
        let overview = scan_workspace_with_rules(&ws, &settings.aggregation_rule)?;
        let task_opt = overview
            .active_tasks
            .iter()
            .find(|t| t.req_id == req_id || t.task_key.contains(req_id))
            .cloned();
        let task = match task_opt {
            Some(t) => t,
            None => {
                let fallback = scan_workspace_with_rules(&ws, &TaskAggregationRule::default())?;
                fallback
                    .active_tasks
                    .into_iter()
                    .find(|t| t.req_id == req_id || t.task_key.contains(req_id))
                    .ok_or_else(|| anyhow!("active task '{req_id}' not found in {}", ws.id))?
            }
        };
        let inputs: Vec<TurnRepoInput> = task
            .repos
            .iter()
            .filter(|r| repo_filter.map(|f| f == r.repo_id).unwrap_or(true))
            .map(|r| TurnRepoInput {
                repo_id: r.repo_id.clone(),
                worktree_path: r.worktree_path.clone(),
                branch: r.branch.clone(),
            })
            .collect();
        if inputs.is_empty() {
            return Err(anyhow!("no matching repositories for task '{req_id}'"));
        }
        Ok((ws, task.req_id.clone(), inputs))
    }

    fn resolve_workspace(&self, args: &Value) -> Result<WorkspaceConfig> {
        if let Some(dir) = args
            .get("workspace_dir")
            .or_else(|| args.get("workspace_root"))
            .and_then(Value::as_str)
        {
            return WorkspaceConfig::load_from_dir(Path::new(dir))
                .with_context(|| format!("failed to load workspace at {dir}"));
        }
        let ws_id = require_str(args, "workspace_id")?;
        let all = discover_workspaces(&self.config.workspace_root)?;
        all.into_iter()
            .find(|w| w.id == ws_id)
            .ok_or_else(|| {
                anyhow!(
                    "workspace '{ws_id}' not found under {}",
                    self.config.workspace_root.display()
                )
            })
    }
}

fn require_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("missing required string argument '{key}'"))
}

fn json_str_vec(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub fn prompt_definitions() -> Value {
    json!([
        {
            "name": "fix_review_annotations",
            "description": "Load all open human inline review annotations + Praxis requirement context + live surrounding source + static risk audit for a REQ and return a ready-to-execute AI rework prompt.",
            "arguments": [
                { "name": "workspace_id", "required": true },
                { "name": "req_id", "required": true }
            ]
        },
        {
            "name": "pre_review_risk_checklist",
            "description": "Generate a concise pre-review risk checklist combining static audit findings and cross-repo changed files.",
            "arguments": [
                { "name": "workspace_id", "required": true },
                { "name": "req_id", "required": true }
            ]
        },
        {
            "name": "pre_signoff_audit",
            "description": "Synthesize a human sign-off readiness verdict combining Praxis constraints, risk blockers, per-repo Conventional Commit drafts, and branch release matrix.",
            "arguments": [
                { "name": "workspace_id", "required": true },
                { "name": "req_id", "required": true }
            ]
        },
        {
            "name": "explore_feature_flow",
            "description": "One-shot multi-repo CodeGraph exploration returning verbatim source slices, call paths, and frontend<->backend REST/SQL bridges for a feature or symbol query.",
            "arguments": [
                { "name": "workspace_id", "required": true },
                { "name": "query", "required": true },
                { "name": "repo_id", "required": false }
            ]
        }
    ])
}

pub fn resource_definitions() -> Value {
    json!([
        {
            "uri": "gitspace://workspaces",
            "name": "Discovered Workspaces",
            "description": "All multi-repo workspaces discovered under GITSPACE_WORKSPACE_ROOT.",
            "mimeType": "application/json"
        },
        {
            "uri": "gitspace://config",
            "name": "GitSpace Settings",
            "description": "Current persisted GitSpaceSettings JSON.",
            "mimeType": "application/json"
        },
        {
            "uri": "gitspace://praxis_requirements",
            "name": "Active Praxis Requirements",
            "description": "Live active Praxis requirement items with bound worktrees read safely from .praxis/workspace.db.",
            "mimeType": "application/json"
        },
        {
            "uri": "gitspace://project_overview",
            "name": "Multi-Repo CodeGraph Project Overview",
            "description": "Auto-indexed multi-repo architectural overview with language stats, key entrypoints, REST API bridges, and SQL tables.",
            "mimeType": "application/json"
        },
        {
            "uri": "gitspace://status",
            "name": "GitSpace Ledger Status",
            "description": "Shared SQLite turn & annotation counts plus safety policy.",
            "mimeType": "application/json"
        }
    ])
}

/// Some knowledge and prompt operations implicitly trigger a workspace code index.
fn uses_builtin_graph(id: &str) -> bool {
    id.starts_with("codegraph_")
        || matches!(id, "knowledge_generate_portrait" | "explore_feature_flow" | "gitspace://project_overview")
}

/// Static JSON Schema catalog before filtering disabled tools.
pub fn tool_definitions() -> Value {
    json!([
        { "name": "workspace_list", "description": "Discover multi-repo workspaces and repositories.", "inputSchema": { "type": "object", "properties": { "root_dir": { "type": "string" } } } },
        { "name": "workspace_init", "description": "Initialize a native gitspace.toml aggregate workspace manifest by scanning direct child Git repositories and creating knowledge/ & .worktrees/.", "inputSchema": { "type": "object", "properties": { "workspace_dir": { "type": "string" }, "workspace_root": { "type": "string" }, "workspace_id": { "type": "string" }, "workspace_name": { "type": "string" }, "domains": { "type": "array", "items": { "type": "string" } }, "force": { "type": "boolean" }, "create_dirs": { "type": "boolean" } } } },
        { "name": "workspace_guard_hooks", "description": "Inspect, install, or remove non-destructive main-repo pre-commit guard hooks blocking accidental edits on protected template/release branches (skips custom core.hooksPath/.husky).", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "action": { "type": "string", "enum": ["status", "install", "remove"] }, "repo_id": { "type": "string" } } } },
        { "name": "workspace_overview", "description": "Aggregate all repositories, active cross-repo REQ worktrees (honoring Praxis bindings & aggregation rules), dirty counts, and 3-tier branch taxonomy.", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "aggregation_mode": { "type": "string", "enum": ["praxis_first", "praxis_only", "worktree_dir", "branch_pattern"] } } } },
        { "name": "workspace_hygiene_audit", "description": "Read-only audit of empty .worktrees shell dirs, orphan worktrees, and merged praxis/* branches.", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" } } } },
        { "name": "praxis_list_requirements", "description": "List Praxis requirement items from .praxis/workspace.db (read-only immutable) with status, acceptance state, domains, and bound worktree counts.", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "status": { "type": "string" }, "only_with_worktrees": { "type": "boolean" }, "limit": { "type": "integer" } } } },
        { "name": "praxis_requirement_context", "description": "Read full Praxis requirement spec (original_request, plan_steps, active_constraints, delivery/acceptance state, and exact worktree base_revision & forbidden_paths).", "inputSchema": { "type": "object", "required": ["req_id"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" } } } },
        { "name": "review_task_summary", "description": "Aggregate cross-repo REQ changes grouped by risk/layer with Praxis metadata and Reviewed state.", "inputSchema": { "type": "object", "required": ["req_id"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" }, "scope": { "type": "string", "enum": ["working_tree", "staged_only", "net_against_template"] }, "exclude_local_files": { "type": "boolean" }, "include_diffs": { "type": "boolean" } } } },
        { "name": "review_get_file_diff", "description": "Fetch full unified diff, risk reasons, and symbol outline for one exact changed file in a REQ.", "inputSchema": { "type": "object", "required": ["req_id", "repo_id", "file_path"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" }, "repo_id": { "type": "string" }, "file_path": { "type": "string" }, "scope": { "type": "string" } } } },
        { "name": "review_risk_audit", "description": "Run deterministic static pre-review risk checks (Praxis forbidden_paths, destructive/non-idempotent Flyway SQL, missing tenant_id, @Transactional rollbackFor, locks, AI stubs, frontend leaks, cross-repo drift).", "inputSchema": { "type": "object", "required": ["req_id"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" }, "scope": { "type": "string" } } } },
        { "name": "review_signoff_readiness", "description": "Read-only pre-signoff readiness assessment returning blockers, warnings, per-repo staging progress, and synthesized Conventional Commit message drafts (never commits).", "inputSchema": { "type": "object", "required": ["req_id"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" }, "scope": { "type": "string" } } } },
        { "name": "review_build_ai_brief", "description": "Build a complete token-efficient Markdown AI handoff brief containing Praxis spec & constraints, open/addressed annotations with live surrounding source, risk findings, and MCP rework instructions.", "inputSchema": { "type": "object", "required": ["req_id"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" } } } },
        { "name": "review_verify_addressed", "description": "Pair every AI-addressed annotation with its live surrounding source and incremental rework turn diff for fast verification.", "inputSchema": { "type": "object", "required": ["req_id"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" } } } },
        { "name": "review_list_annotations", "description": "Fetch inline review annotations (open/addressed/resolved) for a requirement.", "inputSchema": { "type": "object", "required": ["workspace_id", "req_id"], "properties": { "workspace_id": { "type": "string" }, "req_id": { "type": "string" }, "status": { "type": "string", "enum": ["open", "addressed", "resolved"] } } } },
        { "name": "review_add_annotation", "description": "Create an inline review annotation anchored to a repo, file, and line range.", "inputSchema": { "type": "object", "required": ["workspace_id", "req_id", "repo_id", "file_path", "body"], "properties": { "workspace_id": { "type": "string" }, "req_id": { "type": "string" }, "repo_id": { "type": "string" }, "file_path": { "type": "string" }, "line_start": { "type": "integer" }, "line_end": { "type": "integer" }, "side": { "type": "string" }, "severity": { "type": "string", "enum": ["blocker", "warning", "suggestion", "question"] }, "body": { "type": "string" }, "code_snippet": { "type": "string" } } } },
        { "name": "review_mark_addressed", "description": "Mark one human review annotation as addressed after an AI fix turn.", "inputSchema": { "type": "object", "required": ["annotation_id"], "properties": { "annotation_id": { "type": "string" }, "note": { "type": "string" }, "turn_number": { "type": "integer" } } } },
        { "name": "review_export_prompt", "description": "Export open inline review annotations as structured Markdown feedback.", "inputSchema": { "type": "object", "required": ["workspace_id", "req_id"], "properties": { "workspace_id": { "type": "string" }, "req_id": { "type": "string" } } } },
        { "name": "turn_checkpoint", "description": "Record an immutable shadow Git tree snapshot for one AI modification turn without touching HEAD or real git index.", "inputSchema": { "type": "object", "required": ["req_id", "summary"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" }, "summary": { "type": "string" }, "agent_name": { "type": "string" }, "repo_id": { "type": "string" }, "resolved_annotation_ids": { "type": "array", "items": { "type": "string" } }, "skip_if_unchanged": { "type": "boolean" } } } },
        { "name": "turn_complete_rework", "description": "Atomic 1-call AI rework closure: captures shadow Turn N snapshot, marks supplied annotation IDs addressed with turn_number=N, and returns incremental diff summary.", "inputSchema": { "type": "object", "required": ["req_id", "summary"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" }, "summary": { "type": "string" }, "agent_name": { "type": "string" }, "addressed": { "type": "array", "items": { "type": "object", "required": ["annotation_id"], "properties": { "annotation_id": { "type": "string" }, "note": { "type": "string" } } } } } } },
        { "name": "turn_list", "description": "List the recorded AI modification turn timeline for a requirement.", "inputSchema": { "type": "object", "required": ["workspace_id", "req_id"], "properties": { "workspace_id": { "type": "string" }, "req_id": { "type": "string" } } } },
        { "name": "turn_diff", "description": "Inspect the exact incremental diff between two recorded AI turns.", "inputSchema": { "type": "object", "required": ["workspace_id", "req_id"], "properties": { "workspace_id": { "type": "string" }, "req_id": { "type": "string" }, "from_turn": { "type": "integer" }, "to_turn": { "type": "integer" }, "repo_id": { "type": "string" } } } },
        { "name": "turn_diff_working_tree", "description": "Compare latest (or specified) recorded turn against current live uncommitted working tree without creating a snapshot.", "inputSchema": { "type": "object", "required": ["req_id"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" }, "from_turn": { "type": "integer" }, "repo_id": { "type": "string" } } } },
        { "name": "branch_release_matrix", "description": "Compute Merge / Cherry-pick / Revert delivery status of a REQ across template and release branches.", "inputSchema": { "type": "object", "required": ["req_id"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" } } } },
        { "name": "template_sync", "description": "Authorized Upstream Template -> Local Template merge sync (fail-closed on dirty template worktree or conflicts).", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "repo_id": { "type": "string" }, "fetch_remote": { "type": "boolean" } } } },
        { "name": "workspace_run_typecheck", "description": "Safely run only the pre-declared typecheck_commands from praxis.toml against a repository or linked REQ worktree.", "inputSchema": { "type": "object", "required": ["repo_id"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "repo_id": { "type": "string" }, "req_id": { "type": "string" } } } },
        { "name": "workspace_search_history", "description": "Search commit messages across all repositories in a workspace simultaneously.", "inputSchema": { "type": "object", "required": ["query"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "query": { "type": "string" }, "limit_per_repo": { "type": "integer" } } } },
        { "name": "file_history", "description": "Inspect commit history (--follow) for a single file in a workspace repository.", "inputSchema": { "type": "object", "required": ["repo_id", "file_path"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "repo_id": { "type": "string" }, "file_path": { "type": "string" }, "limit": { "type": "integer" } } } },
        { "name": "codegraph_explore", "description": "One-shot multi-repo code knowledge graph exploration: returns verbatim line-numbered source slices, 2-hop call/import/API/SQL paths, cross-repo blast radius, and ready-to-read Markdown context (auto-indexes incrementally on first call).", "inputSchema": { "type": "object", "required": ["query"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "workspace_root": { "type": "string" }, "query": { "type": "string" }, "repo_id": { "type": "string" }, "max_files": { "type": "integer" } } } },
        { "name": "codegraph_project_overview", "description": "Return a structured multi-repo project overview (sub-repos, languages, domains, entrypoints, frontend<->backend REST API contract bridges, SQL tables, and Markdown summary).", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "workspace_root": { "type": "string" }, "auto_index": { "type": "boolean" } } } },
        { "name": "codegraph_symbol_search", "description": "Fast SQLite symbol search across all repositories in a workspace (filterable by repo_id and symbol kind such as class, method, endpoint, sql_table, component).", "inputSchema": { "type": "object", "required": ["query"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "workspace_root": { "type": "string" }, "query": { "type": "string" }, "repo_id": { "type": "string" }, "kind": { "type": "string" }, "limit": { "type": "integer" } } } },
        { "name": "codegraph_impact", "description": "Analyze blast radius and dependency impact for a symbol, REST endpoint, or SQL table across all workspace repositories (incoming callers, outgoing callees, API bridges, touched SQL tables).", "inputSchema": { "type": "object", "required": ["target"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "workspace_root": { "type": "string" }, "target": { "type": "string" }, "repo_id": { "type": "string" } } } },
        { "name": "codegraph_rebuild_index", "description": "Incrementally update (or full_rebuild=true) the local SQLite CodeGraph index stored outside the Git repos (~/.gitspace/codegraph/) and return index statistics.", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "workspace_root": { "type": "string" }, "repo_id": { "type": "string" }, "full_rebuild": { "type": "boolean" } } } },
        { "name": "codegraph_endpoints", "description": "List indexed REST API endpoints across workspace repositories with optional query and repo_id filters (auto-indexes on first call).", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "workspace_root": { "type": "string" }, "query": { "type": "string" }, "repo_id": { "type": "string" }, "limit": { "type": "integer" } } } },
        { "name": "codegraph_tables", "description": "List indexed SQL tables (from DDL, Flyway migrations, and MyBatis/Mapper edges) with reference counts.", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "workspace_root": { "type": "string" }, "query": { "type": "string" }, "repo_id": { "type": "string" }, "limit": { "type": "integer" } } } },
        { "name": "workflow_list_requirements", "description": "List workspace requirements with live worktree reconciliation and auto-status derivation (no worktree -> completed; committed worktree -> verifying). Defaults to status='with_worktrees' unless status or query is given.", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "status": { "type": "string", "description": "with_worktrees (default) | in_progress | verifying | completed | active | all" }, "query": { "type": "string" }, "limit": { "type": "integer" } } } },
        { "name": "workflow_get_requirement", "description": "Fetch full details of a requirement including description, constraints, plan steps, bound worktrees, and registered artifacts.", "inputSchema": { "type": "object", "required": ["req_id"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" } } } },
        { "name": "workflow_create_requirement", "description": "Create a new structured requirement (auto-assigns collision-free REQ-YYYYMMDD-NNN) in GitSpace lightweight workflow store (Praxis replacement).", "inputSchema": { "type": "object", "required": ["short_name"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" }, "short_name": { "type": "string" }, "title": { "type": "string" }, "description": { "type": "string" }, "status": { "type": "string" }, "domains": { "type": "array", "items": { "type": "string" } }, "constraints": { "type": "array", "items": { "type": "string" } }, "plan_steps": { "type": "array", "items": { "type": "string" } } } } },
        { "name": "workflow_update_requirement", "description": "Update a requirement's status, plan steps, constraints, description, or acceptance status (auto-imports if legacy Praxis record).", "inputSchema": { "type": "object", "required": ["req_id"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" }, "title": { "type": "string" }, "status": { "type": "string" }, "description": { "type": "string" }, "domains": { "type": "array", "items": { "type": "string" } }, "constraints": { "type": "array", "items": { "type": "string" } }, "plan_steps": { "type": "array", "items": { "type": "string" } }, "acceptance_status": { "type": "string" }, "acceptance_note": { "type": "string" }, "note": { "type": "string" } } } },
        { "name": "workflow_preview_worktrees", "description": "Dry-run preview of multi-repo linked worktree paths, branch names, local_files, setup commands, and conflict warnings for a requirement.", "inputSchema": { "type": "object", "required": ["req_id", "repo_ids"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" }, "short_name": { "type": "string" }, "repo_ids": { "type": "array", "items": { "type": "string" } } } } },
        { "name": "workflow_create_worktrees", "description": "Create isolated multi-repo linked worktrees from configured template branches, copy local_files, optionally sync templates & run setup commands, and bind to the requirement.", "inputSchema": { "type": "object", "required": ["req_id", "repo_ids"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" }, "repo_ids": { "type": "array", "items": { "type": "string" } }, "sync_template": { "type": "boolean" }, "run_setup": { "type": "boolean" } } } },
        { "name": "workflow_register_artifact", "description": "Register or upsert a requirement artifact path (test SQL, verification guide, doc, evidence).", "inputSchema": { "type": "object", "required": ["req_id", "rel_path"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" }, "kind": { "type": "string" }, "rel_path": { "type": "string" }, "summary": { "type": "string" } } } },
        { "name": "workflow_import_from_praxis", "description": "Idempotently import historical requirements and worktree bindings from read-only .praxis/workspace.db into GitSpace workflow store.", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "req_id": { "type": "string" } } } },
        { "name": "knowledge_list_docs", "description": "List indexed workspace knowledge/ and docs/ documents with categories, titles, and heading outlines.", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "category": { "type": "string" }, "query": { "type": "string" }, "limit": { "type": "integer" } } } },
        { "name": "knowledge_search", "description": "Full-text FTS5 + CJK bigram search across workspace knowledge/ and docs/, returning matched lines and concise snippets.", "inputSchema": { "type": "object", "required": ["query"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "query": { "type": "string" }, "category": { "type": "string" }, "limit": { "type": "integer" } } } },
        { "name": "knowledge_read_doc", "description": "Read a knowledge/ or docs/ file with its full-file sha256, optional line range and Markdown preview.", "inputSchema": { "type": "object", "required": ["rel_path"], "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "rel_path": { "type": "string" }, "start_line": { "type": "integer" }, "max_lines": { "type": "integer" } } } },
        {
            "name": "knowledge_upsert_doc",
            "description": "Save a knowledge note. Use req_id + kind for canonical Markdown paths, Obsidian properties and automatic requirement links. For business_rule provide domain and topic. Pass expected_sha256 from knowledge_read_doc when updating a managed note. Generic documents still use rel_path + content.",
            "inputSchema": {
                "type": "object", "required": ["content"],
                "properties": {
                    "workspace_id": {"type": "string"}, "workspace_dir": {"type": "string"},
                    "rel_path": {"type": "string"}, "content": {"type": "string"},
                    "req_id": {"type": "string"},
                    "kind": {"type": "string", "enum": ["requirement", "business_rule", "test_guide"]},
                    "domain": {"type": "string"}, "topic": {"type": "string"},
                    "expected_sha256": {"type": "string", "description": "Digest of previous complete file. Empty string permits creation or identical retry only."}
                }
            }
        },
        { "name": "knowledge_rebuild_index", "description": "Incrementally update (or full_rebuild=true) the workspace knowledge FTS5 index.", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "full_rebuild": { "type": "boolean" } } } },
        { "name": "knowledge_generate_portrait", "description": "Generate or refresh a Chinese system portrait Markdown document under knowledge/系统画像/<workspace>/ using live CodeGraph topology, REST endpoints, and SQL tables, then index it immediately.", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" }, "repo_id": { "type": "string" }, "rel_path": { "type": "string" } } } },
        { "name": "plugins_list", "description": "List all GitSpace v2 first-party modular plugins and discovered third-party external plugins with enabled status.", "inputSchema": { "type": "object", "properties": { "workspace_id": { "type": "string" }, "workspace_dir": { "type": "string" } } } }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Saving a managed note reuses the same file and registration without losing manual edits.
    #[test]
    fn requirement_notes_are_linked_and_guarded() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("demo");
        std::fs::create_dir(&ws).unwrap();
        std::fs::write(ws.join("praxis.toml"), "schema_version = 3\n[workspace]\nid = 'demo'\nname = 'Demo'\n").unwrap();
        let server = McpServer::new(McpConfig {
            workspace_root: tmp.path().to_path_buf(),
            db_path: tmp.path().join("test.db"),
        });
        let req = "REQ-20261207-002";
        let created = server.call_tool("workflow_create_requirement", &json!({
            "workspace_dir": ws, "req_id": req, "short_name": "叫模取消"
        })).unwrap();
        let mut args = json!({
            "workspace_dir": ws, "req_id": req, "kind": "requirement",
            "content": "# 叫模取消\n\n上下模处于同一阶段时可整副取消。"
        });
        let year = &created["requirement"]["created_at"].as_str().unwrap()[..4];
        let path = format!("knowledge/需求/{year}/叫模取消__{req}.md");
        let save = |input: &Value| server.call_tool("knowledge_upsert_doc", input);
        let mut invalid = args.clone();
        invalid["content"] = json!("---\nrequirement: OTHER\n---\n# 叫模取消\n\n不可串用其他需求。");
        assert!(save(&invalid).is_err());
        assert!(!ws.join(&path).exists());
        assert_eq!(save(&args).unwrap()["rel_path"], path);
        save(&args).unwrap();
        let read = || server.call_tool("knowledge_read_doc", &json!({"workspace_dir": ws, "rel_path": path})).unwrap();
        let doc = read();
        assert!(doc["content"].as_str().unwrap().contains("requirement:"));
        args["content"] = json!("# 叫模取消\n\n不同阶段禁止取消。");
        assert!(save(&args).is_err());
        args["expected_sha256"] = doc["sha256"].clone();
        save(&args).unwrap();
        args["content"] = json!("# 旧版\n\n旧内容");
        assert!(save(&args).is_err());
        assert!(read()["content"].as_str().unwrap().contains("不同阶段禁止取消"));
        let details = server.call_tool("workflow_get_requirement", &json!({"workspace_dir": ws, "req_id": req})).unwrap();
        assert_eq!(details["artifacts"].as_array().unwrap().len(), 1);
        assert_eq!(details["artifacts"][0]["rel_path"], path);
        let mut rule = json!({"workspace_dir": ws, "req_id": req, "kind": "business_rule",
            "domain": "MES", "topic": "整模取消规则", "content": "# 整模取消规则\n\n仅同阶段可取消。"});
        assert_eq!(save(&rule).unwrap()["rel_path"], "knowledge/业务域/MES/整模取消规则.md");
        rule["domain"] = json!("..");
        assert!(save(&rule).is_err());
        rule["kind"] = json!("test_guide");
        rule["content"] = json!("# 指南\n\n## 空标题");
        assert!(save(&rule).is_err());
        rule["content"] = json!("# 验收\n\n核对已签收明细。");
        assert_eq!(save(&rule).unwrap()["rel_path"], "knowledge/测试/叫模取消/页面测试指南.md");
        rule["req_id"] = json!("missing");
        assert!(save(&rule).is_err());
        assert!(!ws.join("knowledge/测试/missing").exists());
    }

    /// Check discovery and direct calls with the default local policy.
    #[test]
    fn mcp_exposes_tools_prompts_resources_and_enforces_no_mutation_guardrails() {
        let tmp = TempDir::new().unwrap();
        let server = McpServer::new(McpConfig {
            workspace_root: tmp.path().to_path_buf(),
            db_path: tmp.path().join("gitspace.db"),
        });

        let init = server
            .handle_request(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
            .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "gitspace-mcp");
        assert!(init["result"]["capabilities"]["prompts"].is_object());
        assert!(init["result"]["capabilities"]["resources"].is_object());

        let list = server
            .handle_request(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
            .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "knowledge_upsert_doc"));
        assert!(tools.iter().any(|t| t["name"] == "workflow_get_requirement"));
        assert!(!tools.iter().any(|t| t["name"].as_str().unwrap().starts_with("codegraph_")
            || t["name"] == "knowledge_generate_portrait"));
        for t in tools {
            let n = t["name"].as_str().unwrap();
            assert!(!n.contains("commit") && !n.contains("push") && !n.contains("reset") && !n.contains("discard"), "forbidden tool: {n}");
        }

        let prompts = server
            .handle_request(&json!({"jsonrpc":"2.0","id":3,"method":"prompts/list"}))
            .unwrap();
        assert!(!prompts["result"]["prompts"].as_array().unwrap().iter()
            .any(|p| p["name"] == "explore_feature_flow"));

        let resources = server
            .handle_request(&json!({"jsonrpc":"2.0","id":4,"method":"resources/list"}))
            .unwrap();
        assert!(!resources["result"]["resources"].as_array().unwrap().iter()
            .any(|r| r["uri"] == "gitspace://project_overview"));
        for name in ["codegraph_explore", "codegraph_rebuild_index", "knowledge_generate_portrait"] {
            assert!(server.call_tool(name, &json!({})).unwrap_err().to_string().contains("CodeGraph"));
        }
        assert!(server.get_prompt("explore_feature_flow", &json!({})).is_err());
        assert!(server.read_resource("gitspace://project_overview").is_err());

        let status_res = server
            .handle_request(&json!({"jsonrpc":"2.0","id":5,"method":"resources/read","params":{"uri":"gitspace://status"}}))
            .unwrap();
        assert!(status_res["result"]["contents"][0]["text"].as_str().unwrap().contains("permanently disabled"));

        let bad = server
            .handle_request(&json!({
                "jsonrpc":"2.0",
                "id":6,
                "method":"tools/call",
                "params":{"name":"git_commit","arguments":{}}
            }))
            .unwrap();
        assert_eq!(bad["result"]["isError"], true);
    }
}
