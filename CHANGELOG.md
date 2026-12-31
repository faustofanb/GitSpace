# Changelog

All notable changes to GitSpace are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Security
- **Full Spec Compliance & Governance Remediation (`REQ-20261230-002`)**:
  - Enforced monotonic policy tightening (`mcp.tools`, `ops.command_policy`, `ops.allowed_executables`, `workflow.require_manual_project_approval`, `ops.require_command_activation`), banned `requirement`-layer overrides on `workflow.*`/`ops.*`/`mcp.tools`, exported `DEFAULT_PROJECT_CEILING` (16 ops, excluding `Operation::Rebase`), and fixed `mcp.tools` `Override::Inherit`-only resolution and fail-closed transport handling.
  - Removed raw shells and wrappers (`sh`, `bash`, `zsh`, `env`, `xargs`, `docker`, `docker-compose`) from `DEV_ALLOWED_EXECUTABLES` into `DEV_FORBIDDEN_EXECUTABLES`, added `CommandPolicy::rank()` and `is_hard_forbidden_shell_or_system()`, and enforced active-only checks plus shell bans on `ops_command_run` `manual=true`.
  - Replaced `mkdir`-based `DirLockGuard` with `flock` (`<path>.flock`, `0600`, `O_NOFOLLOW | O_NONBLOCK`), standardized `open_private_log_file` (`0700` dir / `0600` file), added `sanitized_host_env()` (`cmd.env_clear()` + toolchain/proxy allowlist) and bounded line/ring output readers (64 KiB / 4,096 lines).
  - Hardened MCP session pinning (`ActiveOnly` refuses `roots/list_changed` cross-workspace pivots, auto-pins on `spec=None`, hides out-of-scope existence oracles, removes basename fallback), centralized `McpRead`/`McpEdit` enforcement, wired `mcp.timeout_minutes` into session timeouts, guarded `worktree_create` against symlink/traversal/non-vacant targets, and blocked `http_fallback` under `production || require_approval`.
  - Enforced four hard invariants even in pure Git mode (manual guard, `Started` journal steps, active branch bindings, accepted/protected review locks), rejected symlink `.gitignore` in `append_gitignore`, redacted prefixed secret keys (`DB_PASSWORD`, `OPENAI_API_KEY`, `dbPassword`), and rejected symlink temp image caches with bounded LRU pruning (128 files / 64 MiB).
- Enforced build-tool executable allowlist (`DEFAULT_ALLOWED_EXECUTABLES` + `ops.allowed_executables`) and hard-forbidden shells/interpreters (`HARD_FORBIDDEN_EXECUTABLES`) for `ops_command`.
- Tightened `--mcp-workspace` default scope to `ActiveOnly`, with explicit `--workspace-key <uuid|path>` and `--allow-multi-workspace` flags; desktop MCP export now pins the active workspace.
- Hardened single-session MCP Unix socket transport (`0600` permissions, constant-time `ct_eq`, 5-strike auth lockout, `SUN_LEN` fallback).
- Added `check_cicd_remote_safety` and `GIT_ALLOW_PROTOCOL=http:https:ssh` across all CI/CD Git network operations.
- Hardened SSH/Expect wrapper (`stty_init "-echo"` before `spawn`, dynamic per-invocation sudo prompt, `unset env`, `curl -q -K <0600> --proto =http,https`), archive symlink/traversal guards, and `0600` atomic `manifest-v2.json` / `run.log` writes.
- Enforced fail-closed MCP audit writability checks (`check_workspace_audit_writable`) across persistent write tools and blocked non-null SSH sensitive fields / `ApprovalGate` / prod-only edits in `cicd_change_apply`.
- Added image magic-byte validation and scoped requirement append checks.

