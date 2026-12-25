---
name: gitspace-requirement-intake
description: Use when recording a new user requirement or appending original requirement text and screenshots into GitSpace so raw user inputs stay preserved separately from rolling working notes.
---

# GitSpace 需求接收与交付

工作区 MCP 自带本指引。可调用 `workflow_guide_get({})`，也可读取 MCP 提示词 `gitspace-requirement-intake`。无需在客户端安装 Skill。

1. 先用 `workspace_list`、`workspace_overview`、`doc_config_get` 核对工作区和仓库。用 `requirement_list` 查重并选 1–4 个业务标签。已有需求用 `requirement_get` 读取原状态与待审草案。
2. 新需求用 `requirement_create`。把用户逐字原话放进 `original_text`，获准留存的本地截图放进 `image_paths`。正文 `body` 单独写目标、边界、待确认事项、验收条件与关联双链。不要把润色后的正文当作原话。无可用原文时声明仅有首版快照。
3. 涉及实现、修复、测试或跨仓交付时选 `workflow=development`，按已核实的仓库填写 `repos`，每项写相对路径与分工。只读调查选 `investigation`。只有明确仅记事时才选 `lightweight`。不要靠切换状态、建树或写 Markdown 代替立项。
4. 检查返回的 `archive` 和 `plan`。缺分工或草案失败时用 `requirement_plan_draft` 补齐，旧轻量需求也可走此路径。草案须由人从需求页「审核立项草案」确认。用 `requirement_get` 核对治理模式与门禁。待审时不得代签、宣称已立项或通过轻量状态跳过验收。
5. 追补原话或缺失截图只用 `requirement_asset_attach` 追加，勿重复归档。用 `requirement_handoff_get` 核对。原始需求.md 和 assets/ 只追加。不要存入凭据、未脱敏的秘密或无关文件。图片须为普通非符号链接文件，支持 png、jpg、jpeg、webp、gif。
6. 先查 `requirement_doc_list` 再用 `requirement_doc_upsert` 按号保存有价值的方案和测试材料。业务规则变更用 `requirement_version_record` 记录（不覆写 `原始需求.md`），AI 编码前后用 `checkpoint_create` 留存检查点，滚动摘要用 `requirement_handoff_compact`（<= 120 行并同步状态锚点）。代码调查直接用 `rg` / `git grep` 阅读真实工作树源码，不再使用 CodeGraph。提交、推送、真实发布仍须独立授权。

## 仓库运维命令

新增前读取内置 `workflow_guide_get(topic="gitspace-ops-commands")`，先查重并显式声明 `temporary`。需求专用验证默认临时，长期团队命令明确保留。核对新建回执的 AI 来源和关联需求。
