//! Markdown 主记录的格式、身份和条件编辑。只处理传入的文本，不访问文件系统。

mod drift;
pub use drift::{
    DriftKind, DriftSeverity, DriftWarning, RepoWorktreeFact, detect_drift,
    extract_requirement_from_worktree, matches_requirement_id,
};
mod frontmatter;
mod lifecycle;
pub use lifecycle::{
    GovernanceMode, HumanAcceptanceState, LifecycleInput, MachineVerdict, RepoExecutionState,
    StageKind, StageLedger, StageNode, StageStatus, project_lifecycle, requirement_state_label,
};
mod markdown_ast;
pub use markdown_ast::{
    CalloutTone, InlineImage, InlineLink, InlineStyle, InlineText, ListItemBlock, MarkdownBlock,
    MarkdownDoc, TableAlign, parse_markdown_doc,
};
mod query;
pub use query::{
    RequirementCounts, WorkBucket, WorkGroupBy, WorkItemMeta, WorkQuery, WorkQueueFilter,
    WorkViewMode, WorktreeActivityFilter, classify_requirement_bucket, classify_work_item,
    is_ready_blocked, matches_query,
};
mod rounds;
pub use rounds::{Frozen, Origin};
mod structure;
pub use structure::{
    EmbeddedImage, HeadingAnchor, ParsedStructure, RichLink, SectionChunk, extract_script_links,
    extract_structure, normalize_heading_slug, preview_quick_fix,
};
mod work;
pub use work::{Assignment, Closure, Project, ProjectApproval, Workflow};
#[cfg(test)]
mod tests;

use crate::WorkspaceKey;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

/// 工作区自动识别项目文档使用的内部虚拟前缀。
pub const PROJECT_PREFIX: &str = "@project";

/// 工作区手动加入的额外文档目录使用的内部虚拟前缀。
pub const EXTRA_PREFIX: &str = "@extra";

/// 默认支持作为一等文档保存、检索与高亮预览的脚本/文本扩展名（小写、无点）。
pub const DEFAULT_SCRIPT_EXTENSIONS: &[&str] = &[
    "sql", "sh", "bash", "zsh", "py", "yaml", "yml", "toml", "http",
];

/// 支持作为一等只读预览文档识别与安全解析的纯图片扩展名（小写、无点）。
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp", "ico", "svg"];

/// 设置页供用户按需勾选的额外脚本/文本扩展名预设（默认不自动启用，避免误索引工程源码与配置）。
pub const EXTRA_SCRIPT_EXTENSION_PRESETS: &[&str] = &[
    "json",
    "xml",
    "txt",
    "properties",
    "js",
    "ts",
    "groovy",
    "ini",
    "conf",
];

/// 默认跳过的构建产物、依赖缓存与归档目录名（可通过 `use_default_excludes` 关闭）。
pub const DEFAULT_EXCLUDE_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "target",
    "dist",
    "build",
    "产出物",
    "artifacts",
    "releases",
    "logs",
    "surefire-reports",
    ".pnpm",
    ".next",
    ".nuxt",
    "unpackage",
    "coverage",
    "__pycache__",
];

/// 单次文档库扫描的最大安全文件数上限，防止超大目录拖垮启动与内存。
pub const MAX_VAULT_SCAN_FILES: usize = 10_000;

/// 判断逻辑路径是否属于工作区手动加入的额外文档目录（以 `@extra/` 开头）。
pub fn is_extra_path(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Normal(name)) if name == EXTRA_PREFIX
    )
}

/// 剥离 `@extra/<id>/` 虚拟前缀，返回 `(目录配置ID, 相对路径)`。
pub fn parse_extra_path(path: &Path) -> Option<(&str, &Path)> {
    let rest = path.strip_prefix(EXTRA_PREFIX).ok()?;
    let mut comps = rest.components();
    let id = match comps.next()? {
        Component::Normal(name) => name.to_str()?,
        _ => return None,
    };
    let rel = comps.as_path();
    if id.is_empty() || rel.as_os_str().is_empty() {
        return None;
    }
    Some((id, rel))
}

/// 拦截常见凭据与私钥文件名，避免脚本/额外目录索引泄露敏感内容。
pub fn is_sensitive_doc_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower == ".env"
        || lower.starts_with(".env.")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.ends_with(".jks")
        || lower.ends_with(".secret")
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
}

/// 解析文件名开头的数字编号前缀（如 `01-设计.md` → `Some(1)`、`03_清理.sql` → `Some(3)`）。
pub fn parse_numeric_prefix(filename: &str) -> Option<u32> {
    let bytes = filename.as_bytes();
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 6 {
        return None;
    }
    // 后面必须紧跟常见分隔符或结束（排除 `2026年总结.md` 之类无分隔纯年份标题误判）。
    if let Some(&sep) = bytes.get(digits)
        && !matches!(sep, b'-' | b'_' | b'.' | b' ')
    {
        return None;
    }
    filename[..digits].parse::<u32>().ok()
}

/// 会话/需求目录内的预设文档槽位定义。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionDocSlot {
    /// 槽位稳定键名（如 `design`、`sql_fix`）。
    pub key: String,
    /// 默认文件名主体（如 `调研分析`、`存量清理`）。
    pub name: String,
    /// 扩展名（小写、无点，如 `md`、`sql`、`sh`）。
    pub extension: String,
    /// 可选固定序号（留空按当前目录自动递增）。
    pub seq: Option<u16>,
    /// 创建新需求时是否自动生成该槽位文件。
    pub auto_create: bool,
    /// 自动生成时的默认正文模板（脚本原样写入）。
    pub template: String,
}

/// 需求/会话目录化与数字编号前缀配置。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionDocsConfig {
    /// 是否启用需求目录编号子文档约定。
    pub enabled: bool,
    /// 数字编号前缀零填充位数（1..=4，默认 2 → `01`）。
    pub number_width: u8,
    /// 自动递增的起始编号（0..=100，默认 1）。
    pub start_index: u16,
    /// 编号与名称之间的分隔符（默认 `-`）。
    pub separator: String,
    /// 需求目录即便只有单篇主记录时也常显目录节点，方便一键添加子文档与脚本。
    pub always_show_folder: bool,
    /// 可选预设子文档/脚本槽位清单。
    pub slots: Vec<SessionDocSlot>,
}

impl Default for SessionDocsConfig {
    /// 通用默认：启用数字编号（两位零填充，从 `01-` 开始），目录常显。
    fn default() -> Self {
        Self {
            enabled: true,
            number_width: 2,
            start_index: 1,
            separator: "-".into(),
            always_show_folder: true,
            slots: Vec::new(),
        }
    }
}

impl SessionDocsConfig {
    /// 按配置格式化数字编号前缀（如 `01-`）。
    pub fn format_prefix(&self, seq: u16) -> String {
        let width = usize::from(self.number_width.clamp(1, 4));
        format!("{seq:0width$}{}", self.separator)
    }

    /// 按数字编号、名称与扩展名生成安全文件名；若 `name` 已带数字前缀则不重复添加。
    pub fn format_filename(&self, seq: u16, name: &str, ext: &str) -> Result<String, String> {
        let clean_ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        if !valid_extension(&clean_ext) {
            return Err(format!("不支持的文件扩展名：{ext}"));
        }
        let raw_name = name.trim();
        let without_ext = raw_name
            .strip_suffix(&format!(".{clean_ext}"))
            .unwrap_or(raw_name)
            .trim();
        let sanitized: String = without_ext
            .chars()
            .filter(|c| !c.is_control() && !"/\\:*?\"<>|#[]^".contains(*c))
            .collect::<String>()
            .trim()
            .trim_end_matches('.')
            .to_owned();
        if sanitized.is_empty() {
            return Err("文档名称不能为空或仅含非法字符".into());
        }
        let filename = if !self.enabled || parse_numeric_prefix(&sanitized).is_some() {
            format!("{sanitized}.{clean_ext}")
        } else {
            format!("{}{sanitized}.{clean_ext}", self.format_prefix(seq))
        };
        if !safe_name(&filename) {
            return Err(format!("生成的文件名不合法：{filename}"));
        }
        Ok(filename)
    }
}

/// 手动加入文档库的额外目录（工作区相对路径或本机绝对路径）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtraDocDir {
    /// 稳定配置 ID（仅允许 ASCII 字母、数字、`-`、`_`）。
    pub id: String,
    /// 左侧目录树展示名。
    pub label: String,
    /// 目录路径（相对工作区根或绝对路径）。
    pub path: String,
    /// 是否允许通过文档库/MCP 在此目录下新建与编辑文件（默认只读）。
    pub writable: bool,
    /// 是否在文档库中扫描并显示该目录（默认显示）。
    pub visible: bool,
    /// 可选自定义扩展名白名单（留空时沿用 Markdown + 全局脚本扩展名）。
    pub extensions: Vec<String>,
}

