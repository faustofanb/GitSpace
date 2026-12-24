//! 首页命令使用真实本机文件适配器与合成的只读登记证据，不创建 Git 仓。

use super::*;
use crate::registry::tests::EvidenceReader;
use gitspace_application::work::{
    Focus, Proposal, TaskInput, WorkStore, confirm_work, prepare_work,
};
use gitspace_domain::documents::Workflow;

/// 带有单个登记仓的可编辑草稿。
fn proposal(vault: &LocalVault) -> io::Result<(EvidenceReader, Proposal)> {
    let profile = vault.registry.read(&vault.entry)?;
    let mut draft = Proposal::new(vault.workspace());
    draft.id = "D-01".into();
    draft.title = "中文原始诉求".into();
    draft.body = "请核对原文\n仓外 Excel 仅作说明".into();
    let mut input = TaskInput::for_checkout(&profile.repositories[0])?;
    input.item = "核对数据来源".into();
    input.overrides = r#"{"sync.when":{"set":["notify_only"]}}"#.into();
    draft.tasks.insert("backend".into(), input);
    Ok((EvidenceReader(profile), draft))
}

/// 重启恢复时不因同名仓或同名需求复用草稿，旧版本不能覆盖新版本。
#[test]
fn draft_and_selection_are_versioned_and_scoped() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let (_, mut draft) = proposal(&vault)?;
    draft
        .tasks
        .get_mut("backend")
        .ok_or_else(|| io::Error::other("缺少分工"))?
        .overrides = "{".into();
    let mut book = vault.notebook()?;
    let stale = book.clone();
    book.keep(draft.clone());
    let saved = vault.save_notebook(book)?;
    assert_eq!(saved.selected, Some(Focus::Draft(draft.token)));
    assert!(vault.save_notebook(stale).is_err());
    let VaultStatus::Ready(reopened) = vault.registry.inspect_vault(&vault.entry)? else {
        return Err(io::Error::other("未恢复文档根"));
    };
    assert_eq!(reopened.notebook()?, saved);
    assert!(reopened.refresh(None, false)?.library.pages.is_empty());
    let other = register(&vault.registry, &temp.path().join("乙"))?;
    let VaultStatus::Proposed(plan) = vault.registry.inspect_vault(&other)? else {
        return Err(io::Error::other("缺少乙区"));
    };
    let second = vault.registry.enable_vault(plan)?;
    assert!(second.notebook()?.drafts.is_empty());
    assert!(second.save_notebook(saved).is_err());
    assert!(vault.notebook().is_err());
    Ok(())
}

/// 立项前不写主记录，第四层改变预览，仓身份、权限及研发结案都有独立门禁。
#[test]
fn development_requires_checked_scope_and_cannot_conclude_by_absence() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let (reader, draft) = proposal(&vault)?;
    let db = &vault.registry;
    let catalog = db.load()?;
    let shelf = vault.refresh(None, false)?;
    let prepare = |d| prepare_work(db, &reader, &vault, &catalog, &shelf.library, d);
    let mut missing = draft.clone();
    missing.tasks.clear();
    assert!(prepare(missing).is_err());
    let mut replaced = draft.clone();
    for task in replaced.tasks.values_mut() {
        task.checkout.0 = "1".repeat(64)
    }
    assert!(prepare(replaced).is_err());
    let mut forbidden = draft.clone();
    for task in forbidden.tasks.values_mut() {
        task.overrides = r#"{"permissions":{"set":["rebase"]}}"#.into()
    }
    let blocked = prepare(forbidden)?;
    assert!(!blocked.allowed());
    assert!(confirm_work(db, &reader, &vault, &catalog, &shelf.library, blocked).is_err());
    let plan = prepare(draft)?;
    assert!(plan.allowed());
    let row = &plan.policy().repositories()[0];
    assert!(row.changed());
    assert_eq!(row.proposed.fields["sync.when"].values, ["notify_only"]);
    assert!(
        row.proposed.fields["sync.when"]
            .trace
            .iter()
            .any(|s| s.contains("需求"))
    );
    assert!(!vault.root().join(&plan.result().path).exists());
    let page = confirm_work(db, &reader, &vault, &catalog, &shelf.library, plan).map_err(failed)?;
    assert!(vault.approved(&page)?);
    assert_eq!(page.document.state.as_deref(), Some("new"));
    assert!(Proposal::from_page(&page).is_err());
    assert!(page.body().contains("仓外 Excel"));
    let changed = page
        .raw
        .replace("workflow: \"development\"", "workflow: \"investigation\"");
    let forged = Page::parse(
        vault.workspace(),
        vault.layout(),
        page.path.clone(),
        changed.into(),
    )
    .map_err(io::Error::other)?;
    assert!(!vault.approved(&forged)?);
    Ok(())
}

