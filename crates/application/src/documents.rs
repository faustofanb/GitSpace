//! 文档读写用例。Markdown 决定身份与关系，SQLite 和监听仅提供可恢复的投影。

use crate::{invalid, policy::Fingerprint};
use gitspace_domain::{
    WorkspaceKey,
    documents::{
        Changes, DocKey, DocOrigin, Document, Draft, FrontmatterPatch, HealthDiagnostic, Kind,
        Layout, QuickFixKind, Relation, is_extra_path, is_sensitive_doc_name, parse_extra_path,
        parse_numeric_prefix, preview_quick_fix, strip_project_prefix,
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

    /// 构造纯图片只读文档页（零二进制正文驻留，基于路径/字节数/修改时间生成版本指纹）。
    pub fn parse_image(
        key: WorkspaceKey,
        layout: &Layout,
        path: PathBuf,
        size: u64,
        modified_ns: i128,
    ) -> Result<Self, String> {
        let document = Document::parse(key, layout, &path, "")?;
        let version =
            Fingerprint::bytes(format!("img:{}:{size}:{modified_ns}", path.display()).as_bytes());
        Ok(Self {
            path,
            version,
            document,
            raw: Arc::from(""),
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

/// 一条带正文引用语境的反向链接记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BacklinkMention {
    /// 引用来源文档 ID。
    pub from: String,
    /// 关系类型。
    pub kind: Relation,
    /// 可选目标标题锚点。
    pub anchor: Option<String>,
    /// 引用所在行号（1-based，YAML 关系为 `None`）。
    pub line: Option<usize>,
    /// 引用行上下文摘录。
    pub context: String,
}

/// 单条无法在本区唯一解析的内部引用（附模糊修复候选）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UnresolvedLink {
    /// 原始目标文本。
    pub target: String,
    /// 所在行号（1-based）。
    pub line: Option<usize>,
    /// 所在行上下文摘录。
    pub context: String,
    /// 根据文件名/标题/ID 相似度推荐的候选目标文档 ID。
    pub candidates: Vec<String>,
}

/// 全库文档健康体检汇总报告（非阻断）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VaultHealthReport {
    /// 按来源文档 ID 分组的断链列表。
    pub broken_links: BTreeMap<String, Vec<UnresolvedLink>>,
    /// 既无出链也无反链的孤立知识文档 ID。
    pub orphans: Vec<String>,
    /// 按文档 ID 分组的规范告警（含 H1、畸形双链等）。
    pub warnings: BTreeMap<String, Vec<HealthDiagnostic>>,
    /// 解析或身份校验异常文档（相对路径 → 原因）。
    pub parse_issues: BTreeMap<PathBuf, String>,
}

impl VaultHealthReport {
    /// 返回全库健康告警总数（断链 + 孤立 + 规范告警 + 解析异常）。
    pub fn total_issues(&self) -> usize {
        let broken: usize = self.broken_links.values().map(Vec::len).sum();
        let warns: usize = self.warnings.values().map(Vec::len).sum();
        broken + self.orphans.len() + warns + self.parse_issues.len()
    }

    /// 返回单篇文档的健康问题数。
    pub fn doc_issue_count(&self, doc_id: &str) -> usize {
        let broken = self.broken_links.get(doc_id).map_or(0, Vec::len);
        let warns = self.warnings.get(doc_id).map_or(0, Vec::len);
        let orphan = usize::from(self.orphans.iter().any(|id| id == doc_id));
        broken + warns + orphan
    }
}

/// 局部知识关联图节点。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalGraphNode {
    /// 文档稳定 ID（断链占位节点以 `missing:<target>` 表示）。
    pub id: String,
    /// 展示标题。
    pub title: String,
    /// 来源分类键（`knowledge` / `requirement` / `session` / `extra` / `project` / `missing`）。
    pub origin_key: &'static str,
    /// 是否只读。
    pub readonly: bool,
    /// 距离中心节点的跳数（0 / 1 / 2）。
    pub hop: usize,
    /// 是否为未解析的断链节点。
    pub missing: bool,
}

/// 局部知识关联图有向边。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LocalGraphEdge {
    /// 起点 ID。
    pub from: String,
    /// 终点 ID。
    pub to: String,
    /// 边关系类型。
    pub kind: Relation,
}

/// 以单篇文档为中心的局部关联图谱。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalGraph {
    /// 中心文档 ID。
    pub center: String,
    /// 图内节点清单。
    pub nodes: Vec<LocalGraphNode>,
    /// 图内有向边清单。
    pub edges: Vec<LocalGraphEdge>,
}

