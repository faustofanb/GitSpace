//! End-to-end closed-loop test covering:
//! AI edit -> turn_checkpoint (Turn 1) -> human review_add_annotation ->
//! AI review_list_annotations -> AI fix -> turn_checkpoint (Turn 2) ->
//! review_mark_addressed -> turn_diff(1, 2) -> review_task_summary.

use std::fs;
use std::path::Path;

use gitspace_mcp::{McpConfig, McpServer};
use gitspace_workspace::git_cmd::run_git;
use serde_json::json;
use tempfile::TempDir;

fn setup_repo(dir: &Path, branch: &str) {
    fs::create_dir_all(dir).unwrap();
    run_git(dir, &["init", "-b", branch]).unwrap();
    run_git(dir, &["config", "user.email", "dev@example.com"]).unwrap();
    run_git(dir, &["config", "user.name", "Dev"]).unwrap();
    fs::write(dir.join("OrderService.java"), "public class OrderService { void run() {} }
").unwrap();
    run_git(dir, &["add", "."]).unwrap();
    run_git(dir, &["commit", "-m", "base"]).unwrap();
}

#[test]
fn full_ai_review_and_per_turn_mcp_loop_succeeds_without_polluting_head() {
    let tmp = TempDir::new().unwrap();
    let ws_root = tmp.path().join("aotu");
    let backend = ws_root.join("ifc-mom-column-max");
    setup_repo(&backend, "auto/test");

    let tpl = ws_root.join(".worktrees/.templates/backend");
    fs::create_dir_all(ws_root.join(".worktrees/.templates")).unwrap();
    run_git(&backend, &["worktree", "add", "-b", "auto/local", tpl.to_str().unwrap()]).unwrap();

    let task_wt = ws_root.join(".worktrees/REQ-20261212-999__端到端闭环/REQ-20261212-999__端到端闭环__backend");
    fs::create_dir_all(task_wt.parent().unwrap()).unwrap();
    run_git(&backend, &["worktree", "add", "-b", "praxis/REQ-20261212-999__端到端闭环", task_wt.to_str().unwrap(), "auto/local"]).unwrap();

    fs::write(
        ws_root.join("praxis.toml"),
        r#"schema_version = 3
[workspace]
id = "aotu"
name = "AOTU"
worktree_root = ".worktrees"
[[systems]]
id = "aotu"
name = "AOTU"
[[systems.repositories]]
id = "backend"
name = "后端"
kind = "java-maven"
path = "ifc-mom-column-max"
default_branch = "auto/local"
template_branches = ["auto/test"]
release_branches = ["auto/th/prod"]
typecheck_commands = ["echo typecheck-ok"]
"#,
    ).unwrap();

    let server = McpServer::new(McpConfig {
        workspace_root: tmp.path().to_path_buf(),
        db_path: tmp.path().join("gitspace.db"),
    });

    let head_before = run_git(&task_wt, &["rev-parse", "HEAD"]).unwrap();

    // Turn 1: AI adds a Flyway SQL migration and a transactional service edit.
    fs::create_dir_all(task_wt.join("db/migration")).unwrap();
    fs::write(task_wt.join("db/migration/V1__init.sql"), "ALTER TABLE mes_order ADD COLUMN lock_ver INT;
").unwrap();
    fs::write(task_wt.join("OrderService.java"), "public class OrderService { @Transactional void run() { /* v1 */ } }
").unwrap();

    let t1 = server.call_tool("turn_checkpoint", &json!({
        "workspace_id": "aotu",
        "req_id": "REQ-20261212-999",
        "agent_name": "dsh",
        "summary": "初版实现与迁移脚本"
    })).unwrap();
    assert_eq!(t1["turn_number"], 1);

    // Human reviews summary: Flyway SQL is P0, @Transactional is P1.
    let summary = server.call_tool("review_task_summary", &json!({
        "workspace_id": "aotu",
        "req_id": "REQ-20261212-999"
    })).unwrap();
    assert_eq!(summary["total_files"], 2);
    assert_eq!(summary["groups"][0]["bucket"], "critical_schema");
    assert_eq!(summary["groups"][1]["bucket"], "high_concurrency");

    // Human leaves an inline review annotation.
    let ann = server.call_tool("review_add_annotation", &json!({
        "workspace_id": "aotu",
        "req_id": "REQ-20261212-999",
        "repo_id": "backend",
        "file_path": "OrderService.java",
        "line_start": 1,
        "line_end": 1,
        "severity": "blocker",
        "body": "须补 rollbackFor = Exception.class"
    })).unwrap();
    let ann_id = ann["id"].as_str().unwrap().to_string();

    // AI queries open annotations via MCP.
    let open = server.call_tool("review_list_annotations", &json!({
        "workspace_id": "aotu",
        "req_id": "REQ-20261212-999",
        "status": "open"
    })).unwrap();
    assert_eq!(open["annotations"].as_array().unwrap().len(), 1);

    // Static risk audit catches @Transactional missing rollbackFor before AI rework.
    let audit = server.call_tool("review_risk_audit", &json!({
        "workspace_id": "aotu",
        "req_id": "REQ-20261212-999"
    })).unwrap();
    assert!(audit["warning_count"].as_u64().unwrap() >= 1);

    // Dynamic MCP prompt returns full handoff brief with open annotation & rework protocol.
    let prompt_resp = server.get_prompt("fix_review_annotations", &json!({
        "workspace_id": "aotu",
        "req_id": "REQ-20261212-999"
    })).unwrap();
    let prompt_text = prompt_resp["messages"][0]["content"]["text"].as_str().unwrap();
    assert!(prompt_text.contains("须补 rollbackFor"));
    assert!(prompt_text.contains("turn_complete_rework"));

    // Turn 2: AI fixes OrderService.java and closes rework ATOMICALLY with turn_complete_rework!
    fs::write(task_wt.join("OrderService.java"), "public class OrderService { @Transactional(rollbackFor = Exception.class) void run() { /* v2 */ } }\n").unwrap();
    let rework = server.call_tool("turn_complete_rework", &json!({
        "workspace_id": "aotu",
        "req_id": "REQ-20261212-999",
        "agent_name": "dsh",
        "summary": "补齐 rollbackFor 事务配置",
        "addressed": [{ "annotation_id": ann_id, "note": "已补充 rollbackFor = Exception.class" }]
    })).unwrap();
    assert_eq!(rework["turn"]["turn_number"], 2);
    assert_eq!(rework["marked_addressed_count"], 1);

    // Verify addressed annotation pairing returns live context + turn diff excerpt.
    let verified = server.call_tool("review_verify_addressed", &json!({
        "workspace_id": "aotu",
        "req_id": "REQ-20261212-999"
    })).unwrap();
    assert_eq!(verified["addressed_items"].as_array().unwrap().len(), 1);
    assert!(verified["addressed_items"][0]["live_context"].as_str().unwrap().contains("rollbackFor"));

    // Verify Turn 1 -> Turn 2 incremental diff ONLY contains OrderService.java (not V1__init.sql!).
    let inc = server.call_tool("turn_diff", &json!({
        "workspace_id": "aotu",
        "req_id": "REQ-20261212-999",
        "from_turn": 1,
        "to_turn": 2
    })).unwrap();
    let diff_str = inc["diffs"][0]["unified_diff"].as_str().unwrap();
    assert!(diff_str.contains("rollbackFor = Exception.class"));
    assert!(!diff_str.contains("V1__init.sql"));

    // Verify pre-signoff readiness report & allowlisted typecheck command.
    let readiness = server.call_tool("review_signoff_readiness", &json!({
        "workspace_id": "aotu",
        "req_id": "REQ-20261212-999"
    })).unwrap();
    assert_eq!(readiness["ready_to_commit"], true);
    assert!(readiness["suggested_commit_message"].as_str().unwrap().contains("REQ-20261212-999"));

    let tc = server.call_tool("workspace_run_typecheck", &json!({
        "workspace_id": "aotu",
        "repo_id": "backend",
        "req_id": "REQ-20261212-999"
    })).unwrap();
    assert_eq!(tc["ok"], true);
    assert!(tc["results"][0]["output"].as_str().unwrap().contains("typecheck-ok"));

    let signoff_prompt = server.get_prompt("pre_signoff_audit", &json!({
        "workspace_id": "aotu",
        "req_id": "REQ-20261212-999"
    })).unwrap();
    assert!(signoff_prompt["messages"][0]["content"]["text"].as_str().unwrap().contains("提交前就绪度"));

    // Verify CodeGraph indexing, overview, explore, symbol search & impact via MCP!
    let cg_stats = server.call_tool("codegraph_rebuild_index", &json!({
        "workspace_id": "aotu"
    })).unwrap();
    assert!(cg_stats["total_files"].as_u64().unwrap() >= 1);

    let cg_ov = server.call_tool("codegraph_project_overview", &json!({
        "workspace_id": "aotu"
    })).unwrap();
    assert!(cg_ov["markdown_summary"].as_str().unwrap().contains("AOTU"));

    let cg_exp = server.call_tool("codegraph_explore", &json!({
        "workspace_id": "aotu",
        "query": "OrderService"
    })).unwrap();
    assert!(cg_exp["markdown_context"].as_str().unwrap().contains("OrderService"));

    let cg_sym = server.call_tool("codegraph_symbol_search", &json!({
        "workspace_id": "aotu",
        "query": "OrderService"
    })).unwrap();
    assert!(cg_sym["count"].as_u64().unwrap() >= 1);

    let cg_imp = server.call_tool("codegraph_impact", &json!({
        "workspace_id": "aotu",
        "target": "OrderService"
    })).unwrap();
    assert!(!cg_imp["definitions"].as_array().unwrap().is_empty());

    let explore_prompt = server.get_prompt("explore_feature_flow", &json!({
        "workspace_id": "aotu",
        "query": "OrderService"
    })).unwrap();
    assert!(explore_prompt["messages"][0]["content"]["text"].as_str().unwrap().contains("OrderService"));

    let overview_res = server.read_resource("gitspace://project_overview").unwrap();
    assert!(overview_res["contents"][0]["text"].as_str().unwrap().contains("AOTU"));

    // Verify real HEAD was NEVER touched.
    let head_after = run_git(&task_wt, &["rev-parse", "HEAD"]).unwrap();
    assert_eq!(head_before, head_after);
}
