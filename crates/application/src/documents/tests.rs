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
    assert_eq!(rejected.issues.len(), 3);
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
    let note = page(key, "NOTE", "[[02-架构与交互设计]] [[docs/02-架构与交互设计]] [[README]]")?;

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
