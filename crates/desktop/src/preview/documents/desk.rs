//! 文档工作台 `Desk` 状态结构、缓存与树节点装配。

use super::*;

/// 每个文档视图独占搜索、目录树折叠状态、预编译缓存、多文档草稿缓冲与后台任务。
pub(in crate::preview) struct Desk {
    pub(in crate::preview) code: Option<code::Pane>,
    pub(in crate::preview) opened: Opened,
    pub(in crate::preview) search: Entity<InputState>,
    pub(in crate::preview) doc_filter: DocFilter,
    pub(in crate::preview) tag_filters: BTreeSet<String>,
    pub(in crate::preview) tag_match_all: bool,
    pub(in crate::preview) available_tags: Vec<(String, usize)>,
    pub(in crate::preview) show_hidden: bool,
    pub(in crate::preview) visible: Vec<String>,
    pub(in crate::preview) search_hits: Vec<SearchHit>,
    pub(in crate::preview) grouping: DocTreeGrouping,
    pub(in crate::preview) right_tab: DocRightTab,
    pub(in crate::preview) sidebar_visible: bool,
    pub(in crate::preview) graph_hops: usize,
    pub(in crate::preview) health_scope_all: bool,
    pub(in crate::preview) folded: BTreeSet<String>,
    pub(in crate::preview) tree_rows: Vec<DocTreeRow>,
    pub(in crate::preview) selected: Option<String>,
    pub(in crate::preview) back_stack: Vec<String>,
    pub(in crate::preview) forward_stack: Vec<String>,
    pub(in crate::preview) scroll: UniformListScrollHandle,
    pub(in crate::preview) body_scroll: ScrollHandle,
    /// 大型 Markdown 文档（>80 块）按需虚拟化滚动状态（`(doc_id, version, block_count, ListState)`）。
    pub(in crate::preview) body_list_state:
        std::cell::RefCell<(String, String, usize, gpui_kit::ListState)>,
    pub(in crate::preview) preview_scroll: ScrollHandle,
    pub(in crate::preview) script_scroll: UniformListScrollHandle,
    pub(in crate::preview) properties_expanded: bool,
    pub(in crate::preview) session_strip_expanded: bool,
    pub(in crate::preview) toggled_callouts: BTreeSet<String>,
    pub(in crate::preview) highlight_slug: Option<String>,
    pub(in crate::preview) compiled_cache: DocLru<Arc<CompiledMarkdown>>,
    /// 单槽当前活跃文档缓存（即使原文 > 512 KiB 也复用，避免每帧重编译 AST）。
    pub(in crate::preview) active_compiled: Option<((String, String, bool), Arc<CompiledMarkdown>)>,
    pub(in crate::preview) script_lines_cache: DocLru<CachedScriptLines>,
    /// 单槽当前活跃脚本高亮缓存（即使原文 > 512 KiB 也复用，避免每帧重高亮）。
    pub(in crate::preview) active_script_lines: Option<((String, String, bool), CachedScriptLines)>,
    pub(in crate::preview) broken_link_candidates: BrokenLinkCache,
    pub(in crate::preview) local_graph_cache: LocalGraphCache,
    pub(in crate::preview) req_artifacts: BTreeMap<String, RequirementArtifacts>,
    pub(in crate::preview) req_artifacts_loading: BTreeSet<String>,
    pub(in crate::preview) draft_buffers: BTreeMap<String, Editor>,
    pub(in crate::preview) autosave_task: Option<Task<()>>,
    pub(in crate::preview) autosave_status: Option<String>,
    pub(in crate::preview) autosave_enabled: bool,
    pub(in crate::preview) autosave_delay_secs: u8,
    pub(in crate::preview) autosave_in_flight: bool,
    pub(in crate::preview) autosave_own_revision: bool,
    pub(in crate::preview) autosave_gen: u64,
    pub(in crate::preview) pending_draft_sync: bool,
    pub(in crate::preview) last_dark: Option<bool>,
    pub(in crate::preview) selected_images: BTreeMap<String, PathBuf>,
    pub(in crate::preview) selected_disk_path: Option<PathBuf>,
    pub(in crate::preview) selected_meta_key: Option<(String, String)>,
    pub(in crate::preview) selected_image_preview: Option<PathBuf>,
    pub(in crate::preview) selected_image_bytes: Option<u64>,
    pub(in crate::preview) selected_svg_source: Option<Arc<str>>,
    pub(in crate::preview) image_actual_size: bool,
    pub(in crate::preview) image_show_svg_source: bool,
    pub(in crate::preview) desk_generation: u64,
    pub(in crate::preview) last_synced_line: usize,
    pub(in crate::preview) panes: Entity<ResizableState>,
    pub(in crate::preview) list_focus: FocusHandle,
    pub(in crate::preview) _sizing: Subscription,
    pub(in crate::preview) fallback: bool,
    pub(in crate::preview) frozen: Option<String>,
    pub(in crate::preview) editor: Option<Editor>,
    pub(in crate::preview) _events: Subscription,
    pub(in crate::preview) _timer: Task<()>,
    pub(in crate::preview) query: Option<Task<()>>,
}

