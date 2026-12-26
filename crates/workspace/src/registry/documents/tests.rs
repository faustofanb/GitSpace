//! 仅在临时目录中单测文档适配器和进程内查询投影。没有真实 Git 操作或用户数据。

mod work;
use super::super::tests::synthetic;
use super::*;
use gitspace_application::documents::{create_document, save_document};
use gitspace_domain::documents::{Changes, Draft, Kind};
use rusqlite::Connection;

/// 复用登记夹具。只需真实目录身份，无需创建任何 Git 仓库。
fn register(db: &LocalRegistry, root: &Path) -> io::Result<WorkspaceRef> {
    fs::create_dir(root)?;
    let mut profile = synthetic(&root.canonicalize()?);
    profile.workspace.root = identity(root)?;
    let before = db.load()?;
    let mut next = before.clone();
    next.active = Some(profile.workspace.key);
    next.workspaces.push(profile.workspace.clone());
    db.publish(&before, &next, Some(&profile))?;
    Ok(profile.workspace)
}

/// 每项测试使用独立的新目录。
fn setup(temp: &Path) -> io::Result<LocalVault> {
    let db = LocalRegistry::at(temp.canonicalize()?.join("data"));
    let entry = register(&db, &temp.join("甲"))?;
    let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("应当先预览"));
    };
    assert!(!plan.path().exists());
    db.enable_vault(plan)
}

/// 合成需求和知识，不借用现场数据。
fn draft(id: &str, kind: Kind, content: &str) -> Draft {
    Draft {
        id: id.into(),
        kind,
        title: format!("示例{id}"),
        slug: None,
        tags: Vec::new(),
        body: format!("# 示例{id}\n\n{content}\n"),
    }
}

/// 在测试入口保留拒绝原因。
fn failed(error: SaveError) -> io::Error {
    io::Error::other(format!("{error:?}"))
}

/// 已有目录，即便名称与通用预设相同也不得读取、覆盖或初始化。
#[test]
fn initialization_is_explicit_and_rechecks_root() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let db = LocalRegistry::at(temp.path().join("data"));
    let entry = register(&db, &temp.path().join("甲"))?;
    let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("需要预览"));
    };
    let path = plan.path().to_owned();
    fs::create_dir_all(&path)?;
    fs::write(path.join("old.md"), "保留原文")?;
    assert!(db.enable_vault(plan).is_err());
    assert!(db.inspect_vault(&entry).is_err());
    assert_eq!(fs::read_to_string(path.join("old.md"))?, "保留原文");
    assert!(!db.folder(entry.key).join("vault.json").exists());
    Ok(())
}

/// 保留三版，拒绝重复 ID。成功编辑只改标题，原版进入独立恢复目录。
#[test]
fn checked_save_retains_ancestor_and_conflicting_edits() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let page = create_document(&vault, &draft("T1", Kind::Requirement, "原文")).map_err(failed)?;
    let path = vault.root().join(&page.path);
    let mut duplicate = draft("T1", Kind::Knowledge, "同区重号");
    duplicate.title = "其他位置".into();
    assert!(create_document(&vault, &duplicate).is_err());
    assert!(!vault.root().join("知识/T1__其他位置.md").exists());
    let change = Changes {
        title: Some("新标题".into()),
        ..Changes::default()
    };
    let updated = save_document(&vault, page.clone(), &change).map_err(failed)?;
    assert_eq!(updated.path, page.path);
    assert_eq!(updated.body(), page.body());
    let history = fs::read_dir(vault.data().join("recovery"))?
        .next()
        .ok_or_else(|| io::Error::other("缺少前像"))??;
    assert_eq!(fs::read_to_string(history.path())?, page.raw.as_ref());
    let disk = format!("{}\n外部编辑", updated.raw);
    fs::write(&path, &disk)?;
    let edit = Changes {
        body: Some("# 新标题\n本地修改".into()),
        ..Changes::default()
    };
    let Err(SaveError::Conflict(conflict)) = save_document(&vault, updated.clone(), &edit) else {
        return Err(io::Error::other("未拦截过期写入"));
    };
    assert_eq!(conflict.opened, updated.raw);
    assert_eq!(conflict.disk.as_deref(), Some(disk.as_str()));
    assert!(conflict.local.contains("本地修改"));
    assert_eq!(fs::read_to_string(&path)?, disk);
    Ok(())
}

/// 中文长短检索、双链和删除重建。缓存失效不得使原文或双链丢失。
#[test]
fn search_and_rebuild_are_derived_only() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let a = create_document(
        &vault,
        &draft("A", Kind::Requirement, "中文全文检索 仓外 Excel 说明"),
    )
    .map_err(failed)?;
    let b = create_document(&vault, &draft("B", Kind::Knowledge, &a.wiki())).map_err(failed)?;
    let initial = vault.refresh(None, false)?;
    assert!(initial.warning.is_none(), "{:?}", initial.warning);
    // 原始证据与可编辑正文是两份可独立定位的文档，索引丢失前后均须可查。
    let archived = initial
        .library
        .requirement_docs("A")
        .into_iter()
        .find(|p| p.path.ends_with("原始需求.md"))
        .ok_or_else(|| io::Error::other("missing archive"))?;
    let hits = vec!["A".to_owned(), archived.document.key.id.clone()];
    // 中文短词与整句的排名可不同；验证各查询精确命中两份文档及同查询重建后的次序。
    for q in ["文", "中文", "全文检索", "excel"] {
        let (mut ids, fallback) = vault.search(&initial, q)?;
        assert!(!fallback);
        ids.sort();
        assert_eq!(ids, hits);
    }
    let ranked = vault.search(&initial, "全文检索")?;
    assert_eq!(initial.library.pages.len(), 3);
    assert_eq!(
        initial.library.links(&a.document.key, true),
        ["B".into()].into()
    );
    fs::remove_file(vault.cache_path())?;
    let (mut ids, fallback) = vault.search(&initial, "全文检索")?;
    assert!(fallback);
    ids.sort();
    assert_eq!(ids, hits);
    let rebuilt = vault.refresh(Some(&initial), true)?;
    assert_eq!(rebuilt.revision, initial.revision);
    assert_eq!(rebuilt.library.edges, initial.library.edges);
    assert_eq!(vault.search(&rebuilt, "全文检索")?, ranked);
    assert_eq!(
        fs::read_to_string(vault.root().join(&b.path))?,
        b.raw.as_ref()
    );
    Ok(())
}