/// 统一文档检索请求（桌面端与 MCP 共用）。
#[derive(Clone, Debug, Default)]
pub struct SearchQuery {
    /// 检索关键词。
    pub text: String,
    /// 可选来源域过滤（`knowledge` / `requirement` / `session` / `extra` / `project`）。
    pub origin: Option<String>,
    /// 可选文档类型过滤。
    pub kind: Option<Kind>,
    /// 可选格式过滤（`markdown` / `script`）。
    pub format: Option<String>,
    /// 可选标签过滤（忽略大小写）。
    pub tag: Option<String>,
    /// 可选限定所属需求 ID。
    pub req_id: Option<String>,
    /// 仅返回可写文档。
    pub writable_only: bool,
    /// 是否按标题段落级切片返回结果。
    pub section_mode: bool,
    /// 返回条数上限（1..=100）。
    pub limit: usize,
}

impl SearchQuery {
    /// 判断文档是否符合当前结构化过滤条件。
    pub fn matches_page(&self, page: &Page) -> bool {
        if let Some(ref want_origin) = self.origin {
            let trimmed = want_origin.trim().to_ascii_lowercase();
            if !trimmed.is_empty() && page.document.origin.key() != trimmed {
                return false;
            }
        }
        if let Some(want_kind) = self.kind
            && page.document.kind != want_kind
        {
            return false;
        }
        if let Some(ref want_fmt) = self.format {
            let trimmed = want_fmt.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                let actual = match page.document.format {
                    gitspace_domain::documents::DocFormat::Markdown => "markdown",
                    gitspace_domain::documents::DocFormat::Script(_) => "script",
                    gitspace_domain::documents::DocFormat::Image(_) => "image",
                };
                if actual != trimmed {
                    return false;
                }
            }
        }
        if let Some(ref want_tag) = self.tag {
            let needle = want_tag.trim().trim_start_matches('#').to_lowercase();
            if !needle.is_empty()
                && !page
                    .document
                    .tags
                    .iter()
                    .any(|t| t.to_lowercase() == needle)
            {
                return false;
            }
        }
        if let Some(ref want_req) = self.req_id {
            let trimmed = want_req.trim();
            if !trimmed.is_empty()
                && page.document.key.id != trimmed
                && page.document.owner_requirement.as_deref() != Some(trimmed)
            {
                return false;
            }
        }
        !(self.writable_only && !page.document.write_policy.is_writable())
    }
}

