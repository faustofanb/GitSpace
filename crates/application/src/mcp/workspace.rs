//! 工作区级常驻 MCP 协议层（纯逻辑、零 I/O）。
//! 提供工作区发现、需求建档/状态流转/业务标签/立项草案/业务版本追踪/会话目录子文档与三层滚动 Handoff/附件管理、AI 编码检查点、文档配置与检索/读写、隔离工作树管理、仓库只读同步/差异/日志查询、运维命令管理/受控执行及 CI/CD 状态/脱敏日志工具。

use serde_json::{Map, Value, json};
use uuid::Uuid;

/// 支持协商的 MCP 协议版本列表（按优先级）。
const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
/// 普通字符串参数最大字节长度。
const MAX_STR_LEN: usize = 1024;
/// 字符串数组参数最大元素数。
const MAX_STR_ARRAY_LEN: usize = 96;
/// 正文参数 `body` 最大字节长度。
const MAX_BODY_LEN: usize = 256 * 1024;

/// 工具参数类型约束。
#[derive(Clone, Copy)]
enum ParamKind {
    Str,
    StrArray,
    OptStrArray,
    Body,
    Bool,
    IntRange(i64, i64),
}

/// 单个工具参数描述。
#[derive(Clone, Copy)]
struct ParamSpec {
    name: &'static str,
    description: &'static str,
    kind: ParamKind,
    required: bool,
}

const fn p_str(name: &'static str, description: &'static str, required: bool) -> ParamSpec {
    ParamSpec {
        name,
        description,
        kind: ParamKind::Str,
        required,
    }
}

const fn p_body(name: &'static str, description: &'static str, required: bool) -> ParamSpec {
    ParamSpec {
        name,
        description,
        kind: ParamKind::Body,
        required,
    }
}

const fn p_str_array(name: &'static str, description: &'static str, required: bool) -> ParamSpec {
    ParamSpec {
        name,
        description,
        kind: ParamKind::StrArray,
        required,
    }
}

const fn p_opt_str_array(name: &'static str, description: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        description,
        kind: ParamKind::OptStrArray,
        required: false,
    }
}

const fn p_req_str_array(name: &'static str, description: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        description,
        kind: ParamKind::OptStrArray,
        required: true,
    }
}

const fn p_bool(name: &'static str, description: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        description,
        kind: ParamKind::Bool,
        required: false,
    }
}

const fn p_limit(name: &'static str, description: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        description,
        kind: ParamKind::IntRange(1, 50),
        required: false,
    }
}

const fn p_int_range(
    name: &'static str,
    description: &'static str,
    min: i64,
    max: i64,
) -> ParamSpec {
    ParamSpec {
        name,
        description,
        kind: ParamKind::IntRange(min, max),
        required: false,
    }
}

/// 固定工具定义表，同时驱动 JSON Schema 导出与运行时参数校验。
#[derive(Clone, Copy)]
struct WsTool {
    name: &'static str,
    description: &'static str,
    write: bool,
    params: &'static [ParamSpec],
}

/// 提示词与只读工具共用仓内原稿，客户端无需安装本地 Skill。
const INTAKE_GUIDE: &str = include_str!("../../../../skills/gitspace-requirement-intake/SKILL.md");
const INTAKE_NAME: &str = "gitspace-requirement-intake";

/// 固定白名单，外部请求不能拼接本地路径。工具和标准提示词读取同一正文。
const GUIDES: &[(&str, &str, &str)] = &[
    (INTAKE_NAME, "需求原文、立项与交付", INTAKE_GUIDE),
    (
        "gitspace-ops-commands",
        "仓库命令复用、临时标记与清理",
        include_str!("../../../../skills/gitspace-ops-commands/SKILL.md"),
    ),
    (
        "gitspace-handoff",
        "滚动交接",
        include_str!("../../../../skills/gitspace-handoff/SKILL.md"),
    ),
    (
        "gitspace-multi-repo-sync",
        "多仓状态核对",
        include_str!("../../../../skills/gitspace-multi-repo-sync/SKILL.md"),
    ),
    (
        "gitspace-cicd-triage",
        "CI/CD 故障排查",
        include_str!("../../../../skills/gitspace-cicd-triage/SKILL.md"),
    ),
];

const WORKSPACE_PARAM_OPT_DESC: &str = "推荐优先传入当前会话打开的工作区绝对路径（支持工作区内任意子目录、子仓或 .worktrees 路径自动归属），亦支持 UUID 或唯一目录名；省略时优先命中本会话已绑定工作区，否则回退桌面最新活动工作区（可能误命中他区）";
const WORKSPACE_PARAM_REQ_DESC: &str =
    "工作区绝对路径（支持工作区内任意子目录、子仓或 .worktrees 路径自动归属）、UUID 或唯一目录名";