/// 文档内容格式：区分 Markdown、脚本/配置文本与只读纯图片。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DocFormat {
    /// 标准 Markdown 文档。
    #[default]
    Markdown,
    /// 脚本或结构化文本文件（携带小写无点扩展名，如 `sql`、`sh`）。
    Script(String),
    /// 纯图片文件（携带小写无点扩展名，如 `png`、`svg`），仅支持只读预览。
    Image(String),
}

impl DocFormat {
    /// 是否为 Markdown 格式。
    pub fn is_markdown(&self) -> bool {
        matches!(self, Self::Markdown)
    }

    /// 是否为脚本/文本格式。
    pub fn is_script(&self) -> bool {
        matches!(self, Self::Script(_))
    }

    /// 是否为纯图片格式。
    pub fn is_image(&self) -> bool {
        matches!(self, Self::Image(_))
    }

    /// 返回脚本文档的小写扩展名。
    pub fn script_ext(&self) -> Option<&str> {
        match self {
            Self::Script(ext) => Some(ext.as_str()),
            Self::Markdown | Self::Image(_) => None,
        }
    }

    /// 返回纯图片文档的小写扩展名。
    pub fn image_ext(&self) -> Option<&str> {
        match self {
            Self::Image(ext) => Some(ext.as_str()),
            Self::Markdown | Self::Script(_) => None,
        }
    }

    /// 返回文件对应的展示短标签（如 `SQL`、`SH`、`PNG`、`SVG`）。
    pub fn badge_label(&self) -> String {
        match self {
            Self::Markdown => "MD".into(),
            Self::Script(ext) | Self::Image(ext) => ext.to_ascii_uppercase(),
        }
    }
}

/// 校验单个文件扩展名（1..=16 位 ASCII 字母或数字）。
pub fn valid_extension(ext: &str) -> bool {
    !ext.is_empty() && ext.len() <= 16 && ext.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// 校验相对路径每一段均满足 `safe_name`。
fn safe_relative_path(raw: &str) -> bool {
    let trimmed = raw.trim().trim_matches('/');
    !trimmed.is_empty()
        && trimmed.len() <= 240
        && !trimmed.starts_with('/')
        && !trimmed.contains('\\')
        && trimmed.split('/').all(safe_name)
}

/// 校验隐藏目录匹配规则（允许单段名、相对路径或 `@root:` / `@project/` / `@extra/` 虚拟键）。
fn safe_hidden_rule(raw: &str) -> bool {
    let s = raw.trim().trim_matches('/');
    if s.is_empty() || s.len() > 240 || s.contains('\\') || s.chars().any(char::is_control) {
        return false;
    }
    if matches!(s, "@root:project" | "@root:vault") {
        return true;
    }
    if let Some(rest) = s.strip_prefix("@root:extra:") {
        return valid_id(rest);
    }
    if let Some(rest) = s.strip_prefix("@project/") {
        return safe_relative_path(rest);
    }
    if let Some(rest) = s.strip_prefix("@extra/") {
        return safe_relative_path(rest);
    }
    safe_relative_path(s)
}

/// 默认返回 `true`，供 serde 字段默认值使用。
const fn default_true() -> bool {
    true
}

/// 工作区与仓库内默认识别为项目/架构文档的常见目录名（不区分 ASCII 大小写）。
pub const DEFAULT_PROJECT_DOC_DIRS: &[&str] = &[
    "docs",
    "doc",
    "documentation",
    "architecture",
    "arch",
    "adr",
    "adrs",
    "design",
    "designs",
    "spec",
    "specs",
    "rfc",
    "rfcs",
    "wiki",
    "guides",
    "guide",
    "文档",
    "架构",
    "设计",
    "规范",
];

/// 判断逻辑路径是否属于工作区自动识别的项目文档（以 `@project/` 开头）。
pub fn is_project_path(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Normal(name)) if name == PROJECT_PREFIX
    )
}

/// 剥离 `@project/` 虚拟前缀，返回相对于工作区根的实际路径。
pub fn strip_project_prefix(path: &Path) -> Option<&Path> {
    path.strip_prefix(PROJECT_PREFIX).ok()
}

/// 文档物理来源域（决定目录树分组与只读边界，不与 `Kind` 混用）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DocOrigin {
    /// 文档库内可写知识正文（默认 `knowledge/知识/` 及文档库根下普通笔记）。
    VaultKnowledge,
    /// 需求主记录（`knowledge/需求/<YYYY>/[MM/]<id>__<slug>/需求.md`）。
    VaultRequirement,
    /// 需求会话目录内的子文档、脚本、`原始需求.md` 或 `handoff.md`。
    VaultSessionArtifact {
        /// 所属需求 ID。
        req_id: String,
    },
    /// 用户显式挂载的额外文档目录（保留独立读写开关）。
    ExtraDir {
        /// 额外目录稳定配置 ID。
        id: String,
        /// 是否允许经文档库或 MCP 写入。
        writable: bool,
    },
    /// 自动识别的工作区根或仓库内项目/架构文档（强制只读）。
    ProjectReadOnly {
        /// 相对于工作区根的仓库路径（根仓为 `.`）。
        repo_rel: PathBuf,
        /// 文档通用角色（架构 / 规范 / 常规）。
        #[serde(skip)]
        role: ProjectRole,
    },
}

impl DocOrigin {
    /// 返回稳定的分类键名，供索引与 MCP 过滤使用。
    pub fn key(&self) -> &'static str {
        match self {
            Self::VaultKnowledge => "knowledge",
            Self::VaultRequirement => "requirement",
            Self::VaultSessionArtifact { .. } => "session",
            Self::ExtraDir { .. } => "extra",
            Self::ProjectReadOnly { .. } => "project",
        }
    }

    /// 返回面向界面的简短中文来源标签。
    pub fn label(&self) -> &'static str {
        match self {
            Self::VaultKnowledge => "知识库",
            Self::VaultRequirement => "需求文档",
            Self::VaultSessionArtifact { .. } => "会话产物",
            Self::ExtraDir { writable: true, .. } => "挂载目录 · 可写",
            Self::ExtraDir {
                writable: false, ..
            } => "挂载目录 · 只读",
            Self::ProjectReadOnly { .. } => "项目与架构 · 只读",
        }
    }
}

/// 文档处于只读状态的具体原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadOnlyReason {
    /// 工作区/仓库自动发现的项目与架构文档，禁止静默修改。
    ProjectDiscovery,
    /// 额外挂载目录配置为只读。
    ExtraDirReadOnly,
    /// 非 Markdown 脚本文档不支持 YAML Frontmatter 属性写入。
    NonMarkdownMetadata,
    /// 原始诉求在需求会话中仅可通过专用接口追加。
    OriginalArchive,
    /// 纯图片文件仅提供只读预览，不支持文本编辑。
    ImageAsset,
}

/// 受管需求文档处于冻结状态的具体原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrozenReason {
    /// 受管研发需求已完成交付。
    ManagedRequirementDone,
    /// 受管调查需求已确认结案。
    ManagedRequirementClosed,
}

/// 统一写权限真相源（领域、应用、MCP 与桌面 UI 共享同一判定）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "policy", content = "reason", rename_all = "snake_case")]
pub enum WritePolicy {
    /// 允许经 CAS 与受管字段守卫条件写回。
    Writable,
    /// 强制只读，拒绝写入。
    ReadOnly(ReadOnlyReason),
    /// 受管轮次已冻结，拒绝通用编辑。
    Frozen(FrozenReason),
}

impl WritePolicy {
    /// 是否允许通过文档库/MCP 写入正文。
    pub fn is_writable(self) -> bool {
        matches!(self, Self::Writable)
    }

    /// 是否处于只读或冻结状态。
    pub fn is_readonly(self) -> bool {
        !self.is_writable()
    }