/// 原文以条件写入采用。调查结案要有结论、证据和未验项，外部编辑使预览失效。
#[test]
fn investigation_preserves_original_and_requires_fresh_confirmation() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let (reader, _) = proposal(&vault)?;
    let db = &vault.registry;
    let catalog = db.load()?;
    let initial =
        create_document(&vault, &draft("A", Kind::Requirement, "诉求")).map_err(failed)?;
    let path = vault.root().join(&initial.path);
    let raw = initial
        .raw
        .replace("state: new", "state: 'new'  # 手工备注\n扩展: '保留'")
        .replace('\n', "\r\n");
    fs::write(&path, &raw)?;
    let shelf = vault.refresh(None, false)?;
    let mut adopt = Proposal::from_page(&shelf.library.pages["A"])?;
    adopt.workflow = Workflow::Investigation;
    let plan = prepare_work(db, &reader, &vault, &catalog, &shelf.library, adopt)?;
    let page = confirm_work(db, &reader, &vault, &catalog, &shelf.library, plan).map_err(failed)?;
    assert!(vault.approved(&page)?);
    assert_eq!(page.path, initial.path);
    let shelf = vault.refresh(None, false)?;
    let mut close = Proposal::from_page(&page)?;
    close.conclusion = "已定位".into();
    close.evidence = "记录第一段".into();
    assert!(prepare_work(db, &reader, &vault, &catalog, &shelf.library, close.clone()).is_err());
    close.remaining = "未现场复现".into();
    let plan = prepare_work(db, &reader, &vault, &catalog, &shelf.library, close)?;
    let disk = format!("{}外部修改\r\n", page.raw);
    fs::write(&path, &disk)?;
    assert!(confirm_work(db, &reader, &vault, &catalog, &shelf.library, plan).is_err());
    assert_eq!(fs::read_to_string(&path)?, disk);
    let shelf = vault.refresh(None, false)?;
    let mut close = Proposal::from_page(&shelf.library.pages["A"])?;
    close.conclusion = "已定位".into();
    close.evidence = "记录第一段".into();
    close.remaining = "未现场复现".into();
    let plan = prepare_work(db, &reader, &vault, &catalog, &shelf.library, close)?;
    let closed =
        confirm_work(db, &reader, &vault, &catalog, &shelf.library, plan).map_err(failed)?;
    assert!(vault.approved(&closed)?);
    assert!(
        closed
            .raw
            .contains("state: 'done'  # 手工备注\r\n扩展: '保留'")
    );
    assert!(closed.raw.ends_with("外部修改\r\n"));
    assert!(Proposal::from_page(&closed).is_err());
    let altered = Page::parse(
        vault.workspace(),
        vault.layout(),
        closed.path.clone(),
        closed.raw.replace("已定位", "其他结论").into(),
    )
    .map_err(io::Error::other)?;
    assert!(!vault.approved(&altered)?);
    Ok(())
}

/// 确认前 Git 当前分支被其他进程改变时，原计划不能发布或留下成功凭据。
#[test]
fn branch_drift_invalidates_work_plan_before_publication() -> io::Result<()> {
    use gitspace_application::WorkspaceReader;
    use gitspace_domain::{Head, Preview, RepositoryState};
    /// 仅在返回值上改变分支，不触碰任何仓库。
    struct Changed(EvidenceReader);
    impl WorkspaceReader for Changed {
        /// 提供另一份时间点的合成证据。
        fn inspect(&self, path: &Path) -> io::Result<Preview> {
            let mut preview = self.0.inspect(path)?;
            if let RepositoryState::Independent(repo) = &mut preview.entries[0].state {
                repo.head = Head::Branch("changed".into());
            }
            Ok(preview)
        }
    }
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let (reader, draft) = proposal(&vault)?;
    let db = &vault.registry;
    let catalog = db.load()?;
    let shelf = vault.refresh(None, false)?;
    let plan = prepare_work(db, &reader, &vault, &catalog, &shelf.library, draft)?;
    let path = vault.root().join(&plan.result().path);
    assert!(confirm_work(db, &Changed(reader), &vault, &catalog, &shelf.library, plan).is_err());
    assert!(!path.exists());
    assert!(!vault.data().join("decisions").exists());
    Ok(())
}

/// 原文和草稿同区同 ID 时只按对象类型与轮次恢复，重建索引不得清除草稿。
#[test]
fn selected_round_and_multiple_drafts_survive_cache_loss() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let vault = setup(temp.path())?;
    let (_, first) = proposal(&vault)?;
    let original =
        create_document(&vault, &draft(&first.id, Kind::Requirement, "事项")).map_err(failed)?;
    let second = Proposal::from_page(&original)?;
    let mut book = vault.notebook()?;
    book.keep(first.clone());
    book.keep(second.clone());
    book.selected = Some(Focus::Page(first.id.clone(), 1));
    let book = vault.save_notebook(book)?;
    let _ = vault.refresh(None, false)?;
    fs::remove_file(vault.cache_path())?;
    let VaultStatus::Ready(again) = vault.registry.inspect_vault(&vault.entry)? else {
        return Err(io::Error::other("文档根未恢复"));
    };
    let library = again.refresh(None, true)?.library;
    assert_eq!(library.pages.len(), 2);
    assert!(library.pages.contains_key(&first.id));
    assert!(
        library
            .requirement_docs(&first.id)
            .iter()
            .any(|page| page.path.ends_with("原始需求.md"))
    );
    let recovered = again.notebook()?;
    assert_eq!(book, recovered);
    assert_eq!(recovered.drafts[&first.token], first);
    assert_eq!(recovered.drafts[&second.token], second);
    Ok(())
}
