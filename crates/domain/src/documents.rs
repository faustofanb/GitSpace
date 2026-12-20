//! Markdown 主记录的格式、身份和条件编辑。只处理传入的文本，不访问文件系统。

mod frontmatter;
mod rounds;
pub use rounds::{Frozen, Origin};
mod work;
pub use work::{Assignment, Closure, Project, Workflow};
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

/// 项目文档在导航与徽章中的通用角色分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectRole {
    /// 架构、设计、ADR、RFC 类文档。
    Architecture,
    /// 需求规格、工程规范、协作约定类文档。
    Spec,
    /// 其余项目入口、实施与说明文档。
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
    /// 索引遍历时跳过的一级或多级目录名（留空沿用内置构建缓存跳过集）。
    #[serde(default)]
    pub exclude_dirs: Vec<String>,
    /// 新建需求是否按 `YYYY/MM/<id>__<slug>/需求.md` 按月归档（默认 `false` 保持兼容）。
    #[serde(default)]
    pub group_by_month: bool,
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
            group_by_month: false,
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

    /// 判断目录名是否在文档库排除列表中（大小写不敏感）。
    pub fn is_excluded_dir(&self, name: &str) -> bool {
        self.exclude_dirs
            .iter()
            .any(|d| d.eq_ignore_ascii_case(name))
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
            "closure",
            "delivery",
            "history",
        ];
        let mut seen = BTreeSet::new();
        if !safe_name(&self.requirements)
            || !safe_name(&self.knowledge)
            || self.requirements == PROJECT_PREFIX
            || self.knowledge == PROJECT_PREFIX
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
                .any(|dir| !safe_name(dir) || dir == PROJECT_PREFIX)
        {
            return Err("自定义项目文档目录列表不合法".into());
        }
        if self.exclude_dirs.len() > 64 || self.exclude_dirs.iter().any(|dir| !safe_name(dir)) {
            return Err("文档排除目录列表不合法".into());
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

    /// 认可 GitSpace 原生布局与常见 Obsidian/Markdown 目录结构，排除隐藏项与批注文件。
    pub fn kind(&self, path: &Path) -> Option<Kind> {
        if path.to_str()?.split('/').any(|s| !safe_name(s)) || path.extension()? != "md" {
            return None;
        }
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
            return (parts.len() >= 2).then_some(Kind::Project);
        }
        if parts.first().copied() == Some(self.requirements.as_str()) {
            // 原生标准布局：[需求, YYYY, id__slug, 需求.md]
            if let [_, year, folder, f] = parts.as_slice()
                && year.len() == 4
                && year.bytes().all(|c| c.is_ascii_digit())
                && folder.contains("__")
                && *f == self.primary
            {
                return Some(Kind::Requirement);
            }
            // 目录型需求（父目录含 "__"，如 需求/2026/11/REQ-xxx__标题/00-需求总览.md）：
            // 仅把主入口识别为 Requirement，其余子文档归入 Knowledge，避免需求列表刷屏。
            if parts.len() >= 3
                && let Some(parent) = parts.get(parts.len() - 2)
                && parent.contains("__")
            {
                let is_overview = file == self.primary
                    || file == "00-需求总览.md"
                    || file.eq_ignore_ascii_case("README.md")
                    || file.eq_ignore_ascii_case("index.md");
                return Some(if is_overview {
                    Kind::Requirement
                } else {
                    Kind::Knowledge
                });
            }
            // 单文件型需求（如 需求/2026/标题__REQ-xxx.md）
            return Some(Kind::Requirement);
        }
        // 其余位于文档根或子目录下的 Markdown 统一作为知识文档。
        Some(Kind::Knowledge)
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
        let slug: String = match self.slug.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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
        Document::parse(workspace, layout, &path, &text)?;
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
    /// YAML 允许直接编辑标题、正文及自定义属性，禁止绕过应用改写受管工作流或身份。
    /// 普通 Obsidian/Markdown 文档无 YAML 头时允许直接编辑正文，但禁止伪造受管字段。
    pub fn check_edit(original: &str, local: &str, layout: &Layout) -> Result<(), String> {
        const MANAGED: &[&str] = &[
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
            "closure",
            "delivery",
            "history",
            "review",
        ];
        if crate::editor::unresolved(local) {
            return Err("尚有未处理的合并标记".into());
        }
        let props = |raw: &str| frontmatter::properties(frontmatter::split(raw)?.0);
        let Ok(a) = props(original) else {
            // 原文无 YAML frontmatter：若编辑后新增了 YAML，禁止写入受管字段。
            if let Ok(b) = props(local) {
                for field in ["schema_version", "workspace", "opened_by", "workflow", "delivery", "closure"] {
                    let k = layout.field(field);
                    if b.contains_key(k) {
                        return Err(format!("属性 {k} 由应用管理，请用对应业务入口"));
                    }
                }
            }
            return Ok(());
        };
        let b = props(local)?;
        for field in MANAGED {
            let k = layout.field(field);
            if a.get(k) != b.get(k) {
                return Err(format!("属性 {k} 由应用管理，请用对应业务入口"));
            }
        }
        Ok(())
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

    /// 写入或更新顶层状态属性；若现有 frontmatter 缺少该键则追加，无 frontmatter 时补齐最小头。
    pub fn upsert_state(source: &str, layout: &Layout, value: &str) -> Result<String, String> {
        if value.trim().is_empty() || value.chars().any(char::is_control) || !valid_id(value) {
            return Err("状态不能为空或包含非法字符".into());
        }
        let key = layout.field("state");
        if let Ok((yaml, _)) = frontmatter::split(source) {
            let props = frontmatter::properties(yaml)?;
            if props.contains_key(key) {
                frontmatter::replace(source, key, value)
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
