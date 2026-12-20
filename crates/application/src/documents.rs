//! 文档读写用例。Markdown 决定身份与关系，SQLite 和监听仅提供可恢复的投影。

use crate::{invalid, policy::Fingerprint};
use gitspace_domain::{
    WorkspaceKey,
    documents::{
        Changes, DocKey, Document, Draft, Kind, Layout, Relation, strip_project_prefix,
    },
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// 打开时的不可变正文及其身份。保存必须带回此版本。
#[derive(Clone, Debug)]
pub struct Page {
    /// 本区文档根下的相对路径。
    pub path: PathBuf,
    /// 原始字节的摘要，包含换行与 BOM。
    pub version: Fingerprint,
    /// 从原文解析的业务字段。
    pub document: Document,
    /// 始终保留打开时的原文以供冲突对比。
    pub raw: Arc<str>,
}

impl Page {
    /// 从当前区的主记录生成可读页面。
    pub fn parse(
        key: WorkspaceKey,
        layout: &Layout,
        path: PathBuf,
        raw: Arc<str>,
    ) -> Result<Self, String> {
        let document = Document::parse(key, layout, &path, &raw)?;
        Ok(Self {
            path,
            version: Fingerprint::bytes(raw.as_bytes()),
            document,
            raw,
        })
    }

    /// 不含 Frontmatter 的原始 Markdown。
    pub fn body(&self) -> &str {
        &self.raw[self.document.body_start..]
    }

    /// 生成可插入 Obsidian 的精确双链，项目文档剥离内部 `@project/` 前缀。
    pub fn wiki(&self) -> String {
        if let Some(rel) = strip_project_prefix(&self.path) {
            return format!(
                "[[{}|{}]]",
                rel.with_extension("").display(),
                self.document.title
            );
        }
        let path = self.path.with_extension("");
        format!("[[{}|{}]]", path.display(), self.document.key.id)
    }
}

/// 一条本区关系。反向查询使用同一份源关系。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Edge {
    /// 来源主记录。
    pub from: String,
    /// 已核实的本区目标。
    pub to: String,
    /// 元数据声明或正文双链。
    pub kind: Relation,
}

/// 当前视图只接收一个工作区的不可变集合。无法登记的文件仅暴露路径和阻因。
#[derive(Clone, Debug)]
pub struct Library {
    /// 查询边界。
    pub workspace: WorkspaceKey,
    /// 唯一 ID 对应的有效记录。
    pub pages: BTreeMap<String, Arc<Page>>,
    /// 由来源正文重新推导，非独立真源。
    pub edges: BTreeSet<Edge>,
    /// 重复 ID、无效链接及不可编辑源。
    pub issues: BTreeMap<PathBuf, String>,
}

/// 扫描适配器按路径提供原文，解析错误不影响其他记录的阅读。
pub type Sources = BTreeMap<PathBuf, Result<Arc<Page>, String>>;