impl Desk {
    /// 判断当前文档是否存在激活草稿（不含后台已暂存的多文档草稿）。
    pub(in crate::preview) fn page(&self) -> Option<&Arc<Page>> {
        self.opened.shelf.library.pages.get(self.selected.as_ref()?)
    }

    /// 懒计算断链修复首条候选建议（仅在打开体检面板且文档代数变化时执行）。
    pub(in crate::preview) fn broken_link_candidate(&self, target: &str) -> Option<String> {
        let mut cache = self.broken_link_candidates.borrow_mut();
        if !cache.1 || cache.0 != self.desk_generation {
            let mut next = BTreeMap::new();
            let lib = &self.opened.shelf.library;
            for brk in lib.health_report().broken_links.values().flatten() {
                if !brk.candidates.is_empty() || next.contains_key(&brk.target) {
                    continue;
                }
                let first =
                    gitspace_application::documents::suggest_link_candidates_for(lib, &brk.target)
                        .into_iter()
                        .next();
                next.insert(brk.target.clone(), first);
            }
            *cache = (self.desk_generation, true, next);
        }
        cache.2.get(target).and_then(|c| c.clone())
    }

    /// 懒计算并按 `(desk_generation, center_id, hops)` 缓存局部图谱。
    pub(in crate::preview) fn local_graph_cached(
        &self,
        center_id: &str,
        hops: usize,
    ) -> gitspace_application::documents::LocalGraph {
        let mut cache = self.local_graph_cache.borrow_mut();
        if let Some(((desk_gen, id, h), graph)) = cache.as_ref()
            && *desk_gen == self.desk_generation
            && id == center_id
            && *h == hops
        {
            return graph.clone();
        }
        let built = self.opened.shelf.library.local_graph(center_id, hops);
        *cache = Some((
            (self.desk_generation, center_id.to_owned(), hops),
            built.clone(),
        ));
        built
    }

    /// 释放可重建的文档渲染与图谱缓存（后台标签闲置回收）。
    pub(in crate::preview) fn trim_render_caches(&mut self) {
        self.compiled_cache.clear();
        self.active_compiled = None;
        self.script_lines_cache.clear();
        self.active_script_lines = None;
        *self.local_graph_cache.borrow_mut() = None;
        *self.broken_link_candidates.borrow_mut() = (0, false, BTreeMap::new());
    }

    /// 懒加载并缓存预编译 Markdown AST（真 LRU + 16 MiB 字节预算；> 512 KiB 写入单槽活跃缓存避免每帧重编）。
    pub(in crate::preview) fn compiled_for_page(
        &mut self,
        page: &Page,
        dark: bool,
    ) -> Arc<CompiledMarkdown> {
        let key = (page.document.key.id.clone(), page.version.0.clone(), dark);
        if let Some(hit) = self.compiled_cache.get(&key) {
            return hit;
        }
        if let Some((active_key, active)) = &self.active_compiled
            && *active_key == key
        {
            return Arc::clone(active);
        }
        let line_offset = page
            .raw
            .get(..page.document.body_start)
            .map(|h| h.bytes().filter(|&b| b == b'\n').count())
            .unwrap_or(0);
        let compiled = Arc::new(CompiledMarkdown::compile(page.body(), line_offset, dark));
        if page.raw.len() <= 512 * 1024 {
            let est_bytes = page.body().len().saturating_mul(4).max(1024);
            self.compiled_cache
                .insert(key, Arc::clone(&compiled), est_bytes);
        } else {
            self.active_compiled = Some((key, Arc::clone(&compiled)));
        }
        compiled
    }

