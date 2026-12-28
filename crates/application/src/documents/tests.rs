//! 使用合成原文验证单区身份和严格的有向关系。

use super::*;
use gitspace_domain::documents::Kind;
use uuid::Uuid;

/// 构造有或没有关联的知识页。
fn page(key: WorkspaceKey, id: &str, tail: &str) -> Result<Arc<Page>, String> {
    let layout = Layout::default();
    let draft = Draft {
        id: id.into(),
        kind: Kind::Knowledge,
        title: format!("标题{id}"),
        slug: None,
        tags: Vec::new(),
        body: format!("# 标题\n\n{tail}\n"),
    };
    let (path, text) = draft.render(key, &layout, 2026)?;
    Page::parse(key, &layout, path, text.into()).map(Arc::new)
}

/// 同名 ID 可以出现在不同区，本区重复时两个来源都不登记。
#[test]
fn scopes_ids_and_deduplicates_backlinks() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    let other = WorkspaceKey(Uuid::new_v4());
    let a = page(key, "A", "")?;
    let b = page(key, "B", &format!("{} [[A]] 仓外 Excel 确认", a.wiki()))?;
    let mut sources = Sources::from([
        (a.path.clone(), Ok(a.clone())),
        (b.path.clone(), Ok(b.clone())),
    ]);
    let library = Library::assemble(key, &sources);
    assert!(library.issues.is_empty());
    assert_eq!(library.links(&a.document.key, true), ["B".into()].into());
    assert_eq!(library.links(&b.document.key, false), ["A".into()].into());
    assert!(
        library
            .links(&page(other, "A", "")?.document.key, true)
            .is_empty()
    );
    assert_eq!(library.search_raw("确认"), ["B"]);
    let mut duplicate = (*a).clone();
    duplicate.path = "知识/副本.md".into();
    sources.insert(duplicate.path.clone(), Ok(Arc::new(duplicate)));
    let rejected = Library::assemble(key, &sources);
    assert!(!rejected.pages.contains_key("A"));
    assert!(rejected.edges.is_empty());
    assert_eq!(rejected.issues.len(), 2);
    Ok(())
}

/// 普通关联可互引，前置与重开不能构成环。
#[test]
fn detects_cycles_but_allows_related_links() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    for kind in ["related", "requires", "reopens"] {
        let mut sources = Sources::new();
        for (from, to) in [("A", "B"), ("B", "A")] {
            let original = page(key, from, "")?;
            let text = original.raw.replacen(
                "schema_version:",
                &format!("relations: [{{kind: {kind}, id: {to}}}]\nschema_version:"),
                1,
            );
            let parsed = Page::parse(key, &Layout::default(), original.path.clone(), text.into())?;
            sources.insert(parsed.path.clone(), Ok(Arc::new(parsed)));
        }
        let library = Library::assemble(key, &sources);
        assert_eq!(library.issues.is_empty(), kind == "related");
        assert_eq!(library.edges.is_empty(), kind != "related");
    }
    Ok(())
}

/// 项目文档支持 `[[docs/xx]]` 与唯一短名双向链接，歧义短名不误连，且写入用例强制只读。
#[test]
fn resolves_project_wiki_links_and_blocks_writes() -> Result<(), String> {
    struct NoopStore(WorkspaceKey, Layout);
    impl DocumentStore for NoopStore {
        fn workspace(&self) -> WorkspaceKey {
            self.0
        }
        fn layout(&self) -> &Layout {
            &self.1
        }
        fn year(&self) -> i16 {
            2026
        }
        fn publish_document(&self, _plan: WritePlan) -> Result<(), SaveError> {
            Err(invalid("不应触发持久化").into())
        }
    }

    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let arch = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("@project/docs/02-架构与交互设计.md"),
        "# 架构与交互设计\n\n正文\n".into(),
    )?);
    assert_eq!(arch.wiki(), "[[docs/02-架构与交互设计|架构与交互设计]]");
    let dup1 = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("@project/backend/README.md"),
        "# backend\n".into(),
    )?);
    let dup2 = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("@project/web/README.md"),
        "# web\n".into(),
    )?);
    let note = page(
        key,
        "NOTE",
        "[[02-架构与交互设计]] [[docs/02-架构与交互设计]] [[README]]",
    )?;

    let sources = Sources::from([
        (arch.path.clone(), Ok(arch.clone())),
        (dup1.path.clone(), Ok(dup1)),
        (dup2.path.clone(), Ok(dup2)),
        (note.path.clone(), Ok(note.clone())),
    ]);
    let library = Library::assemble(key, &sources);
    assert!(library.issues.is_empty());
    assert_eq!(
        library.links(&note.document.key, false),
        [arch.document.key.id.clone()].into()
    );
    assert_eq!(
        library.links(&arch.document.key, true),
        ["NOTE".into()].into()
    );

    let store = NoopStore(key, layout);
    assert!(matches!(
        save_document(&store, arch.clone(), &Changes::default()),
        Err(SaveError::Refused(_))
    ));
    assert!(matches!(
        save_raw(&store, arch, "# 尝试修改\n".into()),
        Err(SaveError::Refused(_))
    ));
    Ok(())
}