impl Library {
    /// 先聚合同区身份再解析双链。目录枚举顺序不得决定重复 ID 的归属。
    pub fn assemble(workspace: WorkspaceKey, sources: &Sources) -> Self {
        let mut result = Self {
            workspace,
            pages: BTreeMap::new(),
            edges: BTreeSet::new(),
            issues: BTreeMap::new(),
        };
        let mut duplicates = BTreeSet::new();
        for (path, source) in sources {
            let page = match source {
                Ok(page) if page.document.key.workspace == workspace && &page.path == path => page,
                Ok(_) => {
                    result
                        .issues
                        .insert(path.clone(), "工作区或路径不符".into());
                    continue;
                }
                Err(error) => {
                    result.issues.insert(path.clone(), error.clone());
                    continue;
                }
            };
            let id = &page.document.key.id;
            if let Some(first) = result.pages.remove(id) {
                result
                    .issues
                    .insert(first.path.clone(), format!("重复 ID · {id}"));
                duplicates.insert(id.clone());
            }
            if duplicates.contains(id) {
                result
                    .issues
                    .insert(path.clone(), format!("重复 ID · {id}"));
            } else {
                result.pages.insert(id.clone(), page.clone());
            }
        }
        let paths: BTreeMap<_, _> = result
            .pages
            .iter()
            .map(|(id, p)| (p.path.with_extension(""), id))
            .collect();
        // 仅在无歧义时登记项目相对路径与纯文件名索引，供 Obsidian `[[短名]]` 与 `[[docs/xx]]` 解析。
        let mut project_paths: BTreeMap<PathBuf, Option<&String>> = BTreeMap::new();
        let mut unique_stems: BTreeMap<String, Option<&String>> = BTreeMap::new();
        for (id, p) in &result.pages {
            if let Some(rel) = strip_project_prefix(&p.path) {
                project_paths
                    .entry(rel.with_extension(""))
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(id));
            }
            if let Some(stem) = p.path.file_stem().and_then(|s| s.to_str()) {
                unique_stems
                    .entry(stem.to_owned())
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(id));
            }
        }
        for (id, page) in &result.pages {
            for reference in &page.document.references {
                let target = paths
                    .get(Path::new(&reference.target))
                    .copied()
                    .or_else(|| {
                        result
                            .pages
                            .get_key_value(&reference.target)
                            .map(|(to, _)| to)
                    })
                    .or_else(|| {
                        if reference.kind == Relation::Wiki {
                            project_paths
                                .get(Path::new(&reference.target))
                                .and_then(|v| *v)
                                .or_else(|| unique_stems.get(&reference.target).and_then(|v| *v))
                        } else {
                            None
                        }
                    });
                let Some(to) = target.filter(|to| *to != id) else {
                    if reference.kind != Relation::Wiki {
                        result.issues.insert(
                            page.path.clone(),
                            format!("目标未在本区唯一登记或为自身 · {}", reference.target),
                        );
                    }
                    continue;
                };
                result.edges.insert(Edge {
                    from: id.clone(),
                    to: to.clone(),
                    kind: reference.kind,
                });
            }
        }
        result.remove_cycles();
        result
    }

    /// 消除所有能在有限步到达叶子的依赖，剩余起点处于环中或依赖环。
    fn remove_cycles(&mut self) {
        let mut outgoing: BTreeMap<String, usize> = BTreeMap::new();
        let mut parents: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for edge in &self.edges {
            if matches!(edge.kind, Relation::Requires | Relation::Reopens) {
                *outgoing.entry(edge.from.clone()).or_default() += 1;
                parents
                    .entry(edge.to.clone())
                    .or_default()
                    .push(edge.from.clone());
            }
        }
        let mut leaves: Vec<_> = self
            .pages
            .keys()
            .filter(|id| !outgoing.contains_key(*id))
            .cloned()
            .collect();
        while let Some(leaf) = leaves.pop() {
            for parent in parents.remove(&leaf).unwrap_or_default() {
                if let Some(n) = outgoing.get_mut(&parent) {
                    *n -= 1;
                    if *n == 0 {
                        outgoing.remove(&parent);
                        leaves.push(parent);
                    }
                }
            }
        }
        for id in outgoing.keys() {
            self.issues.insert(
                self.pages[id].path.clone(),
                format!("存在循环前置或重开关系 · {id}"),
            );
        }
        self.edges.retain(|e| {
            !outgoing.contains_key(&e.from)
                || !matches!(e.kind, Relation::Requires | Relation::Reopens)
        });
    }

    /// 对外查找必须同时核对隔离键。
    pub fn find(&self, key: &DocKey) -> Option<&Arc<Page>> {
        if key.workspace != self.workspace {
            return None;
        }
        self.pages.get(&key.id)
    }

    /// 相关链接双向去重，实际方向由各自源文件保持。
    pub fn links(&self, key: &DocKey, back: bool) -> BTreeSet<String> {
        if self.find(key).is_none() {
            return BTreeSet::new();
        }
        self.edges
            .iter()
            .filter_map(|e| {
                if back && e.to == key.id {
                    Some(e.from.clone())
                } else if !back && e.from == key.id {
                    Some(e.to.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    /// 以同区路径、ID、内容摘要、关系及格式版核对查询缓存。
    pub fn fingerprint(&self) -> io::Result<Fingerprint> {
        let inputs = self
            .pages
            .iter()
            .map(|(id, page)| (id, &page.path, &page.version))
            .collect::<Vec<_>>();
        Fingerprint::of(&(1u32, self.workspace, inputs, &self.edges))
    }

    /// 缓存不可用时，按源记录查找 ID、标题、属性和正文。
    pub fn search_raw(&self, query: &str) -> Vec<String> {
        let query = query.trim().to_lowercase();
        self.pages
            .iter()
            .filter(|(_, page)| query.is_empty() || page.raw.to_lowercase().contains(&query))
            .map(|(id, _)| id.clone())
            .collect()
    }
}

/// 写入冲突时同时保留三个版本，不自动合并或覆盖。
#[derive(Clone, Debug)]
pub struct Conflict {
    /// 打开版。
    pub opened: Arc<str>,
    /// 准备保存的本地版。
    pub local: Arc<str>,
    /// 当前磁盘版。删除时为空。
    pub disk: Option<Arc<str>>,
}

/// 失败和版本冲突分开，界面可保留编辑器内容。
#[derive(Debug)]
pub enum SaveError {
    /// 外部变动，须人工核对。
    Conflict(Conflict),
    /// IO、范围或业务校验失败。
    Refused(io::Error),
}

impl From<io::Error> for SaveError {
    /// 保留系统错误类型，不在错误消息中带入正文。
    fn from(error: io::Error) -> Self {
        Self::Refused(error)
    }
}

/// 只有完成单区校验的变更能交给写适配器。
pub struct WritePlan {
    pub(crate) before: Option<Arc<Page>>,
    pub(crate) after: Arc<Page>,
    pub(crate) decision: Option<crate::work::Decision>,
}

impl WritePlan {
    /// 受控流转的复核信息与脱敏凭据，普通编辑没有这部分。
    pub fn decision(&self) -> Option<&crate::work::Decision> {
        self.decision.as_ref()
    }
    /// 打开时的原文。新建没有旧版。
    pub fn original(&self) -> Option<&Page> {
        self.before.as_deref()
    }
    /// 明确的写入内容与位置。
    pub fn proposed(&self) -> &Arc<Page> {
        &self.after
    }
    /// 确认磁盘原文与打开版一致，文件新增或消失均视作变化。
    pub fn compare(&self, disk: Option<Arc<str>>) -> Result<(), SaveError> {
        if disk.as_deref() != self.original().map(|p| p.raw.as_ref()) {
            return Err(SaveError::Conflict(Conflict {
                opened: self.original().map(|p| p.raw.clone()).unwrap_or_default(),
                local: self.after.raw.clone(),
                disk,
            }));
        }
        Ok(())
    }

    /// 锁内重查全体 ID 与引用，不把缓存当成保存许可。
    pub fn validate(&self, current: &Sources) -> Result<(), SaveError> {
        let mut next = current.clone();
        next.insert(self.after.path.clone(), Ok(self.after.clone()));
        let library = Library::assemble(self.after.document.key.workspace, &next);
        if let Some((path, issue)) = library.issues.iter().next() {
            return Err(invalid(format!("{} · {issue}", path.display())).into());
        }
        Ok(())
    }
}

/// 由本区适配器实现，所有写操作都需要真实文档绑定。
pub trait DocumentStore {
    /// 当前目录的稳定归属。
    fn workspace(&self) -> WorkspaceKey;
    /// 初始化时确认的布局。
    fn layout(&self) -> &Layout;
    /// 首次命名使用的本地年份。
    fn year(&self) -> i16;
    /// 首次命名使用的本地月份（默认 1，仅供按月归档布局使用）。
    fn month(&self) -> u8 {
        1
    }
    /// 串行复核、保留前像、原子保存并回读。
    fn publish_document(&self, plan: WritePlan) -> Result<(), SaveError>;
}

/// 新建只产生初始文档，不登记任务、执行审批或建树。
pub fn create_document(store: &impl DocumentStore, draft: &Draft) -> Result<Arc<Page>, SaveError> {
    if draft.kind == Kind::Project {
        return Err(invalid("项目文档为只读发现，请通过外部编辑器或源码仓库修改").into());
    }
    let key = store.workspace();
    let layout = store.layout();
    let (path, raw) = draft
        .render_at(key, layout, store.year(), Some(store.month()))
        .map_err(invalid)?;
    let after = Arc::new(Page::parse(key, layout, path, raw.into()).map_err(invalid)?);
    store.publish_document(WritePlan {
        decision: None,
        before: None,
        after: after.clone(),
    })?;
    Ok(after)
}

/// 标题及正文可编辑，不能经本文档接口改状态、工作区、ID 或轮次。
pub fn save_document(
    store: &impl DocumentStore,
    before: Arc<Page>,
    changes: &Changes,
) -> Result<Arc<Page>, SaveError> {
    if store.workspace() != before.document.key.workspace {
        return Err(invalid("工作区已切换，拒绝跨区写入").into());
    }
    if before.document.kind == Kind::Project {
        return Err(invalid("项目文档为只读发现，请通过外部编辑器或源码仓库修改").into());
    }
    if before.document.project.is_some() && before.document.state.as_deref() == Some("done") {
        return Err(invalid("完成轮次已冻结，不能用通用文档编辑覆盖").into());
    }
    let layout = store.layout();
    let text = Document::edit(&before.raw, layout, changes).map_err(invalid)?;
    save_raw(store, before, text)
}

/// 原文与表单共用同一份受管字段比较和条件写入协议。
pub fn save_raw(
    store: &impl DocumentStore,
    before: Arc<Page>,
    text: String,
) -> Result<Arc<Page>, SaveError> {
    if store.workspace() != before.document.key.workspace
        || before.document.project.is_some() && before.document.state.as_deref() == Some("done")
    {
        return Err(invalid("文档已冻结或当前工作区已变化").into());
    }
    if before.document.kind == Kind::Project {
        return Err(invalid("项目文档为只读发现，请通过外部编辑器或源码仓库修改").into());
    }
    let layout = store.layout();
    Document::check_edit(&before.raw, &text, layout).map_err(invalid)?;
    let after = Arc::new(
        Page::parse(store.workspace(), layout, before.path.clone(), text.into())
            .map_err(invalid)?,
    );
    if after.document.key != before.document.key {
        return Err(invalid("文档身份已变更").into());
    }
    store.publish_document(WritePlan {
        decision: None,
        before: Some(before),
        after: after.clone(),
    })?;
    Ok(after)
}

/// 更新轻量需求文档的状态属性（仅限非受管项目需求，受管项目须经交付/结案流转）。
pub fn set_requirement_state(
    store: &impl DocumentStore,
    before: Arc<Page>,
    next_state: &str,
) -> Result<Arc<Page>, SaveError> {
    if store.workspace() != before.document.key.workspace {
        return Err(invalid("工作区已切换，拒绝跨区写入").into());
    }
    if before.document.kind != Kind::Requirement {
        return Err(invalid("仅需求文档支持直接流转状态").into());
    }
    if before.document.project.is_some() {
        return Err(invalid("受管项目需求请通过「交付与结案」流程更新状态").into());
    }
    if !matches!(next_state, "new" | "active" | "review" | "done") {
        return Err(invalid(format!("不支持的需求状态：{next_state}")).into());
    }
    if before.document.state.as_deref() == Some(next_state) {
        return Ok(before);
    }
    let layout = store.layout();
    let text = Document::upsert_state(&before.raw, layout, next_state).map_err(invalid)?;
    let after = Arc::new(
        Page::parse(store.workspace(), layout, before.path.clone(), text.into())
            .map_err(invalid)?,
    );
    if after.document.key != before.document.key {
        return Err(invalid("文档身份已变更").into());
    }
    store.publish_document(WritePlan {
        decision: None,
        before: Some(before),
        after: after.clone(),
    })?;
    Ok(after)
}

#[cfg(test)]
mod tests;