    /// 返回面向用户或 AI 的可读原因说明。
    pub fn reason_text(self) -> &'static str {
        match self {
            Self::Writable => "可编辑",
            Self::ReadOnly(ReadOnlyReason::ProjectDiscovery) => {
                "项目文档为只读自动识别，请通过源码仓库或外部编辑器修改"
            }
            Self::ReadOnly(ReadOnlyReason::ExtraDirReadOnly) => {
                "该额外挂载目录已设为只读，禁止写入"
            }
            Self::ReadOnly(ReadOnlyReason::OriginalArchive) => {
                "原始需求只可追加，请使用「追加原始需求 / 图片」或 requirement_asset_attach"
            }
            Self::ReadOnly(ReadOnlyReason::NonMarkdownMetadata) => {
                "非 Markdown 脚本文档不支持写入 Frontmatter 属性"
            }
            Self::ReadOnly(ReadOnlyReason::ImageAsset) => "图片文件为只读预览，不支持文本编辑",
            Self::Frozen(FrozenReason::ManagedRequirementDone) => {
                "已完成轮次已冻结，不能用通用文档编辑覆盖"
            }
            Self::Frozen(FrozenReason::ManagedRequirementClosed) => "已结案的受管需求不可直接修改",
        }
    }
}

/// 健康诊断严重级别。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthSeverity {
    /// 提示性信息（如跳过超大文件或孤立笔记）。
    Info,
    /// 规范或引用告警（不阻断全库索引）。
    Warning,
    /// 严重错误（需人工核对）。
    Error,
}

/// 健康诊断类型码。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthCode {
    /// 正文缺少一级标题。
    MissingH1,
    /// 正文存在多个一级标题。
    MultipleH1,
    /// 存在无法解析或语法异常的内部引用。
    BrokenLink,
    /// 知识文档既无出链也无反链。
    OrphanDocument,
    /// 文档缺少显式标题。
    MissingTitle,
    /// 需求目录名与 `id__slug` 不一致。
    FolderSlugMismatch,
    /// 扫描时安全跳过了符号链接。
    SymlinkSkipped,
    /// 扫描时跳过了超大或二进制文件。
    SkippedLargeOrBinary,
}

/// 面向诊断面板与一键修复建议的修复动作。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum QuickFixKind {
    /// 在正文起始处补齐 `# 标题`。
    InsertH1,
    /// 将多余的一级标题降级为二级标题。
    DemoteExtraH1,
    /// 将失效双链目标替换为候选目标。
    ReplaceWikiTarget {
        /// 原失效目标文本。
        from: String,
        /// 建议替换的目标文本。
        to: String,
    },
    /// 基于断链目标新建知识文档。
    CreateMissingDoc {
        /// 目标文档名或路径。
        target: String,
    },
}

/// 单条非阻断文档健康诊断项。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthDiagnostic {
    /// 严重级别。
    pub severity: HealthSeverity,
    /// 诊断类型码。
    pub code: HealthCode,
    /// 面向用户的说明文案。
    pub message: String,
    /// 可选关联行号（1-based，相对全文）。
    pub line: Option<usize>,
    /// 可选关联目标（如断链原文本）。
    pub target: Option<String>,
    /// 可选一键修复建议（预览确认后才写盘）。
    pub fixes: Vec<QuickFixKind>,
}

/// 结构化 Frontmatter 属性补丁（仅允许安全字段与自定义属性，拒绝改写受管字段）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontmatterPatch {
    /// 可选修改文档标题。
    pub title: Option<String>,
    /// 可选替换业务标签列表（空数组清除）。
    pub tags: Option<Vec<String>>,
    /// 可选替换别名列表（空数组清除）。
    pub aliases: Option<Vec<String>>,
    /// 可选新增或更新的自定义顶层属性（标量或字符串列表）。
    pub set_custom: BTreeMap<String, serde_json::Value>,
    /// 可选移除的自定义顶层属性键名。
    pub remove_custom: Vec<String>,
}

impl FrontmatterPatch {
    /// 从用户输入文本解析自定义属性值（支持布尔、整数、浮点、`[a, b]` 列表或普通字符串），
    /// 避免上层视图直接依赖 `serde_json`。
    pub fn set_custom_text(&mut self, key: String, raw: &str) {
        let trimmed = raw.trim();
        let value = if trimmed.eq_ignore_ascii_case("true") {
            serde_json::Value::Bool(true)
        } else if trimmed.eq_ignore_ascii_case("false") {
            serde_json::Value::Bool(false)
        } else if let Ok(n) = trimmed.parse::<i64>() {
            serde_json::Value::Number(n.into())
        } else if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let items: Vec<serde_json::Value> = inner
                .split([',', '，'])
                .map(|s| s.trim().trim_matches('"').trim_matches('\''))
                .filter(|s| !s.is_empty())
                .map(|s| serde_json::Value::String(s.to_owned()))
                .collect();
            serde_json::Value::Array(items)
        } else {
            serde_json::Value::String(trimmed.to_owned())
        };
        self.set_custom.insert(key, value);
    }
}

/// 项目文档在导航与徽章中的通用角色分类。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProjectRole {
    /// 架构、设计、ADR、RFC 类文档。
    Architecture,
    /// 需求规格、工程规范、协作约定类文档。
    Spec,
    /// 其余项目入口、实施与说明文档。
    #[default]
    General,
}

/// 按相对路径与标题关键字识别通用项目文档角色（零客户硬编码）。
pub fn project_role(path: &Path, title: &str) -> ProjectRole {
    let rel = strip_project_prefix(path).unwrap_or(path);
    let rel_lower = rel.to_string_lossy().to_lowercase();
    let title_lower = title.to_lowercase();
    let has_any = |keys: &[&str]| {
        keys.iter()
            .any(|k| rel_lower.contains(k) || title_lower.contains(k))
    };
    if has_any(&[
        "architecture",
        "arch",
        "adr",
        "design",
        "rfc",
        "架构",
        "设计",
    ]) {
        ProjectRole::Architecture
    } else if has_any(&[
        "spec",
        "agents",
        "claude",
        "contributing",
        "convention",
        "norm",
        "rule",
        "规格",
        "规范",
        "约定",
    ]) {
        ProjectRole::Spec
    } else {
        ProjectRole::General
    }
}

/// 独立文档根下的命名约定。映射只改变已知属性的名称，不决定业务权限。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layout {
    /// 需求子目录。
    pub requirements: String,
    /// 知识子目录。
    pub knowledge: String,
    /// 需求主文件名。
    pub primary: String,
    /// 按需建立的批注文档名。
    pub review: String,
    /// 逻辑属性到物理键名的单项覆盖。
    pub fields: BTreeMap<String, String>,
    /// 新建需求 ID 建议前缀（如 `REQ`）。留空不自动加前缀。
    #[serde(default)]
    pub id_prefix: String,
    /// 需求目录或知识文件命名模板（留空默认 `{id}__{slug}`，须含 `{id}`）。
    #[serde(default)]
    pub folder_pattern: String,
    /// 归档子目录名（留空默认 `归档`）。
    #[serde(default)]
    pub archive_dir: String,
    /// 新建需求文档的默认 Markdown 正文模板。
    #[serde(default)]
    pub requirement_template: String,
    /// 新建知识文档的默认 Markdown 正文模板。
    #[serde(default)]
    pub knowledge_template: String,
    /// 额外识别的项目文档目录名（位于工作区根或已登记仓根下，留空沿用内置通用目录集）。
    #[serde(default)]
    pub project_dirs: Vec<String>,
    /// 索引遍历时跳过的一级或多级目录名（与默认排除集按 `use_default_excludes` 合并）。
    #[serde(default)]
    pub exclude_dirs: Vec<String>,
    /// 是否启用内置默认排除目录集（`DEFAULT_EXCLUDE_DIRS`，默认 `true`）。
    #[serde(default = "default_true")]
    pub use_default_excludes: bool,
    /// 新建需求是否按 `YYYY/MM/<id>__<slug>/需求.md` 按月归档（默认 `false` 保持兼容）。
    #[serde(default)]
    pub group_by_month: bool,
    /// 是否自动发现并显示工作区/仓库项目文档（默认 `true`）。
    #[serde(default = "default_true")]
    pub show_project_docs: bool,
    /// 视图默认隐藏的目录名或相对路径（可通过界面眼睛按钮一键切换显示）。
    #[serde(default)]
    pub hidden_dirs: Vec<String>,
    /// 手动加入文档库的额外目录列表（支持工作区相对路径或外部目录）。
    #[serde(default)]
    pub extra_dirs: Vec<ExtraDocDir>,
    /// 是否启用 SQL/Shell/JSON 等脚本作为一等文档保存、检索与高亮预览（默认 `true`）。
    #[serde(default = "default_true")]
    pub enable_script_docs: bool,
    /// 自定义脚本扩展名列表（留空时沿用 `DEFAULT_SCRIPT_EXTENSIONS`）。
    #[serde(default)]
    pub script_extensions: Vec<String>,
    /// 需求/会话目录化与数字编号前缀配置。
    #[serde(default)]
    pub session_docs: SessionDocsConfig,
}

