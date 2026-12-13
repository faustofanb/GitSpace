//! GitSpace desktop launcher (`gitspace`) and embedded MCP subcommand (`gitspace mcp`).
//!
//! Supports launching directly on an aggregate workspace directory (e.g. `gitspace ../project/ifc/haomei`):
//! automatically scans immediate child Git repositories, sets `GITSPACE_ACTIVE_WORKSPACE`, and opens
//! the workspace cleanly without requiring the user to pick a single child repo manually.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

use gitspace_workspace::WorkspaceConfig;

fn main() {
    let raw_args: Vec<OsString> = std::env::args_os().collect();

    // 1. Embedded MCP server subcommand: `gitspace mcp [--workspace-root <dir>] [--db <file>]`.
    if raw_args.get(1).and_then(|s| s.to_str()) == Some("mcp") {
        let mut cfg = gitspace_mcp::McpConfig::from_env();
        let mut i = 2;
        while i < raw_args.len() {
            match raw_args[i].to_str() {
                Some("--workspace-root") if i + 1 < raw_args.len() => {
                    cfg.workspace_root = PathBuf::from(&raw_args[i + 1]);
                    i += 2;
                }
                Some("--db") if i + 1 < raw_args.len() => {
                    cfg.db_path = PathBuf::from(&raw_args[i + 1]);
                    i += 2;
                }
                _ => i += 1,
            }
        }
        let server = gitspace_mcp::McpServer::new(cfg);
        let stdin = io::stdin();
        let stdout = io::stdout();
        if let Err(e) = server.serve_stdio(stdin.lock(), stdout.lock()) {
            eprintln!("gitspace mcp error: {e}");
            std::process::exit(1);
        }
        return;
    }

    // 2. Intercept aggregate workspace root paths (e.g. `gitspace haomei` or `gitspace haomei aotu`).
    // Never pass 2+ positional paths to `gitcomet_app`, because 2 positional paths invoke difftool mode!
    let mut rewritten_args: Vec<OsString> = Vec::with_capacity(raw_args.len());
    if let Some(bin) = raw_args.first() {
        rewritten_args.push(bin.clone());
    }
    let mut first_ws_set = false;
    for raw in raw_args.iter().skip(1) {
        let arg_str = raw.to_string_lossy();
        if arg_str.starts_with('-') {
            rewritten_args.push(raw.clone());
            continue;
        }
        let candidate = PathBuf::from(raw);
        if WorkspaceConfig::is_aggregate_workspace_dir(&candidate) {
            let canon = std::fs::canonicalize(&candidate).unwrap_or(candidate);
            if let Ok(ws) = WorkspaceConfig::load_from_dir(&canon) {
                let child_repos = ws.existing_repo_paths();
                if let Some(first_repo) = child_repos.first() {
                    gitspace_ext::state::register_workspace_tab_from_config(&ws);
                    if !first_ws_set {
                        gitspace_ext::state::set_initial_active_workspace(canon);
                        rewritten_args.push(first_repo.as_os_str().to_os_string());
                        first_ws_set = true;
                    } else {
                        gitspace_ext::state::queue_initial_extra_workspace_anchor(first_repo.clone());
                    }
                    continue;
                }
            }
        }
        rewritten_args.push(raw.clone());
    }

    let launch = gitcomet_app::AppLaunch::new(gitspace_ext::identity())
        .about("GitSpace — Multi-repo Worktree Governance & AI Code Review Git Client")
        .extension(gitspace_ext::GitSpaceExtension);
    let code = launch.run_with_args(rewritten_args);
    std::process::exit(code);
}
