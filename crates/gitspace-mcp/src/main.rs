//! Standalone stdio MCP server entrypoint (`gitspace-mcp`).

use std::io;

use gitspace_mcp::{McpConfig, McpServer};

fn main() -> anyhow::Result<()> {
    let mut config = McpConfig::from_env();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--workspace-root" => {
                if let Some(val) = args.next() {
                    config.workspace_root = val.into();
                }
            }
            "--db" => {
                if let Some(val) = args.next() {
                    config.db_path = val.into();
                }
            }
            _ => {}
        }
    }

    let server = McpServer::new(config);
    let stdin = io::stdin();
    let stdout = io::stdout();
    server.serve_stdio(stdin.lock(), stdout.lock())
}
