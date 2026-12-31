# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `1.0.x` | Yes |
| `< 1.0` | No |

## Security Model & Trust Boundaries

GitSpace is designed for local, multi-repository development with strict workspace isolation and explicit approval gates:

- **Workspace Isolation**: Each registered project directory is stored under an isolated `<workspace_uid>` domain. Caches, indexes, approvals, drafts, and asynchronous UI results never cross workspace boundaries.
- **MCP Scope (Default Tightened)**:
  - `--mcp-workspace` defaults to `ActiveOnly` scope (limiting access to the active workspace). Sessions pin once (via `--workspace-key`, `cwd`, initial MCP `roots/list`, or first resolved workspace call) and reject `roots/list_changed` cross-workspace pivots. Out-of-scope workspace arguments return a uniform refusal without leaking existence. Callers can explicitly opt into `--allow-multi-workspace`.
  - `--mcp-stdio <session_id>` uses a private `0600` Unix domain socket, constant-time token verification (`ct_eq`), 5-strike auth lockout, session timeout propagated from `mcp.timeout_minutes`, fail-closed `mcp.tools` (conflict/disabled/empty denies all tools), and one-time approval for single-line edit proposals.
  - Workspace MCP centralizes `Operation::McpRead` / `Operation::McpEdit` enforcement in the tool dispatcher (failing closed on `permissions` conflicts); persistent write tools check audit writability before execution and fail closed if `mcp-audit.json` is corrupt or unwritable.
- **Command & Git Safety**:
  - `ops_command` enforces a build-tool allowlist (`DEFAULT_ALLOWED_EXECUTABLES`) extendable via `ops.allowed_executables`, while removing raw shells and wrappers (`sh`, `bash`, `zsh`, `env`, `xargs`, `docker`, `docker-compose`) from `DEV_ALLOWED_EXECUTABLES` and hard-forbidding shells/interpreters. Manual-mode runs (`manual=true`) strictly read active policy and block hard-forbidden shells.
  - Layer policy validation enforces monotonic tightening from global → workspace → repo for `mcp.tools`, `ops.command_policy`, `ops.allowed_executables`, and true security gates (`workflow.require_manual_project_approval`, `ops.require_command_activation`), and forbids `requirement`-layer overrides on `workflow.*`, `ops.*`, and `mcp.tools`.
  - Child processes spawned by `repo_ops` and CI/CD clear and rebuild their environment via `sanitized_host_env()` (preserving toolchain/proxy variables while stripping AI/cloud secrets), bound output lines to 64 KiB and ring buffers to 4,096 lines, and write private logs under `0700` dirs / `0600` files.
  - System Git invocations run with `GIT_TERMINAL_PROMPT=0`, `GIT_NO_LAZY_FETCH=1`, `GIT_CONFIG_NOSYSTEM=1`, disabled optional locks and hooks, and `GIT_ALLOW_PROTOCOL=http:https:ssh` on network CI/CD operations. Pure Git mode still preserves four hard invariants (manual guard, `Started` journal steps, active branch bindings, and accepted/protected review locks).
  - Local `file://`, bare paths, and dangerous `core.sshCommand` / `credential.helper` overrides are rejected before CI/CD network execution; `cicd_change_apply` blocks `http_fallback` on production or approval-gated profiles and guards inline `HttpRequest` / `LocalScript` edits.
- **Secrets & Permissions**:
  - External `.conf` credentials, sockets, run manifests, and run logs are written atomically with `0600` permissions on Unix.
  - Logs, AI diffs, and MCP audit entries scrub common tokens, URLs, and cookies.
  - Human acceptance, review note resolution, and commits restricted to human-only policies cannot be self-approved by external AI clients.
- **Compile-Time Safety**: Workspace-wide lints enforce `unsafe_code = "forbid"`, `clippy::unwrap_used = "deny"`, and `clippy::expect_used = "deny"` across all targets.

## Reporting a Vulnerability

If you discover a security vulnerability, **please do not open a public issue with exploit details**.

1. Use **GitHub Security Advisories** (Private Vulnerability Reporting) on the repository to submit a report privately.
2. Include a clear description of the affected component, reproduction steps using synthetic/isolated directories, potential impact, and any suggested mitigation.
3. Do not include real customer data, private repository contents, credentials, or personal paths in your report.

We will acknowledge receipt and coordinate remediation and disclosure once a fix is ready.