/// 模拟按路径合并的改名、删除通知。整根离线时不生成批量墓碑。
#[test]
fn renamed_paths_and_removed_volume_keep_identity() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let a = create_document(&vault, &draft("A", Kind::Knowledge, "文档甲")).map_err(failed)?;
    let shelf = vault.refresh(None, false)?;
    let renamed = PathBuf::from("知识/新名称.md");
    fs::rename(vault.root().join(&a.path), vault.root().join(&renamed))?;
    let changed = [a.path.clone(), renamed.clone()].into();
    let moved =
        vault.update_cancellable(Some(&shelf), Some(&changed), false, &CancelToken::new())?;
    assert!(moved.warning.is_none(), "{:?}", moved.warning);
    assert_eq!(moved.library.pages["A"].path, renamed);
    let backup = vault.root().with_file_name("暂离");
    let cache = fs::read(vault.cache_path())?;
    fs::rename(vault.root(), &backup)?;
    assert!(vault.refresh(Some(&moved), true).is_err());
    assert_eq!(fs::read(vault.cache_path())?, cache);
    fs::rename(backup, vault.root())?;
    fs::remove_file(vault.root().join(&renamed))?;
    let deleted = vault.update_cancellable(
        Some(&moved),
        Some(&[renamed].into()),
        false,
        &CancelToken::new(),
    )?;
    assert!(deleted.library.pages.is_empty() && deleted.warning.is_none());
    let db = Connection::open(vault.cache_path()).map_err(io::Error::other)?;
    let doc_count: i64 = db
        .query_row("SELECT count(*) FROM docs WHERE id='A'", [], |row| {
            row.get(0)
        })
        .map_err(io::Error::other)?;
    let sec_count: i64 = db
        .query_row(
            "SELECT count(*) FROM sections WHERE doc_id='A'",
            [],
            |row| row.get(0),
        )
        .map_err(io::Error::other)?;
    assert_eq!(doc_count, 0);
    assert_eq!(sec_count, 0);
    db.execute(
        "INSERT INTO sections_fts(sections_fts) VALUES('integrity-check')",
        [],
    )
    .map_err(io::Error::other)?;
    Ok(())
}

/// 手工改坏原文不能污染上一个有效库，切换工作区后旧视图失去读写权。
#[test]
fn invalid_sources_freeze_cache_and_scope() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let page = create_document(&vault, &draft("A", Kind::Knowledge, "甲区")).map_err(failed)?;
    let shelf = vault.refresh(None, false)?;
    let saved = fs::read(vault.cache_path())?;
    fs::write(vault.root().join("知识/重号.md"), page.raw.as_bytes())?;
    let invalid = vault.refresh(Some(&shelf), true)?;
    assert_eq!(invalid.library.issues.len(), 2);
    assert_eq!(fs::read(vault.cache_path())?, saved);
    let db = &vault.registry;
    let entry = register(db, &temp.path().join("乙"))?;
    let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("乙应未绑定"));
    };
    let other = db.enable_vault(plan)?;
    let doc = create_document(&other, &draft("A", Kind::Knowledge, "乙区")).map_err(failed)?;
    assert!(vault.search(&shelf, "甲区").is_err());
    assert!(other.search(&shelf, "甲区").is_err());
    assert!(save_document(&other, page, &Changes::default()).is_err());
    assert!(vault.refresh(None, false).is_err());
    let new_shelf = other.refresh(None, false)?;
    assert_eq!(new_shelf.library.pages["A"].document.key, doc.document.key);
    assert!(other.search(&new_shelf, "甲区")?.0.is_empty());
    Ok(())
}

/// 外置根预览后若配置改变应重新确认。跨区嵌套会让监听读到另一客户的原文。
#[test]
fn custom_root_reserves_an_independent_namespace() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let db = LocalRegistry::at(base.join("data"));
    let first = register(&db, &base.join("甲"))?;
    let VaultStatus::Proposed(standard) = db.inspect_vault(&first)? else {
        return Err(io::Error::other("需要预览"));
    };
    let root = base.join("独立资料");
    fs::write(db.document_settings(first.key), serde_json::json!({
        "schema_version":1,"root": root, "layout": {"requirements":"任务", "primary":"记录.md", "fields":{"title":"标题"}}
    }).to_string())?;
    assert!(db.enable_vault(standard).is_err());
    assert!(!first.root.path.join(".gitspace-vault").exists());
    let VaultStatus::Proposed(plan) = db.inspect_vault(&first)? else {
        return Err(io::Error::other("需要确认新位置"));
    };
    assert_eq!(
        plan.overrides(),
        ["文档根", "需求目录", "主文件名", "属性映射"]
    );
    let vault = db.enable_vault(plan)?;
    let p = create_document(&vault, &draft("A", Kind::Requirement, "甲区")).map_err(failed)?;
    assert!(p.path.starts_with("任务") && p.path.ends_with("记录.md"));
    assert!(p.raw.contains("标题: "));
    let second = register(&db, &base.join("乙"))?;
    let child = root.join("知识/其他资料");
    fs::write(
        db.document_settings(second.key),
        serde_json::json!({"schema_version":1,"root": child}).to_string(),
    )?;
    assert!(db.inspect_vault(&second).is_err());
    assert!(!child.exists());
    Ok(())
}