impl Default for Layout {
    /// 通用预设。版本由本区文档绑定持有。
    fn default() -> Self {
        Self {
            requirements: "需求".into(),
            knowledge: "知识".into(),
            primary: "需求.md".into(),
            review: "review-notes.md".into(),
            fields: BTreeMap::new(),
            id_prefix: String::new(),
            folder_pattern: String::new(),
            archive_dir: String::new(),
            requirement_template: String::new(),
            knowledge_template: String::new(),
            project_dirs: Vec::new(),
            exclude_dirs: Vec::new(),
            use_default_excludes: true,
            group_by_month: false,
            show_project_docs: true,
            hidden_dirs: Vec::new(),
            extra_dirs: Vec::new(),
            enable_script_docs: true,
            script_extensions: Vec::new(),
            session_docs: SessionDocsConfig::default(),
        }
    }
}

/// 一个需求只能有一份主记录，知识文档独立保存。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// 有业务状态、轮次与简称的需求文档。
    Requirement,
    /// 仅有身份、标题和关系的知识文档。
    Knowledge,
    /// 从工作区或已登记仓库自动识别的项目与架构文档（只读投影）。
    Project,
}

/// 根目录和简称都是单段文件名，禁止把配置扩展为路径。
fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 160
        && !name.starts_with('.')
        && name.trim() == name
        && !name.ends_with('.')
        && !name
            .chars()
            .any(|c| c.is_control() || "/\\:*?\"<>|#[]^".contains(c))
}

/// 验证外部输入的稳定文档标识。禁止分隔符、路径与锚点。
fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 80
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
}

impl Layout {
    /// 解析映射后的属性名。
    pub fn field<'a>(&'a self, key: &'a str) -> &'a str {
        self.fields.get(key).map(String::as_str).unwrap_or(key)
    }

    /// 判断目录名是否属于内置或自定义的项目文档目录。
    pub fn is_project_doc_dir(&self, name: &str) -> bool {
        DEFAULT_PROJECT_DOC_DIRS
            .iter()
            .any(|d| d.eq_ignore_ascii_case(name))
            || self
                .project_dirs
                .iter()
                .any(|d| d.eq_ignore_ascii_case(name))
    }

    /// 返回当前生效的排除目录列表（按 `use_default_excludes` 决定是否合并默认排除集并去重）。
    pub fn effective_exclude_dirs(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        let iter_defaults = if self.use_default_excludes {
            DEFAULT_EXCLUDE_DIRS
        } else {
            &[]
        };
        for raw in iter_defaults
            .iter()
            .copied()
            .chain(self.exclude_dirs.iter().map(String::as_str))
        {
            let trimmed = raw.trim().trim_matches('/');
            if trimmed.is_empty() {
                continue;
            }
            if seen.insert(trimmed.to_lowercase()) {
                out.push(trimmed.to_owned());
            }
        }
        out
    }

    /// 判断目录名是否在文档库生效排除列表中（大小写不敏感）。
    pub fn is_excluded_dir(&self, name: &str) -> bool {
        self.effective_exclude_dirs()
            .iter()
            .any(|d| !d.contains('/') && d.eq_ignore_ascii_case(name))
    }

