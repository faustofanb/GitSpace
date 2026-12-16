//! Multi-repository workspace governance engine for GitSpace.
//!
//! Provides native `praxis.toml` parsing, cross-repo REQ worktree aggregation,
//! three-tier branch taxonomy with multi-customer remote filtering, safe local-template
//! synchronization, release cherry-pick/revert matrix tracking, and worktree hygiene.

pub mod ai_agent;
pub mod apps;
pub mod config;
pub mod error;
pub mod git_cmd;
pub mod git_mgmt;
pub mod hygiene;
pub mod matrix;
pub mod ops;
pub mod praxis;
pub mod req_docs;
pub mod scanner;
pub mod settings;
pub mod sync;
pub mod taxonomy;

pub use ai_agent::{
    DetectedAgent, detect_configured_agents, format_agent_command_line, launch_agent_externally,
    resolve_agent_executable, run_agent_prompt_cli,
};
pub use apps::{
    LocalApp, LocalAppCategory, app_display_name, discover_local_apps, discover_local_apps_in_dirs,
    open_path_with_app, resolve_editor_for_repo_kind, run_command_in_external_terminal,
};
pub use config::{
    GuardHookAction, GuardHookOutcome, InitWorkspaceOutcome, InitWorkspaceRequest,
    RegisterRepoRequest, ResolvedRepoConfig, WorkspaceConfig, discover_workspaces,
    init_workspace_manifest, manage_main_repo_guard_hooks, register_repo_in_manifest,
    resolve_manifest_write_path, unregister_repo_from_manifest,
};
pub use git_mgmt::{
    BranchRichInfo, CommitChangedFile, CommitFilterQuery, FilteredCommitEntry, RemoteInfo,
    TagInfo, clone_repo_into_workspace, create_branch, create_repo_tag, delete_branch_safe,
    delete_repo_tag, get_git_user_name, list_branch_rich_entries, list_commit_changed_files,
    list_repo_remotes, list_repo_tags, lock_worktree, prune_worktrees, push_branch_set_upstream,
    push_repo_tag, query_filtered_commits, query_workspace_filtered_commits, rebase_onto_branch,
    remove_repo_remote, remove_worktree_safe, rename_branch, run_worktree_setup_commands,
    set_repo_remote, unlock_worktree,
};
pub use error::{Result, WorkspaceError};
pub use hygiene::{
    HygieneCleanupResult, HygieneReport, audit_workspace_hygiene,
    audit_workspace_hygiene_from_overview, run_safe_hygiene_cleanup,
};
pub use matrix::{
    BranchDeliveryCell, DeliveryState, ReleaseMatrix, RepoReleaseMatrix, compute_release_matrix,
    compute_release_matrix_with_prefix,
};
pub use praxis::{
    PraxisRequirement, PraxisWorkspaceSnapshot, PraxisWorktreeBinding, praxis_acceptance_label_zh,
    praxis_status_label_zh, read_praxis_snapshot,
};
pub use scanner::{
    PraxisTaskMeta, RepoStatus, TaskGroup, TaskRepoWorktree, WorkspaceOverview, WorktreeEntry,
    WorktreeKind, count_commits_ahead_of_base, extract_task_identity,
    extract_task_identity_with_rule, scan_repo, scan_workspace, scan_workspace_with_rules,
};
pub use sync::{RepoSyncOutcome, SyncStatus, sync_local_templates};
pub use ops::{
    CleanupCandidate, CleanupCriteria, CleanupKind, CommitSummary, ConditionalCleanupResult,
    CreateWorktreeOutcome, CreateWorktreeRequest, CrossRepoCommitHit, FileHistoryEntry,
    LineBlameInfo, ReflogEntry, RepoOpOutcome, StashEntry, batch_fetch_workspace,
    batch_pull_workspace, blame_file_lines, checkout_branch, cherry_pick_commits, commit_staged,
    create_recovery_branch_from_reflog, create_worktree_from_branch, discard_file_changes,
    execute_conditional_cleanup, fetch_repo, format_datetime_zh, format_relative_time_zh,
    list_file_history, list_recent_commit_messages, list_recent_commits, list_reflog,
    list_workspace_stashes, merge_branch, preview_conditional_cleanup, pull_repo, push_repo,
    read_file_at_ref, revert_commits, run_custom_command, save_stash, search_workspace_commits,
    stage_all, stash_action, unstage_all,
};
pub use req_docs::{
    RequirementDocCategory, RequirementDocItem, discover_requirement_docs,
    read_requirement_doc_preview,
};
pub use settings::{
    AiAgentLaunchMode, AiAgentProfile, BackdropFit, BackdropFrost, BackdropSettings,
    BranchVisibilityRule, CommandPreset, CommandPresetScope, CommandRunTarget,
    CommitMessagePreset, CompoundCommandGroup, CompoundCommandStep, DefaultDiffLayout,
    DiffHighlightMode, FileListGrouping, GitSpaceSettings, LayoutPreferences,
    OpenTargetWindowMode, PullMode, RequirementDocConfig, ResolvedCommandPreset, SidebarDensity,
    SidebarReqTitleMode, TaskAggregationMode, TaskAggregationRule, WorkflowConfigRule,
    RecentCommand, WorkspaceDefaultView, command_directory,
};
pub use taxonomy::{
    BranchRole, BranchTaxonomy, ClassifiedBranch, DEFAULT_TASK_BRANCH_PREFIXES,
    classify_repo_branches, classify_repo_branches_with_prefixes,
    classify_repo_branches_with_whitelist, derive_remote_filter_tokens,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn init_repo(dir: &std::path::Path, branch: &str) {
        fs::create_dir_all(dir).unwrap();
        git_cmd::run_git(dir, &["init", "-b", branch]).unwrap();
        git_cmd::run_git(dir, &["config", "user.email", "test@example.com"]).unwrap();
        git_cmd::run_git(dir, &["config", "user.name", "Tester"]).unwrap();
        fs::write(dir.join("README.md"), "base
").unwrap();
        git_cmd::run_git(dir, &["add", "."]).unwrap();
        git_cmd::run_git(dir, &["commit", "-m", "init"]).unwrap();
    }

    #[test]
    fn parses_praxis_toml_and_aggregates_multi_repo_req_worktrees() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let backend = root.join("ifc-mom-column-max");
        let web = root.join("ifc-web-mom-max");
        init_repo(&backend, "auto/test");
        init_repo(&web, "奥图弹簧/develop");

        // Create local template worktrees.
        let tpl_backend = root.join(".worktrees/.templates/backend");
        let tpl_web = root.join(".worktrees/.templates/web");
        fs::create_dir_all(root.join(".worktrees/.templates")).unwrap();
        git_cmd::run_git(&backend, &["worktree", "add", "-b", "auto/local", tpl_backend.to_str().unwrap()]).unwrap();
        git_cmd::run_git(&web, &["worktree", "add", "-b", "local", tpl_web.to_str().unwrap()]).unwrap();

        // Create cross-repo REQ task worktrees.
        let task_dir = root.join(".worktrees/REQ-20261212-001__测试需求");
        fs::create_dir_all(&task_dir).unwrap();
        let wt_b = task_dir.join("REQ-20261212-001__测试需求__backend");
        let wt_w = task_dir.join("REQ-20261212-001__测试需求__web");
        git_cmd::run_git(&backend, &["worktree", "add", "-b", "praxis/REQ-20261212-001__测试需求", wt_b.to_str().unwrap(), "auto/local"]).unwrap();
        git_cmd::run_git(&web, &["worktree", "add", "-b", "praxis/REQ-20261212-001__测试需求", wt_w.to_str().unwrap(), "local"]).unwrap();

        // Dirty one file in backend worktree and add an empty historical shell dir.
        fs::write(wt_b.join("Service.java"), "class Service {}
").unwrap();
        fs::create_dir_all(root.join(".worktrees/REQ-20261101-001__历史空壳")).unwrap();

        // Add a release branch and merged praxis branch.
        git_cmd::run_git(&backend, &["branch", "auto/th/prod", "auto/test"]).unwrap();
        git_cmd::run_git(&backend, &["branch", "praxis/REQ-20261101-001__已合入", "auto/test"]).unwrap();

        fs::write(
            root.join("praxis.toml"),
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
[[systems.repositories]]
id = "web"
name = "前端"
kind = "pnpm-web"
path = "ifc-web-mom-max"
default_branch = "local"
template_branches = ["奥图弹簧/develop"]
"#,
        ).unwrap();

        let ws = WorkspaceConfig::load_from_dir(root).unwrap();
        let overview = scan_workspace(&ws).unwrap();
        assert_eq!(overview.repositories.len(), 2);
        assert_eq!(overview.active_tasks.len(), 1);
        assert_eq!(overview.active_tasks[0].repos.len(), 2);
        assert_eq!(overview.active_tasks[0].total_dirty_files, 1);

        let backend_tax = overview.repositories[0].taxonomy.as_ref().unwrap();
        assert_eq!(backend_tax.release.len(), 1);
        assert_eq!(backend_tax.upstream_template.len(), 1);
        assert_eq!(backend_tax.local_template.len(), 1);
        assert_eq!(backend_tax.active_tasks.len(), 1);
        assert_eq!(backend_tax.archivable_tasks.len(), 1);

        // Audit & safe cleanup.
        let hygiene = audit_workspace_hygiene(&ws).unwrap();
        assert_eq!(hygiene.empty_worktree_dirs.len(), 1);
        assert_eq!(hygiene.merged_task_branches.len(), 1);
        let cleaned = run_safe_hygiene_cleanup(&ws, true, true).unwrap();
        assert_eq!(cleaned.removed_empty_dirs, 1);
        assert_eq!(cleaned.deleted_merged_branches, 1);

        // Sync upstream -> local template (offline mode).
        fs::write(backend.join("upstream.txt"), "from upstream
").unwrap();
        git_cmd::run_git(&backend, &["add", "."]).unwrap();
        git_cmd::run_git(&backend, &["commit", "-m", "upstream change"]).unwrap();
        let synced = sync_local_templates(&ws, Some("backend"), false).unwrap();
        assert_eq!(synced[0].status, SyncStatus::Updated);
        assert!(tpl_backend.join("upstream.txt").is_file());
    }

    #[test]
    fn detects_cherry_pick_and_revert_in_release_matrix() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let backend = root.join("backend");
        init_repo(&backend, "haomei/develop");
        git_cmd::run_git(&backend, &["branch", "local"]).unwrap();
        git_cmd::run_git(&backend, &["branch", "release/prod"]).unwrap();

        git_cmd::run_git(&backend, &["checkout", "-b", "praxis/REQ-001__测试", "local"]).unwrap();
        fs::write(backend.join("feat.txt"), "hello
").unwrap();
        git_cmd::run_git(&backend, &["add", "."]).unwrap();
        git_cmd::run_git(&backend, &["commit", "-m", "feat(mes): 新增功能"]).unwrap();
        let feat_oid = git_cmd::run_git(&backend, &["rev-parse", "HEAD"]).unwrap();
        let feat_oid = feat_oid.trim();

        // Advance release/prod with a separate commit so cherry-pick creates a distinct OID.
        git_cmd::run_git(&backend, &["checkout", "release/prod"]).unwrap();
        fs::write(backend.join("prod.txt"), "prod
").unwrap();
        git_cmd::run_git(&backend, &["add", "."]).unwrap();
        git_cmd::run_git(&backend, &["commit", "-m", "chore: prod config"]).unwrap();
        git_cmd::run_git(&backend, &["cherry-pick", feat_oid]).unwrap();

        // Cherry-pick then revert on haomei/develop.
        git_cmd::run_git(&backend, &["checkout", "haomei/develop"]).unwrap();
        git_cmd::run_git(&backend, &["cherry-pick", feat_oid]).unwrap();
        git_cmd::run_git(&backend, &["revert", "--no-edit", "HEAD"]).unwrap();

        fs::write(
            root.join("praxis.toml"),
            r#"schema_version = 3
[workspace]
id = "hm"
name = "HM"
[[systems]]
id = "hm"
name = "HM"
[[systems.repositories]]
id = "backend"
name = "后端"
path = "backend"
default_branch = "local"
template_branches = ["haomei/develop"]
release_branches = ["release/prod"]
"#,
        ).unwrap();

        let ws = WorkspaceConfig::load_from_dir(root).unwrap();
        let mat = compute_release_matrix(&ws, "REQ-001").unwrap();
        let cells = &mat.repos[0].cells;
        let prod = cells.iter().find(|c| c.target_branch == "release/prod").unwrap();
        let dev = cells.iter().find(|c| c.target_branch == "haomei/develop").unwrap();
        assert_eq!(prod.state, DeliveryState::CherryPicked);
        assert_eq!(dev.state, DeliveryState::Reverted);
    }

    #[test]
    fn supports_utf8_chinese_filenames_worktree_creation_checkout_cherry_pick_and_conditional_cleanup() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let backend = root.join("backend");
        init_repo(&backend, "haomei/develop");
        git_cmd::run_git(&backend, &["branch", "local"]).unwrap();

        // Chinese filename must NOT be octal-escaped thanks to -c core.quotePath=false!
        fs::write(backend.join("V1__挤压工艺参数自动带出.sql"), "SELECT 1;
").unwrap();
        let status = git_cmd::run_git(&backend, &["status", "--porcelain"]).unwrap();
        assert!(status.contains("V1__挤压工艺参数自动带出.sql"), "got: {status}");
        assert!(!status.contains(r"\346"), "octal escape leaked: {status}");
        git_cmd::run_git(&backend, &["add", "."]).unwrap();
        git_cmd::run_git(&backend, &["commit", "-m", "add sql"]).unwrap();

        fs::write(
            root.join("praxis.toml"),
            r#"schema_version = 3
[workspace]
id = "hm"
name = "HM"
[[systems]]
id = "hm"
name = "HM"
[[systems.repositories]]
id = "backend"
name = "后端"
path = "backend"
default_branch = "local"
template_branches = ["haomei/develop"]
local_files = [".env.local"]
"#,
        ).unwrap();
        fs::write(backend.join(".env.local"), "PORT=8080
").unwrap();

        assert!(WorkspaceConfig::is_aggregate_workspace_dir(root));
        let ws = WorkspaceConfig::load_from_dir(root).unwrap();

        // Create worktree from local branch with local_files copy.
        let wt_dir = root.join(".worktrees/REQ-99__demo/REQ-99__demo__backend");
        let created = create_worktree_from_branch(
            &ws,
            &CreateWorktreeRequest {
                repo_id: "backend".to_string(),
                base_branch: "haomei/develop".to_string(),
                new_branch: "praxis/REQ-99__demo".to_string(),
                target_dir: wt_dir.clone(),
                copy_local_files: true,
            },
        ).unwrap();
        assert_eq!(created.copied_local_files, vec![".env.local".to_string()]);
        assert!(wt_dir.join(".env.local").is_file());

        // Checkout + cherry-pick test.
        fs::write(wt_dir.join("new_feat.txt"), "ok
").unwrap();
        git_cmd::run_git(&wt_dir, &["add", "new_feat.txt"]).unwrap();
        git_cmd::run_git(&wt_dir, &["commit", "-m", "feat: demo"]).unwrap();
        let commits = list_recent_commits(&wt_dir, Some("praxis/REQ-99__demo"), 5).unwrap();
        assert_eq!(commits[0].subject, "feat: demo");

        checkout_branch(&backend, "local").unwrap();
        let cp = cherry_pick_commits("backend", &backend, &[commits[0].oid.clone()]);
        assert!(cp.ok, "cherry-pick failed: {}", cp.message);
        let _ = fs::remove_file(wt_dir.join(".env.local"));

        // Conditional cleanup preview: only_merged=false, older_than_days=None catches praxis/REQ-99__demo cleanly,
        // and NEVER includes protected branches (local, haomei/develop).
        let cands = preview_conditional_cleanup(
            &ws,
            &CleanupCriteria {
                branch_prefix: "praxis/".to_string(),
                only_merged: false,
                only_clean_worktrees: true,
                older_than_days: None,
                include_empty_shells: true,
                include_detached_orphans: true,
            },
            &[],
        ).unwrap();
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].kind, CleanupKind::WorktreeAndBranch);
        let done = execute_conditional_cleanup(&cands, true);
        assert_eq!(done.removed_worktrees, 1);
        assert_eq!(done.deleted_branches, 1);
        assert!(done.errors.is_empty());
    }

    #[test]
    fn supports_commit_revert_stash_reflog_file_history_and_cross_repo_search() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let backend = root.join("backend");
        init_repo(&backend, "main");
        fs::write(
            root.join("praxis.toml"),
            r#"schema_version = 3
[workspace]
id = "demo"
name = "Demo"
[[systems]]
id = "demo"
name = "Demo"
[[systems.repositories]]
id = "backend"
name = "后端"
path = "backend"
default_branch = "main"
template_branches = ["main"]
"#,
        ).unwrap();
        let ws = WorkspaceConfig::load_from_dir(root).unwrap();

        // Stage + Commit + Recent Messages + File History + Cross-repo Search.
        fs::write(backend.join("Order.java"), "class Order { int v = 1; }
").unwrap();
        stage_all(&backend).unwrap();
        let c = commit_staged("backend", &backend, "feat(mes): 新增订单校验", false);
        assert!(c.ok, "{}", c.message);
        let msgs = list_recent_commit_messages(&backend, 5);
        assert_eq!(msgs[0], "feat(mes): 新增订单校验");

        let hist = list_file_history(&backend, "Order.java", 10).unwrap();
        assert_eq!(hist.len(), 1);
        let hits = search_workspace_commits(&ws, "订单校验", 10);
        assert_eq!(hits.len(), 1);

        // Stash push + list + pop.
        fs::write(backend.join("Order.java"), "class Order { int v = 2; }
").unwrap();
        let st = save_stash("backend", &backend, "wip order");
        assert!(st.ok, "{}", st.message);
        let stashes = list_workspace_stashes(&ws);
        assert_eq!(stashes.len(), 1);
        let pop = stash_action("backend", &backend, "pop", &stashes[0].reference);
        assert!(pop.ok, "{}", pop.message);
        discard_file_changes(&backend, "Order.java", false).unwrap();

        // Revert + Reflog recovery branch.
        let rev = revert_commits("backend", &backend, &[hist[0].oid.clone()]);
        assert!(rev.ok, "{}", rev.message);
        let reflogs = list_reflog(&backend, 10).unwrap();
        assert!(!reflogs.is_empty());
        create_recovery_branch_from_reflog(&backend, "recover/order", &hist[0].oid).unwrap();
    }

    #[test]
    fn reads_praxis_sqlite_and_respects_all_aggregation_rules() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("测试工作区");
        let backend = root.join("backend");
        init_repo(&backend, "auto/test");
        git_cmd::run_git(&backend, &["branch", "auto/local"]).unwrap();
        let base_oid = git_cmd::run_git(&backend, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Bound Praxis worktree.
        let task_dir = root.join(".worktrees/REQ-20261213-001__盘点审核优化");
        fs::create_dir_all(&task_dir).unwrap();
        let wt_bound = task_dir.join("REQ-20261213-001__盘点审核优化__backend");
        git_cmd::run_git(
            &backend,
            &[
                "worktree",
                "add",
                "-b",
                "praxis/REQ-20261213-001__盘点审核优化",
                wt_bound.to_str().unwrap(),
                "auto/local",
            ],
        )
        .unwrap();
        fs::write(wt_bound.join("Audit.java"), "class Audit {}\n").unwrap();

        // Unbound worktree.
        let wt_unbound = root.join(".worktrees/custom-scratch/backend");
        fs::create_dir_all(wt_unbound.parent().unwrap()).unwrap();
        git_cmd::run_git(
            &backend,
            &[
                "worktree",
                "add",
                "-b",
                "feat/scratch-branch",
                wt_unbound.to_str().unwrap(),
                "auto/local",
            ],
        )
        .unwrap();

        // Create `.praxis/workspace.db` matching real Praxis schema.
        let praxis_dir = root.join(".praxis");
        fs::create_dir_all(&praxis_dir).unwrap();
        let db_path = praxis_dir.join("workspace.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE requirements (
                requirement_id TEXT PRIMARY KEY,
                short_name TEXT,
                status TEXT,
                original_request TEXT,
                systems_json TEXT,
                domains_json TEXT,
                created_at TEXT,
                updated_at TEXT
            );
            CREATE TABLE runtime_state (
                scope TEXT NOT NULL,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                updated_at TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (scope, key)
            );
            "#,
        )
        .unwrap();
        conn.execute(
            "INSERT INTO requirements VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                "REQ-20261213-001",
                "盘点审核优化",
                "verifying",
                "优化工序在制盘点审核接口并避免级联行锁超时",
                r#"["aotu"]"#,
                r#"["mes","wms"]"#,
                "2026-12-13T01:00:00Z",
                "2026-12-13T02:00:00Z"
            ],
        )
        .unwrap();
        let wt_json = serde_json::json!({
            "binding_id": "WT-REQ-20261213-001--backend",
            "requirement_id": "REQ-20261213-001",
            "repository_id": "backend",
            "repository_path": wt_bound.to_string_lossy(),
            "path": task_dir.to_string_lossy(),
            "branch": "praxis/REQ-20261213-001__盘点审核优化",
            "base_branch": "auto/local",
            "base_revision": base_oid,
            "local_files": [".env.dev"],
            "forbidden_paths": ["deploy/prod.yml"],
        });
        conn.execute(
            "INSERT INTO runtime_state (scope, key, value) VALUES ('worktree', 'WT-REQ-20261213-001--backend', ?1)",
            [wt_json.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO runtime_state (scope, key, value) VALUES ('requirement_delivery', 'REQ-20261213-001', ?1)",
            [r#"{"requirement_id":"REQ-20261213-001","manual_acceptance_status":"awaiting_manual_acceptance","implementation":{"backend":{"status":"implemented","artifact_ids":["ART-1","ART-2"]}}}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO runtime_state (scope, key, value) VALUES ('requirement_stage', 'REQ-20261213-001:plan', ?1)",
            [r#"{"steps":["拆分盘点审核事务边界","补充锁超时回归测试"]}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO runtime_state (scope, key, value) VALUES ('requirement_constraint', 'C-1', ?1)",
            [r#"{"requirement_id":"REQ-20261213-001","status":"active","statement":"严禁修改生产环境部署配置"}"#],
        )
        .unwrap();
        drop(conn);

        fs::write(
            root.join("praxis.toml"),
            r#"schema_version = 3
[workspace]
id = "aotu"
name = "AOTU"
[[systems]]
id = "aotu"
name = "AOTU"
[[systems.repositories]]
id = "backend"
name = "后端"
kind = "java-maven"
path = "backend"
default_branch = "auto/local"
template_branches = ["auto/test"]
"#,
        )
        .unwrap();

        let ws = WorkspaceConfig::load_from_dir(&root).unwrap();

        // 1. PraxisFirst (default): includes bound Praxis task (enriched) + unbound worktree.
        let ov_first = scan_workspace_with_rules(&ws, &TaskAggregationRule::default()).unwrap();
        assert!(ov_first.praxis_db_detected);
        assert_eq!(ov_first.praxis_requirement_count, 1);
        assert_eq!(ov_first.active_tasks.len(), 2);
        let req_task = ov_first
            .active_tasks
            .iter()
            .find(|t| t.req_id == "REQ-20261213-001")
            .unwrap();
        let meta = req_task.praxis.as_ref().unwrap();
        assert_eq!(meta.status_label_zh, "验收中");
        assert_eq!(meta.acceptance_label_zh.as_deref(), Some("待人工验收"));
        assert_eq!(meta.plan_steps.len(), 2);
        assert_eq!(meta.active_constraints, vec!["严禁修改生产环境部署配置"]);
        assert_eq!(meta.artifact_count, 2);
        assert_eq!(req_task.repos[0].base_revision.as_deref(), Some(base_oid.as_str()));
        assert_eq!(req_task.repos[0].forbidden_paths, vec!["deploy/prod.yml"]);
        assert!(req_task.repos[0].bound_via_praxis);

        // 2. PraxisOnly: excludes unbound scratch worktree.
        let rule_only = TaskAggregationRule {
            mode: TaskAggregationMode::PraxisOnly,
            ..Default::default()
        };
        let ov_only = scan_workspace_with_rules(&ws, &rule_only).unwrap();
        assert_eq!(ov_only.active_tasks.len(), 1);
        assert_eq!(ov_only.active_tasks[0].req_id, "REQ-20261213-001");

        // 3. Status filter excludes non-matching Praxis status.
        let rule_filtered = TaskAggregationRule {
            mode: TaskAggregationMode::PraxisOnly,
            praxis_include_statuses: vec!["in_progress".to_string()],
            ..Default::default()
        };
        let ov_filtered = scan_workspace_with_rules(&ws, &rule_filtered).unwrap();
        assert!(ov_filtered.active_tasks.is_empty());

        // 4. BranchPattern with prefix `feat/` picks up scratch branch.
        let rule_branch = TaskAggregationRule {
            mode: TaskAggregationMode::BranchPattern,
            branch_prefix: "feat/".to_string(),
            req_id_prefix: String::new(),
            ..Default::default()
        };
        let ov_branch = scan_workspace_with_rules(&ws, &rule_branch).unwrap();
        assert_eq!(ov_branch.active_tasks.len(), 1);
        assert_eq!(ov_branch.active_tasks[0].task_key, "scratch-branch");
    }

    #[test]
    fn discovers_and_prioritizes_local_apps_and_per_kind_editors() {
        let tmp = TempDir::new().unwrap();
        let apps_dir = tmp.path().join("Applications");
        fs::create_dir_all(apps_dir.join("winc.app")).unwrap();
        fs::create_dir_all(apps_dir.join("IntelliJ IDEA.app")).unwrap();
        fs::create_dir_all(apps_dir.join("HBuilderX.app")).unwrap();
        fs::create_dir_all(apps_dir.join("Fork.app")).unwrap();
        fs::create_dir_all(apps_dir.join("cmux.app")).unwrap();
        fs::create_dir_all(apps_dir.join("RandomTool.app")).unwrap();

        let apps = discover_local_apps_in_dirs(&[apps_dir]);
        assert_eq!(apps.len(), 6);
        assert_eq!(apps[0].name, "winc");
        assert_eq!(apps[0].category, LocalAppCategory::Editor);
        assert_eq!(apps[1].name, "IntelliJ IDEA");
        assert_eq!(apps[1].category, LocalAppCategory::Editor);
        assert_eq!(apps[2].name, "HBuilderX");
        assert_eq!(apps[2].category, LocalAppCategory::Editor);
        assert_eq!(apps[3].name, "Fork");
        assert_eq!(apps[3].category, LocalAppCategory::GitTool);
        assert_eq!(apps[4].name, "cmux");
        assert_eq!(apps[4].category, LocalAppCategory::Terminal);
        assert_eq!(app_display_name("/Applications/winc.app"), "winc");
        assert_eq!(app_display_name("/Volumes/Soft/IntelliJ IDEA.app/"), "IntelliJ IDEA");
        assert_eq!(app_display_name("/opt/homebrew/bin/nvim"), "nvim");

        let mut settings = GitSpaceSettings::default();
        settings.external_editor_app = "Cursor".to_string();
        settings
            .repo_kind_editors
            .insert("pnpm-uniapp".to_string(), "HBuilderX".to_string());
        assert_eq!(resolve_editor_for_repo_kind(&settings, "pnpm-uniapp"), "HBuilderX");
        assert_eq!(resolve_editor_for_repo_kind(&settings, "java-maven"), "Cursor");
    }

    #[test]
    fn blames_committed_and_uncommitted_lines_cleanly() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_repo(&repo, "main");
        fs::write(repo.join("App.java"), "class App {\n    int a = 1;\n}\n").unwrap();
        git_cmd::run_git(&repo, &["add", "App.java"]).unwrap();
        git_cmd::run_git(&repo, &["commit", "-m", "feat(mes): 初始化 App 类"]).unwrap();

        // Modify line 2 in working tree without committing.
        fs::write(repo.join("App.java"), "class App {\n    int a = 2;\n}\n").unwrap();

        let lines = blame_file_lines(&repo, "App.java", None).unwrap();
        assert_eq!(lines.len(), 3);
        assert!(!lines[0].uncommitted);
        assert_eq!(lines[0].author, "Tester");
        assert_eq!(lines[0].summary, "feat(mes): 初始化 App 类");
        assert!(lines[1].uncommitted);
        assert_eq!(lines[1].short_oid, "未提交");
        assert!(!lines[2].uncommitted);

        // Blame at HEAD sees all 3 lines committed.
        let head_lines = blame_file_lines(&repo, "App.java", Some("HEAD")).unwrap();
        assert_eq!(head_lines.len(), 3);
        assert!(head_lines.iter().all(|l| !l.uncommitted));
    }

    #[test]
    fn supports_fork_idea_repo_remote_tag_worktree_branch_rules_and_filtered_log() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("ws");
        let repo = root.join("backend");
        init_repo(&repo, "develop");

        // Register & unregister sub-repository in praxis.toml safely.
        register_repo_in_manifest(
            &root,
            &RegisterRepoRequest {
                id: "backend".to_string(),
                name: "后端服务".to_string(),
                kind: "java-maven".to_string(),
                rel_path: "backend".to_string(),
                default_branch: Some("local".to_string()),
                template_branches: vec!["develop".to_string()],
                release_branches: vec!["prod".to_string()],
            },
        )
        .unwrap();
        let ws = WorkspaceConfig::load_from_dir(&root).unwrap();
        assert_eq!(ws.repositories.len(), 1);
        let rcfg = &ws.repositories[0];

        // Remotes CRUD.
        set_repo_remote(&repo, "origin", "https://example.com/backend.git").unwrap();
        let remotes = list_repo_remotes(&repo).unwrap();
        assert_eq!(remotes.len(), 1);
        assert_eq!(remotes[0].fetch_url, "https://example.com/backend.git");
        set_repo_remote(&repo, "origin", "https://example.com/backend-v2.git").unwrap();
        assert_eq!(list_repo_remotes(&repo).unwrap()[0].fetch_url, "https://example.com/backend-v2.git");
        remove_repo_remote(&repo, "origin").unwrap();
        assert!(list_repo_remotes(&repo).unwrap().is_empty());

        // Tags CRUD.
        create_repo_tag(&repo, "v1.0.0", None, Some("首个发布版本")).unwrap();
        let tags = list_repo_tags(&repo, 20).unwrap();
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].name, "v1.0.0");
        assert!(tags[0].is_annotated);
        delete_repo_tag(&repo, "v1.0.0").unwrap();
        assert!(list_repo_tags(&repo, 20).unwrap().is_empty());

        // Branch create, rename, protected delete guard, rich branch listing & visibility rules.
        create_branch(&repo, "feat/wip-lock", Some("develop"), true).unwrap();
        fs::create_dir_all(repo.join("mes")).unwrap();
        fs::write(repo.join("mes/Lock.java"), "class Lock {}\n").unwrap();
        git_cmd::run_git(&repo, &["add", "."]).unwrap();
        git_cmd::run_git(&repo, &["commit", "-m", "feat(mes): 优化级联锁"]).unwrap();

        rename_branch(&repo, "feat/wip-lock", "praxis/REQ-88__级联锁").unwrap();
        assert!(delete_branch_safe(rcfg, "develop", true, &[]).is_err());
        let rich = list_branch_rich_entries(rcfg).unwrap();
        assert!(rich.iter().any(|b| b.name == "praxis/REQ-88__级联锁" && b.is_head));

        let mut rules = BranchVisibilityRule::default();
        let rkey = BranchVisibilityRule::repo_key("ws", "backend");
        assert!(rules.toggle_pin(&rkey, "develop"));
        assert!(rules.is_pinned(&rkey, "develop"));
        assert!(rules.add_hidden_prefix("praxis/"));
        assert!(rules.matches_hidden_rule(&rkey, "praxis/REQ-88__级联锁", false));
        assert!(!rules.matches_hidden_rule(&rkey, "develop", false));

        // Worktree lock / unlock / safe remove / prune.
        let wt_dir = root.join(".worktrees/wt-check");
        git_cmd::run_git(&repo, &["worktree", "add", "-b", "temp/wt", wt_dir.to_str().unwrap(), "develop"]).unwrap();
        lock_worktree(&repo, &wt_dir, Some("审阅保护中")).unwrap();
        unlock_worktree(&repo, &wt_dir).unwrap();
        remove_worktree_safe(&repo, &wt_dir, false, Some("temp/wt")).unwrap();
        prune_worktrees(&repo).unwrap();

        // Multi-condition commit history filter + changed files inspection.
        let filtered = query_filtered_commits(
            &repo,
            &CommitFilterQuery {
                branch_or_scope: Some("--all".to_string()),
                author: get_git_user_name(&repo),
                since_days: Some(7),
                pathspec: Some("mes/".to_string()),
                message_grep: Some("级联锁".to_string()),
                exclude_merges: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(filtered.len(), 1);
        let files = list_commit_changed_files(&repo, &filtered[0].oid).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "mes/Lock.java");

        // Unregister removes from praxis.toml cleanly without deleting directory.
        assert!(unregister_repo_from_manifest(&root, "backend").unwrap());
        assert!(WorkspaceConfig::load_from_dir(&root).unwrap().repositories.is_empty());
        assert!(repo.is_dir());
    }

    /// A command's folder is part of its identity, including in history and groups.
    #[test]
    fn command_folders_follow_context_unless_explicit() {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().join("工作树");
        let other = tmp.path().join("outside repo");
        let old: CommandPreset = serde_json::from_str(r#"{"label":"启动","command":"dev"}"#).unwrap();
        assert_eq!(command_directory(&base, &old.working_dir), base);
        assert_eq!(command_directory(&base, "app"), base.join("app"));
        assert_eq!(command_directory(&base, other.to_str().unwrap()), other);
        let mut cfg = GitSpaceSettings::default();
        let scope = CommandPresetScope::Stack("default".into());
        for dir in ["app", "", "app"] {
            cfg.upsert_command_preset(&scope, None, CommandPreset {
                working_dir: dir.into(), ..old.clone()
            });
            cfg.record_recent_command_in("dev", dir);
        }
        let path = tmp.path().join("test.json");
        cfg.save_to(&path).unwrap();
        let cfg = GitSpaceSettings::load_from(&path);
        assert_eq!(cfg.recent_commands.len(), 2);
        assert_eq!(cfg.recent_commands[0].parts(), ("dev", "app"));
        assert_eq!(cfg.resolve_commands_for_repo(None, None, "default", &["dev".into()], &[]).len(), 2);
        let group = cfg.synthesize_compound_group_for_repos("ws", &[("ui".into(), "default".into())], None, CommandRunTarget::Embedded);
        assert_eq!(group.steps[0].working_dir, "app");
        let step: CompoundCommandStep = serde_json::from_str(r#"{"repo_id":"ui","command":"dev"}"#).unwrap();
        assert!(step.working_dir.is_empty());
    }

    /// Moving a command keeps its pin; duplicate and stale edits must not destroy another row.
    #[test]
    fn command_edits_keep_the_pin_and_reject_stale_or_duplicate_changes() {
        let mut cfg = GitSpaceSettings::default();
        let repo = CommandPresetScope::Repo("demo/web".into());
        let stack = CommandPresetScope::Stack("custom".into());
        let mut cmd = CommandPreset {
            label: "启动".into(),
            command: "dev".into(),
            working_dir: "app".into(),
            target: CommandRunTarget::External,
            pinned: true,
        };
        cfg.save_command_edit(&repo, None, cmd.clone()).unwrap();
        let original = (repo.clone(), 0, cmd.clone());
        assert!(cfg.save_command_edit(&CommandPresetScope::Manifest, Some(&original), cmd.clone()).is_err());
        assert!(cfg.save_command_edit(&repo, None, CommandPreset { command: " ".into(), ..cmd.clone() }).is_err());
        cmd.pinned = false;
        cmd.working_dir = "/other".into();
        cfg.save_command_edit(&stack, Some(&original), cmd.clone()).unwrap();
        assert!(cfg.repo_id_command_presets["demo/web"].is_empty());
        assert!(cfg.save_command_edit(&stack, None, cmd.clone()).is_err());
        assert!(cfg.save_command_edit(&repo, Some(&original), cmd.clone()).is_err());
        cmd.pinned = true;
        assert_eq!(cfg.repo_command_presets["custom"], [cmd]);
        let group = cfg.synthesize_compound_group_for_repos(
            "demo", &[("web".into(), "custom".into())],
            Some(("web", "serve", "dist")), CommandRunTarget::Embedded,
        );
        assert_eq!(group.steps[0].working_dir, "dist");
        assert_eq!(group.steps[0].command, "serve");
    }

    #[test]
    fn persists_per_repo_and_stack_command_presets_with_pins_and_history() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.json");
        let mut settings = GitSpaceSettings::default();

        let repo_scope = CommandPresetScope::Repo(GitSpaceSettings::repo_preset_key("aotu", "backend"));
        settings.upsert_command_preset(
            &repo_scope,
            None,
            CommandPreset {
                label: "启动后台服务".to_string(),
                working_dir: String::new(),
                command: "mvn -pl lamp-support/lamp-boot-server spring-boot:run".to_string(),
                target: CommandRunTarget::External,
                pinned: true,
            },
        );
        settings.record_recent_command("pnpm dev");
        settings.record_recent_command("mvn -B -T 4 clean install -DskipTests");
        settings.record_recent_command("pnpm dev");
        settings.save_to(&cfg_path).unwrap();

        let loaded = GitSpaceSettings::load_from(&cfg_path);
        assert_eq!(loaded.recent_commands[0].parts(), ("pnpm dev", ""));
        assert_eq!(loaded.recent_commands.len(), 2);

        let resolved = loaded.resolve_commands_for_repo(
            Some("aotu"),
            Some("backend"),
            "java-maven",
            &["mvn -q -DskipTests compile".to_string()],
            &[],
        );
        assert_eq!(resolved[0].preset.label, "启动后台服务");
        assert_eq!(resolved[0].preset.target, CommandRunTarget::External);
        assert_eq!(resolved[0].scope, repo_scope);
        assert_eq!(
            GitSpaceSettings::suggest_label_for_command("mvn -B -T 4 clean install -DskipTests"),
            "Maven 编译安装"
        );
    }

    #[test]
    fn persists_layout_widths_collapse_and_sidebar_customization() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.json");
        let mut settings = GitSpaceSettings::default();
        settings.layout.review_tree_width = LayoutPreferences::clamp_width(420.4, 200.0, 560.0);
        settings.layout.workflow_list_width = LayoutPreferences::clamp_width(120.0, 200.0, 560.0);
        settings.layout.knowledge_tree_collapsed = true;
        settings.layout.sidebar_density = SidebarDensity::Compact;
        settings.layout.sidebar_req_title_mode = SidebarReqTitleMode::IdFirst;
        assert!(settings.layout.toggle_req_pin("aotu", "REQ-20261212-002"));
        assert!(settings.layout.is_req_pinned("aotu", "REQ-20261212-002"));
        settings.save_to(&cfg_path).unwrap();

        let mut loaded = GitSpaceSettings::load_from(&cfg_path);
        assert_eq!(loaded.layout.review_tree_width, 420.0);
        assert_eq!(loaded.layout.workflow_list_width, 200.0);
        assert!(loaded.layout.knowledge_tree_collapsed);
        assert_eq!(loaded.layout.sidebar_density, SidebarDensity::Compact);
        assert_eq!(loaded.layout.sidebar_req_title_mode, SidebarReqTitleMode::IdFirst);
        assert!(loaded.layout.is_req_pinned("aotu", "REQ-20261212-002"));
        assert!(!loaded.layout.toggle_req_pin("aotu", "REQ-20261212-002"));

        loaded.layout.reset_all_pane_widths();
        assert_eq!(loaded.layout.review_tree_width, 300.0);
        assert!(!loaded.layout.knowledge_tree_collapsed);

        // Multi-repo Compound Command Group synthesis & persistence.
        let synth = loaded.synthesize_compound_group_for_repos(
            "aotu",
            &[
                ("backend".to_string(), "java-maven".to_string()),
                ("web".to_string(), "pnpm-web".to_string()),
            ],
            None,
            CommandRunTarget::Embedded,
        );
        assert_eq!(synth.steps.len(), 2);
        assert!(synth.label.contains("backend"));
        assert!(synth.label.contains("web"));
        loaded.upsert_compound_command("aotu", synth.clone());
        loaded.save_to(&cfg_path).unwrap();
        let reloaded = GitSpaceSettings::load_from(&cfg_path);
        assert_eq!(reloaded.compound_commands_for_workspace("aotu").len(), 1);
        assert_eq!(reloaded.compound_commands_for_workspace("aotu")[0].steps.len(), 2);
    }

    #[test]
    fn persists_backdrop_settings_and_clamps_ranges() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.json");
        let mut settings = GitSpaceSettings::default();
        assert!(!settings.backdrop.enabled);
        assert_eq!(settings.backdrop.opacity_percent(), 26);

        settings.backdrop.enabled = true;
        settings.backdrop.image_path = "~/Pictures/wallpaper.png".to_string();
        settings.backdrop.opacity = 1.5;
        settings.backdrop.blur_px = 42.0;
        settings.backdrop.fit = BackdropFit::Contain;
        settings.backdrop.frost = BackdropFrost::Clear;
        settings.save_to(&cfg_path).unwrap();

        let loaded = GitSpaceSettings::load_from(&cfg_path);
        assert!(loaded.backdrop.enabled);
        assert_eq!(loaded.backdrop.opacity_percent(), 85);
        assert_eq!(loaded.backdrop.clamped_blur_px(), 24.0);
        assert_eq!(loaded.backdrop.fit, BackdropFit::Contain);
        assert_eq!(loaded.backdrop.frost, BackdropFrost::Clear);
        assert!(loaded.backdrop.has_source());
        let resolved = loaded.backdrop.resolved_image_path().unwrap();
        assert!(resolved.ends_with("Pictures/wallpaper.png"));
    }

    #[test]
    fn discovers_requirement_docs_and_prefers_gitspace_toml() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        init_repo(&root.join("svc-a"), "main");

        // Write both praxis.toml and gitspace.toml; native gitspace.toml must win.
        fs::write(
            root.join("praxis.toml"),
            "schema_version = 3\n[workspace]\nid = \"legacy\"\nname = \"Legacy\"\n",
        )
        .unwrap();
        fs::write(
            root.join("gitspace.toml"),
            "schema_version = 3\n[workspace]\nid = \"native\"\nname = \"NativeWS\"\n[[systems]]\nid = \"s\"\nname = \"S\"\n[[systems.repositories]]\nid = \"svc\"\nname = \"Service\"\nkind = \"rust\"\npath = \"svc-a\"\n",
        )
        .unwrap();
        let cfg = WorkspaceConfig::load_from_dir(root).unwrap();
        assert_eq!(cfg.id, "native");
        assert_eq!(cfg.name, "NativeWS");

        // Populate requirement artifact docs + migration SQL + worktree doc.
        let req_id = "REQ-20261213-001";
        fs::create_dir_all(root.join(format!(".gitspace/artifacts/{req_id}/code-change"))).unwrap();
        fs::create_dir_all(root.join(format!(".praxis/artifacts/{req_id}/database-migration")))
            .unwrap();
        fs::create_dir_all(root.join("产出物")).unwrap();
        fs::write(
            root.join(format!(".gitspace/artifacts/{req_id}/code-change/summary.md")),
            "# 变更说明\n新增多行提交消息支持\n",
        )
        .unwrap();
        fs::write(
            root.join(format!(".praxis/artifacts/{req_id}/database-migration/V1__init.sql")),
            "ALTER TABLE t ADD COLUMN x INT;\n",
        )
        .unwrap();
        fs::write(
            root.join(format!("产出物/{req_id}_验收清单.md")),
            "- [x] 验收通过\n",
        )
        .unwrap();

        let docs = discover_requirement_docs(
            root,
            req_id,
            None,
            &[],
            &RequirementDocConfig::default(),
        );
        assert_eq!(docs.len(), 3);
        assert!(docs.iter().any(|d| d.category == RequirementDocCategory::CodeChange));
        assert!(docs.iter().any(|d| d.category == RequirementDocCategory::DatabaseMigration));
        let (preview, _truncated) = read_requirement_doc_preview(&docs[0].abs_path, 4096).unwrap();
        assert!(!preview.is_empty());
    }

    #[test]
    fn persists_v2_review_window_and_agent_settings() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.json");
        let mut s = GitSpaceSettings::default();
        assert!(s.commit_message_multiline);
        assert!(s.review_auto_stage_on_reviewed);
        assert!(!s.review_show_stage_button_in_footer);
        assert!(s.review_highlight_staged_files);
        assert_eq!(s.diff_highlight_mode, DiffHighlightMode::FullLineAndWord);
        assert_eq!(s.repo_open_window_mode, OpenTargetWindowMode::CurrentWindowTab);
        assert_eq!(s.workspace_open_window_mode, OpenTargetWindowMode::CurrentWindowTab);
        assert!(s.workspace_tab_use_root_label);
        assert!(s.ai_agents.iter().any(|a| a.id == "codex"));
        assert!(s.ai_agents.iter().any(|a| a.id == "antigravity"));
        assert!(s.ai_agents.iter().any(|a| a.id == "dsh"));

        s.diff_highlight_mode = DiffHighlightMode::FullLineOnly;
        s.repo_open_window_mode = OpenTargetWindowMode::NewWindow;
        s.commit_message_preset = CommitMessagePreset::MultilineDetailed;
        s.upsert_ai_agent(AiAgentProfile {
            id: "my-cli".to_string(),
            name: "My CLI".to_string(),
            command: "my-cli".to_string(),
            args_template: "ask {prompt}".to_string(),
            mode: AiAgentLaunchMode::CliPrompt,
            enabled: true,
        });
        s.default_ai_agent_id = "my-cli".to_string();
        s.save_to(&cfg_path).unwrap();

        let loaded = GitSpaceSettings::load_from(&cfg_path);
        assert_eq!(loaded.diff_highlight_mode, DiffHighlightMode::FullLineOnly);
        assert_eq!(loaded.repo_open_window_mode, OpenTargetWindowMode::NewWindow);
        assert_eq!(loaded.commit_message_preset, CommitMessagePreset::MultilineDetailed);
        let agent = loaded.default_ai_agent().unwrap();
        assert_eq!(agent.id, "my-cli");
        let cmdline = format_agent_command_line(agent, tmp.path(), Some("review diff"));
        assert!(cmdline.contains("my-cli"));
        assert!(cmdline.contains("review diff"));
    }
}