/// 统一文档检索命中项（附 BM25 分数、命中章节路径与摘要片段）。
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    /// 命中文档 ID。
    pub doc_id: String,
    /// 相关性得分（越大越相关）。
    pub score: f64,
    /// 命中章节面包屑路径。
    pub heading_path: String,
    /// 命中章节标题 slug 锚点。
    pub anchor: String,
    /// 命中起始行号（1-based）。
    pub line: usize,
    /// 可读命中摘要片段。
    pub snippet: String,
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
    /// 一次性预构建的链接索引（消除 UI 每帧重建开销）。
    link_index: Arc<LinkIndex>,
    /// 预计算正链邻接表。
    outgoing: BTreeMap<String, BTreeSet<String>>,
    /// 预计算反链邻接表。
    incoming: BTreeMap<String, BTreeSet<String>>,
    /// 预计算的带上下文反链明细。
    backlink_mentions: BTreeMap<String, Vec<BacklinkMention>>,
    /// 预计算的断链明细（含模糊候选）。
    unresolved_by_doc: BTreeMap<String, Vec<UnresolvedLink>>,
    /// 全库非阻断健康体检报告。
    health: VaultHealthReport,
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
            link_index: Arc::new(LinkIndex::default()),
            outgoing: BTreeMap::new(),
            incoming: BTreeMap::new(),
            backlink_mentions: BTreeMap::new(),
            unresolved_by_doc: BTreeMap::new(),
            health: VaultHealthReport::default(),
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
        let index = Arc::new(LinkIndex::build(&result.pages));
        for (id, page) in &result.pages {
            // 先处理 YAML 严格关系与未包含在 rich_links 中的引用。
            let mut rich_by_norm: BTreeMap<&str, Vec<&gitspace_domain::documents::RichLink>> =
                BTreeMap::new();
            for rl in &page.document.rich_links {
                rich_by_norm
                    .entry(rl.normalized_target.as_str())
                    .or_default()
                    .push(rl);
            }
            let mut seen_broken: BTreeSet<String> = BTreeSet::new();
            for reference in &page.document.references {
                let target = if reference.kind == Relation::Wiki {
                    index.resolve(&result.pages, Some(&page.path), &reference.target)
                } else {
                    index.resolve_strict(&result.pages, &reference.target)
                };
                let Some(to) = target.as_ref().filter(|to| *to != id).cloned() else {
                    // 仅当全部引用均含锚点（同文档锚点跳转如 `[[SelfTitle#h2]]`）时才跳过自身断链提示。
                    if target.as_deref() == Some(id.as_str())
                        && reference.kind == Relation::Wiki
                        && rich_by_norm
                            .get(reference.target.as_str())
                            .is_some_and(|v| !v.is_empty() && v.iter().all(|r| r.anchor.is_some()))
                    {
                        continue;
                    }
                    if reference.kind != Relation::Wiki {
                        result.issues.insert(
                            page.path.clone(),
                            format!("目标未在本区唯一登记或为自身 · {}", reference.target),
                        );
                    }
                    if seen_broken.insert(reference.target.clone()) {
                        let first_rl = rich_by_norm
                            .get(reference.target.as_str())
                            .and_then(|v| v.first().copied());
                        result
                            .unresolved_by_doc
                            .entry(id.clone())
                            .or_default()
                            .push(UnresolvedLink {
                                target: reference.target.clone(),
                                line: first_rl.map(|r| r.line),
                                context: first_rl.map(|r| r.context.clone()).unwrap_or_default(),
                                // 候选建议改为检视器按需计算，避免万级文档装配期出现 O(N*M) 卡顿。
                                candidates: Vec::new(),
                            });
                    }
                    continue;
                };
                result.edges.insert(Edge {
                    from: id.clone(),
                    to: to.clone(),
                    kind: reference.kind,
                });
                if reference.kind != Relation::Wiki {
                    result
                        .backlink_mentions
                        .entry(to)
                        .or_default()
                        .push(BacklinkMention {
                            from: id.clone(),
                            kind: reference.kind,
                            anchor: None,
                            line: None,
                            context: format!("Frontmatter {:?} 关系声明", reference.kind),
                        });
                }
            }
            // 正文富链接保留全部锚点、行号与上下文摘录。
            for rl in &page.document.rich_links {
                if let Some(to) = index
                    .resolve(&result.pages, Some(&page.path), &rl.normalized_target)
                    .filter(|to| to != id)
                {
                    result
                        .backlink_mentions
                        .entry(to)
                        .or_default()
                        .push(BacklinkMention {
                            from: id.clone(),
                            kind: rl.kind,
                            anchor: rl.anchor.clone(),
                            line: Some(rl.line),
                            context: rl.context.clone(),
                        });
                }
            }
            // 收集文档自身解析阶段产生的非阻断规范告警。
            if !page.document.health_warnings.is_empty() {
                result
                    .health
                    .warnings
                    .insert(id.clone(), page.document.health_warnings.clone());
            }
        }
        result.remove_cycles();
        // 基于消环后的最终边集合一次性构建正反邻接表与孤立知识文档体检。
        for edge in &result.edges {
            result
                .outgoing
                .entry(edge.from.clone())
                .or_default()
                .insert(edge.to.clone());
            result
                .incoming
                .entry(edge.to.clone())
                .or_default()
                .insert(edge.from.clone());
        }
        let mut orphans = Vec::new();
        for (id, page) in &result.pages {
            if matches!(page.document.origin, DocOrigin::VaultKnowledge)
                && page.document.format.is_markdown()
                && !result.outgoing.contains_key(id)
                && !result.incoming.contains_key(id)
            {
                orphans.push(id.clone());
            }
        }
        result.health.broken_links = result.unresolved_by_doc.clone();
        result.health.orphans = orphans;
        result.health.parse_issues = result.issues.clone();
        // 清理已成环/删除节点的无效反链摘录并稳定排序。
        let valid_edges = &result.edges;
        for (to, mentions) in &mut result.backlink_mentions {
            mentions.retain(|m| {
                valid_edges.contains(&Edge {
                    from: m.from.clone(),
                    to: to.clone(),
                    kind: m.kind,
                })
            });
            mentions.sort_by(|a, b| a.from.cmp(&b.from).then_with(|| a.line.cmp(&b.line)));
        }
        result.link_index = index;
        result
    }

    /// 统一解析双链或相对 Markdown 链接目标，供正文跳转与关系图谱共用（O(1) 复用预建索引）。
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
        self.link_index.resolve(&self.pages, from_path, &decoded)
    }

    /// 返回当前文档中未能在本区解析的双链/相对链接目标（O(1) 复用预计算结果）。
    pub fn unresolved_links(&self, key: &DocKey) -> Vec<String> {
        if self.find(key).is_none() {
            return Vec::new();
        }
        self.unresolved_by_doc
            .get(&key.id)
            .map(|items| items.iter().map(|u| u.target.clone()).collect())
            .unwrap_or_default()
    }

    /// 返回当前文档断链明细（包含行号、上下文与候选修复目标）。
    pub fn unresolved_details(&self, key: &DocKey) -> &[UnresolvedLink] {
        if self.find(key).is_none() {
            return &[];
        }
        self.unresolved_by_doc
            .get(&key.id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// 返回指向指定文档的全部反向链接语境摘录。
    pub fn backlink_mentions(&self, key: &DocKey) -> &[BacklinkMention] {
        if self.find(key).is_none() {
            return &[];
        }
        self.backlink_mentions
            .get(&key.id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// 返回全库健康体检汇总报告。
    pub fn health_report(&self) -> &VaultHealthReport {
        &self.health
    }

    /// 计算以 `center_id` 为中心的局部关联图谱（支持 1-hop / 2-hop，含断链节点与真实边拓扑）。
    pub fn local_graph(&self, center_id: &str, hops: usize) -> LocalGraph {
        if !self.pages.contains_key(center_id) {
            return LocalGraph::default();
        }
        let max_hops = hops.clamp(1, 2);
        let mut visited: BTreeMap<String, usize> = BTreeMap::new();
        let mut queue = std::collections::VecDeque::new();
        visited.insert(center_id.to_owned(), 0);
        queue.push_back((center_id.to_owned(), 0usize));
        while let Some((cur, depth)) = queue.pop_front() {
            if depth >= max_hops {
                continue;
            }
            let next_depth = depth + 1;
            if let Some(outs) = self.outgoing.get(&cur) {
                for to in outs {
                    if visited.len() < 40 && !visited.contains_key(to) {
                        visited.insert(to.clone(), next_depth);
                        queue.push_back((to.clone(), next_depth));
                    }
                }
            }
            if let Some(ins) = self.incoming.get(&cur) {
                for from in ins {
                    if visited.len() < 40 && !visited.contains_key(from) {
                        visited.insert(from.clone(), next_depth);
                        queue.push_back((from.clone(), next_depth));
                    }
                }
            }
        }
        let mut nodes: Vec<LocalGraphNode> = visited
            .iter()
            .filter_map(|(id, hop)| {
                let page = self.pages.get(id)?;
                Some(LocalGraphNode {
                    id: id.clone(),
                    title: page.document.title.clone(),
                    origin_key: page.document.origin.key(),
                    readonly: page.document.write_policy.is_readonly(),
                    hop: *hop,
                    missing: false,
                })
            })
            .collect();
        let mut edges: BTreeSet<LocalGraphEdge> = self
            .edges
            .iter()
            .filter(|e| visited.contains_key(&e.from) && visited.contains_key(&e.to))
            .map(|e| LocalGraphEdge {
                from: e.from.clone(),
                to: e.to.clone(),
                kind: e.kind,
            })
            .collect();
        // 附带中心文档直连的断链占位节点（最多 6 个）。
        if let Some(broken) = self.unresolved_by_doc.get(center_id) {
            for u in broken.iter().take(6) {
                let ghost_id = format!("missing:{}", u.target);
                nodes.push(LocalGraphNode {
                    id: ghost_id.clone(),
                    title: u.target.clone(),
                    origin_key: "missing",
                    readonly: false,
                    hop: 1,
                    missing: true,
                });
                edges.insert(LocalGraphEdge {
                    from: center_id.to_owned(),
                    to: ghost_id,
                    kind: Relation::Wiki,
                });
            }
        }
        LocalGraph {
            center: center_id.to_owned(),
            nodes,
            edges: edges.into_iter().collect(),
        }
    }

    /// 缓存不可用时的统一内存检索回退（支持过滤条件、简单加权排序与章节切片摘录）。
    pub fn search_hits(&self, query: &SearchQuery) -> Vec<SearchHit> {
        let needle = query.text.trim().to_lowercase();
        let limit = if query.limit == 0 {
            20
        } else {
            query.limit.clamp(1, 100)
        };
        let mut hits = Vec::new();
        for (id, page) in &self.pages {
            if !query.matches_page(page) {
                continue;
            }
            if needle.is_empty() {
                hits.push(SearchHit {
                    doc_id: id.clone(),
                    score: 1.0,
                    heading_path: String::new(),
                    anchor: String::new(),
                    line: 1,
                    snippet: first_body_snippet(page.body()),
                });
                continue;
            }
            let title_hit = page.document.title.to_lowercase().contains(&needle);
            let alias_hit = page
                .document
                .aliases
                .iter()
                .any(|a| a.to_lowercase().contains(&needle));
            let tag_hit = page
                .document
                .tags
                .iter()
                .any(|t| t.to_lowercase().contains(&needle));
            let id_hit = id.to_lowercase().contains(&needle);
            let raw_hit = page.raw.to_lowercase().contains(&needle);
            if !(title_hit || alias_hit || tag_hit || id_hit || raw_hit) {
                continue;
            }
            let base_score = (if title_hit { 10.0 } else { 0.0 })
                + (if id_hit { 8.0 } else { 0.0 })
                + (if alias_hit { 6.0 } else { 0.0 })
                + (if tag_hit { 5.0 } else { 0.0 })
                + (if raw_hit { 1.0 } else { 0.0 });
            if query.section_mode && !page.document.sections.is_empty() {
                let mut matched_section = false;
                for sec in &page.document.sections {
                    if sec.heading_path.to_lowercase().contains(&needle)
                        || sec.text.to_lowercase().contains(&needle)
                    {
                        matched_section = true;
                        let sec_score = base_score
                            + if sec.heading_path.to_lowercase().contains(&needle) {
                                4.0
                            } else {
                                0.0
                            };
                        hits.push(SearchHit {
                            doc_id: id.clone(),
                            score: sec_score,
                            heading_path: sec.heading_path.clone(),
                            anchor: sec.anchor.clone(),
                            line: sec.start_line,
                            snippet: snippet_around(&sec.text, &needle),
                        });
                    }
                }
                if !matched_section {
                    hits.push(SearchHit {
                        doc_id: id.clone(),
                        score: base_score,
                        heading_path: String::new(),
                        anchor: String::new(),
                        line: 1,
                        snippet: snippet_around(page.body(), &needle),
                    });
                }
            } else {
                let (heading_path, anchor, line, snippet) = page
                    .document
                    .sections
                    .iter()
                    .find(|sec| {
                        sec.heading_path.to_lowercase().contains(&needle)
                            || sec.text.to_lowercase().contains(&needle)
                    })
                    .map(|sec| {
                        (
                            sec.heading_path.clone(),
                            sec.anchor.clone(),
                            sec.start_line,
                            snippet_around(&sec.text, &needle),
                        )
                    })
                    .unwrap_or_else(|| {
                        (
                            String::new(),
                            String::new(),
                            1,
                            snippet_around(page.body(), &needle),
                        )
                    });
                hits.push(SearchHit {
                    doc_id: id.clone(),
                    score: base_score,
                    heading_path,
                    anchor,
                    line,
                    snippet,
                });
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.doc_id.cmp(&b.doc_id))
                .then_with(|| a.line.cmp(&b.line))
        });
        hits.truncate(limit);
        hits
    }

    /// 返回指定需求目录下的全部主文档、编号子文档与脚本文档（排除图片资产，主文档置顶，其余按数字前缀升序）。
    pub fn requirement_docs(&self, req_id: &str) -> Vec<Arc<Page>> {
        let req_page = self.pages.get(req_id);
        let req_dir = req_page
            .filter(|p| p.document.kind == Kind::Requirement)
            .and_then(|p| p.path.parent());
        let mut items: Vec<Arc<Page>> = self
            .pages
            .values()
            .filter(|p| {
                !p.document.format.is_image()
                    && (p.document.key.id == req_id
                        || p.document.owner_requirement.as_deref() == Some(req_id)
                        || req_dir.is_some_and(|dir| p.path.starts_with(dir)))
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

    /// 相关链接双向去重，实际方向由各自源文件保持（O(1) 复用预计算邻接表）。
    pub fn links(&self, key: &DocKey, back: bool) -> BTreeSet<String> {
        if self.find(key).is_none() {
            return BTreeSet::new();
        }
        if back {
            self.incoming.get(&key.id).cloned().unwrap_or_default()
        } else {
            self.outgoing.get(&key.id).cloned().unwrap_or_default()
        }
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
    if !after.document.write_policy.is_writable() {
        return Err(invalid(after.document.write_policy.reason_text()).into());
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
    let layout = store.layout();
    let live_policy = layout.write_policy(
        &before.path,
        before.document.project.as_ref(),
        before.document.state.as_deref(),
    );
    if !before.document.write_policy.is_writable() || !live_policy.is_writable() {
        return Err(invalid(live_policy.reason_text()).into());
    }
    if let Some(project) = &before.document.project
        && (before.document.state.as_deref() == Some("done") || project.closure.is_some())
    {
        return Err(invalid("完成轮次已冻结，不能用通用文档编辑覆盖").into());
    }
    let text = Document::edit_for(&before.path, &before.raw, layout, changes).map_err(invalid)?;
    save_raw(store, before, text)
}

/// 原文与表单共用同一份受管字段比较和条件写入协议。
pub fn save_raw(
    store: &impl DocumentStore,
    before: Arc<Page>,
    text: String,
) -> Result<Arc<Page>, SaveError> {
    if store.workspace() != before.document.key.workspace {
        return Err(invalid("文档已冻结或当前工作区已变化").into());
    }
    if let Some(project) = &before.document.project
        && (before.document.state.as_deref() == Some("done") || project.closure.is_some())
    {
        return Err(invalid("文档已冻结或当前工作区已变化").into());
    }
    let layout = store.layout();
    let live_policy = layout.write_policy(
        &before.path,
        before.document.project.as_ref(),
        before.document.state.as_deref(),
    );
    if !before.document.write_policy.is_writable() || !live_policy.is_writable() {
        return Err(invalid(live_policy.reason_text()).into());
    }
    Document::check_edit_for(&before.path, &before.raw, &text, layout).map_err(invalid)?;
    let after = Arc::new(
        Page::parse(store.workspace(), layout, before.path.clone(), text.into())
            .map_err(invalid)?,
    );
    if after.document.key != before.document.key {
        return Err(invalid("文档身份已变更").into());
    }
    if !after.document.write_policy.is_writable() {
        return Err(invalid(after.document.write_policy.reason_text()).into());
    }
    store.publish_document(WritePlan {
        decision: None,
        before: Some(before),
        after: after.clone(),
    })?;
    Ok(after)
}

/// 结构化无损更新安全 Frontmatter 属性（标题、标签、别名及自定义属性），始终走 CAS 与写权限守卫。
pub fn update_document_properties(
    store: &impl DocumentStore,
    before: Arc<Page>,
    patch: &FrontmatterPatch,
) -> Result<Arc<Page>, SaveError> {
    if store.workspace() != before.document.key.workspace {
        return Err(invalid("工作区已切换，拒绝跨区写入").into());
    }
    if !before.document.format.is_markdown() {
        return Err(invalid("仅 Markdown 文档支持写入 Frontmatter 属性").into());
    }
    let layout = store.layout();
    let live_policy = layout.write_policy(
        &before.path,
        before.document.project.as_ref(),
        before.document.state.as_deref(),
    );
    if !before.document.write_policy.is_writable() || !live_policy.is_writable() {
        return Err(invalid(live_policy.reason_text()).into());
    }
    if let Some(project) = &before.document.project
        && (before.document.state.as_deref() == Some("done") || project.closure.is_some())
    {
        return Err(invalid("已完成或已结案的受管需求不可直接修改元数据").into());
    }
    let text = Document::patch_frontmatter(&before.raw, layout, patch).map_err(invalid)?;
    if text == before.raw.as_ref() {
        return Ok(before);
    }
    save_raw(store, before, text)
}

/// 经预览确认后对单篇文档应用健康诊断一键修复（CAS 条件写回，绝不静默修改）。
pub fn apply_quick_fix(
    store: &impl DocumentStore,
    before: Arc<Page>,
    fix: &QuickFixKind,
) -> Result<Arc<Page>, SaveError> {
    if matches!(fix, QuickFixKind::CreateMissingDoc { .. }) {
        return Err(invalid("新建缺失文档请使用新建文档入口，禁止覆盖当前文档").into());
    }
    if store.workspace() != before.document.key.workspace {
        return Err(invalid("工作区已切换，拒绝跨区写入").into());
    }
    if !before.document.format.is_markdown() {
        return Err(invalid("仅 Markdown 文档支持一键规范修复").into());
    }
    let layout = store.layout();
    let live_policy = layout.write_policy(
        &before.path,
        before.document.project.as_ref(),
        before.document.state.as_deref(),
    );
    if !before.document.write_policy.is_writable() || !live_policy.is_writable() {
        return Err(invalid(live_policy.reason_text()).into());
    }
    let next =
        preview_quick_fix(&before.raw, layout, &before.document.title, fix).map_err(invalid)?;
    if next == before.raw.as_ref() {
        return Ok(before);
    }
    save_raw(store, before, next)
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
    let layout = store.layout();
    let live_policy = layout.write_policy(
        &before.path,
        before.document.project.as_ref(),
        before.document.state.as_deref(),
    );
    if !before.document.write_policy.is_writable() || !live_policy.is_writable() {
        return Err(invalid(live_policy.reason_text()).into());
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

/// 单区无歧义链接索引（拥有所有权，随 `Library` 预构建复用），统一服务图谱建边与正文点击跳转。
#[derive(Clone, Debug, Default)]
struct LinkIndex {
    exact_full: BTreeMap<PathBuf, String>,
    exact_no_ext: BTreeMap<PathBuf, Option<String>>,
    stripped_paths: BTreeMap<PathBuf, Option<String>>,
    req_dirs: BTreeMap<PathBuf, Option<String>>,
    req_dir_names: BTreeMap<String, Option<String>>,
    unique_filenames: BTreeMap<String, Option<String>>,
    unique_stems: BTreeMap<String, Option<String>>,
    unique_titles: BTreeMap<String, Option<String>>,
    unique_titles_ci: BTreeMap<String, Option<String>>,
    unique_aliases: BTreeMap<String, Option<String>>,
}

impl LinkIndex {
    fn insert_unique<K: Ord>(map: &mut BTreeMap<K, Option<String>>, key: K, id: &str) {
        map.entry(key)
            .and_modify(|slot| {
                if slot.as_deref() != Some(id) {
                    *slot = None;
                }
            })
            .or_insert_with(|| Some(id.to_owned()));
    }

    fn build(pages: &BTreeMap<String, Arc<Page>>) -> Self {
        let mut idx = Self::default();
        for (id, p) in pages {
            idx.exact_full.insert(p.path.clone(), id.clone());
            if p.document.format.is_markdown() {
                Self::insert_unique(&mut idx.exact_no_ext, p.path.with_extension(""), id);
            }
            if let Some(rel) = strip_project_prefix(&p.path) {
                Self::insert_unique(&mut idx.stripped_paths, rel.to_path_buf(), id);
                if p.document.format.is_markdown() {
                    Self::insert_unique(&mut idx.stripped_paths, rel.with_extension(""), id);
                }
            } else if let Some((_, rel)) = parse_extra_path(&p.path) {
                Self::insert_unique(&mut idx.stripped_paths, rel.to_path_buf(), id);
                if p.document.format.is_markdown() {
                    Self::insert_unique(&mut idx.stripped_paths, rel.with_extension(""), id);
                }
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
            .or_else(|| self.exact_no_ext.get(p).and_then(Option::as_ref))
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
        let is_md_ext = {
            let lower = clean.to_ascii_lowercase();
            lower.ends_with(".md") || lower.ends_with(".markdown")
        };
        // 1. 相对来源路径归一化精确命中
        if let Some(from) = from_path
            && let Some(rel) = resolve_relative_path(from, clean)
        {
            if let Some(id) = self
                .exact_full
                .get(&rel)
                .or_else(|| self.exact_no_ext.get(&rel).and_then(Option::as_ref))
                .or_else(|| {
                    is_md_ext
                        .then(|| {
                            self.exact_no_ext
                                .get(&rel.with_extension(""))
                                .and_then(Option::as_ref)
                        })
                        .flatten()
                })
            {
                return Some(id.clone());
            }
            if let Some(id) = self.req_dirs.get(&rel).and_then(Option::as_ref) {
                return Some(id.clone());
            }
        }
        // 2. 文档库精确路径（含扩展名 / 去 .md 或 .markdown）
        let tp = Path::new(clean);
        if let Some(id) = self
            .exact_full
            .get(tp)
            .or_else(|| self.exact_no_ext.get(tp).and_then(Option::as_ref))
            .or_else(|| {
                is_md_ext
                    .then(|| {
                        self.exact_no_ext
                            .get(&tp.with_extension(""))
                            .and_then(Option::as_ref)
                    })
                    .flatten()
            })
        {
            return Some(id.clone());
        }
        // 3. 精确文档 ID
        if pages.contains_key(clean) {
            return Some(clean.to_owned());
        }
        // 4. 剥离 `@project/` 或 `@extra/<id>/` 后的相对路径（无歧义）
        if let Some(id) = self
            .stripped_paths
            .get(tp)
            .and_then(Option::as_ref)
            .or_else(|| {
                is_md_ext
                    .then(|| {
                        self.stripped_paths
                            .get(&tp.with_extension(""))
                            .and_then(Option::as_ref)
                    })
                    .flatten()
            })
        {
            return Some(id.clone());
        }
        // 5. 需求目录路径或目录名（如 `REQ-xxx__slug`）
        if let Some(id) = self
            .req_dirs
            .get(tp)
            .and_then(Option::as_ref)
            .or_else(|| self.req_dir_names.get(clean).and_then(Option::as_ref))
        {
            return Some(id.clone());
        }
        // 6. 唯一文件名（含扩展名，如 `03-存量清理.sql`）或唯一 Markdown stem
        if let Some(id) = self
            .unique_filenames
            .get(clean)
            .and_then(Option::as_ref)
            .or_else(|| {
                self.unique_stems
                    .get(clean.strip_suffix(".md").unwrap_or(clean))
                    .and_then(Option::as_ref)
            })
        {
            return Some(id.clone());
        }
        // 7. 唯一标题（精确 → 忽略大小写）或唯一 aliases
        let lower = clean.to_lowercase();
        self.unique_titles
            .get(clean)
            .and_then(Option::as_ref)
            .or_else(|| self.unique_titles_ci.get(&lower).and_then(Option::as_ref))
            .or_else(|| self.unique_aliases.get(&lower).and_then(Option::as_ref))
            .cloned()
    }
}

/// 批量修改轻量需求状态的汇总结果（自动跳过受管需求以保护立项收据与状态机）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BatchStateSummary {
    /// 实际更新并落盘的需求 ID。
    pub updated: Vec<String>,
    /// 状态本就与目标一致、无需写入的需求 ID。
    pub unchanged: Vec<String>,
    /// 因受管立项而安全跳过的需求 ID。
    pub skipped_managed: Vec<String>,
    /// 写入失败的需求 ID 与错误原因。
    pub failed: Vec<(String, String)>,
}

/// 按需为单条断链目标计算最多 3 个候选文档 ID，避免在全库装配阶段触发 $O(N \times M)$ 扫描。
pub fn suggest_link_candidates_for(library: &Library, raw_target: &str) -> Vec<String> {
    suggest_link_candidates(&library.pages, raw_target)
}

/// 按子串/前缀匹配为断链推荐最多 3 个候选文档 ID。
fn suggest_link_candidates(pages: &BTreeMap<String, Arc<Page>>, raw_target: &str) -> Vec<String> {
    let needle = raw_target
        .trim()
        .trim_end_matches(".md")
        .rsplit('/')
        .next()
        .unwrap_or(raw_target)
        .to_lowercase();
    if needle.chars().count() < 2 {
        return Vec::new();
    }
    let mut scored: Vec<(usize, String)> = Vec::new();
    for (id, p) in pages {
        let title_l = p.document.title.to_lowercase();
        let id_l = id.to_lowercase();
        let stem_l = p
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        let score = if title_l == needle || id_l == needle || stem_l == needle {
            100
        } else if title_l.contains(&needle) || stem_l.contains(&needle) || id_l.contains(&needle) {
            60
        } else if needle.contains(&title_l) && title_l.chars().count() >= 2 {
            40
        } else if p
            .document
            .aliases
            .iter()
            .any(|a| a.to_lowercase().contains(&needle))
        {
            50
        } else {
            0
        };
        if score > 0 {
            scored.push((score, id.clone()));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().take(3).map(|(_, id)| id).collect()
}

/// 提取正文首段摘要（最多约 120 字符，跳过标题行与空行）。
fn first_body_snippet(body: &str) -> String {
    for line in body.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with("```") || t.starts_with("~~~") {
            continue;
        }
        return truncate_chars(t, 120);
    }
    truncate_chars(body.trim(), 120)
}

/// 在文本中截取包含关键词的首行摘要。
fn snippet_around(text: &str, needle_lower: &str) -> String {
    for line in text.lines() {
        let t = line.trim();
        if !t.is_empty() && t.to_lowercase().contains(needle_lower) {
            return truncate_chars(t, 140);
        }
    }
    truncate_chars(text.trim(), 140)
}

/// 按 Unicode 标量数安全截断文本。
fn truncate_chars(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_owned();
    }
    let mut out = String::new();
    for ch in input.chars().take(max_chars) {
        out.push(ch);
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests;