    /// 判断相对路径或其任一目录段是否命中生效排除目录规则（大小写不敏感）。
    pub fn is_excluded_path(&self, rel: &Path) -> bool {
        let excludes = self.effective_exclude_dirs();
        if excludes.is_empty() {
            return false;
        }
        let rel_norm = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => s.to_str(),
                _ => None,
            })
            .collect::<Vec<_>>();
        let joined = rel_norm.join("/").to_lowercase();
        for raw in &excludes {
            let rule = raw.trim().trim_matches('/').to_lowercase();
            if rule.is_empty() {
                continue;
            }
            if rule.contains('/') {
                if joined == rule || joined.starts_with(&format!("{rule}/")) {
                    return true;
                }
            } else if rel_norm.iter().any(|seg| seg.eq_ignore_ascii_case(&rule)) {
                return true;
            }
        }
        false
    }

    /// 判断目录节点键或相对路径是否命中 `hidden_dirs`（大小写不敏感）。
    pub fn is_hidden_path(&self, key_or_rel: &str) -> bool {
        if self.hidden_dirs.is_empty() {
            return false;
        }
        let candidate = key_or_rel.trim().trim_matches('/').to_lowercase();
        if candidate.is_empty() {
            return false;
        }
        let stripped = candidate
            .strip_prefix("@root:project/")
            .or_else(|| candidate.strip_prefix("@root:vault/"))
            .unwrap_or(&candidate);
        let segs: Vec<&str> = stripped.split('/').filter(|s| !s.is_empty()).collect();
        for raw in &self.hidden_dirs {
            let rule = raw.trim().trim_matches('/').to_lowercase();
            if rule.is_empty() {
                continue;
            }
            if rule.starts_with("@root:") {
                if candidate == rule || candidate.starts_with(&format!("{rule}/")) {
                    return true;
                }
                continue;
            }
            if rule.contains('/') {
                let norm_rule = rule
                    .strip_prefix("@project/")
                    .or_else(|| rule.strip_prefix("@root:project/"))
                    .or_else(|| rule.strip_prefix("@root:vault/"))
                    .unwrap_or(&rule);
                if stripped == norm_rule || stripped.starts_with(&format!("{norm_rule}/")) {
                    return true;
                }
            } else if segs.iter().any(|seg| *seg == rule) {
                return true;
            }
        }
        false
    }

    /// 返回当前生效的脚本扩展名列表（全部小写、去重、无点）。
    pub fn effective_script_extensions(&self) -> Vec<String> {
        let source: Vec<String> = if self.script_extensions.is_empty() {
            DEFAULT_SCRIPT_EXTENSIONS
                .iter()
                .map(|s| (*s).to_owned())
                .collect()
        } else {
            self.script_extensions
                .iter()
                .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|s| !s.is_empty() && !matches!(s.as_str(), "md" | "markdown"))
                .collect()
        };
        let mut uniq = BTreeSet::new();
        for ext in source {
            uniq.insert(ext);
        }
        uniq.into_iter().collect()
    }

    /// 按配置ID查找已登记的额外文档目录。
    pub fn extra_dir(&self, id: &str) -> Option<&ExtraDocDir> {
        self.extra_dirs.iter().find(|d| d.id == id)
    }

    /// 根据逻辑路径判断文档格式（Markdown、只读图片或启用的脚本），敏感文件名始终返回 `None`。
    pub fn doc_format(&self, path: &Path) -> Option<DocFormat> {
        if is_sensitive_doc_name(path) {
            return None;
        }
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if matches!(ext.as_str(), "md" | "markdown") {
            return Some(DocFormat::Markdown);
        }
        if IMAGE_EXTENSIONS.contains(&ext.as_str()) {
            if let Some((extra_id, _)) = parse_extra_path(path) {
                let dir = self.extra_dir(extra_id)?;
                if !dir.extensions.is_empty() {
                    let allowed = dir
                        .extensions
                        .iter()
                        .any(|e| e.trim().trim_start_matches('.').eq_ignore_ascii_case(&ext));
                    return allowed.then_some(DocFormat::Image(ext));
                }
            }
            return Some(DocFormat::Image(ext));
        }
        if is_project_path(path) {
            return None;
        }
        if let Some((extra_id, _)) = parse_extra_path(path) {
            let dir = self.extra_dir(extra_id)?;
            if !dir.extensions.is_empty() {
                let allowed = dir
                    .extensions
                    .iter()
                    .any(|e| e.trim().trim_start_matches('.').eq_ignore_ascii_case(&ext));
                return allowed.then_some(DocFormat::Script(ext));
            }
        }
        if self.enable_script_docs && self.effective_script_extensions().iter().any(|e| e == &ext) {
            Some(DocFormat::Script(ext))
        } else {
            None
        }
    }

    /// 若路径位于需求目录（含 `__`）内部，返回所属需求 ID。
    pub fn owner_requirement_id(&self, path: &Path) -> Option<String> {
        let parts = path
            .components()
            .map(|c| match c {
                Component::Normal(n) => n.to_str(),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        if parts.first().copied() != Some(self.requirements.as_str()) || parts.len() < 3 {
            return None;
        }
        for dir in parts[1..parts.len() - 1].iter().rev() {
            if let Some((id, _)) = frontmatter::split_double_underscore(dir) {
                return Some(id);
            }
        }
        None
    }

    /// 展开目录或文件主干名称，默认 `{id}__{slug}`。
    pub fn stem(&self, id: &str, slug: &str, year: i16) -> String {
        if self.folder_pattern.trim().is_empty() {
            format!("{id}__{slug}")
        } else {
            self.folder_pattern
                .replace("{id}", id)
                .replace("{slug}", slug)
                .replace("{year}", &year.to_string())
        }
    }

    /// 目录及所有受管属性应一一对应，不能覆盖未知业务字段。
    pub fn validate(&self) -> Result<(), String> {
        const KEYS: &[&str] = &[
            "schema_version",
            "id",
            "workspace",
            "title",
            "slug",
            "state",
            "round",
            "acceptance",
            "relations",
            "workflow",
            "repositories",
            "opened_by",
            "approval_mode",
            "closure",
            "delivery",
            "history",
            "tags",
        ];
        let mut seen = BTreeSet::new();
        if !safe_name(&self.requirements)
            || !safe_name(&self.knowledge)
            || self.requirements == PROJECT_PREFIX
            || self.knowledge == PROJECT_PREFIX
            || self.requirements == EXTRA_PREFIX
            || self.knowledge == EXTRA_PREFIX
            || !safe_name(&self.primary)
            || !safe_name(&self.review)
            || !self.review.ends_with(".md")
            || crate::trees::folded(&self.primary) == crate::trees::folded(&self.review)
            || self.requirements.to_lowercase() == self.knowledge.to_lowercase()
            || !self.primary.ends_with(".md")
            || self.fields.keys().any(|k| !KEYS.contains(&k.as_str()))
            || KEYS
                .iter()
                .any(|k| !valid_id(self.field(k)) || !seen.insert(self.field(k)))
        {
            return Err("文档布局存在越界目录、重复属性或未知映射".into());
        }
        if self.project_dirs.len() > 32
            || self
                .project_dirs
                .iter()
                .any(|dir| !safe_name(dir) || dir == PROJECT_PREFIX || dir == EXTRA_PREFIX)
        {
            return Err("自定义项目文档目录列表不合法".into());
        }
        if self.exclude_dirs.len() > 64
            || self.exclude_dirs.iter().any(|dir| !safe_relative_path(dir))
        {
            return Err("文档排除目录列表不合法".into());
        }
        if self.hidden_dirs.len() > 128 || self.hidden_dirs.iter().any(|dir| !safe_hidden_rule(dir))
        {
            return Err("隐藏目录规则列表不合法".into());
        }
        if self.extra_dirs.len() > 32 {
            return Err("额外加入的文档目录数量超过上限（32）".into());
        }
        let mut extra_ids = BTreeSet::new();
        for dir in &self.extra_dirs {
            if !valid_id(&dir.id) || !extra_ids.insert(dir.id.as_str()) {
                return Err(format!("额外文档目录 ID 非法或重复：{}", dir.id));
            }
            if dir.label.trim().is_empty()
                || dir.label.len() > 80
                || dir.label.chars().any(char::is_control)
            {
                return Err(format!("额外文档目录显示名不合法：{}", dir.id));
            }
            let p = dir.path.trim();
            if p.is_empty()
                || p.chars().any(char::is_control)
                || Path::new(p)
                    .components()
                    .any(|c| matches!(c, Component::ParentDir))
            {
                return Err(format!("额外文档目录路径不合法：{p}"));
            }
            if dir.extensions.len() > 64
                || dir
                    .extensions
                    .iter()
                    .any(|e| !valid_extension(e.trim().trim_start_matches('.')))
            {
                return Err(format!("额外文档目录扩展名不合法：{}", dir.id));
            }
        }
        if self.script_extensions.len() > 64
            || self
                .script_extensions
                .iter()
                .any(|e| !valid_extension(e.trim().trim_start_matches('.')))
        {
            return Err("脚本文档扩展名列表不合法".into());
        }
        let sd = &self.session_docs;
        if !(1..=4).contains(&sd.number_width)
            || sd.start_index > 100
            || sd.separator.is_empty()
            || sd.separator.len() > 3
            || !sd
                .separator
                .chars()
                .all(|c| matches!(c, '-' | '_' | '.' | ' '))
            || sd.slots.len() > 16
        {
            return Err("会话目录编号配置不合法".into());
        }
        let mut slot_keys = BTreeSet::new();
        for slot in &sd.slots {
            if !valid_id(&slot.key)
                || !slot_keys.insert(slot.key.as_str())
                || slot.name.trim().is_empty()
                || !valid_extension(slot.extension.trim().trim_start_matches('.'))
                || slot.template.len() > 16_384
            {
                return Err(format!("会话预设文档槽位不合法：{}", slot.key));
            }
        }
        if (!self.id_prefix.is_empty() && !valid_id(&self.id_prefix))
            || (!self.folder_pattern.is_empty()
                && (!self.folder_pattern.contains("{id}")
                    || !safe_name(&self.stem("id", "slug", 2026))))
            || (!self.archive_dir.is_empty() && !safe_name(&self.archive_dir))
            || self.requirement_template.len() > 16_384
            || self.knowledge_template.len() > 16_384
        {
            return Err("文档前缀、命名模板、归档目录或正文模板不合法".into());
        }
        Ok(())
    }

    /// 认可 GitSpace 原生布局、额外目录、脚本文件与常见 Obsidian/Markdown 目录结构，排除隐藏项与批注文件。
    pub fn kind(&self, path: &Path) -> Option<Kind> {
        let s = path.to_str()?;
        if s.split('/').any(|seg| !safe_name(seg)) {
            return None;
        }
        let format = self.doc_format(path)?;
        let parts = path
            .components()
            .map(|c| match c {
                Component::Normal(n) => n.to_str(),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let file = *parts.last()?;
        if crate::trees::folded(file) == crate::trees::folded(&self.review) {
            return None;
        }
        if parts.first().copied() == Some(PROJECT_PREFIX) {
            return (parts.len() >= 2 && (format.is_markdown() || format.is_image()))
                .then_some(Kind::Project);
        }
        if let Some((extra_id, _)) = parse_extra_path(path) {
            let dir = self.extra_dir(extra_id)?;
            return Some(if dir.writable {
                Kind::Knowledge
            } else {
                Kind::Project
            });
        }
        if parts.first().copied() == Some(self.requirements.as_str()) {
            // 原生标准布局：[需求, YYYY, id__slug, 需求.md]
            if format.is_markdown()
                && let [_, year, folder, f] = parts.as_slice()
                && year.len() == 4
                && year.bytes().all(|c| c.is_ascii_digit())
                && folder.contains("__")
                && *f == self.primary
            {
                return Some(Kind::Requirement);
            }
            // 目录型需求（父级路径含 "__"，如 需求/2026/11/REQ-xxx__标题/00-需求总览.md 或其子目录脚本）：
            // 仅把需求目录直接子级的主入口 Markdown 识别为 Requirement，其余子文档/子目录/脚本归入 Knowledge。
            if parts.len() >= 3
                && let Some(req_idx) = parts[1..parts.len() - 1]
                    .iter()
                    .rposition(|p| p.contains("__"))
                    .map(|rel| rel + 1)
            {
                let is_direct_child = req_idx == parts.len() - 2;
                let is_overview = format.is_markdown()
                    && (file == self.primary
                        || file == "需求.md"
                        || file == "00-需求.md"
                        || file == "00-需求总览.md"
                        || file.eq_ignore_ascii_case("README.md")
                        || file.eq_ignore_ascii_case("index.md"));
                return Some(if is_direct_child && is_overview {
                    Kind::Requirement
                } else {
                    Kind::Knowledge
                });
            }
            // 单文件型需求 Markdown（如 需求/2026/标题__REQ-xxx.md）；脚本归入 Knowledge。
            return Some(if format.is_markdown() {
                Kind::Requirement
            } else {
                Kind::Knowledge
            });
        }
        // 其余位于文档根或子目录下的 Markdown 与脚本统一作为知识文档。
        Some(Kind::Knowledge)
    }

    /// 精确计算文档来源域（区分知识库、需求主档、会话产物、额外挂载目录与只读项目文档）。
    pub fn origin(&self, path: &Path, title: &str) -> Option<DocOrigin> {
        let kind = self.kind(path)?;
        if let Some(rel) = strip_project_prefix(path) {
            let repo_rel = rel
                .parent()
                .filter(|p| {
                    !p.as_os_str().is_empty()
                        && !p
                            .components()
                            .next()
                            .and_then(|c| c.as_os_str().to_str())
                            .is_some_and(|n| self.is_project_doc_dir(n))
                })
                .and_then(|p| p.components().next())
                .map(|c| PathBuf::from(c.as_os_str()))
                .unwrap_or_else(|| PathBuf::from("."));
            return Some(DocOrigin::ProjectReadOnly {
                repo_rel,
                role: project_role(path, title),
            });
        }
        if let Some((extra_id, _)) = parse_extra_path(path) {
            let dir = self.extra_dir(extra_id)?;
            return Some(DocOrigin::ExtraDir {
                id: extra_id.to_owned(),
                writable: dir.writable,
            });
        }
        if kind == Kind::Requirement {
            return Some(DocOrigin::VaultRequirement);
        }
        if let Some(req_id) = self.owner_requirement_id(path) {
            return Some(DocOrigin::VaultSessionArtifact { req_id });
        }
        Some(DocOrigin::VaultKnowledge)
    }

    /// 根据路径、受管项目与状态计算统一写权限策略。
    pub fn write_policy(
        &self,
        path: &Path,
        project: Option<&Project>,
        state: Option<&str>,
    ) -> WritePolicy {
        if self.doc_format(path).is_some_and(|f| f.is_image()) {
            return WritePolicy::ReadOnly(ReadOnlyReason::ImageAsset);
        }
        if is_project_path(path) {
            return WritePolicy::ReadOnly(ReadOnlyReason::ProjectDiscovery);
        }
        if let Some((extra_id, _)) = parse_extra_path(path) {
            return match self.extra_dir(extra_id) {
                Some(dir) if dir.writable => WritePolicy::Writable,
                _ => WritePolicy::ReadOnly(ReadOnlyReason::ExtraDirReadOnly),
            };
        }
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("原始需求.md"))
            && self.owner_requirement_id(path).is_some()
            && path
                .parent()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .is_some_and(|dir| dir.contains("__"))
        {
            return WritePolicy::ReadOnly(ReadOnlyReason::OriginalArchive);
        }
        if let Some(proj) = project {
            if proj.closure.is_some() {
                return WritePolicy::Frozen(FrozenReason::ManagedRequirementClosed);
            }
            if state == Some("done") {
                return WritePolicy::Frozen(FrozenReason::ManagedRequirementDone);
            }
        }
        WritePolicy::Writable
    }
}

/// 业务键跨工作区永不相等，路径和标题不是身份。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DocKey {
    /// 所属工作区。
    pub workspace: WorkspaceKey,
    /// 本区唯一的稳定 ID。
    pub id: String,
}

/// 有向关系类型。只有前置与重开关系禁止成环。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    /// 关联。
    Related,
    /// 重开自。
    Reopens,
    /// 前置依赖。
    Requires,
    /// 正文中显式的双链。
    Wiki,
}

