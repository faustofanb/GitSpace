//! 受管源码编辑、知识归档和可恢复草稿。路径只能来自已确认的分工仓。
use crate::{
    documents::{Conflict, DocumentStore, Page, SaveError, WritePlan},
    invalid,
    policy::Fingerprint,
    review::ReviewPort,
    trees::{Step, preview_tree},
};
use gitspace_domain::{
    WorkspaceKey,
    documents::{DocKey, Draft, Kind},
    editor::preserve,
    history::work_path,
    trees::Binding,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

/// 当前任务和存档无关。重开、切区与树换址使旧窗口失效。
#[derive(Clone, Debug)]
pub struct Scope {
    /// 打开时已确认的主记录。
    pub page: Arc<Page>,
    /// 分工仓。
    pub repo: String,
    /// 任务树绑定。
    pub tree: Binding,
}

/// 实际文件内容和保存能力。
#[derive(Clone, Debug)]
pub struct File {
    /// 相对任务树的规范路径。
    pub path: PathBuf,
    /// 打开的原始 UTF-8 字节。
    pub raw: Arc<str>,
    /// 已暂存、审阅锁或受限文件不可直接改写。
    pub blocked: Option<String>,
}

/// Git 文件列表和条件保存交给持锁适配器。
pub trait EditorPort: ReviewPort {
    /// 已跟踪和未忽略的源码目录。
    fn paths(&self, scope: &Scope) -> io::Result<BTreeSet<PathBuf>>;
    /// 每次读取均核对边界与当前索引锁。
    fn file(&self, scope: &Scope, path: &Path) -> io::Result<File>;
    /// 保存不调用 Git 暂存，不触碰其他树。
    fn publish_source(&self, request: Save<'_>) -> Result<File, SaveError>;
}

/// 只允许已完成初始化的任务目录。相对路径不构成写入授权。
pub fn scope(port: &impl EditorPort, page: Arc<Page>, repo: &str) -> io::Result<Scope> {
    let plan = preview_tree(port, page.clone(), repo, false)?;
    let data = plan.data();
    if data.step != Step::Ready {
        return Err(invalid("请先准备该仓受管任务树"));
    }
    Ok(Scope {
        page,
        repo: repo.to_string(),
        tree: data.tree.clone().ok_or_else(|| invalid("无受管树"))?,
    })
}

/// 单次条件写入。界面不能自行更改应用校验结果。
pub struct Save<'a> {
    guard: Option<&'a dyn Fn() -> io::Result<()>>,
    original: &'a File,
    scope: &'a Scope,
    local: String,
}
impl Save<'_> {
    /// 返工时临时文件本身不能作为未跟踪修改进入第二次 Git 版本复核。
    pub fn temp_parent<'a>(&'a self, ordinary: &'a Path) -> &'a Path {
        if self.guard.is_some() {
            &self.scope.tree.control.path
        } else {
            ordinary
        }
    }
    /// 仅用于取得原工作区、仓锁和目标路径。
    pub fn target(&self) -> (&Scope, &File) {
        (self.scope, self.original)
    }
    /// 临近发布重读原文和权限。只把同一文件的三份版本带回界面。
    pub fn check(&self, port: &impl EditorPort) -> Result<&str, SaveError> {
        let now = scope(port, self.scope.page.clone(), &self.scope.repo)?;
        if now.tree != self.scope.tree {
            return Err(invalid("任务树绑定已发生变化").into());
        }
        let latest = port.file(&now, &self.original.path)?;
        if latest.raw != self.original.raw {
            return Err(SaveError::Conflict(Conflict {
                opened: self.original.raw.clone(),
                local: self.local.clone().into(),
                disk: Some(latest.raw),
            }));
        }
        if let Some(reason) = latest.blocked {
            return Err(invalid(reason).into());
        }
        if let Some(guard) = self.guard {
            guard()?
        }
        Ok(&self.local)
    }
}

/// 保留换行风格，只允许直接保存已存在且未锁定的普通文件。
pub fn save(
    port: &impl EditorPort,
    scope: &Scope,
    original: &File,
    text: &str,
) -> Result<File, SaveError> {
    save_checked(port, scope, original, text, None)
}

/// 外部返工与原生编辑仅追加不同的批准条件，持锁重验和原子写入共用原入口。
pub(crate) fn save_checked(
    port: &impl EditorPort,
    scope: &Scope,
    original: &File,
    text: &str,
    guard: Option<&dyn Fn() -> io::Result<()>>,
) -> Result<File, SaveError> {
    if original.blocked.is_some() || !work_path(&original.path) {
        return Err(invalid("文件不可直接写入").into());
    }
    let local = preserve(&original.raw, text).map_err(invalid)?;
    if local.len() > 1024 * 1024 {
        return Err(invalid("编辑文件超过 1 MiB").into());
    }
    port.publish_source(Save {
        guard,
        original,
        scope,
        local,
    })
}

