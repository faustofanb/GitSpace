---
name: gitspace-requirement-intake
description: Use when recording a new user requirement or appending original requirement text and screenshots into GitSpace so raw user inputs stay preserved separately from rolling working notes.
---

# GitSpace Requirement Intake

Separate immutable raw user inputs from structured plans and rolling handoffs.

## Three-Layer Structure

1. **Primary requirement doc (`需求.md`)**: structured status, scope, acceptance criteria, and links.
2. **Raw archive (`原始需求.md` + `assets/`)**: append-only original user wording and validated image attachments.
3. **Rolling handoff (`handoff.md`)**: overwrite-compacted <=120-line working summary.

## Workflow

1. Create or locate the requirement via `requirement_create` or `requirement_list`.
2. Preserve verbatim user text and any local screenshots (`png`, `jpg`, `jpeg`, `webp`, `gif`) using `requirement_asset_attach`.
3. Write structured analysis or plans as numbered child docs with `requirement_doc_upsert` (`link_from_primary: true`).
4. Initialize `handoff.md` via `requirement_handoff_compact`.

## Guardrails

- Never modify or overwrite prior entries in `原始需求.md`.
- Only attach regular, non-symlink image files; never store credential files or unredacted secrets in `assets/`.