const WORKSPACE_TOOLS: &[WsTool] = &[
    WsTool {
        name: "workflow_guide_get",
        description: "获取 GitSpace 内置指引，包括需求归档与立项、交接、仓库命令、多仓核对和 CI/CD 诊断，无需本地 Skill。",
        write: false,
        params: &[p_str(
            "topic",
            "可选 gitspace-requirement-intake（默认）、gitspace-handoff、gitspace-multi-repo-sync、gitspace-ops-commands 或 gitspace-cicd-triage",
            false,
        )],
    },
    WsTool {
        name: "workspace_list",
        description: "列出当前 MCP 会话作用域内可见的已登记工作区（ID、根路径、仓库数、活动标记与当前作用域模式）。",
        write: false,
        params: &[],
    },
    WsTool {
        name: "workspace_overview",
        description: "查看指定工作区概况、已登记仓库清单、文档库状态与需求数量统计。",
        write: false,
        params: &[p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false)],
    },
    WsTool {
        name: "requirement_list",
        description: "列出工作区需求，支持按状态、业务标签、关联仓库、年份、活跃工作树、待分诊及关键词筛选，并汇总工作区已有标签词频。",
        write: false,
        params: &[
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
            p_str("state", "筛选状态：new / active / review / done", false),
            p_str("tag", "按单个业务标签筛选（忽略大小写）", false),
            p_str("repo", "按分工仓库或活跃工作树所在仓库相对路径筛选", false),
            p_str("year", "按需求目录年份筛选（如 2026）", false),
            p_bool(
                "has_worktree",
                "仅筛选存在关联工作树的需求（true）或无工作树需求（false）",
            ),
            p_bool(
                "only_triage",
                "仅筛选已建档需求中处于待分诊态势的需求（含待审草案或未立项文档需求）",
            ),
            p_str("query", "按编号、标题或业务标签模糊筛选", false),
            p_int_range("limit", "每页最大返回条数（默认 50，范围 1–200）", 1, 200),
            p_int_range("offset", "分页偏移量（默认 0）", 0, 100_000),
            p_bool("compact", "精简模式：省略审批策略与冗余元数据字段"),
        ],
    },
    WsTool {
        name: "requirement_get",
        description: "读取单条需求详情、元数据、关联工作树与正文。",
        write: false,
        params: &[
            p_str("id", "需求编号（如 REQ-20261220-007）", true),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "requirement_create",
        description: "创建需求并归档。请传 original_text 原话及 image_paths 截图。默认策略（workflow.mode=lite 轻量优先）下，省略 workflow 且未传 repos 时默认创建轻量需求（lightweight）；AI 应根据工作量与复杂度判断：小改动/单点修复保持轻量即可，多仓联动、跨模块重构、高风险变更或需正式审阅/核验/分轨交付时传 workflow=development 与 repos，或后续对已有轻量需求调用 requirement_plan_draft 升级为受管研发。返回后核对 archive 与 plan（含 workflow_mode / governance_mode / approval_mode / blockers）。",
        write: true,
        params: &[
            p_str("title", "需求标题", true),
            p_str(
                "slug",
                "可选简短需求概述（用于目录、工作树与分支名；若工作区配置 task.slug_style=zh_short，传纯英文或超长会报错并要求调用方重新生成简短中文）",
                false,
            ),
            p_body("body", "需求正文（Markdown，若无一级标题将自动补齐）", true),
            p_body(
                "original_text",
                "用户逐字原话，与整理后的正文分开。未传时只归档首版正文快照。",
                false,
            ),
            p_opt_str_array(
                "image_paths",
                "用户提交的本地截图路径，沿用 requirement_asset_attach 校验",
            ),
            p_str(
                "workflow",
                "可选：省略时按工作区 workflow.mode 生效策略决定（默认 lite 且无 repos 时创建 lightweight 轻量需求；显式传 repos 或 standard/strict 模式下默认 development）。AI 可先建轻量需求，评估工作量较大时传 development 或后续调用 requirement_plan_draft 升级；只读调查用 investigation。",
                false,
            ),
            p_opt_str_array(
                "repos",
                "已核实的研发分工，如 [\"api: 修改接口\"]。单仓可省略，多仓不猜测。",
            ),
            p_str(
                "id",
                "可选自定义需求编号，留空自动按 REQ-YYYYMMDD-NNN 递增",
                false,
            ),
            p_str(
                "state",
                "初始状态：new（受管研发/调查创建时必须为 new）/ active / review（仅 lightweight 允许）/ done（历史归档）",
                false,
            ),
            p_opt_str_array(
                "tags",
                "业务标签数组（建议先用 requirement_list 查看 available_tags 并填写 1–4 个简短业务模块/域标签，便于搜索与同类需求关联）",
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "requirement_set_state",
        description: "更新轻量需求状态（new / active / review / done）；受管项目需求须经交付流程（进入实施中请用 worktree_create 自动推进或调用 requirement_start）。",
        write: true,
        params: &[
            p_str("id", "需求编号", true),
            p_str("state", "目标状态：new / active / review / done", true),
            p_str(
                "expected_version",
                "可选期望磁盘版本号（CAS 并发保护，不一致时拒绝覆盖）",
                false,
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "requirement_start",
        description: "受管研发需求进入实施中（Event::Start：new → active）的受控入口；要求已通过立项校验且至少 1 个受管工作树已就绪，支持 dry_run 预览且幂等。不放开 review/done、验收或提交门禁。",
        write: true,
        params: &[
            p_str("req_id", "受管研发需求编号", true),
            p_bool("dry_run", "仅预览是否满足推进条件而不写入（默认 false）"),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "requirement_set_tags",
        description: "更新或清空指定需求的业务标签列表（忽略大小写去重；已结案/完成的受管需求拒绝修改）。",
        write: true,
        params: &[
            p_str("id", "需求编号", true),
            p_req_str_array("tags", "完整业务标签数组（传空数组清空全部标签）"),
            p_str(
                "expected_version",
                "可选期望磁盘版本号（CAS 并发保护，不一致时拒绝覆盖）",
                false,
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "requirement_plan_draft",
        description: "为已有未立项需求提交或续办跨仓立项计划，也是将已有轻量需求（new 或 active 状态）按工作量升级为受管研发/只读调查的标准入口（可在 rationale 中记录工作量评估与升级依据）。对已立项的受管研发需求（new / active / review），传入新增仓库时仅追加分工仓（不移除既有分工；生效策略允许时自动生效，开启强制人工审核时引导桌面端确认）。已立项需求重复提交相同分工幂等返回。",
        write: true,
        params: &[
            p_str("req_id", "已有未立项需求编号（如 REQ-20261221-003）", true),
            p_opt_str_array(
                "repos",
                "跨仓分工数组，每项为 '仓库相对路径: 分工说明'（或仅仓库相对路径；只读调查可省略或传空数组）",
            ),
            p_str(
                "workflow",
                "工作流：development（默认）或 investigation",
                false,
            ),
            p_body(
                "rationale",
                "可选计划依据说明（供人工核对草案时展示）",
                false,
            ),
            p_opt_str_array("uncertainties", "可选待人工核实的不确定项列表"),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "doc_config_get",
        description: "查看工作区文档库生效配置（文档根、需求目录与数字编号规则 session_docs、显示/隐藏目录、排除目录、额外加入目录 extra_dirs 及脚本扩展名）。",
        write: false,
        params: &[p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false)],
    },
    WsTool {
        name: "requirement_doc_list",
        description: "列出指定需求（会话）目录下的全部主文档、编号子文档与脚本文档，并返回下一个可用数字编号（next_seq / next_prefix）及 session_docs 规则。",
        write: false,
        params: &[
            p_str("req_id", "需求编号（如 REQ-20261221-002）", true),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "requirement_doc_upsert",
        description: "在指定需求（会话）目录下按数字编号前缀创建或更新有价值的文档与脚本（如 01-调研分析.md、02-存量清理.sql）；脚本原样写入，不注入 YAML 或 Markdown 标题。",
        write: true,
        params: &[
            p_str("req_id", "所属需求编号（如 REQ-20261221-002）", true),
            p_str(
                "name",
                "文件短名（如 调研分析 / 存量清理；留空编号前缀时自动按配置递增添加，如 01-调研分析.md）",
                true,
            ),
            p_body("content", "文件完整正文内容（Markdown 或脚本源码）", true),
            p_str(
                "extension",
                "可选文件扩展名（小写无点，默认 md；支持 sql / sh / py / json / yaml 等已启用脚本扩展名）",
                false,
            ),
            p_int_range(
                "seq",
                "可选指定数字编号（0..=9999；留空自动顺延递增）",
                0,
                9999,
            ),
            p_str(
                "title",
                "可选 Markdown 文档标题（仅 md 补齐 H1 时使用）",
                false,
            ),
            p_str(
                "subdir",
                "可选需求目录内子目录相对路径（如 sql / scripts，禁止 .. 或隐藏目录）",
                false,
            ),
            p_bool(
                "link_from_primary",
                "是否在需求主文档末尾自动补齐指向本文件的双链（默认 false）",
            ),
            p_str(
                "expected_version",
                "可选期望内容版本指纹（用于并发写入 CAS 校验，不匹配时拒绝覆盖）",
                false,
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "doc_search",
        description: "检索工作区文档库、额外加入目录及自动识别的 @project 项目架构文档（含脚本文档）。",
        write: false,
        params: &[
            p_str("query", "检索关键词", true),
            p_str(
                "origin",
                "可选来源域过滤：knowledge / requirement / session / extra / project",
                false,
            ),
            p_str(
                "kind",
                "可选类型过滤：requirement / knowledge / project",
                false,
            ),
            p_str("format", "可选格式过滤：markdown / script", false),
            p_str("tag", "可选业务标签过滤（忽略大小写）", false),
            p_str("req_id", "可选限定某需求（会话）目录内检索", false),
            p_bool("writable_only", "仅返回可写文档（默认 false）"),
            p_str(
                "mode",
                "检索粒度：doc（默认按文档聚合）或 section（按标题段落切片）",
                false,
            ),
            p_limit("limit", "返回条数上限（1..=50，默认 20）"),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "doc_read",
        description: "读取单篇文档、脚本文档、额外目录文件或 @project 项目文档正文与关系元数据（受敏感过滤保护）。",
        write: false,
        params: &[
            p_str("id_or_path", "文档 ID 或相对路径", true),
            p_str(
                "section",
                "可选仅读取指定标题名称或锚点 slug 对应章节",
                false,
            ),
            p_int_range("line_start", "可选起始行号（1-based，包含）", 1, 100000),
            p_int_range("line_end", "可选结束行号（1-based，包含）", 1, 100000),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "doc_upsert",
        description: "创建或更新文档库中的知识/需求文档或脚本文档（传 req_id 时归入需求目录并自动编号；拒绝写入只读 @project 或只读额外目录）。",
        write: true,
        params: &[
            p_str("id", "文档稳定 ID（或脚本短名/相对路径）", true),
            p_str("title", "文档标题", true),
            p_body("body", "Markdown 正文或脚本源码", true),
            p_str(
                "kind",
                "新建时的文档类型：knowledge（默认）或 requirement",
                false,
            ),
            p_str(
                "extension",
                "可选文件扩展名（默认 md；支持 sql / sh / py / json / yaml 等已启用脚本扩展名）",
                false,
            ),
            p_str("dir", "可选目标子目录（如 知识/sql 或 @extra/<id>）", false),
            p_str(
                "req_id",
                "可选所属需求编号（传入时自动归入该需求目录并按数字前缀递增保存）",
                false,
            ),
            p_str(
                "expected_version",
                "可选 CAS 预期版本指纹（不匹配时拒绝覆盖，防止冲突）",
                false,
            ),
            p_opt_str_array(
                "tags",
                "可选业务标签列表（写入 Frontmatter tags；传 [] 清空）",
            ),
            p_opt_str_array(
                "aliases",
                "可选文档别名列表（写入 Frontmatter aliases；传 [] 清空）",
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "worktree_list",
        description: "列出工作区已登记仓库的主检出与全部隔离任务工作树。",
        write: false,
        params: &[
            p_str("repo", "可选仓库相对路径键（如 \".\"）", false),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "worktree_create",
        description: "为需求按需创建或幂等复用隔离任务工作树（仅在确认目标仓库需要修改代码前调用；只读调查或确认无需改动的关联仓不要建树；不执行自动提交、推送或合并）。",
        write: true,
        params: &[
            p_str("req_id", "需求编号", true),
            p_str(
                "slug",
                "可选简短需求概述（若工作区配置 task.slug_style=zh_short，即使手填纯英文或超长也会报错并要求调用方重新生成简短中文；留空则按需求简称/标题校验推导）",
                false,
            ),
            p_str("repo", "仓库相对路径键（单仓工作区可省略）", false),
            p_str(
                "base_branch",
                "可选基准分支（默认主检出当前分支或 main）",
                false,
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "repo_status",
        description: "只读查询指定仓库或隔离工作树的分支、HEAD 提交与变更文件摘要。",
        write: false,
        params: &[
            p_str("repo", "可选仓库相对路径键（如 \".\"）", false),
            p_str("worktree_path", "可选已挂载工作树绝对或相对路径", false),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "ops_command_list",
        description: "列出工作区已登记仓库的检出目录及已装配/已覆写的运维命令（含自动装配与 policy.json 草稿层）。",
        write: false,
        params: &[
            p_str(
                "repo",
                "可选仓库相对路径键（留空列出全部已登记仓库）",
                false,
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "ops_command_upsert",
        description: "先读 gitspace-ops-commands 并查重。按用途显式传 temporary。MCP 新建自动记为 AI 新增，编辑保留来源。仅保存草稿；可执行文件受已激活策略 ops.command_policy 约束（strict 硬禁 Shell/解释器与系统高危工具，dev 放行常用脚本运行时但仍禁 Shell/提权/Git/网络，unrestricted 仅允许显式配置且人工验收保护期仍硬禁 Shell/高危工具）。",
        write: true,
        params: &[
            p_str(
                "name",
                "命令标识短名（1..=64 位 ASCII 字母/数字/-/_，或带匹配的 job./service. 前缀）",
                true,
            ),
            p_str(
                "kind",
                "命令类别：compile / check / test / package / service",
                true,
            ),
            p_str_array(
                "args",
                "可执行程序及参数数组（1..=96 项，不含控制字符，首项为程序名）",
                true,
            ),
            p_bool(
                "temporary",
                "单需求、单测试或排障传 true，长期复用传 false。省略时新建独立命令默认临时，编辑保留原值。",
            ),
            p_str(
                "requirement_id",
                "已核实的关联需求编号，无关联可省略",
                false,
            ),
            p_str("purpose", "用途及临时或长期的判断依据，禁止包含凭据", false),
            p_str(
                "repo",
                "仓库相对路径键（scope=repo 时使用；单仓工作区可省略）",
                false,
            ),
            p_str(
                "scope",
                "作用域：repo（默认，仅当前仓）或 workspace（工作区默认）",
                false,
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "ops_command_set_state",
        description: "在 policy.json 草稿中禁用（disable）或恢复继承/删除覆写（reset）指定运维命令。",
        write: true,
        params: &[
            p_str(
                "key",
                "命令策略键（如 job.test / service.dev）或唯一短名",
                true,
            ),
            p_str("action", "操作类型：disable 或 reset", true),
            p_str(
                "repo",
                "仓库相对路径键（scope=repo 时使用；单仓工作区可省略）",
                false,
            ),
            p_str("scope", "作用域：repo（默认）或 workspace", false),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "ops_command_run",
        description: "在指定已登记仓库的主检出或隔离工作树内受控运行单次运维命令（继承登录 Shell/mise；拒绝长驻 service/terminal；人工验收保护期仅允许 compile 类命令）。",
        write: true,
        params: &[
            p_str("key", "命令策略键（如 job.compile）或唯一短名", true),
            p_str(
                "repo",
                "仓库相对路径键（单仓或已传 worktree_path 时可省略）",
                false,
            ),
            p_str(
                "worktree_path",
                "可选目标工作树绝对或相对路径（必须属于已登记仓库有效检出）",
                false,
            ),
            p_int_range("timeout_secs", "可选超时秒数（1..=600，默认 180）", 1, 600),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "requirement_handoff_get",
        description: "按层级读取指定需求交接上下文（summary=L1 摘要+过期预警 / detail=L2 结构化状态+有效规则 / full=L3 含原始需求摘录与版本检查点明细）。",
        write: false,
        params: &[
            p_str("req_id", "需求 ID", true),
            p_str("level", "读取层级：summary（默认）/ detail / full", false),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "requirement_handoff_compact",
        description: "将本轮会话结论按固定五段结构覆盖压缩写入 <req_dir>/handoff.md（硬上限 120 行且保底保留下一步），并同步记录带工作树/检查点锚点的 L2 handoff-state。",
        write: true,
        params: &[
            p_str("req_id", "需求 ID", true),
            p_str("goal", "当前目标与范围", true),
            p_opt_str_array("effective_rules", "当前有效的业务规则清单（可选）"),
            p_opt_str_array("completed", "已完成要点清单（可选）"),
            p_opt_str_array(
                "modified_scope",
                "当前实际修改范围（可选，留空自动采集工作树变更）",
            ),
            p_opt_str_array("decisions", "已敲定关键决策清单（可选）"),
            p_opt_str_array("confirmed_conclusions", "已确认的业务结论（可选）"),
            p_opt_str_array("rejected_options", "已否决的实现方案及原因（可选）"),
            p_opt_str_array("verified_results", "已执行的编译与测试结果（可选）"),
            p_opt_str_array("unverified_items", "尚未验证的内容（可选）"),
            p_opt_str_array("blockers_or_risks", "阻塞项或未决风险清单（可选）"),
            p_opt_str_array("next_actions", "下一步可执行动作清单（可选）"),
            p_opt_str_array("human_decisions_needed", "需要人工决定的事项（可选）"),
            p_opt_str_array("evidence_refs", "相关文件/提交/测试证据引用（可选）"),
            p_str(
                "expected_version",
                "可选 CAS 预期版本（传入 handoff_version SHA-256 防止覆盖他人新交接）",
                false,
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "requirement_version_history",
        description: "读取需求当前有效业务规则（active / pending_confirm / obsolete / rejected_options）、业务版本历史与任意两版差异（严格区别于交付轮次 round 与编码轮次 coding_round）。",
        write: false,
        params: &[
            p_str("req_id", "需求 ID", true),
            p_bool(
                "include_snapshots",
                "是否在历史记录中包含每版正文快照（默认 false，单版上限 16 KiB）",
            ),
            p_int_range("limit", "返回历史版本条数上限（默认 50，1..=200）", 1, 200),
            p_int_range("offset", "分页偏移量（默认 0）", 0, 100000),
            p_int_range("diff_from", "可选差异对比起点业务版本号（如 1）", 1, 100000),
            p_int_range("diff_to", "可选差异对比终点业务版本号（如 2）", 1, 100000),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "requirement_version_record",
        description: "记录一条新的需求业务版本（新增/修改/取消/替代/否决方案），绝不覆写原始需求存档 原始需求.md。",
        write: true,
        params: &[
            p_str("req_id", "需求 ID", true),
            p_str("summary", "本版变更概要", true),
            p_str("reason", "变更原因（可选）", false),
            p_int_range(
                "coding_round",
                "可选关联的 AI 编码检查点轮次（0..=100000）",
                0,
                100000,
            ),
            p_body(
                "changes_json",
                "可选 JSON 数组字符串，元素含 item_id?/kind(initial|added|modified|cancelled|superseded|rejected_option)/status(active|pending_confirm|cancelled|superseded|rejected)/summary/previous_summary?/reason?/impact_repos?/impact_acceptance?/replaced_item_id?",
                false,
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "checkpoint_create",
        description: "为需求关联工作树创建隔离影子库 AI 编码检查点（不污染业务分支历史、不改变暂存区与工作文件、支持幂等与多仓部分失败隔离）。",
        write: true,
        params: &[
            p_str("req_id", "需求 ID", true),
            p_str("summary", "本轮修改说明", true),
            p_str(
                "repo",
                "可选仓库相对路径键（留空覆盖该需求关联的全部工作树）",
                false,
            ),
            p_bool(
                "is_initial",
                "是否为首轮编码前的初始基线（coding_round=0，默认 false）",
            ),
            p_int_range(
                "coding_round",
                "可选显式编码轮次（0..=100000；留空自动递增）",
                0,
                100000,
            ),
            p_str(
                "idempotency_key",
                "可选幂等键（同轮重复调用返回 reused）",
                false,
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "checkpoint_list",
        description: "查询需求的跨仓库 AI 编码检查点历史（最新在前）。",
        write: false,
        params: &[
            p_str("req_id", "需求 ID", true),
            p_str("repo", "可选仓库相对路径键", false),
            p_int_range("limit", "返回条数上限（1..=100，默认 30）", 1, 100),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "checkpoint_diff",
        description: "比较编码检查点差异：支持任意两轮（between）、初始到指定轮（from_initial）或指定轮到当前工作树（to_worktree）。",
        write: false,
        params: &[
            p_str("req_id", "需求 ID", true),
            p_str("repo", "仓库相对路径键", true),
            p_str(
                "mode",
                "比较模式：between / from_initial / to_worktree",
                true,
            ),
            p_str(
                "from_id",
                "起点检查点 UUID（between 与 to_worktree 必填）",
                false,
            ),
            p_str(
                "to_id",
                "终点检查点 UUID（between 与 from_initial 必填）",
                false,
            ),
            p_bool(
                "include_patch",
                "是否附带统一文本差异补丁（默认 false，上限 64 KiB）",
            ),
            p_str(
                "file_path",
                "当 include_patch=true 时可选限定单文件相对路径",
                false,
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "requirement_asset_attach",
        description: "向指定需求目录只追加保存用户原始需求文本（原始需求.md）及图片附件（assets/，校验格式与非符号链接）。",
        write: true,
        params: &[
            p_str("req_id", "需求 ID", true),
            p_body(
                "text",
                "用户原始需求文本（可选，与 image_paths 至少填一项）",
                false,
            ),
            p_opt_str_array(
                "image_paths",
                "待归档本地图片绝对路径列表（png/jpg/jpeg/webp/gif，可选）",
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "git_sync_status",
        description: "只读查询工作区单个或全部已登记仓库的当前分支、脏文件数、领先/落后提交数及工作树数量。",
        write: false,
        params: &[
            p_str(
                "repo",
                "可选仓库相对路径键（留空则返回本区全部已登记仓库）",
                false,
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "git_diff_summary",
        description: "只读汇总指定仓库或隔离工作树的工作区/暂存区文件级增删行统计（numstat）。",
        write: false,
        params: &[
            p_str(
                "repo",
                "仓库相对路径键（已传 worktree_path 时可省略）",
                false,
            ),
            p_str(
                "worktree_path",
                "可选已挂载工作树绝对或相对路径（必须属于本区已登记仓库有效检出）",
                false,
            ),
            p_bool("staged", "是否查询暂存区差异（默认 false 查询工作区）"),
            p_int_range("limit", "最多返回文件条数（1..=200，默认 100）", 1, 200),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "git_log_recent",
        description: "只读查询指定仓库及可选分支的最近提交历史摘要（作者、时间、短提交号与标题）。",
        write: false,
        params: &[
            p_str("repo", "仓库相对路径键", true),
            p_str("branch", "可选分支或修订引用（默认 HEAD）", false),
            p_limit("limit", "最多返回提交条数（1..=50，默认 20）"),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "cicd_run_get",
        description: "查询逐节点步骤回执、退出码、清理告警及制品摘要。",
        write: false,
        params: &[
            p_str("workspace", WORKSPACE_PARAM_REQ_DESC, true),
            p_str("run_id", "原始或续跑运行 ID", true),
            p_str("job_id", "限制节点", false),
            p_str("step_id", "限制步骤", false),
        ],
    },
    WsTool {
        name: "cicd_resume_plan",
        description: "只读诊断恢复范围、复用证据和后续发布冲突，外部平台状态需单独核实。",
        write: false,
        params: &[
            p_str("workspace", WORKSPACE_PARAM_REQ_DESC, true),
            p_str("run_id", "原始或续跑运行 ID", true),
            p_str("job_id", "限制节点", false),
            p_str("step_id", "限制步骤", false),
        ],
    },
    WsTool {
        name: "cicd_execution_plan",
        description: "按环境查询当前生效交付配置、步骤来源与副作用。静态检查，不连接远端。",
        write: false,
        params: &[
            p_str("workspace", WORKSPACE_PARAM_REQ_DESC, true),
            p_str("pipeline_id", "流水线 ID", true),
            p_str(
                "job_ids",
                "只读预览本次范围，逗号分隔节点 ID，可用 + 前缀包含上游",
                false,
            ),
            p_str("job_id", "限制节点", false),
            p_str("step_id", "限制步骤", false),
        ],
    },
    WsTool {
        name: "cicd_change_plan",
        description: "只读生成字段变更计划、影响环境与版本。",
        write: false,
        params: &[
            p_str("workspace", WORKSPACE_PARAM_REQ_DESC, true),
            p_body(
                "changes_json",
                r#"精确变更的 JSON 数组，每项含 pipeline_id、job_id、step_id、field、value。支持 remote_dest_path（null 清空）、remote_script_args（[] 显式空参数，null 恢复继承）、connection_id、pre_cmd（受限安装参数）、http_fallback（value 含 environment、output_key、default，null 移除该环境缺省值）和 composition（capture、attach、upgrade、detach，执行步骤变动须桌面确认）。"#,
                true,
            ),
        ],
    },
    WsTool {
        name: "cicd_change_apply",
        description: "按原计划与磁盘版本原子保存配置，禁止执行流水线。",
        write: true,
        params: &[
            p_str("workspace", WORKSPACE_PARAM_REQ_DESC, true),
            p_body(
                "changes_json",
                r#"精确变更的 JSON 数组，每项含 pipeline_id、job_id、step_id、field、value。支持 remote_dest_path（含 null）、remote_script_args、connection_id、pre_cmd（受限安装参数）、http_fallback。"#,
                true,
            ),
            p_str("plan_id", "同客户端变更计划标识", true),
            p_str("expected_version", "计划基准版本", true),
        ],
    },
    WsTool {
        name: "cicd_status",
        description: "只读查看工作区 CI/CD 目标、环境部署配置摘要（已剥离全部密码凭据）及最近运行记录。",
        write: false,
        params: &[p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false)],
    },
    WsTool {
        name: "cicd_run_logs",
        description: "只读读取指定或最近一次 CI/CD 运行的日志尾部（自动去除 ANSI 控制符并按凭据规则脱敏）。",
        write: false,
        params: &[
            p_str("run_id", "可选运行 ID（留空则读取最近一次）", false),
            p_str(
                "target_id",
                "可选目标 ID（读取分目标构建/上传/CD 日志时使用）",
                false,
            ),
            p_str(
                "job_id",
                "可选 v2 DAG 节点 ID（与 step_id 配合读取节点/步骤日志）",
                false,
            ),
            p_str("step_id", "可选 v2 步骤 ID（读取单步日志）", false),
            p_str(
                "kind",
                "日志类型：summary / build / upload / cd（默认 summary）",
                false,
            ),
            p_int_range("tail", "最多返回末尾行数（1..=1000，默认 200）", 1, 1000),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
    WsTool {
        name: "workspace_refresh",
        description: "通知 GitSpace 桌面端立即静默刷新工作区视图（默认刷新 git 工作区变更与提交，可选 scopes: git / work / documents / ops / all；AI 修改代码或外部写入后调用此工具可让桌面端即时看到最新结果，无需手动刷新）。",
        write: false,
        params: &[
            p_opt_str_array(
                "scopes",
                "可选刷新范围数组：git / work / documents / ops / all（留空默认 [\"git\"]）",
            ),
            p_str(
                "repo",
                "可选目标仓库相对路径或工作树路径提示（留空刷新当前活跃检出）",
                false,
            ),
            p_str(
                "reason",
                "可选触发原因简述（如已完成某模块代码修改）",
                false,
            ),
            p_str("workspace", WORKSPACE_PARAM_OPT_DESC, false),
        ],
    },
];

impl WsTool {
    fn schema(self) -> Value {
        let mut properties = Map::new();
        let mut required = Vec::new();
        for p in self.params {
            let prop = match p.kind {
                ParamKind::Str => json!({
                    "type": "string",
                    "description": p.description,
                    "maxLength": MAX_STR_LEN,
                }),
                ParamKind::StrArray => json!({
                    "type": "array",
                    "description": p.description,
                    "minItems": 1,
                    "maxItems": MAX_STR_ARRAY_LEN,
                    "items": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_STR_LEN,
                    },
                }),
                ParamKind::OptStrArray => json!({
                    "type": "array",
                    "description": p.description,
                    "minItems": 0,
                    "maxItems": MAX_STR_ARRAY_LEN,
                    "items": {
                        "type": "string",
                        "maxLength": MAX_STR_LEN,
                    },
                }),
                ParamKind::Body => json!({
                    "type": "string",
                    "description": p.description,
                    "maxLength": MAX_BODY_LEN,
                }),
                ParamKind::Bool => json!({
                    "type": "boolean",
                    "description": p.description,
                }),
                ParamKind::IntRange(min, max) => json!({
                    "type": "integer",
                    "description": p.description,
                    "minimum": min,
                    "maximum": max,
                }),
            };
            properties.insert(p.name.to_owned(), prop);
            if p.required {
                required.push(Value::String(p.name.to_owned()));
            }
        }
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": !self.write,
                "openWorldHint": false,
                "destructiveHint": false,
            },
        })
    }

    fn validate_args(self, args: &Value) -> Result<(), String> {
        let obj = args
            .as_object()
            .ok_or_else(|| "参数必须是 JSON 对象".to_owned())?;
        for key in obj.keys() {
            if !self.params.iter().any(|p| p.name == key) {
                return Err(format!("不支持的参数：{key}"));
            }
        }
        for spec in self.params {
            let Some(val) = obj.get(spec.name) else {
                if spec.required {
                    return Err(format!("缺少必填参数：{}", spec.name));
                }
                continue;
            };
            if val.is_null() && !spec.required {
                continue;
            }
            match spec.kind {
                ParamKind::Str => {
                    let Some(s) = val.as_str() else {
                        return Err(format!("参数 {} 必须是字符串", spec.name));
                    };
                    if s.len() > MAX_STR_LEN {
                        return Err(format!("参数 {} 超过长度上限", spec.name));
                    }
                    if spec.required && s.trim().is_empty() {
                        return Err(format!("参数 {} 不能为空", spec.name));
                    }
                }
                ParamKind::StrArray => {
                    let Some(arr) = val.as_array() else {
                        return Err(format!("参数 {} 必须是字符串数组", spec.name));
                    };
                    if arr.is_empty() || arr.len() > MAX_STR_ARRAY_LEN {
                        return Err(format!(
                            "参数 {} 长度必须在 1..={MAX_STR_ARRAY_LEN} 之间",
                            spec.name
                        ));
                    }
                    for item in arr {
                        let Some(s) = item.as_str() else {
                            return Err(format!("参数 {} 的元素必须全是字符串", spec.name));
                        };
                        if s.is_empty() || s.len() > MAX_STR_LEN || s.chars().any(char::is_control)
                        {
                            return Err(format!(
                                "参数 {} 包含空串、超长项或非法控制字符",
                                spec.name
                            ));
                        }
                    }
                }
                ParamKind::OptStrArray => {
                    let Some(arr) = val.as_array() else {
                        return Err(format!("参数 {} 必须是字符串数组", spec.name));
                    };
                    if arr.len() > MAX_STR_ARRAY_LEN {
                        return Err(format!(
                            "参数 {} 长度不能超过 {MAX_STR_ARRAY_LEN}",
                            spec.name
                        ));
                    }
                    for item in arr {
                        let Some(s) = item.as_str() else {
                            return Err(format!("参数 {} 的元素必须全是字符串", spec.name));
                        };
                        if s.len() > MAX_STR_LEN || s.chars().any(char::is_control) {
                            return Err(format!("参数 {} 包含超长项或非法控制字符", spec.name));
                        }
                    }
                }
                ParamKind::Body => {
                    let Some(s) = val.as_str() else {
                        return Err(format!("参数 {} 必须是字符串", spec.name));
                    };
                    if s.len() > MAX_BODY_LEN {
                        return Err(format!("参数 {} 超过长度上限", spec.name));
                    }
                    if spec.required && s.trim().is_empty() {
                        return Err(format!("参数 {} 不能为空", spec.name));
                    }
                }
                ParamKind::Bool => {
                    if !val.is_boolean() {
                        return Err(format!("参数 {} 必须是布尔值", spec.name));
                    }
                }
                ParamKind::IntRange(min, max) => {
                    let Some(n) = val.as_i64() else {
                        return Err(format!("参数 {} 必须是整数", spec.name));
                    };
                    if !(min..=max).contains(&n) {
                        return Err(format!("参数 {} 必须在 {min}..={max} 之间", spec.name));
                    }
                }
            }
        }
        Ok(())
    }
}

/// 由工作区适配器实现的工具分派端口。
pub trait WorkspaceHandler {
    /// 执行已完成协议与 Schema 校验的单次工作区级工具调用。
    fn invoke(&self, client: Uuid, name: &str, args: &Value) -> Result<Value, String>;
}

/// 工作区级常驻 MCP 会话状态机（无 I/O、无状态持久化）。
#[derive(Clone)]
pub struct WorkspaceSession {
    client: Uuid,
    initialized: bool,
    client_supports_roots: bool,
    next_server_req_id: u64,
    pending_roots_req_id: Option<String>,
}

impl Default for WorkspaceSession {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceSession {
    /// 创建全新的独立客户端会话身份。
    pub fn new() -> Self {
        Self {
            client: Uuid::new_v4(),
            initialized: false,
            client_supports_roots: false,
            next_server_req_id: 1,
            pending_roots_req_id: None,
        }
    }

    /// 获取本会话的审计关联 ID。
    pub fn client(&self) -> Uuid {
        self.client
    }

    /// 客户端在 `initialize` 握手中是否声明支持 MCP `roots` 能力。
    pub fn client_supports_roots(&self) -> bool {
        self.client_supports_roots
    }

    /// 构造服务端主动发起的 `roots/list` JSON-RPC 请求并记录待匹配请求 ID。
    pub fn build_roots_list_request(&mut self) -> (String, Value) {
        let id = format!("gitspace-roots-{}", self.next_server_req_id);
        self.next_server_req_id = self.next_server_req_id.saturating_add(1);
        self.pending_roots_req_id = Some(id.clone());
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "roots/list",
            "params": {},
        });
        (id, req)
    }

    /// 判断收到的 JSON-RPC 消息是否为客户端对服务端请求的响应帧。
    pub fn is_server_response(v: &Value) -> bool {
        v["jsonrpc"] == "2.0"
            && v.get("method").is_none()
            && v.get("id").is_some()
            && (v.get("result").is_some() || v.get("error").is_some())
    }

    /// 解析客户端对当前挂起 `roots/list` 请求的响应，返回根 URI 列表或错误信息。
    /// 若消息并非响应帧或 ID 与当前挂起请求不符，返回 `None` 以便调用方安全忽略。
    pub fn parse_roots_response(&mut self, v: &Value) -> Option<Result<Vec<String>, String>> {
        if !Self::is_server_response(v) {
            return None;
        }
        let expected = self.pending_roots_req_id.as_deref()?;
        if v["id"].as_str() != Some(expected) {
            return None;
        }
        self.pending_roots_req_id = None;
        if let Some(err) = v.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("roots/list failed");
            return Some(Err(msg.to_owned()));
        }
        let Some(roots) = v
            .get("result")
            .and_then(|r| r.get("roots"))
            .and_then(Value::as_array)
        else {
            return Some(Err("roots/list 响应缺少 roots 数组".into()));
        };
        let uris = roots
            .iter()
            .filter_map(|item| item.get("uri").and_then(Value::as_str))
            .map(str::to_owned)
            .collect();
        Some(Ok(uris))
    }

    /// 判断消息是否为 `notifications/initialized` 通知。
    pub fn is_initialized_notification(v: &Value) -> bool {
        v.get("id").is_none() && v["method"].as_str() == Some("notifications/initialized")
    }

    /// 判断消息是否为 `notifications/roots/list_changed` 通知。
    pub fn is_roots_list_changed_notification(v: &Value) -> bool {
        v.get("id").is_none() && v["method"].as_str() == Some("notifications/roots/list_changed")
    }

    /// 将原始请求映射为固定工具名或拒绝类别，避免把用户输入写入审计字段。
    pub fn command(v: &Value) -> &'static str {
        match v["method"].as_str() {
            Some("tools/call") => WORKSPACE_TOOLS
                .iter()
                .find(|t| v["params"]["name"] == t.name)
                .map_or("denied", |t| t.name),
            Some("initialize") => "initialize",
            Some("tools/list") => "tools/list",
            Some("prompts/list") => "prompts/list",
            Some("prompts/get") => "prompts/get",
            Some("notifications/roots/list_changed") => "roots/list_changed",
            Some("ping") => "ping",
            _ => "protocol",
        }
    }

    /// 是否为会变更文档库或工作树的写工具。
    pub fn is_write_tool(name: &str) -> bool {
        WORKSPACE_TOOLS
            .iter()
            .find(|t| t.name == name)
            .is_some_and(|t| t.write)
    }

    /// 处理单条 UTF-8 JSON-RPC 2.0 消息；通知不返回响应帧。
    pub fn handle(&mut self, v: &Value, handler: &impl WorkspaceHandler) -> Option<Value> {
        let id = &v["id"];
        let err_reply = |code: i32, msg: &str| {
            let reply_id = if id.is_string() || id.is_i64() {
                id.clone()
            } else {
                Value::Null
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": reply_id,
                "error": { "code": code, "message": msg },
            }))
        };
        if v["jsonrpc"] != "2.0" {
            return err_reply(-32600, "Invalid JSON-RPC version");
        }
        let Some(method) = v["method"].as_str() else {
            return err_reply(-32600, "Missing method");
        };
        if v.get("id").is_none() {
            // 通知不触发任何工具调用，也不输出响应字节。
            if method == "notifications/initialized" {
                self.initialized = true;
            }
            return None;
        }
        if !id.is_string() && !id.is_i64() {
            return err_reply(-32600, "Invalid request id");
        }
        let params = v.get("params").unwrap_or(&Value::Null);
        let result = match method {
            "ping" => json!({}),
            "initialize" => {
                let negotiated = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .filter(|ver| PROTOCOL_VERSIONS.contains(ver))
                    .unwrap_or(PROTOCOL_VERSIONS[0]);
                self.client_supports_roots = params
                    .get("capabilities")
                    .and_then(|c| c.get("roots"))
                    .is_some_and(Value::is_object);
                self.initialized = true;
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": { "tools": { "listChanged": false }, "prompts": { "listChanged": false } },
                    "serverInfo": {
                        "name": "gitspace",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": "调用任意工作区工具时，若未通过 --workspace-key 固定工作区，请优先在 workspace 参数中传入当前会话打开的工作区绝对路径（或任意子目录/.worktrees 路径，亦支持唯一目录名或 UUID）；服务端会自动将子目录归属到所属已登记工作区并在首次传入时锁定本会话，避免省略参数误命中其他工作区。先调用 workflow_guide_get 获取内置提示词，无需安装 Skill。创建仓库命令前读 gitspace-ops-commands 并先查重，明确传 temporary，单次验证用 true，长期复用用 false。用 workspace_list、workspace_overview、doc_config_get 核对范围。requirement_list 查重和选标签。requirement_create 分传正文、original_text 原话、image_paths 截图及 repos 分工。默认按工作区 workflow.mode（默认 lite）创建轻量需求（lightweight）；AI 应按工作量与复杂度评估：小改动、单点修复或日常优化保持轻量（可按需建树并用 requirement_set_state 流转）；多仓联动、跨模块重构、高风险变更或需正式审阅/核验/分轨交付时传 workflow=development + repos 或调用 requirement_plan_draft 升级为受管研发；只读调查用 investigation。对已立项的受管研发需求（new / active / review）需补充仓库时，调用 requirement_plan_draft 传入新增仓仅追加分工（不移除既有分工；策略关闭强制人工审核时自动生效，开启时引导桌面端点击「追加分工仓」确认）。检查 archive 与 plan（当生效策略 workflow.require_manual_project_approval=false 且条件完整时自动完成受管立项，开启时须人工确认；缺失或阻断项用 requirement_asset_attach 或 requirement_plan_draft 补齐）。业务规则变更用 requirement_version_record，AI 编码前后用 checkpoint_create，源码调查直接用 rg/git grep（不使用 CodeGraph）。提交、推送、CI/CD 审批、调查结案与人工验收仍须人工确认。",
                })
            }
            _ if !self.initialized => return err_reply(-32002, "Server not initialized"),
            "prompts/list" => json!({"prompts": GUIDES.iter().map(|(name,description,_)|
                json!({"name":name,"description":description,"arguments":[]})
            ).collect::<Vec<_>>()}),
            "prompts/get" => {
                let Some((_, _, content)) =
                    GUIDES.iter().find(|(name, _, _)| params["name"] == *name)
                else {
                    return err_reply(-32602, "Unknown prompt");
                };
                json!({"messages": [{"role":"user","content":{"type":"text","text":content}}]})
            }
            "tools/list" => {
                let tools: Vec<Value> = WORKSPACE_TOOLS.iter().map(|t| t.schema()).collect();
                json!({ "tools": tools })
            }
            "tools/call" => self.call_tool(params, handler),
            _ => return err_reply(-32601, "Method not found"),
        };
        Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }))
    }

    fn call_tool(&self, params: &Value, handler: &impl WorkspaceHandler) -> Value {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return tool_error("缺少工具名称");
        };
        let Some(spec) = WORKSPACE_TOOLS.iter().find(|t| t.name == name) else {
            return tool_error(format!("未知工具：{name}"));
        };
        let empty = Value::Object(Map::new());
        let args = params.get("arguments").unwrap_or(&empty);
        if let Err(msg) = spec.validate_args(args) {
            return tool_error(msg);
        }
        if name == "workflow_guide_get" {
            let topic = args["topic"].as_str().unwrap_or(INTAKE_NAME);
            let Some((_, _, content)) = GUIDES.iter().find(|(name, _, _)| topic == *name) else {
                return tool_error("未知指引，请查看 topic 参数列出的可用主题");
            };
            return json!({"content":[{"type":"text","text":content}], "isError":false});
        }
        match handler.invoke(self.client, name, args) {
            Ok(payload) => json!({
                "content": [{ "type": "text", "text": payload.to_string() }],
                "isError": false,
            }),
            Err(msg) => tool_error(msg),
        }
    }
}

fn tool_error(msg: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": msg.into() }],
        "isError": true,
    })
}

/// 读取全部已注册的工作区级工具名称（供文档与测试核验）。
pub fn tool_names() -> Vec<&'static str> {
    WORKSPACE_TOOLS.iter().map(|t| t.name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EchoHandler;
    impl WorkspaceHandler for EchoHandler {
        fn invoke(&self, _client: Uuid, name: &str, args: &Value) -> Result<Value, String> {
            Ok(json!({ "tool": name, "args": args }))
        }
    }

    #[test]
    fn initializes_lists_all_tools_and_validates_params() {
        let mut session = WorkspaceSession::new();
        let handler = EchoHandler;

        // 未初始化前禁止 tools/list
        let early = session.handle(
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            &handler,
        );
        assert_eq!(
            early.as_ref().and_then(|v| v["error"]["code"].as_i64()),
            Some(-32002)
        );

        // initialize 成功并协商协议版本
        let init = session.handle(
            &json!({
                "jsonrpc":"2.0",
                "id":2,
                "method":"initialize",
                "params":{
                    "protocolVersion":"2025-06-18",
                    "capabilities":{},
                    "clientInfo":{"name":"unit","version":"1.0"}
                }
            }),
            &handler,
        );
        assert_eq!(
            init.as_ref()
                .and_then(|v| v["result"]["protocolVersion"].as_str()),
            Some("2025-06-18")
        );

        // 通知不返回内容
        assert!(
            session
                .handle(
                    &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                    &handler
                )
                .is_none()
        );

        // 不支持 prompts 的客户端也可调用工具取得同一份提示词。
        let call = |method: &str, name: &str, session: &mut WorkspaceSession| {
            session
                .handle(
                    &json!({"jsonrpc":"2.0","id":7,"method":method,"params":{"name":name}}),
                    &handler,
                )
                .unwrap_or(Value::Null)["result"]
                .clone()
        };
        assert_eq!(
            call("prompts/list", "", &mut session)["prompts"][0]["name"],
            INTAKE_NAME
        );
        let guide = call("tools/call", "workflow_guide_get", &mut session);
        assert_eq!(guide["content"][0]["text"], INTAKE_GUIDE);
        assert_eq!(
            call("prompts/get", INTAKE_NAME, &mut session)["messages"][0]["content"]["text"],
            INTAKE_GUIDE
        );

        for (name, _, guide) in GUIDES {
            let reply = session.handle(&json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"workflow_guide_get","arguments":{"topic":name}}}),&handler);
            assert_eq!(
                reply.unwrap_or(Value::Null)["result"]["content"][0]["text"],
                *guide
            );
            assert_eq!(
                call("prompts/get", name, &mut session)["messages"][0]["content"]["text"],
                *guide
            );
        }

        // 工具表与实际注册项保持一致。
        let listed = session.handle(
            &json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
            &handler,
        );
        let count = listed
            .as_ref()
            .and_then(|v| v["result"]["tools"].as_array())
            .map(Vec::len);
        let names = tool_names();
        assert_eq!(count, Some(names.len()));
        assert_eq!(
            names
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            names.len()
        );
        assert!(names.contains(&"workflow_guide_get"));
        assert!(names.contains(&"cicd_change_plan"));
        assert!(!WorkspaceSession::is_write_tool("workflow_guide_get"));
        assert!(WorkspaceSession::is_write_tool("cicd_change_apply"));
        assert!(!WorkspaceSession::is_write_tool("cicd_change_plan"));
        assert!(WorkspaceSession::is_write_tool("requirement_set_tags"));
        assert!(WorkspaceSession::is_write_tool(
            "requirement_handoff_compact"
        ));
        assert!(WorkspaceSession::is_write_tool("requirement_asset_attach"));
        for ro in [
            "requirement_handoff_get",
            "git_sync_status",
            "git_diff_summary",
            "git_log_recent",
            "cicd_status",
            "cicd_run_logs",
            "workspace_refresh",
        ] {
            assert!(
                !WorkspaceSession::is_write_tool(ro),
                "{ro} should be read-only"
            );
        }
        // OptStrArray 允许空数组
        let empty_opt = session.handle(
            &json!({
                "jsonrpc":"2.0","id":99,"method":"tools/call",
                "params":{"name":"requirement_handoff_compact","arguments":{"req_id":"REQ-1","goal":"g","completed":[]}}
            }),
            &handler,
        );
        assert_eq!(
            empty_opt
                .as_ref()
                .and_then(|v| v["result"]["isError"].as_bool()),
            Some(false)
        );

        // 校验 Bool 与 IntRange 参数约束
        let bad_bool = session.handle(
            &json!({
                "jsonrpc":"2.0","id":30,"method":"tools/call",
                "params":{"name":"requirement_doc_upsert","arguments":{"req_id":"REQ-1","name":"方案","content":"ok","link_from_primary":"yes"}}
            }),
            &handler,
        );
        assert_eq!(
            bad_bool
                .as_ref()
                .and_then(|v| v["result"]["isError"].as_bool()),
            Some(true)
        );
        let bad_seq = session.handle(
            &json!({
                "jsonrpc":"2.0","id":31,"method":"tools/call",
                "params":{"name":"requirement_doc_upsert","arguments":{"req_id":"REQ-1","name":"方案","content":"ok","seq":10000}}
            }),
            &handler,
        );
        assert_eq!(
            bad_seq
                .as_ref()
                .and_then(|v| v["result"]["isError"].as_bool()),
            Some(true)
        );

        // 拒绝未知参数
        let bad_key = session.handle(
            &json!({
                "jsonrpc":"2.0","id":4,"method":"tools/call",
                "params":{"name":"workspace_list","arguments":{"extra":"x"}}
            }),
            &handler,
        );
        assert_eq!(
            bad_key
                .as_ref()
                .and_then(|v| v["result"]["isError"].as_bool()),
            Some(true)
        );

        // 拒绝缺少必填参数
        let missing = session.handle(
            &json!({
                "jsonrpc":"2.0","id":5,"method":"tools/call",
                "params":{"name":"requirement_create","arguments":{"title":"t"}}
            }),
            &handler,
        );
        assert_eq!(
            missing
                .as_ref()
                .and_then(|v| v["result"]["isError"].as_bool()),
            Some(true)
        );

        // 拒绝越界 limit
        let bad_limit = session.handle(
            &json!({
                "jsonrpc":"2.0","id":6,"method":"tools/call",
                "params":{"name":"doc_search","arguments":{"query":"abc","limit":99}}
            }),
            &handler,
        );
        assert_eq!(
            bad_limit
                .as_ref()
                .and_then(|v| v["result"]["isError"].as_bool()),
            Some(true)
        );

        // 拒绝超长普通字符串
        let long_str = "a".repeat(MAX_STR_LEN + 1);
        let too_long = session.handle(
            &json!({
                "jsonrpc":"2.0","id":7,"method":"tools/call",
                "params":{"name":"doc_search","arguments":{"query":long_str}}
            }),
            &handler,
        );
        assert_eq!(
            too_long
                .as_ref()
                .and_then(|v| v["result"]["isError"].as_bool()),
            Some(true)
        );

        // 合法调用正常分派
        let ok = session.handle(
            &json!({
                "jsonrpc":"2.0","id":8,"method":"tools/call",
                "params":{"name":"doc_search","arguments":{"query":"架构","limit":10}}
            }),
            &handler,
        );
        assert_eq!(
            ok.as_ref().and_then(|v| v["result"]["isError"].as_bool()),
            Some(false)
        );
        assert_eq!(
            WorkspaceSession::command(&json!({
                "method":"tools/call","params":{"name":"worktree_create"}
            })),
            "worktree_create"
        );
        assert!(WorkspaceSession::is_write_tool("worktree_create"));
        assert!(WorkspaceSession::is_write_tool("ops_command_upsert"));
        assert!(WorkspaceSession::is_write_tool("ops_command_run"));
        assert!(!WorkspaceSession::is_write_tool("ops_command_list"));
        assert!(!WorkspaceSession::is_write_tool("workspace_list"));

        // 拒绝空 args 数组或非字符串元素
        let empty_args = session.handle(
            &json!({
                "jsonrpc":"2.0","id":9,"method":"tools/call",
                "params":{"name":"ops_command_upsert","arguments":{"name":"build","kind":"compile","args":[]}}
            }),
            &handler,
        );
        assert_eq!(
            empty_args
                .as_ref()
                .and_then(|v| v["result"]["isError"].as_bool()),
            Some(true)
        );
        let non_str_args = session.handle(
            &json!({
                "jsonrpc":"2.0","id":10,"method":"tools/call",
                "params":{"name":"ops_command_upsert","arguments":{"name":"build","kind":"compile","args":["mvn", 123]}}
            }),
            &handler,
        );
        assert_eq!(
            non_str_args
                .as_ref()
                .and_then(|v| v["result"]["isError"].as_bool()),
            Some(true)
        );

        // 拒绝越界 timeout_secs
        let bad_timeout = session.handle(
            &json!({
                "jsonrpc":"2.0","id":11,"method":"tools/call",
                "params":{"name":"ops_command_run","arguments":{"key":"job.compile","timeout_secs":999}}
            }),
            &handler,
        );
        assert_eq!(
            bad_timeout
                .as_ref()
                .and_then(|v| v["result"]["isError"].as_bool()),
            Some(true)
        );
    }

    #[test]
    fn roots_capability_protocol_helpers_and_schema_hints() {
        let handler = EchoHandler;

        // 无 roots 能力或为 null 时视为不支持
        let mut s_none = WorkspaceSession::new();
        let _ = s_none.handle(
            &json!({
                "jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":"2025-06-18","capabilities":{"roots":null}}
            }),
            &handler,
        );
        assert!(!s_none.client_supports_roots());

        // 声明 roots 对象时识别为支持，且 instructions/schema 携带绝对路径与子目录归属引导
        let mut s = WorkspaceSession::new();
        let init = s.handle(
            &json!({
                "jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":"2025-06-18","capabilities":{"roots":{"listChanged":true}}}
            }),
            &handler,
        );
        assert!(s.client_supports_roots());
        let instructions = init
            .as_ref()
            .and_then(|v| v["result"]["instructions"].as_str())
            .unwrap_or("");
        assert!(instructions.contains("workspace 参数"));
        assert!(instructions.contains(".worktrees"));

        let init_notif = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert!(WorkspaceSession::is_initialized_notification(&init_notif));
        assert!(s.handle(&init_notif, &handler).is_none());

        let changed_notif = json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"});
        assert!(WorkspaceSession::is_roots_list_changed_notification(
            &changed_notif
        ));
        assert_eq!(
            WorkspaceSession::command(&changed_notif),
            "roots/list_changed"
        );
        assert!(s.handle(&changed_notif, &handler).is_none());

        let listed = s.handle(
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            &handler,
        );
        let overview_desc = listed
            .as_ref()
            .and_then(|v| v["result"]["tools"].as_array())
            .and_then(|arr| arr.iter().find(|t| t["name"] == "workspace_overview"))
            .and_then(|t| t["inputSchema"]["properties"]["workspace"]["description"].as_str())
            .unwrap_or("");
        assert!(overview_desc.contains("绝对路径"));
        assert!(overview_desc.contains("自动归属"));

        // 构造 roots/list 请求并解析正常响应 / 忽略无关 ID / 解析错误响应
        let (req_id, req) = s.build_roots_list_request();
        assert_eq!(req["method"], "roots/list");
        assert_eq!(req["id"], req_id);

        let unrelated = json!({"jsonrpc":"2.0","id":"other-id","result":{"roots":[]}});
        assert!(WorkspaceSession::is_server_response(&unrelated));
        assert!(s.parse_roots_response(&unrelated).is_none());

        let ok_resp = json!({
            "jsonrpc":"2.0",
            "id":req_id,
            "result":{"roots":[{"uri":"file:///tmp/ws-a","name":"ws-a"},{"uri":"file:///tmp/ws-a/sub"}]}
        });
        assert_eq!(
            s.parse_roots_response(&ok_resp),
            Some(Ok(vec![
                "file:///tmp/ws-a".to_owned(),
                "file:///tmp/ws-a/sub".to_owned()
            ]))
        );
        // 消费后重复同 ID 响应被忽略
        assert!(s.parse_roots_response(&ok_resp).is_none());

        let (req_id2, _) = s.build_roots_list_request();
        let err_resp = json!({
            "jsonrpc":"2.0",
            "id":req_id2,
            "error":{"code":-32601,"message":"roots unsupported"}
        });
        assert_eq!(
            s.parse_roots_response(&err_resp),
            Some(Err("roots unsupported".to_owned()))
        );
    }
}
