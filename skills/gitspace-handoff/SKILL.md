---
name: gitspace-handoff
description: Use when starting, continuing, or wrapping up a multi-turn task tracked under a GitSpace requirement to maintain a bounded <=120-line rolling handoff.md without inflating requirement documentation.
---

# GitSpace Rolling Handoff Protocol

Keep long-running requirement context crisp and reusable across agent sessions without piling up unbounded chat logs.

## Workflow

1. **Resume with layered context**
   - Call `requirement_handoff_get` with `req_id` and `level: "summary"` (default L1). Inspect `staleness`, `handoff_version`, `spec_version`, `latest_checkpoints`, and `artifacts`.
   - If `staleness.stale == true`, re-verify real worktree source (`rg` / `git grep` + direct reads, no CodeGraph) and diff against the latest checkpoint before editing.
   - Escalate to `level: "detail"` (L2 `handoff_state` + `effective_spec`) or `level: "full"` (L3 original excerpt + recent spec versions + checkpoints) only when needed.
2. **Track checkpoints and requirement versions cleanly**
   - Before round 1 edits, call `checkpoint_create` with `is_initial: true`.
   - After each coding round, call `checkpoint_create` with a concise `summary` (keeps business branch history and staging area untouched).
   - When business rules are added, modified, cancelled, superseded, or rejected, call `requirement_version_record` (never overwrite `原始需求.md`). Keep `spec_version` (`v1`/`v2`), `coding_round` (`CP #0`/`#1`), and delivery `round` (`R1`/`R2`) distinct.
3. **Overwrite-compact at turn end**
   - Call `requirement_handoff_compact` with `goal`, `completed`, `decisions`, `blockers_or_risks`, `next_actions`, `evidence_refs`, and optional L2 fields (`effective_rules`, `confirmed_conclusions`, `rejected_options`, `verified_results`, `unverified_items`, `human_decisions_needed`, `expected_version`).
   - Both L1 `handoff.md` (<= 120 lines, guaranteed space for next actions) and L2 `handoff-state` (with live worktree & checkpoint anchors) update atomically.

## Guardrails

- Never dump raw command logs, secrets, tokens, or private credentials into `handoff.md`.
- Promote long-term reusable conclusions into `knowledge/知识/` rather than keeping them trapped inside a single requirement handoff.