    /// 只读查询文档预编译缓存（先查 LRU 再查单槽活跃缓存，零克隆）。
    pub(in crate::preview) fn peek_compiled(
        &self,
        key: &(String, String, bool),
    ) -> Option<Arc<CompiledMarkdown>> {
        if let Some(hit) = self.compiled_cache.peek(key) {
            return Some(Arc::clone(hit));
        }
        self.active_compiled
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| Arc::clone(v))
    }

    /// 懒加载并缓存脚本词法高亮行（真 LRU + 8 MiB 字节预算；> 512 KiB 写入单槽活跃缓存避免每帧重高亮）。
    pub(in crate::preview) fn script_lines_for_page(
        &mut self,
        page: &Page,
        dark: bool,
    ) -> CachedScriptLines {
        let key = (page.document.key.id.clone(), page.version.0.clone(), dark);
        if let Some(hit) = self.script_lines_cache.get(&key) {
            return hit;
        }
        if let Some((active_key, active)) = &self.active_script_lines
            && *active_key == key
        {
            return Arc::clone(active);
        }
        let lang = Lang::from_path(&page.path);
        let lines: Vec<HighlightedLine> = page
            .raw
            .lines()
            .map(|line| {
                let hl = if lang != Lang::Plain {
                    highlight_line(lang, line, dark)
                } else {
                    Vec::new()
                };
                (line.to_owned(), hl)
            })
            .collect();
        let cached = Arc::new(lines);
        if page.raw.len() <= 512 * 1024 {
            let est_bytes = page.raw.len().saturating_mul(4).max(1024);
            self.script_lines_cache
                .insert(key, Arc::clone(&cached), est_bytes);
        } else {
            self.active_script_lines = Some((key, Arc::clone(&cached)));
        }
        cached
    }

    /// 只读查询脚本高亮缓存（先查 LRU 再查单槽活跃缓存，零克隆）。
    pub(in crate::preview) fn peek_script_lines(
        &self,
        key: &(String, String, bool),
    ) -> Option<CachedScriptLines> {
        if let Some(hit) = self.script_lines_cache.peek(key) {
            return Some(Arc::clone(hit));
        }
        self.active_script_lines
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| Arc::clone(v))
    }

    /// 安排 150ms 防抖的分屏实时预览编译，同时后台解析本地图片路径（零渲染线程 I/O）。
    pub(in crate::preview) fn schedule_split_preview(
        &mut self,
        cx: &mut Context<WorkspacePreview>,
    ) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        if editor.mode != EditorMode::Markdown || editor.view_mode != DocViewMode::Split {
            return;
        }
        let text = editor.body.read(cx).value().to_string();
        let dark = cx.theme().is_dark();
        let draft_key = editor.draft_key.clone();
        let vault = self.opened.vault.clone();
        let expected_ws = vault.workspace();
        let doc_path = editor.before.as_ref().map(|b| b.path.clone());
        editor._preview_task = Some(cx.spawn(async move |owner, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let (compiled, resolved_imgs) = cx
                .background_spawn(async move {
                    let compiled = Arc::new(CompiledMarkdown::compile(&text, 0, dark));
                    let mut imgs = BTreeMap::new();
                    if let Some(path) = doc_path {
                        for raw_rel in compiled.image_refs() {
                            if let Some(abs) = vault.resolve_local_image(&path, &raw_rel) {
                                imgs.insert(raw_rel, abs);
                            }
                        }
                    }
                    (compiled, imgs)
                })
                .await;
            let _ = owner.update(cx, |view, cx| {
                if view.workspace_key() != Some(expected_ws) {
                    return;
                }
                if let Some(desk) = &mut view.desk
                    && let Some(ed) = &mut desk.editor
                    && ed.draft_key == draft_key
                {
                    if !resolved_imgs.is_empty() {
                        desk.selected_images.extend(resolved_imgs);
                    }
                    ed.split_preview_doc = Some(compiled);
                    cx.notify();
                }
            });
        }));
    }

    /// 依据编辑器光标前文本动态计算 `[[` 双链补全候选（支持 `#标题` 二级补全）。
    pub(in crate::preview) fn update_wiki_autocomplete(&mut self, cx: &App) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        if editor.mode != EditorMode::Markdown {
            editor.wiki_suggest = None;
            return;
        }
        let text = editor.body.read(cx).value();
        let cursor = editor.body.read(cx).cursor().min(text.len());
        let Some(prefix) = text.get(..cursor) else {
            editor.wiki_suggest = None;
            return;
        };
        let Some(open_pos) = prefix.rfind("[[") else {
            editor.wiki_suggest = None;
            return;
        };
        let between = &prefix[open_pos + 2..];
        if between.contains("]]") || between.contains('\n') || between.len() > 80 {
            editor.wiki_suggest = None;
            return;
        }
        let pages = &self.opened.shelf.library.pages;
        let items: Vec<WikiSuggestItem> = if let Some((doc_part, sec_part)) =
            between.split_once('#')
        {
            let target_id = self
                .opened
                .shelf
                .library
                .resolve_link(None, doc_part.trim())
                .or_else(|| {
                    let needle = doc_part.trim().to_lowercase();
                    pages
                        .values()
                        .find(|p| {
                            p.document.key.id.to_lowercase() == needle
                                || p.document.title.to_lowercase() == needle
                        })
                        .map(|p| p.document.key.id.clone())
                });
            let Some(target_page) = target_id.as_ref().and_then(|id| pages.get(id)) else {
                editor.wiki_suggest = None;
                return;
            };
            let sec_needle = sec_part.trim().to_lowercase();
            target_page
                .document
                .outline
                .iter()
                .filter(|h| sec_needle.is_empty() || h.text.to_lowercase().contains(&sec_needle))
                .take(12)
                .map(|h| WikiSuggestItem {
                    insert_text: format!("{}#{}", doc_part.trim(), h.text),
                    label: h.text.clone(),
                    detail: format!("H{} · {}", h.depth, target_page.document.title),
                })
                .collect()
        } else {
            let needle = between.trim().to_lowercase();
            let mut list: Vec<WikiSuggestItem> = pages
                .values()
                .filter(|p| {
                    if needle.is_empty() {
                        return true;
                    }
                    p.document.title.to_lowercase().contains(&needle)
                        || p.document.key.id.to_lowercase().contains(&needle)
                        || p.path.to_string_lossy().to_lowercase().contains(&needle)
                        || p.document
                            .aliases
                            .iter()
                            .any(|a| a.to_lowercase().contains(&needle))
                })
                .take(12)
                .map(|p| WikiSuggestItem {
                    insert_text: p.document.key.id.clone(),
                    label: p.document.title.clone(),
                    detail: p.document.key.id.clone(),
                })
                .collect();
            list.truncate(12);
            list
        };
        if items.is_empty() {
            editor.wiki_suggest = None;
        } else {
            editor.wiki_suggest = Some(WikiSuggest {
                replace_start: open_pos + 2,
                replace_end: cursor,
                items,
                selected: 0,
            });
        }
    }

    /// 构造轻量链接可达性判定器（零正文读取与摘要分配，仅用于渲染断链波浪下划线）。
    pub(in crate::preview) fn link_resolved_checker(
        &self,
        from_path: Option<PathBuf>,
    ) -> LinkResolvedChecker {
        let lib = self.opened.shelf.library.clone();
        Rc::new(move |link: &MarkdownLink| {
            let target = match link {
                MarkdownLink::Wiki { target, .. } => target.as_str(),
                MarkdownLink::Href(url) => {
                    if url.starts_with("http://")
                        || url.starts_with("https://")
                        || url.starts_with('#')
                    {
                        return true;
                    }
                    url.split('#').next().unwrap_or("")
                }
            };
            if target.trim().is_empty() {
                return true;
            }
            lib.resolve_link(from_path.as_deref(), target).is_some()
        })
    }

    /// 构造给阅读器/分屏预览使用的双链悬停预览卡片解析器。
    pub(in crate::preview) fn link_preview_resolver(
        &self,
        from_path: Option<PathBuf>,
    ) -> LinkPreviewResolver {
        let lib = self.opened.shelf.library.clone();
        Rc::new(move |link: &MarkdownLink| {
            let target = match link {
                MarkdownLink::Wiki { target, .. } => target.as_str(),
                MarkdownLink::Href(url) => {
                    if url.starts_with("http://")
                        || url.starts_with("https://")
                        || url.starts_with('#')
                    {
                        return None;
                    }
                    url.split('#').next().unwrap_or("")
                }
            };
            if target.trim().is_empty() {
                return None;
            }
            if let Some(id) = lib.resolve_link(from_path.as_deref(), target)
                && let Some(pg) = lib.pages.get(&id)
            {
                let excerpt = pg
                    .body()
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .take(3)
                    .collect::<Vec<_>>()
                    .join("\n");
                return Some(LinkPreviewInfo {
                    title: pg.document.title.clone(),
                    origin_label: pg.document.origin.label().to_owned(),
                    tags: pg.document.tags.iter().take(3).cloned().collect(),
                    excerpt,
                    resolved: true,
                });
            }
            Some(LinkPreviewInfo {
                title: format!("未解析引用：{target}"),
                origin_label: "断链".into(),
                tags: Vec::new(),
                excerpt: "当前文档库中未找到匹配文档，可在右栏「体检」创建目标。".into(),
                resolved: false,
            })
        })
    }

    /// 构造安全本地图片路径解析器（仅读取异步预热后的内存缓存，绝不阻塞渲染线程）。
    pub(in crate::preview) fn image_resolver(&self, _doc_path: PathBuf) -> ImageResolver {
        let cache = self.selected_images.clone();
        Rc::new(move |raw_rel: &str| cache.get(raw_rel).cloned())
    }

    /// 判断当前选中文档是否尚待异步预热磁盘路径与本地图片映射。
    pub(in crate::preview) fn needs_selected_assets(&self) -> bool {
        self.selected_meta_key.is_none() && self.page().is_some()
    }

    /// 后台预热当前选中文档的 `CompiledMarkdown` 或脚本高亮行缓存（不在 render 阶段解析）。
    pub(in crate::preview) fn warm_selected(&mut self, dark: bool) {
        let Some(page) = self.page().cloned() else {
            return;
        };
        if page.document.format.is_markdown() {
            let _ = self.compiled_for_page(&page, dark);
        } else if page.document.format.is_script() {
            let _ = self.script_lines_for_page(&page, dark);
        }
    }

    /// 当外部工具（如 MCP）写入了当前正在编辑的文档或后台草稿缓冲时，标记 `disk_changed` 以便弹窗合并而非静默覆盖。
    pub(in crate::preview) fn flag_disk_changed_for_paths(&mut self, paths: &[String]) -> bool {
        let mut hit_any = false;
        let check = |ed: &mut Editor| {
            let Some(orig) = ed.before.as_ref() else {
                return false;
            };
            let orig_rel = orig.path.display().to_string();
            let hit = paths.is_empty() || paths.iter().any(|p| p == &orig_rel);
            if hit && !ed.disk_changed {
                ed.disk_changed = true;
                return true;
            }
            false
        };
        if let Some(ed) = self.editor.as_mut()
            && check(ed)
        {
            hit_any = true;
        }
        for ed in self.draft_buffers.values_mut() {
            if check(ed) {
                hit_any = true;
            }
        }
        hit_any
    }

    /// 跳转到指定标题 slug（分屏态滚右侧预览，阅读态滚正文画布）。
    pub(in crate::preview) fn scroll_to_heading(&mut self, slug: &str, dark: bool) {
        if let Some(ed) = &self.editor
            && ed.view_mode == DocViewMode::Split
            && let Some(compiled) = &ed.split_preview_doc
            && let Some(&idx) = compiled.doc.heading_blocks.get(slug)
        {
            self.highlight_slug = Some(slug.to_owned());
            self.preview_scroll.scroll_to_top_of_item(idx);
            return;
        }
        let Some(page) = self.page().cloned() else {
            return;
        };
        let compiled = self.compiled_for_page(&page, dark);
        if let Some(&idx) = compiled.doc.heading_blocks.get(slug) {
            self.highlight_slug = Some(slug.to_owned());
            self.scroll_body_to_block(&page, &compiled, idx);
        }
    }

    /// 确保大型 Markdown 文档的虚拟化 `ListState` 与 `(doc_id, version, block_count)` 严格一致。
    pub(in crate::preview) fn ensure_body_list_state(
        &self,
        doc_id: &str,
        version: &str,
        block_count: usize,
    ) -> gpui_kit::ListState {
        let mut slot = self.body_list_state.borrow_mut();
        if slot.0 != doc_id || slot.1 != version || slot.2 != block_count {
            slot.0 = doc_id.to_owned();
            slot.1 = version.to_owned();
            slot.2 = block_count;
            slot.3 = gpui_kit::ListState::new(block_count, gpui_kit::ListAlignment::Top, px(240.));
        }
        slot.3.clone()
    }

    /// 将正文滚动至指定块索引（兼容 `>80` 块 `gpui_kit::list` 虚拟化与常规 `ScrollHandle`）。
    pub(in crate::preview) fn scroll_body_to_block(
        &self,
        page: &Page,
        compiled: &CompiledMarkdown,
        idx: usize,
    ) {
        let block_count = compiled.doc.blocks.len();
        if block_count > 80 {
            let list_state =
                self.ensure_body_list_state(&page.document.key.id, &page.version.0, block_count);
            list_state.scroll_to(gpui_kit::ListOffset {
                item_ix: idx,
                offset_in_item: px(0.),
            });
        } else {
            self.body_scroll.scroll_to_top_of_item(idx);
        }
    }

    /// 切换文档或重置视图时同步清空常规与虚拟化正文滚动状态。
    pub(in crate::preview) fn reset_body_scroll(&self) {
        self.body_scroll.set_offset(point(px(0.), px(0.)));
        let mut slot = self.body_list_state.borrow_mut();
        slot.0.clear();
        slot.1.clear();
        slot.2 = 0;
        slot.3 = gpui_kit::ListState::new(0, gpui_kit::ListAlignment::Top, px(240.));
    }

    /// 分屏模式下将左侧编辑器光标行号同步到右侧预览块。
    pub(in crate::preview) fn sync_split_scroll(&mut self, cx: &App) {
        let Some(ed) = &self.editor else { return };
        if ed.view_mode != DocViewMode::Split {
            return;
        }
        let cursor_line = ed.body.read(cx).cursor_position().line as usize + 1;
        if cursor_line == self.last_synced_line {
            return;
        }
        if let Some(doc) = &ed.split_preview_doc
            && let Some(block_idx) = doc.block_for_line(cursor_line)
        {
            self.last_synced_line = cursor_line;
            self.preview_scroll.scroll_to_top_of_item(block_idx);
        }
    }

    /// 返回当前文档库根目录路径。
    pub(in crate::preview) fn vault_root(&self) -> PathBuf {
        self.opened.vault.root().to_path_buf()
    }

    /// 返回 `(可见篇数, 总篇数, 标签筛选数, 当前选中文档摘要(文件名, 格式徽章, 行数))`。
    pub(in crate::preview) fn status_metrics(
        &self,
    ) -> (usize, usize, usize, Option<(String, String, usize)>) {
        let sel = self.page().map(|p| {
            let fname = p
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&p.document.title)
                .to_owned();
            let fmt = if p.document.format.is_markdown() {
                "MD".to_owned()
            } else {
                p.document.format.badge_label().to_owned()
            };
            let lines = p.raw.lines().count();
            (fname, fmt, lines)
        });
        (
            self.visible.len(),
            self.opened.shelf.library.pages.len(),
            self.tag_filters.len(),
            sel,
        )
    }

    /// 清空全部标签筛选条件并刷新列表。
    pub(in crate::preview) fn clear_tag_filters(&mut self, cx: &mut Context<WorkspacePreview>) {
        self.tag_filters.clear();
        self.filter(cx);
    }

    /// 返回当前已加载文档库中适合总览展示的最多 8 条需求/文档摘要（含业务标签）。
    pub(in crate::preview) fn recent_pages(
        &self,
    ) -> Vec<(String, String, String, Vec<String>, bool)> {
        let mut reqs: Vec<(String, String, String, Vec<String>, bool)> = self
            .opened
            .shelf
            .library
            .pages
            .values()
            .filter(|pg| pg.document.kind == Kind::Requirement)
            .map(|pg| {
                let st = pg.document.state.clone().unwrap_or_else(|| "new".into());
                (
                    pg.document.key.id.clone(),
                    pg.document.title.clone(),
                    st,
                    pg.document.tags.clone(),
                    true,
                )
            })
            .collect();
        reqs.sort_by(|a, b| b.0.cmp(&a.0));
        if reqs.len() < 8 {
            for pg in self
                .opened
                .shelf
                .library
                .pages
                .values()
                .filter(|pg| pg.document.kind != Kind::Requirement)
                .take(8 - reqs.len())
            {
                let st = match pg.document.kind {
                    Kind::Knowledge => "知识",
                    Kind::Project => "项目",
                    Kind::Requirement => "需求",
                };
                reqs.push((
                    pg.document.key.id.clone(),
                    pg.document.title.clone(),
                    st.into(),
                    pg.document.tags.clone(),
                    false,
                ));
            }
        }
        reqs.truncate(8);
        reqs
    }

    /// 返回当前文档库目录显示名。
    pub(in crate::preview) fn vault_name(&self) -> String {
        self.opened
            .vault
            .root()
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("vault")
            .to_owned()
    }

    /// 根据可见文档、树/平铺模式与搜索状态重建扁平目录树行。
    pub(in crate::preview) fn rebuild_tree(&mut self, cx: &App) {
        let searching = !self.search.read(cx).value().trim().is_empty();
        self.rebuild_tree_with_searching(searching);
    }

    pub(in crate::preview) fn rebuild_tree_with_searching(&mut self, searching: bool) {
        let vault_name = self.vault_name();
        let layout = self.opened.vault.layout();
        self.tree_rows = build_doc_tree(
            &self.visible,
            &self.opened.shelf.library.pages,
            &vault_name,
            self.grouping,
            &self.folded,
            searching,
            layout,
            self.show_hidden,
        );
    }

    /// 查找文档 ID 在当前扁平 `tree_rows` 中的行索引。
    pub(in crate::preview) fn doc_row_index(&self, id: &str) -> Option<usize> {
        self.tree_rows
            .iter()
            .position(|row| matches!(row, DocTreeRow::Doc { id: row_id, .. } if row_id == id))
    }

    /// 记录阅读历史，避免重复压栈并限制容量。
    pub(in crate::preview) fn push_history(&mut self, next_id: &str) {
        if let Some(prev) = self.selected.as_deref()
            && prev != next_id
        {
            if self.back_stack.last().map(String::as_str) != Some(prev) {
                self.back_stack.push(prev.to_owned());
                if self.back_stack.len() > 64 {
                    self.back_stack.remove(0);
                }
            }
            self.forward_stack.clear();
        }
    }

    /// 展开目标文档所属根组及全部祖先目录（兼容额外目录、隐藏目录与 Compact Folders 合并键）。
    pub(in crate::preview) fn unfold_ancestors(&mut self, id: &str, cx: &App) {
        let Some(page) = self.opened.shelf.library.pages.get(id) else {
            return;
        };
        let layout = self.opened.vault.layout();
        let (root_key, rel) = if let Some((extra_id, rest)) = parse_extra_path(&page.path) {
            if layout.extra_dir(extra_id).is_some_and(|d| !d.visible) {
                self.show_hidden = true;
            }
            (format!("@root:extra:{extra_id}"), rest)
        } else if page.document.kind == Kind::Project {
            (
                "@root:project".to_owned(),
                strip_project_prefix(&page.path).unwrap_or(&page.path),
            )
        } else {
            if layout.is_hidden_path(&page.path.to_string_lossy()) {
                self.show_hidden = true;
            }
            ("@root:vault".to_owned(), page.path.as_path())
        };
        let parent_rel = rel
            .parent()
            .map(|p| {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .unwrap_or_default();
        let prefix = format!("{root_key}/");
        let semantic_group = match page.document.origin {
            gitspace_domain::documents::DocOrigin::VaultKnowledge => "@group:knowledge",
            gitspace_domain::documents::DocOrigin::VaultRequirement
            | gitspace_domain::documents::DocOrigin::VaultSessionArtifact { .. } => {
                "@group:requirements"
            }
            gitspace_domain::documents::DocOrigin::ExtraDir { .. } => "@group:extra",
            gitspace_domain::documents::DocOrigin::ProjectReadOnly { .. } => "@group:project",
        };
        let sem_prefix = format!("{semantic_group}/");
        self.folded.retain(|key| {
            if key == &root_key || key == semantic_group {
                return false;
            }
            if let Some(sub) = key
                .strip_prefix(&prefix)
                .or_else(|| key.strip_prefix(&sem_prefix))
                && !parent_rel.is_empty()
                && (parent_rel == sub || parent_rel.starts_with(&format!("{sub}/")))
            {
                return false;
            }
            true
        });
        self.rebuild_tree(cx);
    }

    /// 获取文档所属需求 ID 及目录相对路径（需求本身或其子文档/脚本）。
    pub(in crate::preview) fn owner_req_dir(&self, page: &Page) -> Option<(String, PathBuf)> {
        if page.document.kind == Kind::Requirement {
            let dir = page.path.parent()?.to_path_buf();
            return Some((page.document.key.id.clone(), dir));
        }
        if let Some(req_id) = &page.document.owner_requirement {
            if let Some(req_page) = self.opened.shelf.library.pages.get(req_id)
                && let Some(dir) = req_page.path.parent()
            {
                return Some((req_id.clone(), dir.to_path_buf()));
            }
            if let Some(dir) = page.path.parent() {
                return Some((req_id.clone(), dir.to_path_buf()));
            }
        }
        None
    }

    /// 切换单个目录节点折叠状态。
    pub(in crate::preview) fn toggle_folder(&mut self, key: String, cx: &App) {
        if !self.folded.remove(&key) {
            self.folded.insert(key);
        }
        self.rebuild_tree(cx);
    }

    /// 切换全部子目录折叠或全部展开。
    pub(in crate::preview) fn toggle_collapse_all(&mut self, cx: &App) {
        if self.folded.is_empty() {
            let sub_dirs: BTreeSet<String> = self
                .tree_rows
                .iter()
                .filter_map(|row| match row {
                    DocTreeRow::Dir { key, depth, .. } if *depth >= 1 => Some(key.clone()),
                    _ => None,
                })
                .collect();
            if sub_dirs.is_empty() {
                self.folded = self
                    .tree_rows
                    .iter()
                    .filter_map(|row| match row {
                        DocTreeRow::Dir { key, .. } => Some(key.clone()),
                        _ => None,
                    })
                    .collect();
            } else {
                self.folded = sub_dirs;
            }
        } else {
            self.folded.clear();
        }
        self.rebuild_tree(cx);
    }

    /// 由共享查找命令聚焦，编辑期间保留编辑器焦点。
    pub(in crate::preview) fn focus_search(&self, window: &mut Window, cx: &mut App) {
        if let Some(p) = &self.code {
            p.focus(window, cx)
        } else if self.editor.is_none() {
            self.search.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    /// 失联与索引降级不会显示成成功。
    pub(in crate::preview) fn status(&self) -> String {
        if let Some(code) = &self.code {
            return code.status();
        }
        if let Some(e) = &self.frozen {
            return format!("已冻结上次快照 · {e} · ⌘R 重新核对");
        }
        if let Some(editor) = &self.editor {
            return if editor.conflict.is_some() {
                "磁盘内容已改变 · 可打开块级合并裁决，原文尚未替换".into()
            } else if editor.disk_changed {
                "磁盘已被外部修改 · 建议核对差异后再保存".into()
            } else {
                self.autosave_status
                    .clone()
                    .unwrap_or_else(|| "本地编辑中 · ⌘S 显式保存落盘".into())
            };
        }
        let shelf = &self.opened.shelf;
        let mode = shelf
            .warning
            .as_deref()
            .or(self.opened.warning.as_deref())
            .unwrap_or(if self.fallback {
                "原文查询 · 可重建索引"
            } else {
                "本区文档"
            });
        format!(
            "{} / {} 篇   ·   {mode}   ·   {}",
            self.visible.len(),
            shelf.library.pages.len(),
            self.opened.vault.root().display()
        )
    }

    /// 统计当前文档库全部业务标签词频并裁剪失效筛选键。
    pub(in crate::preview) fn refresh_available_tags(&mut self) {
        let mut tag_counts: BTreeMap<String, (String, usize)> = BTreeMap::new();
        for p in self.opened.shelf.library.pages.values() {
            for tag in &p.document.tags {
                let norm = tag.to_lowercase();
                tag_counts
                    .entry(norm)
                    .and_modify(|(_, c)| *c += 1)
                    .or_insert_with(|| (tag.clone(), 1));
            }
        }
        let mut available: Vec<(String, usize)> = tag_counts.into_values().collect();
        available.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        self.available_tags = available;
        let valid: BTreeSet<String> = self
            .available_tags
            .iter()
            .map(|(t, _)| t.to_lowercase())
            .collect();
        self.tag_filters.retain(|k| valid.contains(k));
    }

    /// 判断文档是否满足当前多选标签筛选条件。
    pub(in crate::preview) fn matches_tags(&self, page: &Page) -> bool {
        if self.tag_filters.is_empty() {
            return true;
        }
        if self.tag_match_all {
            self.tag_filters
                .iter()
                .all(|want| page.document.tags.iter().any(|t| t.to_lowercase() == *want))
        } else {
            page.document
                .tags
                .iter()
                .any(|t| self.tag_filters.contains(&t.to_lowercase()))
        }
    }

    /// 搜索只改变可见集合，外部更新后优先保留同一 ID 的选择。
    pub(in crate::preview) fn display(&mut self, rows: Vec<String>, fallback: bool, cx: &App) {
        self.refresh_available_tags();
        let filter = self.doc_filter;
        let pages = &self.opened.shelf.library.pages;
        let filtered: Vec<String> = rows
            .into_iter()
            .filter(|id| {
                pages
                    .get(id)
                    .is_some_and(|p| filter.matches(p) && self.matches_tags(p))
            })
            .collect();
        self.visible = filtered;
        self.fallback = fallback;
        self.rebuild_tree(cx);
        if !self
            .selected
            .as_ref()
            .is_some_and(|id| self.visible.contains(id))
        {
            self.selected = self
                .tree_rows
                .iter()
                .find_map(|row| match row {
                    DocTreeRow::Doc { id, .. } => Some(id.clone()),
                    _ => None,
                })
                .or_else(|| self.visible.first().cloned());
            if let Some(id) = self.selected.clone() {
                self.unfold_ancestors(&id, cx);
                if let Some(pos) = self.doc_row_index(&id) {
                    self.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
                }
            } else {
                self.scroll.scroll_to_item(0, ScrollStrategy::Nearest);
            }
        }
    }

    /// 搜索与监听可交错，旧查询由任务句柄取消，结果再核对快照和输入（保留 FTS5 排序切片）。
    pub(in crate::preview) fn filter(&mut self, cx: &mut Context<WorkspacePreview>) {
        self.query = None;
        let query = self.search.read(cx).value();
        let shelf = self.opened.shelf.clone();
        if query.trim().is_empty() {
            self.search_hits.clear();
            self.display(shelf.library.pages.keys().cloned().collect(), false, cx);
            cx.notify();
            return;
        }
        // 新快照已经排除删除或重号项，检索返回前也不能保留失效的列表行。
        self.visible
            .retain(|id| shelf.library.pages.contains_key(id));
        self.rebuild_tree(cx);
        let vault = self.opened.vault.clone();
        let filter = self.doc_filter;
        let tag_filter = (self.tag_filters.len() == 1)
            .then(|| self.tag_filters.iter().next().cloned())
            .flatten();
        self.query = Some(cx.spawn(async move |owner, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(180))
                .await;
            let needle = query.trim().to_owned();
            let snapshot = shelf.clone();
            let req = SearchQuery {
                text: needle,
                kind: match filter {
                    DocFilter::Requirements => Some(Kind::Requirement),
                    DocFilter::Knowledge => Some(Kind::Knowledge),
                    DocFilter::Project => Some(Kind::Project),
                    DocFilter::All | DocFilter::Scripts | DocFilter::Images => None,
                },
                format: match filter {
                    DocFilter::Scripts => Some("script".into()),
                    DocFilter::Images => Some("image".into()),
                    _ => None,
                },
                tag: tag_filter,
                section_mode: true,
                limit: 80,
                ..SearchQuery::default()
            };
            let found = cx
                .background_spawn(async move { vault.search_ranked(&snapshot, &req) })
                .await;
            let _ = owner.update(cx, |view, cx| {
                let Some(desk) = &mut view.desk else { return };
                if !Arc::ptr_eq(&desk.opened.shelf, &shelf) || desk.search.read(cx).value() != query
                {
                    return;
                }
                match found {
                    Ok((hits, fallback)) => {
                        let mut seen = BTreeSet::new();
                        let rows: Vec<String> = hits
                            .iter()
                            .filter(|h| seen.insert(h.doc_id.clone()))
                            .map(|h| h.doc_id.clone())
                            .collect();
                        desk.search_hits = hits;
                        desk.display(rows, fallback, cx);
                    }
                    Err(e) => desk.frozen = Some(e.to_string()),
                }
                cx.notify();
            });
        }));
    }
}