/// 每个源码草稿绑定真实任务树及原文件版本；定位使用 UTF-8 字节坐标。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Buffer {
    /// 相对路径。
    pub path: PathBuf,
    /// 原文字节。
    pub opened: String,
    /// 本地编辑。
    pub local: String,
    /// 选区和方向。
    pub selections: Vec<(Range<usize>, bool)>,
    /// 纵向滚动。
    pub scroll: i64,
}

/// 同一源码分屏的选择与目录过滤。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDraft {
    /// 需求身份。
    pub key: DocKey,
    /// 本轮。
    pub round: u64,
    /// 仓路径对应的已登记 ID。
    pub repo: String,
    /// 创建检出的收据。
    pub receipt: Uuid,
    /// 源码标签。
    pub tabs: Vec<Buffer>,
    /// 当前文件。
    pub current: usize,
    /// 文件筛选。
    pub filter: String,
}

/// Markdown 表单和原文模式共享唯一的原始版本。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownDraft {
    /// 已有原文与相对路径，新建时为空。
    pub opened: Option<(PathBuf, String)>,
    /// 新建时选择的类型。
    pub kind: Kind,
    /// 业务编号。
    pub id: String,
    /// 标题。
    pub title: String,
    /// 可选简短概述（用于新建需求）。
    #[serde(default)]
    pub slug: String,
    /// 业务标签文本（逗号分隔，暂存恢复时保留）。
    #[serde(default)]
    pub tags: Vec<String>,
    /// 编辑模式（`markdown` / `script`）。
    #[serde(default)]
    pub mode: String,
    /// 新建子文档/脚本时的目标相对目录。
    #[serde(default)]
    pub target_dir: Option<PathBuf>,
    /// 新建需求子文档时的所属需求 ID。
    #[serde(default)]
    pub owner_req: Option<String>,
    /// 新建子文档/脚本时的文件名主干。
    #[serde(default)]
    pub filename: String,
    /// 新建子文档/脚本时的扩展名。
    #[serde(default)]
    pub extension: String,
    /// 视图模式（`reading` / `split` / `source`）。
    #[serde(default)]
    pub view_mode: String,
    /// 纵向滚动偏移（逻辑像素）。
    #[serde(default)]
    pub scroll_y: i64,
    /// 表单正文。
    pub body: String,
    /// 本地 YAML 完整原文。
    pub raw: Option<String>,
    /// 恢复原有模式。
    pub yaml: bool,
}

/// 一次窗口退出时的原子快照。用修订号阻止两个窗口覆盖同一草稿。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drafts {
    /// 独立工作区。
    pub workspace: WorkspaceKey,
    /// 防止覆盖另一窗口保存的内容。
    pub revision: Option<Uuid>,
    /// 主 Markdown 编辑区域（兼容单文档草稿）。
    pub markdown: Option<MarkdownDraft>,
    /// 多文档并发未保存草稿映射（键为文档 ID 或新建草稿 UUID）。
    #[serde(default)]
    pub multi_markdown: BTreeMap<String, MarkdownDraft>,
    /// 独立源码与选区。
    pub source: Option<SourceDraft>,
}
impl Drafts {
    /// 没有内容时也保留修订号，防止旧窗口重放。
    pub fn empty(workspace: WorkspaceKey) -> Self {
        Self {
            workspace,
            revision: None,
            markdown: None,
            multi_markdown: BTreeMap::new(),
            source: None,
        }
    }
    /// 区分无草稿与存在可恢复状态。
    pub fn present(&self) -> bool {
        self.markdown.is_some() || !self.multi_markdown.is_empty() || self.source.is_some()
    }
    /// 恢复时再次检查归属和文件边界。
    pub fn check(&self, key: WorkspaceKey) -> io::Result<()> {
        if self.workspace != key {
            return Err(invalid("编辑草稿不在当前区"));
        }
        if let Some(s) = &self.source
            && (s.key.workspace != key
                || s.tabs.len() > 12
                || s.current >= s.tabs.len()
                || s.tabs.iter().any(|b| {
                    !work_path(&b.path)
                        || b.selections.iter().any(|(r, _)| {
                            r.start > r.end
                                || !b.local.is_char_boundary(r.start)
                                || !b.local.is_char_boundary(r.end)
                        })
                }))
        {
            return Err(invalid("源码草稿不属于当前区、路径或选区失效"));
        }
        Ok(())
    }
}

/// 归档只创建关联知识，不删除、不改写来源主记录。
#[derive(Clone, Debug)]
pub struct Archive {
    /// 用户核对的来源 ID、路径及版本。
    pub source: Arc<Page>,
    /// 将要创建的知识页。
    pub proposed: Arc<Page>,
    digest: Fingerprint,
}
/// 生成只读归档提案。名称冲突由目录和 ID 两处共同检验。
pub fn archive(
    store: &impl DocumentStore,
    source: Arc<Page>,
    id: String,
    title: String,
    text: String,
) -> io::Result<Archive> {
    promote_knowledge_plan(store, source, id, title, None, Vec::new(), text)
}