/// 尚未在同区目录中解析的文档引用。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Reference {
    /// 属性关系或正文双链。
    pub kind: Relation,
    /// 目标 ID 或相对文档根的精确路径。
    pub target: String,
}

/// 只把可安全读取的内容转换成可索引字段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    /// 正式建项后才有工作流。仅有 Markdown 的需求仍可在首页继续立项。
    pub project: Option<Project>,
    /// 工作区和 ID。
    pub key: DocKey,
    /// 类型由本区相对路径确定。
    pub kind: Kind,
    /// 标题可改，文件位置保持稳定。
    pub title: String,
    /// 需求初始固定简称，用于工作树与分支 `{slug}` 展开。
    pub slug: Option<String>,
    /// 工作流声明不构成验收或执行凭证。
    pub state: Option<String>,
    /// 仅在有相同版本交付收据时展示验收结论。
    pub acceptance: Option<String>,
    /// 需求轮次，知识文档没有轮次。
    pub round: Option<u64>,
    /// YAML 和正文中的引用。
    pub references: BTreeSet<Reference>,
    /// 正文的原始 UTF-8 字节偏移。
    pub body_start: usize,
    /// 文档内容格式（Markdown 或脚本扩展名）。
    pub format: DocFormat,
    /// 若该文档位于某个需求目录内，记录所属需求 ID。
    pub owner_requirement: Option<String>,
    /// Frontmatter 中声明的别名列表（用于双链解析）。
    pub aliases: Vec<String>,
    /// Frontmatter 中声明的业务标签列表（归一化、去重，用于检索与业务关联）。
    pub tags: Vec<String>,
    /// 精确来源域（区分知识库、需求主档、会话产物、额外目录与只读项目文档）。
    pub origin: DocOrigin,
    /// 统一写权限策略（GUI / 应用 / MCP 共享）。
    pub write_policy: WritePolicy,
    /// 基于 GFM AST 提取的文档标题大纲。
    pub outline: Vec<HeadingAnchor>,
    /// 按标题切分的段落切片。
    pub sections: Vec<SectionChunk>,
    /// 正文/脚本中提取的富链接（含锚点、行号与上下文摘录）。
    pub rich_links: Vec<RichLink>,
    /// 正文引用的安全本地图片。
    pub images: Vec<EmbeddedImage>,
    /// 解析期间采集的非阻断规范告警。
    pub health_warnings: Vec<HealthDiagnostic>,
}

/// 归一化业务标签列表：按逗号/分号拆分、去除首尾空白与 `#`、过滤控制字符、忽略大小写去重并限制数量。
pub fn normalize_tags(raw: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in raw {
        for part in entry.split([',', '，', ';', '；']) {
            let cleaned: String = part
                .chars()
                .filter(|c| !c.is_control())
                .collect::<String>()
                .trim()
                .trim_start_matches('#')
                .trim()
                .chars()
                .take(32)
                .collect::<String>()
                .trim_end()
                .to_owned();
            if cleaned.is_empty() {
                continue;
            }
            let key = cleaned.to_lowercase();
            if seen.insert(key) {
                out.push(cleaned);
                if out.len() >= 16 {
                    return out;
                }
            }
        }
    }
    out
}

/// 新建文档只接受初始内容。状态与验收声明不由编辑器提供。
#[derive(Clone, Debug)]
pub struct Draft {
    /// 稳定 ID。
    pub id: String,
    /// 类型。
    pub kind: Kind,
    /// 首次标题。
    pub title: String,
    /// 可选简短概述（留空时从标题推导）。
    pub slug: Option<String>,
    /// 业务标签列表（写入 YAML `tags` 数组，便于检索与同类需求关联）。
    pub tags: Vec<String>,
    /// Markdown 正文，必须有且仅有一个一级标题。
    pub body: String,
}

impl Draft {
    /// 为没有外部编号的新文档建议稳定标识，首次保存前允许改成业务编号。
    pub fn suggested_id() -> String {
        uuid::Uuid::new_v4().simple().to_string()
    }

    /// 结合布局中的前缀建议新文档 ID。
    pub fn suggested_id_for(layout: &Layout) -> String {
        let base = Self::suggested_id();
        if layout.id_prefix.is_empty() {
            base
        } else {
            format!("{}-{}", layout.id_prefix, &base[..8])
        }
    }

    /// 首次命名使用标题的安全简称。后续编辑不移动目录。
    pub fn render(
        &self,
        workspace: WorkspaceKey,
        layout: &Layout,
        year: i16,
    ) -> Result<(PathBuf, String), String> {
        self.render_at(workspace, layout, year, None)
    }

