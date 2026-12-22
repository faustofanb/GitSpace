//! 文档读写用例。Markdown 决定身份与关系，SQLite 和监听仅提供可恢复的投影。

use crate::{invalid, policy::Fingerprint};
use gitspace_domain::{
    WorkspaceKey,
    documents::{
        Changes, DocKey, Document, Draft, Kind, Layout, Relation, is_extra_path,
        is_sensitive_doc_name, parse_extra_path, parse_numeric_prefix, strip_project_prefix,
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

    /// 生成可插入 Obsidian 的精确双链，项目/额外目录与脚本文档采用无歧义格式。
    pub fn wiki(&self) -> String {
        if let Some(rel) = strip_project_prefix(&self.path) {
            return format!(
                "[[{}|{}]]",
                rel.with_extension("").display(),
                self.document.title
            );
        }
        if is_extra_path(&self.path) {
            let target = if self.document.format.is_markdown() {
                self.path.with_extension("")
            } else {
                self.path.clone()
            };
            return format!("[[{}|{}]]", target.display(), self.document.title);
        }
        if !self.document.format.is_markdown() {
            return format!("[[{}|{}]]", self.path.display(), self.document.title);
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
        let index = LinkIndex::build(&result.pages);
        for (id, page) in &result.pages {
            for reference in &page.document.references {
                let target = if reference.kind == Relation::Wiki {
                    index.resolve(&result.pages, Some(&page.path), &reference.target)
                } else {
                    index.resolve_strict(&result.pages, &reference.target)
                };
                let Some(to) = target.filter(|to| to != id) else {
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
                    to,
                    kind: reference.kind,
                });
            }
        }
        result.remove_cycles();
        result
    }

    /// 统一解析双链或相对 Markdown 链接目标，供正文跳转与关系图谱共用。
    pub fn resolve_link(&self, from_path: Option<&Path>, raw_target: &str) -> Option<String> {
        let trimmed = raw_target.trim();
        if trimmed.is_empty() {
            return None;
        }
        let scoped = if let Some((scope, rest)) = trimmed.split_once("::") {
            if uuid::Uuid::parse_str(scope).ok() != Some(self.workspace.0) {
                return None;
            }
            rest
        } else {
            trimmed
        };
        let without_frag = scoped
            .split(['|', '#', '?'])
            .next()
            .unwrap_or_default()
            .trim();
        if without_frag.is_empty() {
            return None;
        }
        let decoded = decode_percent_utf8(without_frag).replace('\\', "/");
        LinkIndex::build(&self.pages).resolve(&self.pages, from_path, &decoded)
    }

    /// 返回当前文档中未能在本区解析的双链/相对链接目标（用于右栏诊断提示）。
    pub fn unresolved_links(&self, key: &DocKey) -> Vec<String> {
        let Some(page) = self.find(key) else {
            return Vec::new();
        };
        let index = LinkIndex::build(&self.pages);
        let mut missing = Vec::new();
        for reference in &page.document.references {
            let resolved = if reference.kind == Relation::Wiki {
                index.resolve(&self.pages, Some(&page.path), &reference.target)
            } else {
                index.resolve_strict(&self.pages, &reference.target)
            };
            if resolved.is_none() || resolved.as_deref() == Some(key.id.as_str()) {
                missing.push(reference.target.clone());
            }
        }
        missing
    }

    /// 返回指定需求目录下的全部主文档、编号子文档与脚本文档（主文档置顶，其余按数字前缀升序）。
    pub fn requirement_docs(&self, req_id: &str) -> Vec<Arc<Page>> {
        let req_page = self.pages.get(req_id);
        let req_dir = req_page
            .filter(|p| p.document.kind == Kind::Requirement)
            .and_then(|p| p.path.parent());
        let mut items: Vec<Arc<Page>> = self
            .pages
            .values()
            .filter(|p| {
                p.document.key.id == req_id
                    || p.document.owner_requirement.as_deref() == Some(req_id)
                    || req_dir.is_some_and(|dir| p.path.starts_with(dir))
            })
            .cloned()
            .collect();
        items.sort_by(|a, b| {
            let a_main = a.document.key.id == req_id && a.document.kind == Kind::Requirement;
            let b_main = b.document.key.id == req_id && b.document.kind == Kind::Requirement;
            match (a_main, b_main) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => {
                    let a_name = a
                        .path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default();
                    let b_name = b
                        .path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default();
                    let a_seq = parse_numeric_prefix(a_name);
                    let b_seq = parse_numeric_prefix(b_name);
                    match (a_seq, b_seq) {
                        (Some(x), Some(y)) => x.cmp(&y).then_with(|| a.path.cmp(&b.path)),
                        (Some(_), None) => std::cmp::Ordering::Less,
                        (None, Some(_)) => std::cmp::Ordering::Greater,
                        (None, None) => a.path.cmp(&b.path),
                    }
                }
            }
        });
        items
    }

    /// 计算指定需求目录下一个可用的数字编号（综合已有前缀与 `session_docs.start_index`）。
    pub fn next_session_seq(&self, req_id: &str, layout: &Layout) -> u16 {
        let mut max_seen: Option<u32> = None;
        for page in self.requirement_docs(req_id) {
            if page.document.key.id == req_id && page.document.kind == Kind::Requirement {
                continue;
            }
            if let Some(name) = page.path.file_name().and_then(|s| s.to_str())
                && let Some(num) = parse_numeric_prefix(name)
            {
                max_seen = Some(max_seen.map_or(num, |m| m.max(num)));
            }
        }
        let start = u32::from(layout.session_docs.start_index);
        let next = max_seen.map_or(start, |m| m.saturating_add(1).max(start));
        next.min(u32::from(u16::MAX)) as u16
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
        Fingerprint::of(&(2u32, self.workspace, inputs, &self.edges))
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

/// 在指定相对路径新建文档或脚本文档（遵循条件写入、敏感文件拦截与只读保护）。
pub fn create_file_document(
    store: &impl DocumentStore,
    relative_path: PathBuf,
    raw: String,
) -> Result<Arc<Page>, SaveError> {
    if is_sensitive_doc_name(&relative_path) {
        return Err(invalid("敏感文件名禁止写入文档库").into());
    }
    let key = store.workspace();
    let layout = store.layout();
    let after = Arc::new(Page::parse(key, layout, relative_path, raw.into()).map_err(invalid)?);
    if after.document.kind == Kind::Project {
        return Err(invalid("目标目录为只读文档源，禁止创建或覆盖").into());
    }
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
    let text = Document::edit_for(&before.path, &before.raw, layout, changes).map_err(invalid)?;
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
    Document::check_edit_for(&before.path, &before.raw, &text, layout).map_err(invalid)?;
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

/// 更新 Markdown 文档的业务标签列表（写入 YAML Frontmatter `tags` 数组，归一化、去重；空数组清除标签），
/// 保留受管工作流字段与正文。只读项目文档、非 Markdown 脚本以及已结案/已完成的受管项目需求不允许直接修改。
pub fn set_document_tags(
    store: &impl DocumentStore,
    before: Arc<Page>,
    tags: &[String],
) -> Result<Arc<Page>, SaveError> {
    if store.workspace() != before.document.key.workspace {
        return Err(invalid("工作区已切换，拒绝跨区写入").into());
    }
    if before.document.kind == Kind::Project {
        return Err(invalid("项目只读文档不支持写入业务标签").into());
    }
    if !before.document.format.is_markdown() {
        return Err(invalid("仅 Markdown 文档支持写入 Frontmatter 业务标签").into());
    }
    if let Some(project) = &before.document.project
        && (before.document.state.as_deref() == Some("done") || project.closure.is_some())
    {
        return Err(invalid("已完成或已结案的受管需求不可直接修改元数据").into());
    }
    let next_tags = gitspace_domain::documents::normalize_tags(tags.iter().cloned());
    if before.document.tags == next_tags {
        return Ok(before);
    }
    let layout = store.layout();
    let text = Document::upsert_tags(&before.raw, layout, &next_tags).map_err(invalid)?;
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

/// 更新需求文档的业务标签列表（归一化、去重；空数组清除标签），保留受管工作流字段与正文。
/// 已结案/已完成（`done` 或存在 `closure`）的受管项目需求不允许直接修改，避免破坏收据签名。
pub fn set_requirement_tags(
    store: &impl DocumentStore,
    before: Arc<Page>,
    tags: &[String],
) -> Result<Arc<Page>, SaveError> {
    if before.document.kind != Kind::Requirement {
        return Err(invalid("仅需求文档支持维护业务标签").into());
    }
    set_document_tags(store, before, tags)
}

/// 轻度 URL 百分号解码（仅接受有效 UTF-8 字节序列）。
fn decode_percent_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 基于来源路径归一化相对链接，保持 `@project/` 或 `@extra/<id>/` 边界。
fn resolve_relative_path(from: &Path, target: &str) -> Option<PathBuf> {
    if target.starts_with('/') || target.starts_with('@') {
        return None;
    }
    let (prefix, mut segs): (Option<PathBuf>, Vec<String>) =
        if let Some(rel) = strip_project_prefix(from) {
            let s = rel
                .parent()
                .map(|p| {
                    p.components()
                        .filter_map(|c| c.as_os_str().to_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            (Some(PathBuf::from("@project")), s)
        } else if let Some((extra_id, rel)) = parse_extra_path(from) {
            let s = rel
                .parent()
                .map(|p| {
                    p.components()
                        .filter_map(|c| c.as_os_str().to_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            (Some(PathBuf::from("@extra").join(extra_id)), s)
        } else {
            let s = from
                .parent()
                .map(|p| {
                    p.components()
                        .filter_map(|c| c.as_os_str().to_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            (None, s)
        };
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if segs.is_empty() {
                    return None;
                }
                segs.pop();
            }
            seg => segs.push(seg.to_owned()),
        }
    }
    if segs.is_empty() {
        return None;
    }
    let mut out = prefix.unwrap_or_default();
    for seg in segs {
        out.push(seg);
    }
    Some(out)
}

/// 单区无歧义链接索引，统一服务图谱建边与正文点击跳转。
struct LinkIndex<'a> {
    exact_full: BTreeMap<PathBuf, &'a String>,
    exact_no_ext: BTreeMap<PathBuf, &'a String>,
    stripped_paths: BTreeMap<PathBuf, Option<&'a String>>,
    req_dirs: BTreeMap<PathBuf, Option<&'a String>>,
    req_dir_names: BTreeMap<String, Option<&'a String>>,
    unique_filenames: BTreeMap<String, Option<&'a String>>,
    unique_stems: BTreeMap<String, Option<&'a String>>,
    unique_titles: BTreeMap<String, Option<&'a String>>,
    unique_titles_ci: BTreeMap<String, Option<&'a String>>,
    unique_aliases: BTreeMap<String, Option<&'a String>>,
}

impl<'a> LinkIndex<'a> {
    fn insert_unique<K: Ord>(map: &mut BTreeMap<K, Option<&'a String>>, key: K, id: &'a String) {
        map.entry(key)
            .and_modify(|slot| {
                if *slot != Some(id) {
                    *slot = None;
                }
            })
            .or_insert(Some(id));
    }

    fn build(pages: &'a BTreeMap<String, Arc<Page>>) -> Self {
        let mut idx = Self {
            exact_full: BTreeMap::new(),
            exact_no_ext: BTreeMap::new(),
            stripped_paths: BTreeMap::new(),
            req_dirs: BTreeMap::new(),
            req_dir_names: BTreeMap::new(),
            unique_filenames: BTreeMap::new(),
            unique_stems: BTreeMap::new(),
            unique_titles: BTreeMap::new(),
            unique_titles_ci: BTreeMap::new(),
            unique_aliases: BTreeMap::new(),
        };
        for (id, p) in pages {
            idx.exact_full.insert(p.path.clone(), id);
            idx.exact_no_ext.insert(p.path.with_extension(""), id);
            if let Some(rel) = strip_project_prefix(&p.path) {
                Self::insert_unique(&mut idx.stripped_paths, rel.to_path_buf(), id);
                Self::insert_unique(&mut idx.stripped_paths, rel.with_extension(""), id);
            } else if let Some((_, rel)) = parse_extra_path(&p.path) {
                Self::insert_unique(&mut idx.stripped_paths, rel.to_path_buf(), id);
                Self::insert_unique(&mut idx.stripped_paths, rel.with_extension(""), id);
            }
            if p.document.kind == Kind::Requirement
                && let Some(parent) = p.path.parent()
                && let Some(name) = parent.file_name().and_then(|s| s.to_str())
                && name.contains("__")
            {
                Self::insert_unique(&mut idx.req_dirs, parent.to_path_buf(), id);
                Self::insert_unique(&mut idx.req_dir_names, name.to_owned(), id);
            }
            if let Some(fname) = p.path.file_name().and_then(|s| s.to_str()) {
                Self::insert_unique(&mut idx.unique_filenames, fname.to_owned(), id);
            }
            if p.document.format.is_markdown()
                && let Some(stem) = p.path.file_stem().and_then(|s| s.to_str())
            {
                Self::insert_unique(&mut idx.unique_stems, stem.to_owned(), id);
            }
            let title = p.document.title.trim();
            if !title.is_empty() {
                Self::insert_unique(&mut idx.unique_titles, title.to_owned(), id);
                Self::insert_unique(&mut idx.unique_titles_ci, title.to_lowercase(), id);
            }
            for alias in &p.document.aliases {
                let a = alias.trim();
                if !a.is_empty() {
                    Self::insert_unique(&mut idx.unique_aliases, a.to_lowercase(), id);
                }
            }
        }
        idx
    }

    /// 严格解析（仅用于 YAML `relations`）：要求精确路径或精确 ID。
    fn resolve_strict(&self, pages: &BTreeMap<String, Arc<Page>>, target: &str) -> Option<String> {
        let p = Path::new(target);
        self.exact_full
            .get(p)
            .or_else(|| self.exact_no_ext.get(p))
            .copied()
            .cloned()
            .or_else(|| pages.contains_key(target).then(|| target.to_owned()))
    }

    /// 完整解析（用于正文双链与站内相对链接），仅返回唯一无歧义目标。
    fn resolve(
        &self,
        pages: &BTreeMap<String, Arc<Page>>,
        from_path: Option<&Path>,
        target: &str,
    ) -> Option<String> {
        let clean = target.trim().trim_start_matches("./").trim_end_matches('/');
        if clean.is_empty() {
            return None;
        }
        // 1. 相对来源路径归一化精确命中
        if let Some(from) = from_path
            && let Some(rel) = resolve_relative_path(from, clean)
        {
            if let Some(id) = self
                .exact_full
                .get(&rel)
                .or_else(|| self.exact_no_ext.get(&rel))
                .or_else(|| self.exact_no_ext.get(&rel.with_extension("")))
            {
                return Some((*id).clone());
            }
            if let Some(id) = self.req_dirs.get(&rel).and_then(|v| *v) {
                return Some(id.clone());
            }
        }
        // 2. 文档库精确路径（含扩展名 / 去 .md）
        let tp = Path::new(clean);
        if let Some(id) = self
            .exact_full
            .get(tp)
            .or_else(|| self.exact_no_ext.get(tp))
            .or_else(|| {
                clean
                    .ends_with(".md")
                    .then(|| self.exact_no_ext.get(&tp.with_extension("")))
                    .flatten()
            })
        {
            return Some((*id).clone());
        }
        // 3. 精确文档 ID
        if pages.contains_key(clean) {
            return Some(clean.to_owned());
        }
        // 4. 剥离 `@project/` 或 `@extra/<id>/` 后的相对路径（无歧义）
        if let Some(id) = self.stripped_paths.get(tp).and_then(|v| *v).or_else(|| {
            clean
                .ends_with(".md")
                .then(|| {
                    self.stripped_paths
                        .get(&tp.with_extension(""))
                        .and_then(|v| *v)
                })
                .flatten()
        }) {
            return Some(id.clone());
        }
        // 5. 需求目录路径或目录名（如 `REQ-xxx__slug`）
        if let Some(id) = self
            .req_dirs
            .get(tp)
            .and_then(|v| *v)
            .or_else(|| self.req_dir_names.get(clean).and_then(|v| *v))
        {
            return Some(id.clone());
        }
        // 6. 唯一文件名（含扩展名，如 `03-存量清理.sql`）或唯一 Markdown stem
        if let Some(id) = self
            .unique_filenames
            .get(clean)
            .and_then(|v| *v)
            .or_else(|| {
                self.unique_stems
                    .get(clean.strip_suffix(".md").unwrap_or(clean))
                    .and_then(|v| *v)
            })
        {
            return Some(id.clone());
        }
        // 7. 唯一标题（精确 → 忽略大小写）或唯一 aliases
        let lower = clean.to_lowercase();
        self.unique_titles
            .get(clean)
            .and_then(|v| *v)
            .or_else(|| self.unique_titles_ci.get(&lower).and_then(|v| *v))
            .or_else(|| self.unique_aliases.get(&lower).and_then(|v| *v))
            .cloned()
    }
}

#[cfg(test)]
mod tests;