/// 轻量需求可更新合法状态；受管项目需求与非法状态必须被拒绝。
#[test]
fn updates_lightweight_requirement_state_and_guards_managed() -> Result<(), String> {
    use std::sync::Mutex;

    struct MemStore {
        key: WorkspaceKey,
        layout: Layout,
        saved: Mutex<Option<Arc<Page>>>,
    }
    impl DocumentStore for MemStore {
        fn workspace(&self) -> WorkspaceKey {
            self.key
        }
        fn layout(&self) -> &Layout {
            &self.layout
        }
        fn year(&self) -> i16 {
            2026
        }
        fn publish_document(&self, plan: WritePlan) -> Result<(), SaveError> {
            if let Ok(mut guard) = self.saved.lock() {
                *guard = Some(plan.after);
            }
            Ok(())
        }
    }

    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let draft = Draft {
        id: "REQ-20261220-099".into(),
        kind: Kind::Requirement,
        title: "轻量需求示例".into(),
        slug: None,
        tags: Vec::new(),
        body: "# 轻量需求示例\n\n## 目标\n\n测试状态流转。\n".into(),
    };
    let (path, raw) = draft.render(key, &layout, 2026)?;
    let req = Arc::new(Page::parse(key, &layout, path, raw.into())?);
    let store = MemStore {
        key,
        layout: layout.clone(),
        saved: Mutex::new(None),
    };

    let updated =
        set_requirement_state(&store, req.clone(), "done").map_err(|e| format!("{e:?}"))?;
    assert_eq!(updated.document.state.as_deref(), Some("done"));
    assert!(matches!(
        set_requirement_state(&store, req.clone(), "invalid"),
        Err(SaveError::Refused(_))
    ));

    // 缺少 state 属性的旧/通用 Markdown 需求文档也应支持无损补写状态
    let raw_without_state =
        "---\ntitle: 旧格式需求示例\n---\n# 旧格式需求示例\n\n## 目标\n\n无 state 字段。\n";
    let no_state_req = Arc::new(Page::parse(
        key,
        &layout,
        req.path.clone(),
        raw_without_state.into(),
    )?);
    assert!(!no_state_req.raw.contains("state:"));
    let upserted =
        set_requirement_state(&store, no_state_req, "review").map_err(|e| format!("{e:?}"))?;
    assert_eq!(upserted.document.state.as_deref(), Some("review"));
    assert!(upserted.raw.contains("state:"));

    let other_store = MemStore {
        key: WorkspaceKey(Uuid::new_v4()),
        layout,
        saved: Mutex::new(None),
    };
    assert!(matches!(
        set_requirement_state(&other_store, req.clone(), "done"),
        Err(SaveError::Refused(_))
    ));

    let mut managed = (*req).clone();
    managed.document.project = Some(gitspace_domain::documents::Project {
        opened_by: Uuid::new_v4(),
        workflow: gitspace_domain::documents::Workflow::Development,
        repositories: vec![],
        closure: None,
        approval: None,
        delivery: None,
        history: vec![],
    });
    assert!(matches!(
        set_requirement_state(&store, Arc::new(managed), "done"),
        Err(SaveError::Refused(_))
    ));
    Ok(())
}