    /// 按显式年份与可选月份渲染新文档路径与正文（当 `layout.group_by_month` 为真时归入 `YYYY/MM/`）。
    pub fn render_at(
        &self,
        workspace: WorkspaceKey,
        layout: &Layout,
        year: i16,
        month: Option<u8>,
    ) -> Result<(PathBuf, String), String> {
        layout.validate()?;
        let slug: String = match self
            .slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => raw
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                .collect::<String>()
                .trim_matches(['-', '_'])
                .chars()
                .take(32)
                .collect(),
            None => self
                .title
                .trim()
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                .take(24)
                .collect(),
        };
        if !valid_id(&self.id) || !safe_name(&slug) || !(1000..=9999).contains(&year) {
            return Err("请核对文档 ID、年份和标题中的有效字符".into());
        }
        let mut text = String::from("---\n");
        let mut put =
            |key: &str, v: String| text.push_str(&format!("{}: {v}\n", layout.field(key)));
        put("schema_version", "1".into());
        put("id", frontmatter::quoted(&self.id)?);
        put("workspace", frontmatter::quoted(&workspace.0.to_string())?);
        put("title", frontmatter::quoted(self.title.trim())?);
        let tags = normalize_tags(self.tags.iter().cloned());
        if !tags.is_empty() {
            let quoted_tags = tags
                .iter()
                .map(|t| frontmatter::quoted(t))
                .collect::<Result<Vec<_>, _>>()?;
            put("tags", format!("[{}]", quoted_tags.join(", ")));
        }
        let stem = layout.stem(&self.id, &slug, year);
        if !safe_name(&stem) {
            return Err("展开后的文档命名包含非法字符".into());
        }
        let path = match self.kind {
            Kind::Requirement => {
                put("slug", frontmatter::quoted(&slug)?);
                put("state", "new".into());
                put("round", "1".into());
                put("acceptance", "pending".into());
                let mut dir = PathBuf::from(&layout.requirements).join(year.to_string());
                if layout.group_by_month {
                    let m = month.unwrap_or(1);
                    if !(1..=12).contains(&m) {
                        return Err("月份必须在 1..=12 之间".into());
                    }
                    dir = dir.join(format!("{m:02}"));
                }
                dir.join(stem).join(&layout.primary)
            }
            Kind::Knowledge => PathBuf::from(&layout.knowledge).join(format!("{stem}.md")),
            Kind::Project => {
                return Err("项目文档为只读发现，不能从文档库直接新建".into());
            }
        };
        text.push_str("---\n");
        text.push_str(&self.body);
        let parsed = Document::parse(workspace, layout, &path, &text)?;
        // 新建草稿严格要求正文有且仅有一个一级标题，以及不含非法/畸形双链。
        for warn in &parsed.health_warnings {
            if matches!(
                warn.code,
                HealthCode::MissingH1 | HealthCode::MultipleH1 | HealthCode::BrokenLink
            ) {
                return Err(warn.message.clone());
            }
        }
        Ok((path, text))
    }
}

/// 用户明确修改的部分。未提供的属性和正文逐字节保留。
#[derive(Clone, Debug, Default)]
pub struct Changes {
    /// 只改元数据标题，不据此改目录。
    pub title: Option<String>,
    /// 只在显式编辑正文时替换。
    pub body: Option<String>,
}

/// 对单一顶层受管属性的语法更新。业务状态的实际发布由后续工作流校验。
#[derive(Clone, Copy, Debug)]
pub enum Property {
    /// 文档标题。
    Title,
    /// 已由调用方核准的状态声明。普通编辑器不提供此操作。
    State,
}

impl Document {
    /// 受管字段全集（禁止经普通表单、YAML 原文或属性补丁改写）。
    pub const MANAGED_FIELDS: &[&str] = &[
        "schema_version",
        "workspace",
        "id",
        "slug",
        "state",
        "round",
        "acceptance",
        "relations",
        "workflow",
        "repositories",
        "opened_by",
        "approval_mode",
        "closure",
        "delivery",
        "history",
        "review",
    ];

    /// 提取非受管顶层自定义 Frontmatter 属性的可编辑展示键值对（排除标题、标签、别名与受管字段）。
    pub fn custom_properties_display(source: &str, layout: &Layout) -> Vec<(String, String)> {
        let Ok((head, _)) = frontmatter::split(source) else {
            return Vec::new();
        };
        let Ok(map) = frontmatter::properties(head) else {
            return Vec::new();
        };
        let managed: BTreeSet<&str> = Self::MANAGED_FIELDS
            .iter()
            .map(|f| layout.field(f))
            .chain(Self::MANAGED_FIELDS.iter().copied())
            .chain([
                layout.field("title"),
                layout.field("tags"),
                "title",
                "tags",
                "tag",
                "aliases",
                "alias",
                "status",
                "需求状态",
                "需求简称",
                "需求编号",
            ])
            .collect();
        map.into_iter()
            .filter(|(k, _)| !managed.contains(k.as_str()))
            .map(|(k, v)| {
                let text = match v {
                    serde_json::Value::Null => String::new(),
                    serde_json::Value::Bool(b) => b.to_string(),
                    serde_json::Value::Number(n) => n.to_string(),
                    serde_json::Value::String(s) => s,
                    serde_json::Value::Array(arr) => {
                        let parts: Vec<String> = arr
                            .into_iter()
                            .filter_map(|x| match x {
                                serde_json::Value::String(s) => Some(s),
                                serde_json::Value::Number(n) => Some(n.to_string()),
                                serde_json::Value::Bool(b) => Some(b.to_string()),
                                _ => None,
                            })
                            .collect();
                        format!("[{}]", parts.join(", "))
                    }
                    serde_json::Value::Object(_) => "(复合对象，请在 YAML 模式编辑)".into(),
                };
                (k, text)
            })
            .collect()
    }

    /// YAML 允许直接编辑标题、正文及自定义属性，禁止绕过应用改写受管工作流或身份。
    /// 普通 Obsidian/Markdown 文档无 YAML 头时允许直接编辑正文，但禁止伪造任何受管字段。
    pub fn check_edit(original: &str, local: &str, layout: &Layout) -> Result<(), String> {
        if crate::editor::unresolved(local) {
            return Err("尚有未处理的合并标记".into());
        }
        const COMPAT_MANAGED_KEYS: &[&str] = &["status", "需求状态", "需求简称", "需求编号"];
        let is_managed_key = |k: &str| {
            Self::MANAGED_FIELDS
                .iter()
                .any(|m| layout.field(m) == k || *m == k)
                || COMPAT_MANAGED_KEYS.contains(&k)
        };
        let props = |raw: &str| frontmatter::properties(frontmatter::split(raw)?.0);
        let starts_with_fm = |raw: &str| {
            raw.trim_start_matches('\u{feff}')
                .lines()
                .next()
                .is_some_and(|l| l.trim_end_matches('\r') == "---")
        };
        let Ok(a) = props(original) else {
            // 原文无 YAML frontmatter：若编辑后新增了 YAML，必须合法且禁止写入任何受管字段。
            if starts_with_fm(local) {
                let b = props(local)?;
                if let Some(v) = b
                    .get(layout.field("schema_version"))
                    .or_else(|| b.get("schema_version"))
                    && v.as_u64() != Some(1)
                {
                    return Err("不支持此文档 schema_version".into());
                }
                for key in b.keys() {
                    if is_managed_key(key) {
                        return Err(format!("属性 {key} 由应用管理，请用对应业务入口"));
                    }
                }
            }
            return Ok(());
        };
        let b = props(local)?;
        if let Some(v) = b
            .get(layout.field("schema_version"))
            .or_else(|| b.get("schema_version"))
            && v.as_u64() != Some(1)
        {
            return Err("不支持此文档 schema_version".into());
        }
        for field in Self::MANAGED_FIELDS {
            for k in [layout.field(field), field] {
                if a.get(k) != b.get(k) {
                    return Err(format!("属性 {k} 由应用管理，请用对应业务入口"));
                }
            }
        }
        for k in COMPAT_MANAGED_KEYS {
            if a.get(*k) != b.get(*k) {
                return Err(format!("属性 {k} 由应用管理，请用对应业务入口"));
            }
        }
        Ok(())
    }

