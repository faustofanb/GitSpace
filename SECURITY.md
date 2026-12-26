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
  - `--mcp-workspace` defaults to `ActiveOnly` scope (limiting access to the active workspace). Callers can explicitly pin a workspace with `--workspace-key <uuid|path>` or opt into `--allow-multi-workspace`.
  - `--mcp-stdio <session_id>` uses a private `0600` Unix domain socket, constant-time token verification (`ct_eq`), 5-strike auth lockout, and one-time approval for single-line edit proposals.
  - Persistent MCP write tools check audit writability before execution and fail closed if `mcp-audit.json` is corrupt or unwritable.
- **Command & Git Safety**:
  - `ops_command` enforces a build-tool allowlist (`DEFAULT_ALLOWED_EXECUTABLES`) extendable via `ops.allowed_executables`, while hard-forbidding shells and interpreters (`HARD_FORBIDDEN_EXECUTABLES`).
  - System Git invocations run with `GIT_TERMINAL_PROMPT=0`, `GIT_NO_LAZY_FETCH=1`, `GIT_CONFIG_NOSYSTEM=1`, disabled optional locks and hooks, and `GIT_ALLOW_PROTOCOL=http:https:ssh` on network CI/CD operations.
  - Local `file://`, bare paths, and dangerous `core.sshCommand` / `credential.helper` overrides are rejected before CI/CD network execution.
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