/// 同区未来版本只允许读取原文。跨区、冒用身份或属性歧义都不得经诊断通道回显。
#[test]
fn diagnostic_reader_checks_owner_and_keeps_the_last_index() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let page = create_document(&vault, &draft("A", Kind::Knowledge, "原文")).map_err(failed)?;
    let file = vault.root().join(&page.path);
    let before = vault.refresh(None, false)?;
    let index = fs::read(vault.cache_path())?;
    let future = page.raw.replace("schema_version: 1", "schema_version: 2");
    fs::write(&file, &future)?;
    let after = vault.refresh(Some(&before), true)?;
    assert!(after.library.issues.contains_key(&page.path));
    assert_eq!(vault.read_original(&page.path)?.as_ref(), future);
    assert_eq!(fs::read(vault.cache_path())?, index);
    fs::write(
        &file,
        future.replace(
            &vault.workspace().0.to_string(),
            &Uuid::new_v4().to_string(),
        ),
    )?;
    assert!(vault.read_original(&page.path).is_err());
    let foreign = fs::read(&file)?;
    assert!(matches!(
        save_document(&vault, page.clone(), &Changes::default()),
        Err(SaveError::Refused(_))
    ));
    assert_eq!(fs::read(&file)?, foreign);
    assert!(vault.read_original(Path::new("../其他资料.md")).is_err());
    fs::write(
        &file,
        future.replace("workspace:", "workspace: other\nworkspace:"),
    )?;
    assert!(vault.read_original(&page.path).is_err());
    Ok(())
}

/// 卷内目录被软链替换不能产生整批删除，文件硬链接也不能绕过本区读取边界。
#[cfg(unix)]
#[test]
fn linked_subtrees_never_turn_into_deletions() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let page = create_document(&vault, &draft("A", Kind::Requirement, "甲区")).map_err(failed)?;
    let file = vault.root().join(&page.path);
    let shelf = vault.refresh(None, false)?;
    let index = fs::read(vault.cache_path())?;
    let link = temp.path().join("副本.md");
    fs::hard_link(&file, &link)?;
    assert!(vault.read_original(&page.path).is_err());
    fs::remove_file(link)?;
    let original = file.parent().ok_or_else(|| io::Error::other("无主目录"))?;
    let elsewhere = temp.path().join("原目录");
    fs::rename(original, &elsewhere)?;
    std::os::unix::fs::symlink(&elsewhere, original)?;
    assert!(vault.refresh(Some(&shelf), false).is_err());
    assert_eq!(fs::read(vault.cache_path())?, index);
    Ok(())
}

/// 未知版本不得回退为默认值，预览后即便只改空格也需重新核对。
#[test]
fn settings_version_binds_the_exact_preview() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let db = LocalRegistry::at(temp.path().join("data"));
    let entry = register(&db, &temp.path().join("甲"))?;
    let settings = db.document_settings(entry.key);
    fs::write(&settings, r#"{"schema_version":9}"#)?;
    assert!(db.inspect_vault(&entry).is_err());
    fs::write(&settings, r#"{"schema_version":1}"#)?;
    let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("必须先确认"));
    };
    assert!(plan.overrides().is_empty());
    fs::write(settings, r#"{"schema_version": 1}"#)?;
    assert!(db.enable_vault(plan).is_err());
    assert!(!entry.root.path.join(".gitspace-vault").exists());
    Ok(())
}

/// 归档须依据最新需求，创建一次后可通过反链回查，不可重复覆盖。
#[test]
fn knowledge_requires_original_and_unique_destination() -> io::Result<()> {
    use gitspace_application::editor::archive;
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let p = create_document(&vault, &draft("R1", Kind::Requirement, "正文")).map_err(failed)?;
    let make = |id: &str| {
        archive(
            &vault,
            p.clone(),
            id.into(),
            "定位方法".into(),
            "复用结论".into(),
        )
    };
    let first = make("K1")?;
    assert!(!vault.root().join(&first.proposed.path).exists());
    vault.archive_knowledge(&first).map_err(failed)?;
    assert!(vault.archive_knowledge(&first).is_err());
    let shelf = vault.refresh(None, false)?;
    assert!(
        shelf
            .library
            .edges
            .iter()
            .any(|e| e.from == "K1" && e.to == "R1")
    );
    let changed = make("K2")?;
    fs::write(vault.root().join(&p.path), format!("{}\n变更", p.raw))?;
    assert!(vault.archive_knowledge(&changed).is_err());
    assert!(!vault.root().join(&changed.proposed.path).exists());
    Ok(())
}

/// 原文编辑可增加自定义项，不能改身份、轮次或声明验收成功。
#[test]
fn raw_edit_preserves_custom_fields_and_protects_workflow() -> io::Result<()> {
    use gitspace_application::documents::save_raw;
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let p = create_document(&vault, &draft("R1", Kind::Requirement, "正文")).map_err(failed)?;
    let raw = p.raw.replacen("---\n", "---\ncustom: true # 留存\n", 1);
    let page = save_raw(&vault, p, raw.clone()).map_err(failed)?;
    assert_eq!(page.raw.as_ref(), raw);
    for prop in ["acceptance: passed", "delivery: {}", "history: []"] {
        let bad = raw.replacen("---\n", &format!("---\n{prop}\n"), 1);
        assert!(save_raw(&vault, page.clone(), bad).is_err());
    }
    let edited = save_document(
        &vault,
        page,
        &Changes {
            body: Some("# 新正文\n".into()),
            title: None,
        },
    )
    .map_err(failed)?;
    assert!(edited.raw.contains("custom: true # 留存"));
    Ok(())
}

/// 选区必须是合法 UTF-8 边界。跨区、旧窗口和敏感草稿都不能覆盖原会话。
#[test]
fn editor_session_compare_and_swap_and_selection_guards() -> io::Result<()> {
    use gitspace_application::editor::{Buffer, SourceDraft};
    let a = tempfile::tempdir()?;
    let b = tempfile::tempdir()?;
    let vault = setup(a.path())?;
    let other = setup(b.path())?;
    let mut drafts = vault.editor_drafts()?;
    let before = drafts.clone();
    drafts.source = Some(SourceDraft {
        key: gitspace_domain::documents::DocKey {
            workspace: vault.workspace(),
            id: "R1".into(),
        },
        round: 1,
        repo: "a".into(),
        receipt: Uuid::new_v4(),
        filter: "src".into(),
        current: 0,
        tabs: vec![Buffer {
            path: "src/demo.rs".into(),
            opened: "初".into(),
            local: "新文".into(),
            selections: vec![(0..3, true)],
            scroll: -32,
        }],
    });
    assert!(other.keep_editor(drafts.clone()).is_err());
    let saved = vault.keep_editor(drafts)?;
    assert_eq!(vault.editor_drafts()?, saved);
    assert!(vault.keep_editor(before).is_err());
    let mut bad = saved.clone();
    if let Some(source) = bad.source.as_mut() {
        source.tabs[0].selections[0].0 = 0..2;
    }
    assert!(vault.keep_editor(bad).is_err());
    let mut sensitive = saved.clone();
    if let Some(source) = sensitive.source.as_mut() {
        source.tabs[0].path = "src/.env".into()
    }
    assert!(vault.keep_editor(sensitive).is_err());
    assert_eq!(vault.editor_drafts()?, saved);
    Ok(())
}