### Changed
- **Policy Consistency**: Reconciled `allows_git_action_with_global`, `resolved_*_with_global`, and `validate_values` bounds (`cicd.workers`, `cicd.node_heap_mb`, `cicd.extra_requires_primary`, `cicd.deploy`, `cicd.target`, `delivery.environment`); switched gating callers to `load_active_policy_checked`; replaced substring matching in `presets.rs` `has_package_script` with `read_regular` + `serde_json` `scripts` lookup.
- **Concurrency & Persistence**: Fixed missing locks (`update_repo_command_order`, `save_discovery_text`, `save_policy_draft_text`, `save_appearance`); split non-reentrant `_locked` helpers for strict lock ordering (`lock_workspace -> lock_vault_index`, `lock_workspace -> handoff.lock`); backed up corrupt `ui-state.json` / `appearance.json` files; upgraded rebase sidecar, `version_bump`, and `cache` writes to atomic temp + `sync_all` + rename; set SQLite `PRAGMA journal_size_limit=16777216` and added bounded caps across `recovery/`, `action-*.json`, `git-annotations.json`, `checkpoints-ledger.json`, `spec-versions`, `editor-drafts.json`, and `http.rs` `curl` output.
- **Architecture & Maintainability**:
  - Migrated `themes` from `gitspace-workspace` to `gitspace-desktop/src/themes/` and generalized `DirChangeWatcher` in `gitspace-workspace/src/watcher.rs`.
  - Extracted pure helpers to `domain` / `application` (`parse_hunk_header_starts`, `parse_unified_diff`, `split_argv`, `parse_kv`, `parse_handoff_section`) and removed dead `GenerationGuard` / `extract_repo_location`.
  - Split oversized files across `workspace` and `desktop` (`actions/`, `documents/`, `preview/git/`, `preview/git/diff/`, `preview/work/`, `preview/documents/`, `preview/ops/cicd/studio/inspector/`) so every production `.rs` file is under 4,000 lines.
- **Desktop UI & Portability**: Added active-card-only WebP backdrop loading, `uniform_list` virtualization with incremental `LogSeverity` caching in `CicdLogView` and bounded `RemoteOpsConsoleView`, lazy block-level `gpui_kit::list` virtualization for large Markdown, background `save_appearance`, distinct `"secondary"` shortcut handling with OS display labels, OS-appropriate default UI/mono fonts and shells, and `cx.open_url`.

### Added
- Dual `MIT OR Apache-2.0` licensing (`LICENSE-MIT`, `LICENSE-APACHE`), `SECURITY.md`, `CONTRIBUTING.md`, `CHANGELOG.md`, and `.github/workflows/ci.yml`.
- Desktop close guard (`CloseGuards.running_job`) now tracks active CI/CD runs with `run_gen` race guards across detached poll loops.
- Targeted unit tests across `domain`, `application`, `git`, `workspace`, and `desktop` covering Wave 1–3 security, policy, persistence cap, corruption backup, watcher, log severity, shortcut, and font invariants.
- Loopback `git-http-backend` test harness (`#[cfg(test)] LoopbackGitHttp`) for local CI/CD Git HTTP tests without weakening production protocol checks.

### Fixed
- Eliminated Expect PTY `SIGTTOU` hang by configuring `set stty_init "-echo"` prior to `spawn`.
- Eliminated silent success receipts and swallowed errors in `persist_git_annotations`, `open_file_in_text_editor`, `preview.rs`, `host.rs`, `ops/repo_ops.rs`, and `documents/view.rs`.

## [1.0.0] - 2026-12-25

### Added
- Initial public baseline: 5-crate Rust Workspace (Edition `2024`, `gpui-kit = 1.0.0`), multi-workspace tabs, five-layer requirement workbench, multi-repo Git workbench, CI/CD v2 DAG engine (v1 retired), SQLite FTS5 v2 knowledge base, dual-mode MCP (42 workspace tools + 5 built-in guides), 12 paired built-in themes, 19 rebindable shortcuts, AI coding checkpoints, spec version tracking, rolling `handoff.md`, and `perf_stress` integration suite.
