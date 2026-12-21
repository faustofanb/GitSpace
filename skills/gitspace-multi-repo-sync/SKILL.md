---
name: gitspace-multi-repo-sync
description: Use when surveying branch alignment, dirty working trees, diff stats, and recent commits across multiple GitSpace repositories before planning isolated worktrees or multi-repo edits.
---

# GitSpace Multi-Repo Sync Survey

Build an accurate read-only picture across all registered repositories before creating worktrees or making edits.

## Workflow

1. Call `git_sync_status` without `repo` to get every registered repository's branch, dirty count, ahead/behind counts, and worktree count.
2. For repositories with local modifications, call `git_diff_summary` (`staged: false` and/or `staged: true`) to review file-level line counts.
3. Call `git_log_recent` on target branches to confirm recent conventions and integration points.
4. Only create isolated worktrees via `worktree_create` for repositories that genuinely need code edits.

## Guardrails

- Read-only inspection first; never create speculative worktrees for untouched repositories.
- Do not run destructive resets, forced pushes, or branch deletions during triage.