/// 工作区根与 `docs/` 下的项目文档自动识别、支持双链互引与 FTS 检索、异常文件不污染索引且强制只读。
#[test]
fn discovers_project_architecture_docs_readonly_and_crosslinks() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let ws_root = vault.workspace_root().to_path_buf();
    fs::write(ws_root.join("README.md"), "# 示例项目\n\n项目入口说明\n")?;
    let docs_dir = ws_root.join("docs");
    fs::create_dir_all(&docs_dir)?;
    fs::write(
        docs_dir.join("02-架构与交互设计.md"),
        "# 架构与交互设计\n\n分层设计说明\n",
    )?;
    // 非法 UTF-8 的外部项目文档不应污染文档库 issues 或阻断索引发布。
    fs::write(docs_dir.join("broken.md"), [0xffu8, 0xfeu8, 0x80u8])?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(ws_root.join("README.md"), docs_dir.join("link.md"))?;

    let overview = create_document(
        &vault,
        &draft("OV1", Kind::Knowledge, "参见 [[02-架构与交互设计]]"),
    )
    .map_err(failed)?;
    let shelf = vault.refresh(None, false)?;
    assert!(
        shelf.library.issues.is_empty(),
        "{:?}",
        shelf.library.issues
    );
    assert!(shelf.warning.is_none(), "{:?}", shelf.warning);

    let arch_page = shelf
        .library
        .pages
        .values()
        .find(|p| p.path == Path::new("@project/docs/02-架构与交互设计.md"))
        .cloned()
        .ok_or_else(|| io::Error::other("未自动识别 docs/02-架构与交互设计.md"))?;
    assert_eq!(arch_page.document.kind, Kind::Project);
    assert!(
        shelf
            .library
            .pages
            .values()
            .any(|p| p.path == Path::new("@project/README.md"))
    );
    // 文档库自身文档不得重复以 `@project/` 出现。
    assert!(
        !shelf
            .library
            .pages
            .values()
            .any(|p| p.path.to_string_lossy().contains(".gitspace-vault"))
    );
    assert_eq!(
        shelf.library.links(&overview.document.key, false),
        [arch_page.document.key.id.clone()].into()
    );
    assert_eq!(
        shelf.library.links(&arch_page.document.key, true),
        ["OV1".into()].into()
    );
    let (hits, fallback) = vault.search(&shelf, "分层设计")?;
    assert!(!fallback);
    assert_eq!(hits, vec![arch_page.document.key.id.clone()]);

    assert!(save_document(&vault, arch_page.clone(), &Changes::default()).is_err());
    assert!(
        gitspace_application::documents::save_raw(&vault, arch_page, "# 覆盖\n".into()).is_err()
    );
    // 即使项目 docs/ 中存在损坏文件，文档库自身仍可正常新建保存。
    create_document(&vault, &draft("K2", Kind::Knowledge, "正常保存")).map_err(failed)?;
    Ok(())
}

/// 大库按需索引：排除目录、快跳 >4 MiB 与二进制 `.md`、基于 stat 指纹零重读复用 `Arc<Page>`，以及协作取消。
#[test]
fn skips_unchanged_files_by_stat_and_fast_skips_oversized_and_cancels() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let db = LocalRegistry::at(temp.path().canonicalize()?.join("data"));
    let entry = register(&db, &temp.path().join("大库"))?;
    let settings = db.document_settings(entry.key);
    fs::write(
        &settings,
        r#"{"schema_version":1,"layout":{"exclude_dirs":["ignored_notes"]}}"#,
    )?;
    let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("应当先预览"));
    };
    let vault = db.enable_vault(plan)?;
    let good =
        create_document(&vault, &draft("K1", Kind::Knowledge, "正常可索引内容")).map_err(failed)?;

    // 排除目录中的文档不得进入索引。
    let excluded_dir = vault.root().join("知识/ignored_notes");
    fs::create_dir_all(&excluded_dir)?;
    fs::write(excluded_dir.join("skip.md"), "# 应被排除\n")?;

    // 超大 (> 4 MiB) 与含 NUL 的伪装二进制 `.md` 应快速跳过而不阻塞或冻结索引。
    let big_path = vault.root().join("知识/huge.md");
    let big_file = File::create(&big_path)?;
    big_file.set_len(LIMIT + 1024)?;
    let bin_path = vault.root().join("知识/binary.md");
    fs::write(&bin_path, b"not-markdown\0\x01\x02")?;

    let first = vault.refresh_cancellable(None, false, &CancelToken::new())?;
    assert!(first.library.pages.contains_key(&good.document.key.id));
    assert!(
        !first
            .library
            .pages
            .values()
            .any(|p| p.path.to_string_lossy().contains("ignored_notes"))
    );
    assert!(first.skipped_large >= 2, "skipped={}", first.skipped_large);
    assert!(first.warning.is_none());

    // 第二次刷新：未改文档必须通过 FileStamp 命中复用，且指向同一 Arc 实例。
    let second = vault.refresh_cancellable(Some(&first), false, &CancelToken::new())?;
    assert!(second.reused_cached >= 1, "reused={}", second.reused_cached);
    let p1 = first
        .library
        .pages
        .get(&good.document.key.id)
        .ok_or_else(|| io::Error::other("缺少首次文档"))?;
    let p2 = second
        .library
        .pages
        .get(&good.document.key.id)
        .ok_or_else(|| io::Error::other("缺少二次文档"))?;
    assert!(Arc::ptr_eq(p1, p2));

    // 预取消令牌必须返回 Interrupted 错误，不破坏上次索引。
    let token = CancelToken::new();
    token.cancel();
    let cancelled = vault.refresh_cancellable(Some(&second), false, &token);
    assert_eq!(
        cancelled.err().map(|e| e.kind()),
        Some(io::ErrorKind::Interrupted)
    );
    Ok(())
}