/// 需求目录子文档排序、数字序号递增、相对/标题/别名/脚本链接解析及脚本写入用例。
#[test]
fn resolves_extended_links_and_orders_session_docs() -> Result<(), String> {
    use std::sync::Mutex;

    struct MemStore {
        key: WorkspaceKey,
        layout: Layout,
        saved: Mutex<Option<PathBuf>>,
    }
    impl DocumentStore for MemStore {
        fn workspace(&self) -> WorkspaceKey {
            self.key
        }
        fn layout(&self) -> &Layout {
            &self.layout
        }
        fn year(&self) -> i16 {
            2026
        }
        fn publish_document(&self, plan: WritePlan) -> Result<(), SaveError> {
            if let Ok(mut g) = self.saved.lock() {
                *g = Some(plan.after.path.clone());
            }
            Ok(())
        }
    }

    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let req_raw = format!(
        "---\nschema_version: 1\nid: REQ-20261221-002\nworkspace: \"{}\"\ntitle: 知识库增强\nslug: 增强\nstate: active\nround: 1\nacceptance: pending\naliases: [kb-upgrade]\n---\n# 知识库增强\n\n见 [方案](./01-技术方案.md)、[[02-存量清理.sql]] 和 [[不存在的目标]]\n",
        key.0
    );
    let req = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("需求/2026/REQ-20261221-002__增强/需求.md"),
        req_raw.into(),
    )?);
    let sub1 = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("需求/2026/REQ-20261221-002__增强/01-技术方案.md"),
        "# 技术方案\n\n返回 [[kb-upgrade]]\n".into(),
    )?);
    let sub2 = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("需求/2026/REQ-20261221-002__增强/02-存量清理.sql"),
        "-- 关联 [[REQ-20261221-002__增强]]\nSELECT 1;\n".into(),
    )?);
    let sub10 = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("需求/2026/REQ-20261221-002__增强/10-验收SQL.sql"),
        "SELECT 2;\n".into(),
    )?);
    let sources = Sources::from([
        (req.path.clone(), Ok(req.clone())),
        (sub1.path.clone(), Ok(sub1.clone())),
        (sub2.path.clone(), Ok(sub2.clone())),
        (sub10.path.clone(), Ok(sub10.clone())),
    ]);
    let lib = Library::assemble(key, &sources);
    assert!(lib.issues.is_empty(), "{:?}", lib.issues);

    // 相对路径、脚本名、alias、需求目录名均可解析
    assert_eq!(
        lib.resolve_link(Some(&req.path), "./01-技术方案.md"),
        Some(sub1.document.key.id.clone())
    );
    assert_eq!(
        lib.resolve_link(Some(&req.path), "02-存量清理.sql"),
        Some(sub2.document.key.id.clone())
    );
    assert_eq!(
        lib.resolve_link(None, "kb-upgrade"),
        Some("REQ-20261221-002".into())
    );
    assert_eq!(
        lib.resolve_link(None, "REQ-20261221-002__增强"),
        Some("REQ-20261221-002".into())
    );
    assert_eq!(
        lib.resolve_link(None, "技术方案"),
        Some(sub1.document.key.id.clone())
    );
    assert_eq!(
        lib.unresolved_links(&req.document.key),
        vec!["不存在的目标".to_owned()]
    );

    // 需求目录文件排序：主文档置顶，其余按数字前缀自然升序（01 → 02 → 10）
    let ordered = lib.requirement_docs("REQ-20261221-002");
    let names: Vec<&str> = ordered
        .iter()
        .filter_map(|p| p.path.file_name().and_then(|s| s.to_str()))
        .collect();
    assert_eq!(
        names,
        vec![
            "需求.md",
            "01-技术方案.md",
            "02-存量清理.sql",
            "10-验收SQL.sql"
        ]
    );
    assert_eq!(lib.next_session_seq("REQ-20261221-002", &layout), 11);

    // 新建脚本文档与拒绝敏感文件名
    let store = MemStore {
        key,
        layout,
        saved: Mutex::new(None),
    };
    let created = create_file_document(
        &store,
        PathBuf::from("需求/2026/REQ-20261221-002__增强/11-验证.sh"),
        "echo ok\n".into(),
    )
    .map_err(|e| format!("{e:?}"))?;
    assert_eq!(
        created.wiki(),
        "[[需求/2026/REQ-20261221-002__增强/11-验证.sh|11-验证.sh]]"
    );
    assert!(matches!(
        create_file_document(&store, PathBuf::from("知识/.env"), "SECRET=1".into()),
        Err(SaveError::Refused(_))
    ));
    Ok(())
}