/// 统一「归档知识 / 晋升为知识」提案用例：支持自定义简称与业务标签，自动补齐来源双链。
pub fn promote_knowledge_plan(
    store: &impl DocumentStore,
    source: Arc<Page>,
    id: String,
    title: String,
    slug: Option<String>,
    tags: Vec<String>,
    text: String,
) -> io::Result<Archive> {
    if source.document.key.workspace != store.workspace()
        || source.document.kind != Kind::Requirement
        || text.trim().is_empty()
        || title.contains(['\r', '\n'])
    {
        return Err(invalid("请选择同区需求，填写知识标题和正文"));
    }
    let mut fence: Option<(u8, usize)> = None;
    let mut kept = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let fence_char = trimmed.as_bytes().first().copied();
        if matches!(fence_char, Some(b'`' | b'~')) {
            let ch = fence_char.unwrap_or(b'`');
            let len = trimmed.bytes().take_while(|&b| b == ch).count();
            if len >= 3 {
                match fence {
                    None => {
                        fence = Some((ch, len));
                    }
                    Some((open_ch, open_len))
                        if ch == open_ch && len >= open_len && trimmed[len..].trim().is_empty() =>
                    {
                        fence = None;
                    }
                    _ => {}
                }
                kept.push(line);
                continue;
            }
        }
        if fence.is_none()
            && (trimmed.starts_with("# ") || trimmed.starts_with("#\t") || trimmed == "#")
        {
            continue;
        }
        kept.push(line);
    }
    let clean_text = kept.join("\n");
    if clean_text.trim().is_empty() {
        return Err(invalid("清理一级标题后知识正文为空，请补充内容"));
    }
    let body = format!(
        "# {}\n\n{}\n\n来源 {}\n",
        title.trim(),
        clean_text.trim(),
        source.wiki()
    );
    let draft = Draft {
        id,
        title,
        slug: slug.filter(|s| !s.trim().is_empty()),
        tags,
        body,
        kind: Kind::Knowledge,
    };
    let (path, raw) = draft
        .render(store.workspace(), store.layout(), store.year())
        .map_err(invalid)?;
    let proposed = Arc::new(
        Page::parse(store.workspace(), store.layout(), path, raw.into()).map_err(invalid)?,
    );
    let digest = Fingerprint::of(&(&source.version, &proposed.version, &proposed.path))?;
    Ok(Archive {
        source,
        proposed,
        digest,
    })
}
impl Archive {
    /// 持锁后对照原文版本、目标 ID 和链接再生成写入。
    pub fn checked(&self, library: &crate::documents::Library) -> io::Result<WritePlan> {
        if !library
            .find(&self.source.document.key)
            .is_some_and(|p| p.version == self.source.version && p.path == self.source.path)
            || library.find(&self.proposed.document.key).is_some()
            || library.pages.values().any(|p| p.path == self.proposed.path)
            || Fingerprint::of(&(
                &self.source.version,
                &self.proposed.version,
                &self.proposed.path,
            ))? != self.digest
        {
            return Err(invalid("来源已变或归档重名，未写入"));
        }
        Ok(WritePlan {
            before: None,
            after: self.proposed.clone(),
            decision: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验空草稿、跨工作区隔离、越界路径与非法 UTF-8 选区边界拦截。
    #[test]
    fn drafts_present_and_check_enforce_workspace_and_utf8_bounds() {
        let ws = WorkspaceKey::fresh();
        let other = WorkspaceKey::fresh();
        let mut drafts = Drafts::empty(ws);
        assert!(!drafts.present());
        assert!(drafts.check(ws).is_ok());
        assert!(drafts.check(other).is_err());

        drafts.source = Some(SourceDraft {
            key: DocKey {
                workspace: ws,
                id: "REQ-1".into(),
            },
            round: 1,
            repo: "api".into(),
            receipt: Uuid::new_v4(),
            tabs: vec![Buffer {
                path: PathBuf::from("src/lib.rs"),
                opened: "中文".into(),
                local: "中文".into(),
                selections: vec![(0..3, false)],
                scroll: 0,
            }],
            current: 0,
            filter: String::new(),
        });
        assert!(drafts.present());
        assert!(drafts.check(ws).is_ok());

        // 非 UTF-8 字符边界应被拦截。
        if let Some(s) = &mut drafts.source {
            s.tabs[0].selections = vec![(1..2, false)];
        }
        assert!(drafts.check(ws).is_err());

        // 越界路径应被拦截。
        if let Some(s) = &mut drafts.source {
            s.tabs[0].selections = vec![(0..3, false)];
            s.tabs[0].path = PathBuf::from("../escape.rs");
        }
        assert!(drafts.check(ws).is_err());
    }
}