/// 非活动工作区通过 `LocalRegistry::scoped` 仍可正常访问自身文档库，而未限定句柄继续拦截跨区。
#[test]
fn scoped_registry_inspects_non_active_vault() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let db = LocalRegistry::at(temp.path().canonicalize()?.join("data"));
    let a = register(&db, &temp.path().join("区甲"))?;
    let VaultStatus::Proposed(plan_a) = db.inspect_vault(&a)? else {
        return Err(io::Error::other("区甲应当先预览"));
    };
    let _vault_a = db.enable_vault(plan_a)?;
    let b = register(&db, &temp.path().join("区乙"))?;
    assert_eq!(db.load()?.active, Some(b.key));
    assert!(db.inspect_vault(&a).is_err());
    assert!(matches!(
        db.scoped(a.clone()).inspect_vault(&a)?,
        VaultStatus::Ready(_)
    ));
    Ok(())
}

/// 保存文档设置必须同步更新已绑定 `vault.json` 的 layout 并即时生效（含隐藏、项目文档开关与 extra_dirs）。
#[test]
fn save_documents_settings_syncs_vault_binding_and_extra_dirs() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let db = LocalRegistry::at(base.join("data"));
    let entry = register(&db, &base.join("客户区"))?;
    let ws_root = entry.root.path.clone();
    fs::write(ws_root.join("README.md"), "# 根说明\n")?;
    let extra_dir = base.join("外部SQL脚本");
    fs::create_dir_all(&extra_dir)?;
    fs::write(extra_dir.join("01-check.sql"), "SELECT 1;\n")?;
    fs::write(extra_dir.join(".env"), "SECRET=skip\n")?;

    let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("应当先预览"));
    };
    let _vault = db.enable_vault(plan)?;

    let raw_settings = serde_json::json!({
        "schema_version": 1,
        "layout": {
            "show_project_docs": false,
            "hidden_dirs": ["知识/草稿"],
            "extra_dirs": [{
                "id": "ext_sql",
                "label": "外部SQL",
                "path": extra_dir,
                "writable": true,
                "visible": true,
                "extensions": ["sql"]
            }]
        }
    })
    .to_string();
    db.save_documents_settings_text(entry.key, &raw_settings)?;

    // 重新 inspect_vault 应拿到最新同步的 layout
    let VaultStatus::Ready(reloaded) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("应当已就绪"));
    };
    assert!(!reloaded.layout().show_project_docs);
    assert_eq!(reloaded.layout().hidden_dirs, vec!["知识/草稿"]);
    let shelf = reloaded.refresh(None, false)?;
    // show_project_docs=false 时不应出现 README.md
    assert!(
        !shelf
            .library
            .pages
            .values()
            .any(|p| p.path == Path::new("@project/README.md"))
    );
    // 外部 SQL 目录应被索引，且 `.env` 必须被过滤
    assert!(
        shelf
            .library
            .pages
            .values()
            .any(|p| p.path == Path::new("@extra/ext_sql/01-check.sql"))
    );
    assert!(
        !shelf
            .library
            .pages
            .values()
            .any(|p| p.path.to_string_lossy().contains(".env"))
    );
    Ok(())
}

#[test]
fn handoff_compacts_under_120_lines_and_overwrites() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let _page =
        create_document(&vault, &draft("R10", Kind::Requirement, "甲区")).map_err(failed)?;
    let many: Vec<String> = (1..=60).map(|i| format!("完成项 {i}")).collect();
    let digest = HandoffDigest {
        req_id: "R10".into(),
        updated_at: "2026-12-21 21:00:00 +0800".into(),
        goal: "验证滚动交接压缩上限".into(),
        completed: many.clone(),
        decisions: many.clone(),
        blockers_or_risks: many.clone(),
        next_actions: many.clone(),
        evidence_refs: many,
    };
    let path = vault.compact_requirement_handoff("R10", &digest)?;
    let first = fs::read_to_string(&path)?;
    assert!(first.lines().count() <= MAX_HANDOFF_LINES);
    assert!(first.contains("## 1. 目标"));
    assert!(first.contains("## 5. 下一步"));

    let digest2 = HandoffDigest {
        req_id: "R10".into(),
        updated_at: "2026-12-21 21:30:00 +0800".into(),
        goal: "第二次覆盖压缩".into(),
        completed: vec!["完成项 B".into()],
        decisions: vec![],
        blockers_or_risks: vec![],
        next_actions: vec!["收尾验证".into()],
        evidence_refs: vec![],
    };
    let path2 = vault.compact_requirement_handoff("R10", &digest2)?;
    assert_eq!(path, path2);
    let second = vault.read_requirement_handoff("R10")?.unwrap_or_default();
    assert!(second.contains("第二次覆盖压缩"));
    assert!(!second.contains("完成项 60"));
    assert!(second.lines().count() <= MAX_HANDOFF_LINES);
    let art = vault.inspect_requirement_artifacts("R10")?;
    assert!(art.has_handoff);
    assert!(art.handoff_lines <= MAX_HANDOFF_LINES);
    let shelf = vault.refresh(None, false)?;
    assert!(
        shelf.library.issues.is_empty(),
        "unexpected vault issues after handoff.md: {:?}",
        shelf.library.issues
    );
    assert!(
        shelf.library.requirement_docs("R10").iter().any(|p| p
            .path
            .file_name()
            .and_then(|s| s.to_str())
            == Some("handoff.md"))
    );
    Ok(())
}

