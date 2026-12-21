---
name: gitspace-handoff
description: Use when starting, continuing, or wrapping up a multi-turn task tracked under a GitSpace requirement to maintain a bounded <=120-line rolling handoff.md without inflating requirement documentation.
---

# GitSpace Rolling Handoff Protocol

Keep long-running requirement context crisp and reusable across agent sessions without piling up unbounded chat logs.

## Workflow

1. **Resume from compact state**
   - Call `requirement_handoff_get` with `req_id` (and `workspace` when multiple workspaces are registered).
   - Inspect `content`, `handoff_lines`, and `artifacts` (`has_original`, `assets`, `extra_docs`) before reading full history docs.
2. **Execute bounded work**
   - Work strictly inside the assigned isolated worktree.
   - Save durable design/verification facts rather than raw transcript dumps.
3. **Overwrite-compact at turn end**
   - Call `requirement_handoff_compact` with:
     - `goal`: single-sentence current objective.
     - `completed`: verified milestones only.
     - `decisions`: locked product or architecture choices.
     - `blockers_or_risks`: active risks or external dependencies.
     - `next_actions`: immediately actionable next steps.
     - `evidence_refs`: concise file paths, commit SHAs, or test summaries.
   - `handoff.md` is overwritten atomically and hard-capped at 120 lines.

## Guardrails

- Never dump raw command logs, secrets, tokens, or private credentials into `handoff.md`.
- Promote long-term reusable conclusions into `knowledge/知识/` rather than keeping them trapped inside a single requirement handoff.