/// 验证 `set_document_tags` 可写入知识文档与普通已完成需求，并拦截只读项目文档及已封口受管需求。
#[test]
fn sets_document_tags_on_knowledge_and_plain_done_requirement() -> Result<(), String> {
    struct MemStore {
        key: WorkspaceKey,
        layout: Layout,
        saved: std::sync::Mutex<Option<WritePlan>>,
    }
    impl DocumentStore for MemStore {
        fn workspace(&self) -> WorkspaceKey {
            self.key
        }
        fn layout(&self) -> &Layout {
            &self.layout
        }
        fn year(&self) -> i16 {
            2026
        }
        fn publish_document(&self, plan: WritePlan) -> Result<(), SaveError> {
            *self
                .saved
                .lock()
                .map_err(|_| SaveError::Refused(invalid("锁异常")))? = Some(plan);
            Ok(())
        }
    }

    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let store = MemStore {
        key,
        layout: layout.clone(),
        saved: std::sync::Mutex::new(None),
    };

    // 1. 知识文档可写入 Frontmatter tags
    let know = page(key, "KNOW-1", "正文内容")?;
    let updated_know = set_document_tags(&store, know, &["规范".into(), "ui".into()])
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(updated_know.document.tags, vec!["规范", "ui"]);
    assert!(updated_know.raw.contains("tags: [\"规范\", \"ui\"]"));
    assert!(updated_know.raw.contains("正文内容"));

    // 2. 普通已完成需求（project: None）允许补打/修改标签
    let req_draft = Draft {
        id: "REQ-20261222-090".into(),
        kind: Kind::Requirement,
        title: "历史已完成需求".into(),
        slug: Some("历史需求".into()),
        tags: Vec::new(),
        body: "# 历史已完成需求\n\n正文。\n".into(),
    };
    let (req_path, req_text) = req_draft.render(key, &layout, 2026)?;
    let req_done_text = Document::upsert_state(&req_text, &layout, "done")?;
    let req_done = Arc::new(Page::parse(
        key,
        &layout,
        req_path.clone(),
        req_done_text.into(),
    )?);
    assert!(req_done.document.project.is_none());
    let tagged_done = set_document_tags(&store, req_done, &["MES".into(), "报表".into()])
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(tagged_done.document.tags, vec!["MES", "报表"]);
    assert!(tagged_done.raw.contains("tags: [\"MES\", \"报表\"]"));

    // 3. 只读项目文档拒绝写入标签
    let proj = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("@project/docs/01-需求规格.md"),
        "# 需求规格\n\n正文\n".into(),
    )?);
    assert!(matches!(
        set_document_tags(&store, proj, &["doc".into()]),
        Err(SaveError::Refused(_))
    ));

    // 4. 脚本文件拒绝写入标签
    let script = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("知识/01-test.sql"),
        "SELECT 1;\n".into(),
    )?);
    assert!(matches!(
        set_document_tags(&store, script, &["sql".into()]),
        Err(SaveError::Refused(_))
    ));

    // 5. 已封口受管项目需求（project: Some 且 state: done）拒绝写入标签
    let sealed_raw = format!(
        "---\nschema_version: 1\nid: \"REQ-20261222-091\"\nworkspace: \"{}\"\ntitle: \"封口需求\"\nslug: \"封口\"\nstate: done\nround: 1\nacceptance: pending\nworkflow: investigation\nopened_by: \"{}\"\nrepositories: []\nclosure:\n  operation: \"{}\"\n  conclusion: \"已确认\"\n  evidence: \"无\"\n  remaining: \"无\"\n---\n# 封口需求\n\n正文。\n",
        key.0,
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let sealed = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("需求/2026/REQ-20261222-091__封口/需求.md"),
        sealed_raw.into(),
    )?);
    assert!(sealed.document.project.is_some());
    assert!(matches!(
        set_document_tags(&store, sealed, &["MES".into()]),
        Err(SaveError::Refused(_))
    ));
    Ok(())
}