#[test]
fn append_original_requirement_copies_images_and_rejects_bad_inputs() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let _page =
        create_document(&vault, &draft("R11", Kind::Requirement, "甲区")).map_err(failed)?;
    let img_src = temp.path().join("screen shot.png");
    fs::write(&img_src, b"\x89PNG\r\n\x1a\nfake")?;
    let bad_ext = temp.path().join("payload.sh");
    fs::write(&bad_ext, b"echo no")?;
    let fake_png = temp.path().join("forged.png");
    fs::write(&fake_png, b"not-a-real-png-header")?;

    assert!(
        vault
            .append_original_requirement("R11", Some("bad"), &[bad_ext])
            .is_err()
    );
    assert!(
        vault
            .append_original_requirement("R11", Some("fake"), &[fake_png])
            .is_err()
    );
    #[cfg(unix)]
    {
        let sym = temp.path().join("link.png");
        std::os::unix::fs::symlink(&img_src, &sym)?;
        assert!(
            vault
                .append_original_requirement("R11", Some("sym"), &[sym])
                .is_err()
        );
    }

    let (orig_path, saved) =
        vault.append_original_requirement("R11", Some("原始用户需求正文"), &[img_src])?;
    assert_eq!(saved.len(), 1);
    let text = fs::read_to_string(&orig_path)?;
    assert!(text.contains("首版正文快照") && text.contains("甲区"));
    assert!(text.contains("原始用户需求正文"));
    assert!(text.contains(&format!("assets/{}", saved[0])));
    let art = vault.inspect_requirement_artifacts("R11")?;
    assert!(art.has_original);
    assert_eq!(art.assets.len(), 1);
    let shelf = vault.refresh(None, false)?;
    let original = shelf
        .library
        .requirement_docs("R11")
        .into_iter()
        .find(|p| p.path.ends_with("原始需求.md"))
        .ok_or_else(|| io::Error::other("missing archive"))?;
    assert!(original.document.write_policy.is_readonly());
    assert!(
        gitspace_application::documents::save_raw(&vault, original.clone(), "# 覆盖".to_owned())
            .is_err()
    );
    assert_eq!(fs::read_to_string(&orig_path)?, text);
    assert!(
        shelf.library.issues.is_empty(),
        "unexpected vault issues after 原始需求.md: {:?}",
        shelf.library.issues
    );
    assert!(
        shelf.library.requirement_docs("R11").iter().any(|p| p
            .path
            .file_name()
            .and_then(|s| s.to_str())
            == Some("原始需求.md"))
    );
    Ok(())
}

#[test]
fn promote_requirement_knowledge_creates_linked_doc() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let _page =
        create_document(&vault, &draft("R12", Kind::Requirement, "甲区")).map_err(failed)?;
    let path = vault.promote_requirement_knowledge(
        "R12",
        "Handoff 规范",
        "交接规范",
        "统一使用五段覆盖式摘要避免文档膨胀。",
    )?;
    assert!(path.is_file());
    let raw = fs::read_to_string(&path)?;
    assert!(raw.contains("[[R12]]"));
    assert!(raw.contains("统一使用五段覆盖式摘要"));
    let shelf = vault.refresh(None, false)?;
    assert!(
        shelf
            .library
            .pages
            .values()
            .any(|p| p.document.kind == Kind::Knowledge && p.document.title == "Handoff 规范")
    );
    Ok(())
}

/// SQLite v2 索引：BM25 多字段权重排序、标题段落级切片检索、1–2 字短词元数据优先及 `IndexStats`。
#[test]
fn sqlite_v2_bm25_section_search_and_index_stats() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let mut d_title = draft(
        "K-TITLE",
        Kind::Knowledge,
        "普通说明文字。\n\n## 背景\n\n日常记录。\n",
    );
    d_title.title = "索引优化方案".into();
    d_title.body = "# 索引优化方案\n\n普通说明文字。\n\n## 背景\n\n日常记录。\n".into();
    create_document(&vault, &d_title).map_err(failed)?;

    let mut d_body = draft(
        "K-BODY",
        Kind::Knowledge,
        "这里只提一次。\n\n## 深度章节\n\n包含索引优化详细基准数据与查询延迟。\n",
    );
    d_body.title = "综合笔记".into();
    d_body.body =
        "# 综合笔记\n\n这里只提一次。\n\n## 深度章节\n\n包含索引优化详细基准数据与查询延迟。\n"
            .into();
    create_document(&vault, &d_body).map_err(failed)?;

    let shelf = vault.refresh(None, false)?;
    assert!(shelf.warning.is_none(), "{:?}", shelf.warning);
    let stats = vault.index_stats();
    assert!(stats.exists);
    assert_eq!(stats.schema_version, 4);
    assert_eq!(stats.doc_count, 2);

    // 标题命中必须排在仅正文命中之前（BM25 权重 10.0 > 1.0）。
    let (hits, fallback) = vault.search_ranked(
        &shelf,
        &gitspace_application::documents::SearchQuery {
            text: "索引优化".into(),
            limit: 10,
            ..Default::default()
        },
    )?;
    assert!(!fallback);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].doc_id, "K-TITLE");

    // section_mode 精准命中二级章节与行号。
    let (sec_hits, fallback) = vault.search_ranked(
        &shelf,
        &gitspace_application::documents::SearchQuery {
            text: "基准数据".into(),
            section_mode: true,
            limit: 10,
            ..Default::default()
        },
    )?;
    assert!(!fallback);
    assert_eq!(sec_hits.len(), 1);
    assert_eq!(sec_hits[0].doc_id, "K-BODY");
    assert!(sec_hits[0].heading_path.contains("深度章节"));
    assert!(sec_hits[0].line >= 5);

    // 1–2 字短词：标题命中排在前面。
    let (short_hits, fallback) = vault.search_ranked(
        &shelf,
        &gitspace_application::documents::SearchQuery {
            text: "综合".into(),
            limit: 10,
            ..Default::default()
        },
    )?;
    assert!(!fallback);
    assert_eq!(short_hits[0].doc_id, "K-BODY");
    Ok(())
}

