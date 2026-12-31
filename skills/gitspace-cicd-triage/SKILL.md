---
name: gitspace-cicd-triage
description: Use when diagnosing a failed or stalled local/remote CI/CD pipeline run in GitSpace using credential-safe status and ANSI-cleaned logs.
---

# GitSpace CI/CD Triage

Inspect failures safely without touching credentials or mutating main branches.

## Evidence and recovery

Check the loaded workspace tool list first. A running older binary may only expose status and logs. Never edit a registry file to compensate for unavailable tools.

- Use `cicd_run_get` with `workspace` and `run_id`. Narrow the response with `job_id` and `step_id`. Follow `parent` to the preceding attempt and `root` to the original run. Read the SHA-256, commit, delivery attempt, main and transport codes, health evidence and cleanup phases together.
- Use `cicd_resume_plan` for the full graph. Job filters narrow detail rows only. Separate completed work, pending work, required checks, risks and unknowns. Treat `manual` and `blocked` as unresolved. A warning with a verified successful receipt satisfies success dependencies. Missing receipts, historical failures and progress text never prove success.
- A newer locally generated version alone does not establish publication. Confirm the live version, release platform and concurrent activity independently. Never use a path as an artifact identity. Never rerun a version bump, upload, service restart, migration or notification just because cleanup failed.
- Use `cicd_execution_plan` for the working configuration. Pass `pipeline_id` and optionally `job_ids`, e.g. `+publish` to include dependencies. Check every environment, effective args, required connections and omitted dependencies.
- For authorized maintenance, use `cicd_change_plan` with `changes_json` as a string encoding an array of objects. Each contains `pipeline_id`, `job_id`, `step_id`, `field` and an explicit `value`. Use JSON null for a cleared destination. For script args use [] to pass zero args and null to inherit. Omit untouched operations.
- Inspect effects and the current revision before `cicd_change_apply`. Reuse the same session, workspace and exact string with the returned `expected_version` and `plan_id`. On a conflict, re-read and re-plan. Re-read the result and check its revision. `http_fallback` is blocked when `production || require_approval`, inline `HttpRequest` URL / `LocalScript` edits are guarded, and execution changes to step groups require desktop confirmation. No tool here authorizes a deployment, a deletion or a Git write.

See [CI/CD 操作与示例](../../docs/CI-CD交付与恢复.md) for synthetic examples and compatibility limits.

## Workflow

1. Call `cicd_status` to inspect configured targets, environments (credential-stripped), and recent runs.
2. Identify the failing `run_id` and `target_id`.
3. Call `cicd_run_logs` with `kind` (`summary`, `build`, `upload`, or `cd`) and a bounded `tail` (default `200`).
4. Classify the failure using the receipt and stage evidence.
   - Missing executable / toolchain path / permission bit
   - Build compilation or test failure
   - Archive verification or symlink rejection
   - SSH connectivity, `0600` credential file permission, or remote script non-zero exit
5. Report confirmed facts, hypotheses and open checks separately. Preserve the historical record and link the recovery attempt in the relevant requirement.

## Guardrails

- Never ask for or echo plaintext SSH/sudo passwords.
- Do not retry destructive production deployments or rollbacks without explicit human confirmation.
