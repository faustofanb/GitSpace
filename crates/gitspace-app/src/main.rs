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

    // 2. Intercept aggregate workspace root paths (e.g. `haomei`, `aotu`, or any folder containing child Git repos).
    let mut rewritten_args = raw_args.clone();
    for idx in 1..rewritten_args.len() {
        let arg_str = rewritten_args[idx].to_string_lossy();
        if arg_str.starts_with('-') {
            continue;
        }
        let candidate = PathBuf::from(&rewritten_args[idx]);
        if WorkspaceConfig::is_aggregate_workspace_dir(&candidate) {
            let canon = std::fs::canonicalize(&candidate).unwrap_or(candidate);
            if let Ok(ws) = WorkspaceConfig::load_from_dir(&canon) {
                let child_repos = ws.existing_repo_paths();
                if let Some(first_repo) = child_repos.first() {
                    // Safety: called before spawning UI threads in `main`.
                    unsafe { std::env::set_var("GITSPACE_ACTIVE_WORKSPACE", &canon); }
                    rewritten_args[idx] = first_repo.as_os_str().to_os_string();
                }
            }
            break;
        }
    }

    let launch = gitcomet_app::AppLaunch::new(gitspace_ext::identity())
        .about("GitSpace — Multi-repo Worktree Governance & AI Code Review Git Client")
        .extension(gitspace_ext::GitSpaceExtension);
    let code = launch.run_with_args(rewritten_args);
    std::process::exit(code);
}