/// 孤立软链安全跳过并记入 `skipped_symlinks`，不阻断其余健康文档加载与索引。
#[cfg(unix)]
#[test]
fn stray_symlink_is_skipped_without_freezing_vault() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let good =
        create_document(&vault, &draft("GOOD", Kind::Knowledge, "健康内容")).map_err(failed)?;
    let external = temp.path().join("outside.md");
    fs::write(&external, "# 外部文件\n")?;
    std::os::unix::fs::symlink(&external, vault.root().join("知识/stray_link.md"))?;
    let shelf = vault.refresh(None, false)?;
    assert!(shelf.library.pages.contains_key(&good.document.key.id));
    assert!(
        shelf
            .skipped_symlinks
            .iter()
            .any(|p| p == Path::new("知识/stray_link.md"))
    );
    assert!(shelf.warning.is_none(), "{:?}", shelf.warning);
    Ok(())
}

/// 决策 3A：粘贴图片按归属落盘至 `assets/` 并拦截伪造魔数与 `..` 越界路径解析。
#[test]
fn pasted_image_saves_into_assets_and_blocks_traversal() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let know =
        create_document(&vault, &draft("IMGK", Kind::Knowledge, "图片测试")).map_err(failed)?;
    let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    let (abs, rel) = vault.save_pasted_image(&know.path, "demo.png", png)?;
    assert!(abs.is_file());
    assert!(rel.starts_with("assets/"));
    assert_eq!(vault.resolve_local_image(&know.path, &rel), Some(abs));
    assert!(
        vault
            .resolve_local_image(&know.path, "../secret.png")
            .is_none()
    );
    assert!(
        vault
            .resolve_local_image(&know.path, "assets/no.exe")
            .is_none()
    );
    // 伪造 PNG 扩展名的非图片字节必须拒绝。
    assert!(
        vault
            .save_pasted_image(&know.path, "fake.png", b"not-an-image")
            .is_err()
    );
    // 纯中文图片名必须保留 `.png` 扩展名并可解析回显。
    let (zh_abs, zh_rel) = vault.save_pasted_image(&know.path, "截图.png", png)?;
    assert!(zh_abs.extension().is_some_and(|e| e == "png"), "{zh_abs:?}");
    assert!(zh_rel.ends_with(".png"), "{zh_rel}");
    assert_eq!(vault.resolve_local_image(&know.path, &zh_rel), Some(zh_abs));

    // 需求子目录文档贴图落盘需求根 `assets/` 并返回 `../assets/...`，且 `resolve_local_image` 正常解析。
    let req = create_document(
        &vault,
        &draft("REQ-20261222-901", Kind::Requirement, "需求"),
    )
    .map_err(failed)?;
    let req_dir = req
        .path
        .parent()
        .ok_or_else(|| io::Error::other("no dir"))?;
    let sub = gitspace_application::documents::create_file_document(
        &vault,
        req_dir.join("notes/01-调研.md"),
        "# 调研\n".into(),
    )
    .map_err(failed)?;
    let (sub_abs, sub_rel) = vault.save_pasted_image(&sub.path, "架构图.png", png)?;
    assert!(
        sub_rel.starts_with("../assets/") && sub_rel.ends_with(".png"),
        "{sub_rel}"
    );
    assert_eq!(
        vault.resolve_local_image(&sub.path, &sub_rel),
        Some(sub_abs)
    );

    // 损坏 SQLite 派生缓存后，普通 `refresh(None, false)` 必须自动重建自愈。
    let _ = vault.refresh(None, false)?;
    fs::write(vault.cache_path(), b"not-a-valid-sqlite-database")?;
    let healed = vault.refresh(None, false)?;
    assert!(healed.warning.is_none(), "{:?}", healed.warning);
    assert_eq!(vault.index_stats().schema_version, 4);

    // 1–2 字中文 `section_mode` 正常返回匹配章节与行号。
    let (short_hits, fb) = vault.search_ranked(
        &healed,
        &gitspace_application::documents::SearchQuery {
            text: "调研".into(),
            section_mode: true,
            limit: 10,
            ..Default::default()
        },
    )?;
    assert!(!fb);
    assert!(short_hits.iter().any(|h| h.doc_id == sub.document.key.id));
    Ok(())
}

/// 回归测试：兼容主文档（`00-需求总览.md`）标记 `state: done` 且含受管 `project` 字段时，
/// `save_pasted_image` 必须拒写子文档附件。
#[test]
fn save_pasted_image_blocks_frozen_compat_primary_requirement() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let vault = setup(&root)?;
    let req_dir = PathBuf::from("需求/2026/REQ-20261222-902__兼容冻结测试");
    let op_id = uuid::Uuid::new_v4();
    let primary_raw = format!(
        "---\nschema_version: 1\nid: REQ-20261222-902\nworkspace: \"{}\"\ntitle: 兼容冻结测试\nslug: 兼容冻结测试\nstate: done\nround: 1\nacceptance: approved\nopened_by: \"{op_id}\"\nworkflow: investigation\nrepositories: []\nclosure:\n  operation: \"{op_id}\"\n  conclusion: 完成\n  evidence: 单测\n  remaining: 无\n---\n# 兼容冻结测试\n",
        vault.workspace().0
    );
    let req_dir_abs = vault.root().join(&req_dir);
    fs::create_dir_all(&req_dir_abs)?;
    fs::write(req_dir_abs.join("00-需求总览.md"), primary_raw)?;
    let sub = gitspace_application::documents::create_file_document(
        &vault,
        req_dir.join("notes/01-子文档.md"),
        "# 子文档\n".into(),
    )
    .map_err(failed)?;
    let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde";
    let Err(err) = vault.save_pasted_image(&sub.path, "截图.png", png) else {
        return Err(io::Error::other("冻结兼容主文档需求目录必须拒绝写入图片"));
    };
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    Ok(())
}

