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

    // This isolated fixture explicitly exercises the optional legacy graph.
    fs::write(tmp.path().join("config.json"), r#"{"enabled_plugins":{"gitspace.codegraph":true}}"#).unwrap();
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

#[test]
fn praxis_replacement_init_guard_hooks_portrait_endpoints_tables_and_fail_closed_template_sync() {
    let tmp = TempDir::new().unwrap();
    let ws_root = tmp.path().join("demo");
    let backend = ws_root.join("backend");
    fs::create_dir_all(backend.join("src/main/java/com/demo")).unwrap();
    fs::create_dir_all(backend.join("src/main/resources/db/migration")).unwrap();
    fs::write(backend.join("pom.xml"), "<project/>").unwrap();
    fs::write(
        backend.join("src/main/java/com/demo/OrderController.java"),
        r#"package com.demo;
@RequestMapping("/mes/order")
public class OrderController {
    @PostMapping("/submit")
    public void submitOrder() {}
}
"#,
    )
    .unwrap();
    fs::write(
        backend.join("src/main/resources/db/migration/V1__order.sql"),
        "CREATE TABLE IF NOT EXISTS mes_order_record (id BIGINT PRIMARY KEY, tenant_id BIGINT);\n",
    )
    .unwrap();
    fs::write(backend.join("pnpm-lock.yaml"), "lockfileVersion: 9\n").unwrap();

    run_git(&backend, &["init", "-b", "develop"]).unwrap();
    run_git(&backend, &["config", "user.name", "Test"]).unwrap();
    run_git(&backend, &["config", "user.email", "test@example.com"]).unwrap();
    run_git(&backend, &["add", "."]).unwrap();
    run_git(&backend, &["commit", "-m", "init"]).unwrap();
    run_git(&backend, &["branch", "local"]).unwrap();

    // This isolated fixture explicitly exercises the optional legacy graph.
    fs::write(tmp.path().join("config.json"), r#"{"enabled_plugins":{"gitspace.codegraph":true}}"#).unwrap();
    let server = McpServer::new(McpConfig {
        workspace_root: tmp.path().to_path_buf(),
        db_path: tmp.path().join("gitspace.db"),
    });

    // 1. workspace_init creates native gitspace.toml + knowledge/ + .worktrees/
    let init_res = server
        .call_tool(
            "workspace_init",
            &json!({
                "workspace_dir": ws_root.to_string_lossy(),
                "workspace_id": "demo",
                "workspace_name": "Demo工作空间",
                "domains": ["mes"]
            }),
        )
        .unwrap();
    assert!(ws_root.join("gitspace.toml").is_file());
    assert_eq!(init_res["discovered_repos"], json!(["backend"]));

    // 2. codegraph_endpoints & codegraph_tables
    let eps = server
        .call_tool(
            "codegraph_endpoints",
            &json!({ "workspace_dir": ws_root.to_string_lossy(), "query": "order" }),
        )
        .unwrap();
    assert!(eps["count"].as_u64().unwrap() >= 1);

    let tbls = server
        .call_tool(
            "codegraph_tables",
            &json!({ "workspace_dir": ws_root.to_string_lossy(), "query": "mes_order" }),
        )
        .unwrap();
    assert!(tbls["count"].as_u64().unwrap() >= 1);

    // 3. knowledge_generate_portrait writes knowledge/系统画像/demo/系统总览.md and indexes it
    let portrait = server
        .call_tool(
            "knowledge_generate_portrait",
            &json!({ "workspace_dir": ws_root.to_string_lossy() }),
        )
        .unwrap();
    assert_eq!(
        portrait["doc"]["rel_path"].as_str().unwrap(),
        "knowledge/系统画像/demo/系统总览.md"
    );
    assert!(ws_root.join("knowledge/系统画像/demo/系统总览.md").is_file());
    let ksearch = server
        .call_tool(
            "knowledge_search",
            &json!({ "workspace_dir": ws_root.to_string_lossy(), "query": "mes_order_record" }),
        )
        .unwrap();
    assert!(ksearch["count"].as_u64().unwrap() >= 1);

    // 4. workspace_guard_hooks installs, blocks direct commit on protected develop branch, and removes cleanly
    let installed = server
        .call_tool(
            "workspace_guard_hooks",
            &json!({ "workspace_dir": ws_root.to_string_lossy(), "action": "install" }),
        )
        .unwrap();
    assert_eq!(installed["outcomes"][0]["installed"], true);
    fs::write(backend.join("accidental.txt"), "oops\n").unwrap();
    run_git(&backend, &["add", "accidental.txt"]).unwrap();
    assert!(run_git(&backend, &["commit", "-m", "should fail"]).is_err());

    let removed = server
        .call_tool(
            "workspace_guard_hooks",
            &json!({ "workspace_dir": ws_root.to_string_lossy(), "action": "remove" }),
        )
        .unwrap();
    assert_eq!(removed["outcomes"][0]["installed"], false);
    run_git(&backend, &["reset", "HEAD", "accidental.txt"]).unwrap();
    let _ = fs::remove_file(backend.join("accidental.txt"));

    // 5. Fail-closed template sync blocks workflow_create_worktrees when template worktree is dirty
    let tpl_wt = ws_root.join(".worktrees/.templates/backend");
    fs::create_dir_all(tpl_wt.parent().unwrap()).unwrap();
    run_git(
        &backend,
        &["worktree", "add", tpl_wt.to_str().unwrap(), "local"],
    )
    .unwrap();
    fs::write(tpl_wt.join("pnpm-lock.yaml"), "lockfileVersion: 9\n# dirty\n").unwrap();

    let sync_out = server
        .call_tool(
            "template_sync",
            &json!({ "workspace_dir": ws_root.to_string_lossy(), "repo_id": "backend" }),
        )
        .unwrap();
    assert_eq!(sync_out["outcomes"][0]["status"], "skipped_dirty");
    assert_eq!(sync_out["outcomes"][0]["only_rebuildable_lockfiles"], true);

    let created_req = server
        .call_tool(
            "workflow_create_requirement",
            &json!({
                "workspace_dir": ws_root.to_string_lossy(),
                "req_id": "REQ-20261214-001",
                "short_name": "护栏校验"
            }),
        )
        .unwrap();
    assert_eq!(created_req["requirement"]["req_id"], "REQ-20261214-001");

    let blocked = server
        .call_tool(
            "workflow_create_worktrees",
            &json!({
                "workspace_dir": ws_root.to_string_lossy(),
                "req_id": "REQ-20261214-001",
                "repo_ids": ["backend"],
                "sync_template": true
            }),
        )
        .unwrap();
    assert_eq!(blocked["outcomes"][0]["ok"], false);
    assert!(
        blocked["outcomes"][0]["message"]
            .as_str()
            .unwrap()
            .contains("模板同步阻断")
    );
}

/// The desktop and MCP must see the same staged/reviewed state. Exercise actual
/// linked Git indexes, including a lock outside the checkout and identical paths.
#[test]
fn review_two_worktrees_recovers_from_lock_without_cross_staging() {
    use gitspace_review::{FileReviewStatus, ReviewFileItem, ReviewStore, apply_file_review};
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("review-demo");
    let req = "REQ-20261216-002";
    let task = format!("{req}__双仓审阅");
    let task_dir = root.join(".worktrees").join(&task);
    fs::create_dir_all(&task_dir).unwrap();
    let mut manifest = String::from(
        "schema_version = 3\n[workspace]\nid = \"review-demo\"\nname = \"Review\"\nworktree_root = \".worktrees\"\n[[systems]]\nid = \"app\"\nname = \"App\"\n",
    );
    for (id, kind) in [("backend", "java-maven"), ("mes-pad", "pnpm-uniapp")] {
        let main = root.join(id);
        setup_repo(&main, "main");
        let wt = task_dir.join(format!("{task}__{id}"));
        run_git(&main, &["worktree", "add", "-b", &format!("praxis/{task}"), wt.to_str().unwrap(), "main"]).unwrap();
        fs::write(wt.join("OrderService.java"), format!("// {id}\n")).unwrap();
        manifest.push_str(&format!(
            "[[systems.repositories]]\nid = \"{id}\"\nname = \"{id}\"\nkind = \"{kind}\"\npath = \"{id}\"\ndefault_branch = \"main\"\ntemplate_branches = [\"main\"]\n"
        ));
    }
    fs::write(root.join("gitspace.toml"), manifest).unwrap();
    let db_path = tmp.path().join("gitspace.db");
    let store = ReviewStore::open(&db_path).unwrap();
    let server = McpServer::new(McpConfig { workspace_root: tmp.path().to_owned(), db_path });
    let summary = |scope: &str| server.call_tool("review_task_summary", &json!({
        "workspace_id": "review-demo", "req_id": req, "scope": scope
    })).unwrap();
    let read = || {
        let data = summary("working_tree");
        data["groups"].as_array().unwrap().iter()
            .flat_map(|g| g["files"].as_array().unwrap())
            .map(|file| serde_json::from_value::<ReviewFileItem>(file.clone()).unwrap())
            .collect::<Vec<_>>()
    };
    let initial = read();
    assert_eq!(initial.len(), 2);
    let backend = initial.iter().find(|f| f.repo_id == "backend").unwrap();
    let wt = Path::new(&backend.worktree_path);
    let git_dir = run_git(wt, &["rev-parse", "--absolute-git-dir"]).unwrap();
    let lock = Path::new(git_dir.trim()).join("index.lock");
    fs::write(&lock, b"fixture").unwrap();
    let stage = || apply_file_review(&store, "review-demo", req, backend, FileReviewStatus::Reviewed, true);
    assert!(stage().is_err());
    assert_eq!(fs::read(&lock).unwrap(), b"fixture");
    assert!(read().iter().all(|f| !f.reviewed && !f.staged));
    let owner = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(80));
        fs::remove_file(lock).unwrap();
    });
    assert!(stage().unwrap());
    owner.join().unwrap();
    assert_eq!(summary("staged_only")["total_files"], 1);
    for file in read() {
        let expected = file.repo_id == "backend";
        assert_eq!((file.staged, file.unstaged, file.reviewed), (expected, !expected, expected));
    }
    fs::write(wt.join("OrderService.java"), "// changed after review\n").unwrap();
    let updated = read();
    assert_eq!(updated.len(), 2);
    let changed = updated.iter().find(|f| f.repo_id == "backend").unwrap();
    assert!(changed.staged && changed.unstaged && !changed.reviewed);
}