/// 回归：`apply_quick_fix` 拒绝 `CreateMissingDoc` 与脚本文档；
/// `LinkIndex` 同名脚本不覆盖 Markdown 且错误扩展名不误解析断链。
#[test]
fn review_regressions_quick_fix_and_link_index() -> Result<(), String> {
    struct MemStore {
        key: WorkspaceKey,
        layout: Layout,
        saved: std::sync::Mutex<Option<WritePlan>>,
    }
    impl DocumentStore for MemStore {
        fn workspace(&self) -> WorkspaceKey {
            self.key
        }
        fn layout(&self) -> &Layout {
            &self.layout
        }
        fn year(&self) -> i16 {
            2026
        }
        fn publish_document(&self, plan: WritePlan) -> Result<(), SaveError> {
            *self
                .saved
                .lock()
                .map_err(|_| SaveError::Refused(invalid("锁异常")))? = Some(plan);
            Ok(())
        }
    }
    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let store = MemStore {
        key,
        layout: layout.clone(),
        saved: std::sync::Mutex::new(None),
    };
    let plain = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("知识/note.md"),
        "# 笔记\n\n重要正文不可被清空。\n".into(),
    )?);
    assert!(matches!(
        apply_quick_fix(
            &store,
            plain,
            &QuickFixKind::CreateMissingDoc {
                target: "MISSING".into()
            }
        ),
        Err(SaveError::Refused(_))
    ));
    let script = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("知识/01-清理.sql"),
        "SELECT 1;\n".into(),
    )?);
    assert!(matches!(
        apply_quick_fix(&store, script.clone(), &QuickFixKind::InsertH1),
        Err(SaveError::Refused(_))
    ));
    let md_same_stem = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("知识/01-清理.md"),
        "# 清理说明\n\n见 [坏链接](./01-清理.sh)\n".into(),
    )?);
    let sources = Sources::from([
        (md_same_stem.path.clone(), Ok(md_same_stem.clone())),
        (script.path.clone(), Ok(script)),
    ]);
    let lib = Library::assemble(key, &sources);
    assert_eq!(
        lib.resolve_link(Some(&md_same_stem.path), "知识/01-清理"),
        Some(md_same_stem.document.key.id.clone())
    );
    assert_eq!(
        lib.resolve_link(Some(&md_same_stem.path), "./01-清理.sh"),
        None
    );
    Ok(())
}

/// 回归：`Library::assemble` 延后断链候选推荐（保持空列表），由 `suggest_link_candidates_for` 按需计算。
#[test]
fn assemble_defers_broken_link_candidates_until_requested() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let target = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("知识/部署规范.md"),
        "# 部署规范\n\n正文。\n".into(),
    )?);
    let broken = Arc::new(Page::parse(
        key,
        &layout,
        PathBuf::from("知识/索引.md"),
        "# 索引\n\n参见 [[部署规]]\n".into(),
    )?);
    let sources = Sources::from([
        (target.path.clone(), Ok(target.clone())),
        (broken.path.clone(), Ok(broken.clone())),
    ]);
    let lib = Library::assemble(key, &sources);
    let first_broken = lib
        .health
        .broken_links
        .values()
        .flatten()
        .next()
        .ok_or_else(|| "expected broken link".to_owned())?;
    assert!(first_broken.candidates.is_empty());
    let suggestions = suggest_link_candidates_for(&lib, &first_broken.target);
    assert!(
        suggestions.contains(&target.document.key.id)
            || suggestions.iter().any(|c| c.contains("部署规范")),
        "unexpected suggestions: {suggestions:?}"
    );
    Ok(())
}

/// 回归：`requirement_docs` 排除需求目录下 `assets/` 图片资产，且 `next_session_seq` 不受图片时间戳前缀干扰。
#[test]
fn requirement_docs_excludes_images_and_preserves_seq() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let req_dir = PathBuf::from("需求/2026/REQ-20261228-001__测试");
    let req = Arc::new(Page::parse(
        key,
        &layout,
        req_dir.join("需求.md"),
        "---\nid: REQ-20261228-001\n---\n\n# 测试需求\n".into(),
    )?);
    let sub = Arc::new(Page::parse(
        key,
        &layout,
        req_dir.join("01-方案.md"),
        "# 方案\n".into(),
    )?);
    let img = Arc::new(Page::parse_image(
        key,
        &layout,
        req_dir.join("assets/20261225-114155-0-hash.png"),
        1024,
        1_700_000_000,
    )?);
    let sources = Sources::from([
        (req.path.clone(), Ok(req.clone())),
        (sub.path.clone(), Ok(sub.clone())),
        (img.path.clone(), Ok(img.clone())),
    ]);
    let lib = Library::assemble(key, &sources);
    let docs = lib.requirement_docs("REQ-20261228-001");
    let names: Vec<&str> = docs
        .iter()
        .filter_map(|p| p.path.file_name().and_then(|s| s.to_str()))
        .collect();
    assert_eq!(names, vec!["需求.md", "01-方案.md"]);
    assert_eq!(lib.next_session_seq("REQ-20261228-001", &layout), 2);
    Ok(())
}
