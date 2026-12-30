---
name: gitspace-requirement-intake
description: Use when recording a new user requirement or appending original requirement text and screenshots into GitSpace so raw user inputs stay preserved separately from rolling working notes.
---

# GitSpace 需求接收与交付

工作区 MCP 自带本指引。可调用 `workflow_guide_get({})`，也可读取 MCP 提示词 `gitspace-requirement-intake`。无需在客户端安装 Skill。

1. 先用 `workspace_list`、`workspace_overview`、`doc_config_get` 核对工作区和仓库。用 `requirement_list` 查重并选 1–4 个业务标签。已有需求用 `requirement_get` 读取原状态与待审草案。
2. 新需求用 `requirement_create`。把用户逐字原话放进 `original_text`，获准留存的本地截图放进 `image_paths`。正文 `body` 单独写目标、边界、待确认事项、验收条件与关联双链。不要把润色后的正文当作原话。无可用原文时声明仅有首版快照。
3. 默认策略 `workflow.mode=lite`（轻量优先）下，省略 `workflow` 与 `repos` 时自动创建 `lightweight` 轻量需求。AI 应根据工作量与风险主动判断是否升级为受管研发：
   - **保持轻量（`lightweight`）**：单仓局部小修、样式/文案调整、单点 Bug 修复、简单配置或脚本优化，无需多目标分轨交付门禁；可按需 `worktree_create` 建树并用 `requirement_set_state` 流转状态。
   - **升级为受管研发（`development`）**：多仓联动、跨核心模块重构、接口/数据结构变更、高风险上线或需要正式代码审阅、自动核验收据与多目标分轨交付矩阵；可在 `requirement_create` 直接传 `workflow=development` 与 `repos`，或先以轻量建档并在评估后调用 `requirement_plan_draft`（传 `repos` 与升级 `rationale`）升级为受管研发（`new` 与 `active` 状态轻量需求均支持升级）。
   - **只读调查（`investigation`）**：仅排查定位问题、无需改码建树，允许零仓。不要靠切换状态、建树或写 Markdown 代替受管立项。
4. 检查返回的 `archive` 和 `plan`。轻量需求会返回 `status=lightweight` 与 `can_upgrade_to_managed=true`；当进入受管研发/只读调查时，默认策略 `workflow.require_manual_project_approval=false` 下满足立项条件会自动完成正式受管立项（返回 `status=auto_approved`、`approval_mode=auto_policy`），无需前往桌面端再次审核；若缺仓库分工（`needs_repos`）或被阻断（`blocked`），按提示调用 `requirement_plan_draft` 补齐即可继续自动立项。若工作区显式开启强制人工审核，则会返回 `draft_pending_human_confirmation`，须由人在需求页「审核立项草案」确认；历史待审草案在策略关闭后可由桌面端「按当前策略自动立项」或调用 `requirement_plan_draft` 续办。已立项的受管研发需求（`new`/`active`/`review`）在开发中发现需新增仓库时，可调用 `requirement_plan_draft` 传入新增仓仅追加分工（不移除既有分工；策略允许时自动生效，开启强制人工审核时返回 `manual_approval_required` 并引导用户在桌面端「多仓工作树矩阵」点击「追加分工仓」确认）。受管研发需求仅需为确需改动的仓库按需调用 `worktree_create`，就绪后自动经正式 `Event::Start` 推进至 `active`（历史已建树但仍为 `new` 的异常需求可用 `requirement_start` 预览与幂等纠正）。用 `requirement_get` 核对治理模式、立项来源与门禁。不得伪造人工签名或跳过验收。
5. 追补原话或缺失截图只用 `requirement_asset_attach` 追加，勿重复归档。用 `requirement_handoff_get` 核对。原始需求.md 和 assets/ 只追加。不要存入凭据、未脱敏的秘密或无关文件。图片须为普通非符号链接文件，支持 png、jpg、jpeg、webp、gif。
6. 先查 `requirement_doc_list` 再用 `requirement_doc_upsert` 按号保存有价值的方案和测试材料。业务规则变更用 `requirement_version_record` 记录（不覆写 `原始需求.md`），AI 编码前后用 `checkpoint_create` 留存检查点，滚动摘要用 `requirement_handoff_compact`（<= 120 行并同步状态锚点）。代码调查直接用 `rg` / `git grep` 阅读真实工作树源码，不再使用 CodeGraph。Git 提交、推送、CI/CD 审批、人工验收与真实发布仍须独立授权。

## 仓库运维命令

新增前读取内置 `workflow_guide_get(topic="gitspace-ops-commands")`，先查重并显式声明 `temporary`。需求专用验证默认临时，长期团队命令明确保留。核对新建回执的 AI 来源和关联需求。