    /// 结构化无损更新安全 Frontmatter 属性（`title`、`tags`、`aliases` 及自定义键），
    /// 始终拦截全部受管字段、高版本 `schema_version` 及未闭合 YAML，保留未拥有字节与正文。
    pub fn patch_frontmatter(
        source: &str,
        layout: &Layout,
        patch: &FrontmatterPatch,
    ) -> Result<String, String> {
        let starts_with_fm = source
            .trim_start_matches('\u{feff}')
            .lines()
            .next()
            .is_some_and(|l| l.trim_end_matches('\r') == "---");
        if starts_with_fm {
            let (yaml, _) = frontmatter::split(source)?;
            let props = frontmatter::properties(yaml)?;
            if let Some(v) = props
                .get(layout.field("schema_version"))
                .or_else(|| props.get("schema_version"))
                && v.as_u64() != Some(1)
            {
                return Err("不支持此文档 schema_version，拒绝修改属性".into());
            }
        }
        let mut out = source.to_owned();
        if let Some(title) = &patch.title {
            let clean = title.trim();
            if clean.is_empty() || clean.chars().any(char::is_control) {
                return Err("标题不能为空或包含控制字符".into());
            }
            let key = layout.field("title");
            if frontmatter::split(&out).is_ok()
                && frontmatter::properties(frontmatter::split(&out)?.0)?.contains_key(key)
            {
                out = frontmatter::replace(&out, key, clean)?;
            } else {
                out = frontmatter::upsert_scalar_or_remove(
                    &out,
                    key,
                    Some(serde_json::Value::String(clean.to_owned())),
                )?;
            }
        }
        if let Some(tags) = &patch.tags {
            out = Self::upsert_tags(&out, layout, tags)?;
        }
        if let Some(aliases) = &patch.aliases {
            let cleaned: Vec<String> = aliases
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                .map(str::to_owned)
                .take(32)
                .collect();
            out = frontmatter::upsert_string_list(&out, "aliases", &cleaned)?;
            // 同步清除遗留单数 `alias:`，避免清空 `aliases` 后旧别名复活。
            if let Ok((yaml, _)) = frontmatter::split(&out)
                && let Ok(props) = frontmatter::properties(yaml)
                && props.contains_key("alias")
            {
                out = frontmatter::upsert_string_list(&out, "alias", &[])?;
            }
        }
        const BLOCKED_CUSTOM_ALIASES: &[&str] = &[
            "status",
            "需求状态",
            "需求简称",
            "需求编号",
            "title",
            "tags",
            "tag",
            "aliases",
            "alias",
        ];
        let is_blocked = |k: &str| {
            Self::MANAGED_FIELDS
                .iter()
                .any(|m| layout.field(m) == k || *m == k)
                || BLOCKED_CUSTOM_ALIASES.contains(&k)
                || k == layout.field("title")
                || k == layout.field("tags")
        };
        for (key, value) in &patch.set_custom {
            let trimmed = key.trim();
            if !valid_id(trimmed) || is_blocked(trimmed) {
                return Err(format!("属性 {trimmed} 非法或由应用受管，拒绝修改"));
            }
            if let Some(arr) = value.as_array()
                && !arr.is_empty()
                && arr.iter().all(|v| v.is_string())
            {
                let items: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                out = frontmatter::upsert_string_list(&out, trimmed, &items)?;
            } else {
                out = frontmatter::upsert_scalar_or_remove(&out, trimmed, Some(value.clone()))?;
            }
        }
        for key in &patch.remove_custom {
            let trimmed = key.trim();
            if !valid_id(trimmed) || is_blocked(trimmed) {
                return Err(format!("属性 {trimmed} 非法或由应用受管，拒绝移除"));
            }
            out = frontmatter::upsert_scalar_or_remove(&out, trimmed, None)?;
        }
        Self::check_edit(source, &out, layout)?;
        Ok(out)
    }

    /// 在原有格式上仅替换标题或状态标量。复杂 YAML 不做推测性更新。
    pub fn replace_property(
        source: &str,
        layout: &Layout,
        field: Property,
        value: &str,
    ) -> Result<String, String> {
        let key = match field {
            Property::Title => "title",
            Property::State => "state",
        };
        if value.trim().is_empty()
            || value.chars().any(char::is_control)
            || (matches!(field, Property::State) && !valid_id(value))
        {
            return Err("属性不能为空或包含控制字符".into());
        }
        frontmatter::replace(source, layout.field(key), value)
    }

    /// 写入或更新顶层业务标签列表（归一化、去重；空数组则移除 `tags` 键），保留受管工作流与正文。
    /// 当字段映射为默认 `"tags"` 且原文含单数 `tag:` 键时一并清理，防止旧键在清空后复活。
    pub fn upsert_tags(source: &str, layout: &Layout, tags: &[String]) -> Result<String, String> {
        let normalized = normalize_tags(tags.iter().cloned());
        let key = layout.field("tags");
        let updated = frontmatter::upsert_string_list(source, key, &normalized)?;
        if key == "tags"
            && let Ok((yaml, _)) = frontmatter::split(&updated)
            && let Ok(props) = frontmatter::properties(yaml)
            && props.contains_key("tag")
        {
            return frontmatter::upsert_string_list(&updated, "tag", &[]);
        }
        Ok(updated)
    }

    /// 写入或更新顶层状态属性；兼容 `需求状态` / `status` 旧键避免双键冲突，无 frontmatter 时补齐最小头。
    pub fn upsert_state(source: &str, layout: &Layout, value: &str) -> Result<String, String> {
        if value.trim().is_empty() || value.chars().any(char::is_control) || !valid_id(value) {
            return Err("状态不能为空或包含非法字符".into());
        }
        let key = layout.field("state");
        let explicit_mapping = layout.fields.contains_key("state");
        if let Ok((yaml, _)) = frontmatter::split(source) {
            let props = frontmatter::properties(yaml)?;
            let is_str_key = |k: &str| props.get(k).and_then(serde_json::Value::as_str).is_some();
            if props.contains_key(key) {
                let mut updated = frontmatter::replace(source, key, value)?;
                if !explicit_mapping {
                    if is_str_key("需求状态") {
                        let zh = requirement_state_label(value);
                        if let Ok(next) = frontmatter::replace(&updated, "需求状态", zh) {
                            updated = next;
                        }
                    }
                    if is_str_key("status")
                        && let Ok(next) = frontmatter::replace(&updated, "status", value)
                    {
                        updated = next;
                    }
                }
                Ok(updated)
            } else if !explicit_mapping && is_str_key("需求状态") {
                let mut updated =
                    frontmatter::replace(source, "需求状态", requirement_state_label(value))?;
                if is_str_key("status")
                    && let Ok(next) = frontmatter::replace(&updated, "status", value)
                {
                    updated = next;
                }
                Ok(updated)
            } else if !explicit_mapping && is_str_key("status") {
                frontmatter::replace(source, "status", value)
            } else {
                work::append_fields(
                    source,
                    layout,
                    &[("state", serde_json::Value::String(value.into()))],
                )
            }
        } else {
            let eol = if source.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            let bom_len = source.len() - source.trim_start_matches('\u{feff}').len();
            let (bom, rest) = source.split_at(bom_len);
            Ok(format!("{bom}---{eol}{key}: {value}{eol}---{eol}{rest}"))
        }
    }

    /// 按文档路径与格式校验编辑权限；脚本文档无 YAML 头，仅拦截未解决冲突标记。
    pub fn check_edit_for(
        path: &Path,
        original: &str,
        local: &str,
        layout: &Layout,
    ) -> Result<(), String> {
        match layout.doc_format(path) {
            Some(DocFormat::Script(_)) => {
                if crate::editor::unresolved(local) {
                    return Err("尚有未处理的合并标记".into());
                }
                Ok(())
            }
            Some(DocFormat::Image(_)) => Err("图片文件不支持文本编辑".into()),
            _ => Self::check_edit(original, local, layout),
        }
    }

    /// 按文档路径与格式应用局部编辑；脚本文档仅替换全文并保持原换行风格，图片拒绝编辑。
    pub fn edit_for(
        path: &Path,
        source: &str,
        layout: &Layout,
        changes: &Changes,
    ) -> Result<String, String> {
        match layout.doc_format(path) {
            Some(DocFormat::Script(_)) => {
                if let Some(body) = &changes.body {
                    let normalized = body.replace("\r\n", "\n");
                    if normalized != source.replace("\r\n", "\n") {
                        if source.contains("\r\n") && source.replace("\r\n", "").contains('\n') {
                            return Err("脚本含混合换行，请先在外部编辑器核对".into());
                        }
                        return Ok(if source.contains("\r\n") {
                            normalized.replace('\n', "\r\n")
                        } else {
                            normalized
                        });
                    }
                }
                Ok(source.to_owned())
            }
            Some(DocFormat::Image(_)) => Err("图片文件不支持文本编辑".into()),
            _ => Self::edit(source, layout, changes),
        }
    }

    /// 编辑正文时沿用原文的换行格式，混合换行的全文编辑交回编辑器处理。
    pub fn edit(source: &str, layout: &Layout, changes: &Changes) -> Result<String, String> {
        let mut output = match &changes.title {
            Some(title) if frontmatter::split(source).is_ok() => {
                Self::replace_property(source, layout, Property::Title, title)?
            }
            Some(_) => return Err("当前文档无 YAML 属性头，请在原文模式修改标题".into()),
            None => source.to_owned(),
        };
        if let Some(body) = &changes.body {
            let start = match frontmatter::split(&output) {
                Ok((_, s)) => s,
                Err(_) => {
                    if output.starts_with('\u{feff}') {
                        '\u{feff}'.len_utf8()
                    } else {
                        0
                    }
                }
            };
            let old = &output[start..];
            let normalized = body.replace("\r\n", "\n");
            if normalized != old.replace("\r\n", "\n") {
                if old.contains("\r\n") && old.replace("\r\n", "").contains('\n') {
                    return Err("正文含混合换行，请先在外部编辑器核对".into());
                }
                let crlf = if old.contains('\n') {
                    old.contains("\r\n")
                } else {
                    output[..start].contains("\r\n")
                };
                output.truncate(start);
                if crlf {
                    output.push_str(&normalized.replace('\n', "\r\n"));
                } else {
                    output.push_str(&normalized);
                }
            }
        }
        Ok(output)
    }
}