/// 回归：默认排除目录开关、硬链接/非 UTF-8 跳过但不阻断 FTS5 索引（`read_original` 仍拒硬链接）。
#[test]
fn default_excludes_and_skipped_unreadable_files_do_not_block_fts_index() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = LocalRegistry::at(root.join("data"));
    let entry = register(&db, &root.join("ws"))?;
    let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("应当先预览"));
    };
    let vault = db.enable_vault(plan)?;
    create_document(&vault, &draft("REQ-1", Kind::Requirement, "正常索引正文")).map_err(failed)?;
    fs::create_dir_all(vault.root().join("node_modules/pkg"))?;
    fs::write(
        vault.root().join("node_modules/pkg/note.md"),
        "# 依赖说明\n",
    )?;
    fs::create_dir_all(vault.root().join("dist"))?;
    fs::write(vault.root().join("dist/out.md"), "# 构建产物\n")?;
    fs::create_dir_all(vault.root().join("知识"))?;
    fs::write(
        vault.root().join("知识/bad_utf8.md"),
        [0xff, 0xfe, 0x80, 0x81],
    )?;
    let orig = vault.root().join("知识/orig.md");
    fs::write(&orig, "# 原件\n")?;
    let hard = vault.root().join("知识/hardlink.md");
    #[cfg(unix)]
    let has_hardlink = fs::hard_link(&orig, &hard).is_ok();
    #[cfg(not(unix))]
    let has_hardlink = false;

    let shelf = vault.refresh(None, true)?;
    assert!(
        shelf.library.issues.is_empty(),
        "unexpected issues: {:?}",
        shelf.library.issues
    );
    assert!(
        shelf
            .library
            .pages
            .values()
            .all(|p| !p.path.starts_with("node_modules") && !p.path.starts_with("dist"))
    );
    let min_skipped = if has_hardlink { 2 } else { 1 };
    assert!(
        shelf.skipped_count >= min_skipped,
        "skipped_count={} expected>={min_skipped}",
        shelf.skipped_count
    );
    let stats = vault.index_stats();
    assert!(stats.exists);
    assert!(stats.doc_count >= 1);
    if has_hardlink {
        assert!(vault.read_original(Path::new("知识/hardlink.md")).is_err());
    }

    // 关闭 use_default_excludes 后，node_modules/dist 中的文档应重新被扫描纳入。
    let raw_cfg = db.read_documents_settings_text(entry.key)?;
    let mut cfg = LocalRegistry::parse_documents_settings(&raw_cfg)?;
    cfg.layout.use_default_excludes = false;
    let raw = LocalRegistry::format_documents_settings(&cfg);
    db.save_documents_settings_text(entry.key, &raw)?;
    let VaultStatus::Ready(vault2) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("vault2 应当为 Ready"));
    };
    let shelf2 = vault2.refresh(None, true)?;
    assert!(
        shelf2
            .library
            .pages
            .values()
            .any(|p| p.path.starts_with("node_modules"))
    );
    assert!(
        shelf2
            .library
            .pages
            .values()
            .any(|p| p.path.starts_with("dist"))
    );
    Ok(())
}

/// 回归：`batch_set_requirement_state` 批量更新轻量需求、跳过受管需求并统计未变更项。
#[test]
fn batch_set_requirement_state_updates_lightweight_and_skips_managed() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let vault = setup(&root)?;
    let r1 = create_document(&vault, &draft("REQ-B1", Kind::Requirement, "一")).map_err(failed)?;
    let r2 = create_document(&vault, &draft("REQ-B2", Kind::Requirement, "二")).map_err(failed)?;
    let already_done_raw =
        Document::upsert_state(&r2.raw, vault.layout(), "done").map_err(io::Error::other)?;
    fs::write(vault.root().join(&r2.path), already_done_raw)?;
    let managed_id = "REQ-B3";
    let managed_dir = vault.root().join(format!("需求/2026/{managed_id}__受管"));
    fs::create_dir_all(&managed_dir)?;
    let op_id = uuid::Uuid::new_v4();
    fs::write(
        managed_dir.join("需求.md"),
        format!(
            "---\nschema_version: 1\nid: {managed_id}\nworkspace: \"{}\"\ntitle: 受管需求\nslug: 受管\nstate: active\nround: 1\nacceptance: pending\nopened_by: \"{op_id}\"\nworkflow: investigation\nrepositories: []\n---\n# 受管需求\n",
            vault.workspace().0
        ),
    )?;
    let (shelf, summary) = vault.batch_set_requirement_state(
        &[
            r1.document.key.id.clone(),
            r2.document.key.id.clone(),
            managed_id.to_owned(),
        ],
        "done",
    )?;
    assert_eq!(summary.updated, vec![r1.document.key.id.clone()]);
    assert_eq!(summary.unchanged, vec![r2.document.key.id.clone()]);
    assert_eq!(summary.skipped_managed, vec![managed_id.to_owned()]);
    assert!(summary.failed.is_empty());
    assert_eq!(
        shelf
            .library
            .pages
            .get(&r1.document.key.id)
            .and_then(|p| p.document.state.as_deref()),
        Some("done")
    );
    assert_eq!(
        shelf
            .library
            .pages
            .get(managed_id)
            .and_then(|p| p.document.state.as_deref()),
        Some("active")
    );
    Ok(())
}

/// 回归：工作区含 `@project/README.md` 时，`publish_locked` 的 `FileStamp` 快路径仍可保存并拦截重复 ID。
#[test]
fn publish_locked_fast_path_works_with_project_docs() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let ws_root = vault.workspace_root().to_path_buf();
    fs::write(ws_root.join("README.md"), "# 项目说明\n")?;
    let p1 = create_document(&vault, &draft("FP1", Kind::Knowledge, "初稿")).map_err(failed)?;
    let _shelf = vault.refresh(None, false)?;
    // 修改 p1 正文（触发 publish_locked 快路径校验，含 @project/README.md）。
    let p1_updated = save_document(
        &vault,
        p1,
        &Changes {
            body: Some("# 示例FP1\n\n更新正文\n".into()),
            title: None,
        },
    )
    .map_err(failed)?;
    assert!(p1_updated.body().contains("更新正文"));
    // 尝试创建重复 ID 仍必须被拒绝。
    let mut dup = draft("FP1", Kind::Knowledge, "重复");
    dup.title = "冲突文档".into();
    assert!(create_document(&vault, &dup).is_err());
    Ok(())
}
