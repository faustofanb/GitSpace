---
name: gitspace-cicd-triage
description: Use when diagnosing a failed or stalled local/remote CI/CD pipeline run in GitSpace using credential-safe status and ANSI-cleaned logs.
---

# GitSpace CI/CD Triage

Inspect failures safely without touching credentials or mutating main branches.

## Workflow

1. Call `cicd_status` to inspect configured targets, environments (credential-stripped), and recent runs.
2. Identify the failing `run_id` and `target_id`.
3. Call `cicd_run_logs` with `kind` (`summary`, `build`, `upload`, or `cd`) and a bounded `tail` (default `200`).
4. Classify the failure:
   - Missing executable / toolchain path / permission bit
   - Build compilation or test failure
   - Archive verification or symlink rejection
   - SSH connectivity, `0600` credential file permission, or remote script non-zero exit
5. Record root cause and next steps in `handoff.md` via `requirement_handoff_compact` before making code changes inside an isolated worktree.

## Guardrails

- Never ask for or echo plaintext SSH/sudo passwords.
- Do not retry destructive production deployments or rollbacks without explicit human confirmation.
