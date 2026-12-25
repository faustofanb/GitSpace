//! A01 / A02 / A04 / A05 / A08 / A09 / A22 隔离集成。仅在单独获准后执行，test-core 不包含此目标。

#[path = "registration/replay.rs"]
mod replay;

use gitspace_application::{
    Registry, confirm_registration,
    documents::{SaveError, create_document, save_document},
    policy::{PolicyStore, Source, confirm_policy, preview_policy},
    prepare_registration, preview_workspace, reconcile_candidates, restore, switch_workspace,
};
use gitspace_domain::{
    Head, Observation,
    documents::{Changes, Draft, Kind},
    policy::{Pack, Timing},
};
use gitspace_workspace::{LocalRegistry, LocalWorkspace, VaultStatus};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

/// 测试只允许在自己创建的临时目录内准备仓、合成提交和孤立挂载。
fn setup(temp: &Path, dir: &Path, args: &[&str]) -> io::Result<()> {
    if !dir.canonicalize()?.starts_with(temp) {
        return Err(io::Error::other("目录超出隔离区域"));
    }
    let mut git = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            git.env_remove(key);
        }
    }
    let result = git
        .current_dir(dir)
        .env("HOME", temp)
        .env("XDG_CONFIG_HOME", temp)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .output()?;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "临时仓准备失败 · {args:?} · {}",
            result.status
        )));
    }
    Ok(())
}

/// 所有集成夹具均限定在当前源码工作树内。
fn isolated_directory() -> io::Result<tempfile::TempDir> {
    // 临时 Git 仓和测试挂载必须留在源码工作树内，不得回退到系统临时目录。
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let target = workspace.join("target");
    if target.canonicalize()? != target {
        return Err(io::Error::other(
            "本工程 target 指向其他位置，已停止准备测试仓",
        ));
    }
    tempfile::tempdir_in(target)
}

/// 合成两客户，使用不同分支、同名后端、旧资料哨兵和真实外部挂载。无真实远端或客户路径。
#[test]
fn two_customers_three_repositories_and_restart() -> io::Result<()> {
    let temp = isolated_directory()?;
    let base = temp.path().canonicalize()?;
    let data = base.join("user-data");
    let registry = LocalRegistry::at(data.clone());
    let mut ids = Vec::new();
    for (i, name) in ["甲", "乙"].into_iter().enumerate() {
        let root = base.join(name);
        fs::create_dir(&root)?;
        if i == 0 {
            setup(&base, &root, &["init", "--template=", "-b", "aggregate"])?;
        }
        let branch = format!("开发/{name}");
        for repo in ["backend", "web", "设备", "不选"] {
            let dir = root.join(repo);
            fs::create_dir(&dir)?;
            setup(&base, &dir, &["init", "--template=", "-b", &branch])?;
        }
        let backend = root.join("backend");
        let linked = base.join(format!("外部 {name}"));
        setup(
            &base,
            &backend,
            &[
                "worktree",
                "add",
                "--orphan",
                "-b",
                "occupied",
                linked
                    .to_str()
                    .ok_or_else(|| io::Error::other("临时路径编码"))?,
            ],
        )?;
        fs::write(root.join("AGENTS.md"), "web 暂停使用，请核实")?;
        fs::write(
            root.join("web/package.json"),
            r#"{"packageManager":"npm@10","scripts":{"postinstall":"touch script-ran"}}"#,
        )?;
        fs::write(root.join("web/pnpm-lock.yaml"), "")?;
        fs::create_dir(root.join("knowledge"))?;
        let sentinels = ["praxis.toml", "legacy.db", "knowledge/历史.md"];
        for path in sentinels {
            fs::write(root.join(path), "原样保留")?;
        }
        let head = fs::read(backend.join(".git/HEAD"))?;
        let pointer = fs::read(linked.join(".git"))?;
        let catalog = registry.load()?;
        let reader = LocalWorkspace::new(registry.clone(), catalog.clone());
        let mut snapshot = preview_workspace(&reader, &root)?;
        assert!(reconcile_candidates(&registry, &catalog, &mut snapshot)?.is_empty());
        assert_eq!(snapshot.independent_count(), if i == 0 { 5 } else { 4 });
        let repo = |name: &str| {
            snapshot
                .entries
                .iter()
                .find(|r| r.relative_path == Path::new(name))
                .and_then(Observation::repository)
                .ok_or_else(|| io::Error::other("应为独立仓"))
        };
        assert_eq!(repo("backend")?.head, Head::Branch(branch));
        assert!(
            repo("backend")?
                .occupied
                .iter()
                .any(|tree| tree.path == linked)
        );
        assert!(repo("web")?.evidence.fields["tool.node"].conflict.is_some());
        let choice = BTreeSet::from(["backend", "web", "设备"].map(PathBuf::from));
        let plan = prepare_registration(&registry, &catalog, &snapshot, &choice)?;
        assert_eq!(registry.load()?, catalog);
        if i == 0 {
            assert!(!data.exists());
        }
        let session = confirm_registration(&registry, &reader, plan)?;
        ids.push(
            session
                .catalog
                .active
                .ok_or_else(|| io::Error::other("未激活工作区"))?,
        );
        assert_eq!(session.profile.map(|p| p.paths()), Some(choice));
        if i == 0 {
            verify_policy(&registry, &session.catalog, &root)?;
        }
        assert_eq!(fs::read(backend.join(".git/HEAD"))?, head);
        assert_eq!(fs::read(linked.join(".git"))?, pointer);
        assert!(!root.join("web/script-ran").exists());
        for path in sentinels {
            assert_eq!(fs::read_to_string(root.join(path))?, "原样保留");
        }
    }
    assert_ne!(ids[0], ids[1]);
    for index in [0, 1, 0] {
        switch_workspace(&registry, &registry.load()?, ids[index])?;
        let session = restore(&LocalRegistry::at(data.clone()))?;
        let profile = session
            .profile
            .ok_or_else(|| io::Error::other("恢复失败"))?;
        assert_eq!(profile.workspace.root.path, base.join(["甲", "乙"][index]));
        assert_eq!(
            registry.inputs(ids[index], Source::Active)?.active.pack,
            if index == 0 {
                Pack::Fixed
            } else {
                Pack::General
            }
        );
        assert!(
            profile
                .repositories
                .iter()
                .all(|item| item.repo.workspace == ids[index])
        );
    }
    Ok(())
}

/// 复用真实仓扫描，主动消除锁冲突后只给 Web 改时机，确认前后均不得执行脚本或创建模板。
fn verify_policy(
    registry: &LocalRegistry,
    catalog: &gitspace_application::Catalog,
    root: &Path,
) -> io::Result<()> {
    let key = catalog.active.ok_or_else(|| io::Error::other("无活动区"))?;
    let reader = LocalWorkspace::new(registry.clone(), catalog.clone());
    let package = root.join("web/package.json");
    let manifest = fs::read_to_string(&package)?.replace("npm@10", "pnpm@10");
    fs::write(&package, &manifest)?;
    fs::write(
        registry.policy_path(key),
        r#"{
        "schema_version":1,"pack":"fixed",
        "providers":[{"id":"local","field":"installer","values":["custom","install"],"requires":["package.json","pnpm-lock.yaml"]}],
        "repositories":{"web":{"sync.when":{"set":["notify_only"]}}}
    }"#,
    )?;
    let plan = preview_policy(registry, &reader, catalog, Source::Draft)?;
    assert!(registry.inputs(key, Source::Active)?.version.is_none());
    for row in plan.repositories() {
        let web = row.checkout.relative_path == Path::new("web");
        assert_eq!(
            row.proposed.sync.as_ref().map(|s| s.when),
            Some(if web {
                Timing::NotifyOnly
            } else {
                Timing::BeforeCreate
            })
        );
        assert_eq!(
            row.proposed.fields["installer"].provider.as_deref(),
            web.then_some("local")
        );
    }
    confirm_policy(registry, &reader, plan)?;
    assert_eq!(fs::read_to_string(package)?, manifest);
    assert!(!root.join(".worktrees").exists());
    Ok(())
}

/// A04、A05 独立入口。用操作系统的真实监听捕获外部编辑，再确认重启后单区投影可重建。
#[test]
fn documents_watch_conflict_and_rebuild() -> io::Result<()> {
    let temp = isolated_directory()?;
    let base = temp.path().canonicalize()?;
    let root = base.join("客户");
    let repo = root.join("service");
    fs::create_dir_all(&repo)?;
    setup(&base, &repo, &["init", "--template=", "-b", "develop"])?;
    let db = LocalRegistry::at(base.join("data"));
    let catalog = db.load()?;
    let reader = LocalWorkspace::new(db.clone(), catalog.clone());
    let mut preview = preview_workspace(&reader, &root)?;
    reconcile_candidates(&db, &catalog, &mut preview)?;
    let selected = BTreeSet::from([PathBuf::from("service")]);
    let plan = prepare_registration(&db, &catalog, &preview, &selected)?;
    let session = confirm_registration(&db, &reader, plan)?;
    let entry = session
        .profile
        .ok_or_else(|| io::Error::other("未登记"))?
        .workspace;
    let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("未请求首次确认"));
    };
    let vault = db.enable_vault(plan)?;
    let draft = Draft {
        id: "A".into(),
        kind: Kind::Requirement,
        title: "中文需求".into(),
        slug: None,
        tags: Vec::new(),
        body: "# 中文需求\n\n仓外 Excel 仅作说明\n".into(),
    };
    let page = create_document(&vault, &draft).map_err(|e| io::Error::other(format!("{e:?}")))?;
    let note = Draft {
        id: "B".into(),
        kind: Kind::Knowledge,
        title: "本区知识".into(),
        slug: None,
        tags: Vec::new(),
        body: format!("# 本区知识\n\n{}\n", page.wiki()),
    };
    create_document(&vault, &note).map_err(|e| io::Error::other(format!("{e:?}")))?;
    let first = vault.refresh(None, false)?;
    let watch = vault.watch()?;
    let external = page
        .raw
        .replace("state: new", "state: new  # 保留\n扩展: '中文属性'")
        .replace("仅作说明", "外部变动")
        .replace('\n', "\r\n");
    let path = vault.root().join(&page.path);
    fs::write(&path, &external)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while !watch.pending() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(80));
    }
    assert!(watch.pending(), "未接收到外部编辑通知");
    let updated = watch.refresh(&first, false)?;
    let changes = Changes {
        title: Some("修改标题".into()),
        body: None,
    };
    assert!(matches!(
        save_document(&vault, page.clone(), &changes),
        Err(SaveError::Conflict(_))
    ));
    assert_eq!(fs::read_to_string(&path)?, external);
    let current = updated.library.pages["A"].clone();
    save_document(&vault, current, &changes).map_err(|e| io::Error::other(format!("{e:?}")))?;
    assert_eq!(
        fs::read_to_string(&path)?,
        external.replacen("中文需求", "修改标题", 1)
    );
    drop(watch);
    let baseline = vault.refresh(None, false)?;
    assert!(baseline.warning.is_none());
    fs::remove_file(vault.cache_path())?;
    let reopened = LocalRegistry::at(base.join("data"));
    let VaultStatus::Ready(again) = reopened.inspect_vault(&entry)? else {
        return Err(io::Error::other("已确认的文档根未恢复"));
    };
    let fresh = again.refresh(None, true)?;
    assert_eq!(
        fresh.library.fingerprint()?,
        baseline.library.fingerprint()?
    );
    assert_eq!(
        fresh.library.links(&page.document.key, true),
        ["B".into()].into()
    );
    assert_eq!(again.search(&fresh, "外部变动")?, (vec!["A".into()], false));
    let cache = fs::read(again.cache_path())?;
    let offline = base.join("暂离");
    fs::rename(again.root(), &offline)?;
    assert!(again.refresh(Some(&fresh), true).is_err());
    assert_eq!(fs::read(again.cache_path())?, cache);
    fs::rename(offline, again.root())?;
    Ok(())
}

/// A20 本地只读部分。用隔离提交比较索引、工作区、初始提交和引用，检查脚本哨兵。
#[test]
fn single_checkout_history_does_not_change_git() -> io::Result<()> {
    use gitspace_application::history::{HistoryReader, preview_git};
    use gitspace_domain::history::{GitAction, Intent, Side};
    let temp = isolated_directory()?;
    let base = temp.path().canonicalize()?;
    let registry = LocalRegistry::at(base.join("data"));
    let root = base.join("customer");
    let dir = root.join("repo");
    fs::create_dir_all(&dir)?;
    let git = |args: &[&str]| setup(&base, &dir, args);
    git(&["init", "--template=", "-b", "topic"])?;
    let file = dir.join("example file");
    fs::write(&file, "before\n")?;
    git(&["add", "--", "example file"])?;
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@localhost",
        "commit",
        "-m",
        "initial",
    ])?;
    git(&["tag", "begin"])?;
    fs::write(&file, "staged\n")?;
    git(&["add", "--", "example file"])?;
    fs::write(&file, "after\n")?;
    fs::write(dir.join(":(literal)new"), "created\n")?;
    let catalog = registry.load()?;
    let reader = LocalWorkspace::new(registry.clone(), catalog.clone());
    let mut snapshot = preview_workspace(&reader, &root)?;
    reconcile_candidates(&registry, &catalog, &mut snapshot)?;
    let plan = prepare_registration(
        &registry,
        &catalog,
        &snapshot,
        &[PathBuf::from("repo")].into(),
    )?;
    let session = confirm_registration(&registry, &reader, plan)?;
    let checkout = session
        .profile
        .as_ref()
        .and_then(|p| p.repositories.first())
        .ok_or_else(|| io::Error::other("缺少登记"))?;
    let reader = LocalWorkspace::new(registry.clone(), session.catalog.clone());
    let before = fs::read(dir.join(".git/index"))?;
    let head = fs::read(dir.join(".git/HEAD"))?;
    let h = reader.history(checkout, None, 10)?;
    assert_eq!(h.status.changes.len(), 3);
    assert_eq!(h.commits.len(), 1);
    assert!(!h.reflog.is_empty());
    assert!(h.refs.iter().any(|r| r.name == "refs/tags/begin"));
    for (side, needle) in [
        (Side::Working, "+after"),
        (Side::Index, "+staged"),
        (Side::New, "+created"),
    ] {
        let c = h
            .status
            .changes
            .iter()
            .find(|c| c.side == side)
            .ok_or_else(|| io::Error::other("缺少状态"))?;
        assert!(String::from_utf8_lossy(&reader.diff(checkout, c)?).contains(needle));
    }
    let paths = reader.changed(checkout, &h.commits[0], 0)?;
    assert_eq!(paths.len(), 1);
    assert!(String::from_utf8_lossy(&reader.diff(checkout, &paths[0])?).contains("+before"));
    let check = preview_git(
        &registry,
        &reader,
        &session.catalog,
        &h,
        None,
        10,
        Intent {
            action: GitAction::ResetHard,
            parameter: String::new(),
            commit: h.oid.clone(),
        },
    )?;
    assert!(!check.reasons.is_empty());
    assert_eq!(before, fs::read(dir.join(".git/index"))?);
    assert_eq!(head, fs::read(dir.join(".git/HEAD"))?);
    assert_eq!(fs::read_to_string(file)?, "after\n");
    git(&["config", "filter.guard.clean", "touch unexpected"])?;
    fs::write(dir.join(".gitattributes"), "* filter=guard\n")?;
    assert!(reader.history(checkout, None, 10).is_err());
    assert!(!dir.join("unexpected").exists());
    Ok(())
}

/// A06 / A07 实际读写演练，只有另行获准才运行。任何树和数据都位于当前项目的临时夹具内。
#[test]
fn resume_registered_tree_without_repeating_creation() -> io::Result<()> {
    with_tree(false)
}

/// A10、A11 与 A25 的隔离演练。只有额外授权后才在相同的临时仓内分轨提交并优选。
#[test]
fn delivery_tracks_and_independent_targets() -> io::Result<()> {
    with_tree(true)
}

/// 共用真实登记、立项和单步建树路径，避免两套造数逐渐偏离。
fn with_tree(deliver: bool) -> io::Result<()> {
    use gitspace_application::{
        trees::{Step, confirm_tree, preview_tree},
        work::{Proposal, TaskInput, confirm_work, prepare_work},
    };
    let temp = isolated_directory()?;
    let base = temp.path().canonicalize()?;
    let root = base.join("customer");
    let repo = root.join("service");
    fs::create_dir_all(&repo)?;
    setup(&base, &repo, &["init", "--template=", "-b", "source"])?;
    fs::write(repo.join(".gitignore"), ".local\n")?;
    fs::write(repo.join(".local"), "local-only\n")?;
    setup(&base, &repo, &["add", ".gitignore"])?;
    let commit = |subject: &str| {
        setup(
            &base,
            &repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "commit",
                "--allow-empty",
                "-m",
                subject,
            ],
        )
    };
    commit("base")?;
    let db = LocalRegistry::at(base.join("data"));
    let catalog = db.load()?;
    let reader = LocalWorkspace::new(db.clone(), catalog.clone());
    let mut snapshot = preview_workspace(&reader, &root)?;
    reconcile_candidates(&db, &catalog, &mut snapshot)?;
    let plan = prepare_registration(&db, &catalog, &snapshot, &[PathBuf::from("service")].into())?;
    let session = confirm_registration(&db, &reader, plan)?;
    let profile = session
        .profile
        .ok_or_else(|| io::Error::other("登记缺失"))?;
    let VaultStatus::Proposed(plan) = db.inspect_vault(&profile.workspace)? else {
        return Err(io::Error::other("应为新文档根"));
    };
    let vault = db.enable_vault(plan)?;
    let library = vault.refresh(None, false)?.library;
    let reader = LocalWorkspace::new(db.clone(), session.catalog.clone());
    let mut draft = Proposal::new(profile.workspace.key);
    draft.workflow = gitspace_domain::documents::Workflow::Development;
    draft.title = "建树续作".into();
    draft.body = "仓内单步核对".into();
    let mut item = TaskInput::for_checkout(&profile.repositories[0])?;
    item.item = "初始化服务".into();
    item.overrides = r#"{"init.copy":{"set":[".local"]}}"#.into();
    draft.tasks.insert("service".into(), item);
    let proposal = prepare_work(&db, &reader, &vault, &session.catalog, &library, draft)?;
    let page = confirm_work(&db, &reader, &vault, &session.catalog, &library, proposal)
        .map_err(|e| io::Error::other(format!("{e:?}")))?;
    let preview = || preview_tree(&reader, page.clone(), "service", false);
    let stale = preview()?;
    let target = root.join(&stale.data().layout.path);
    assert!(!target.exists());
    commit("move")?;
    assert!(confirm_tree(&reader, &stale).is_err());
    assert!(!target.exists());
    let current = preview()?;
    assert_eq!(current.data().step, Step::Create);
    let receipt = confirm_tree(&reader, &current)?;
    assert_eq!(confirm_tree(&reader, &current)?, receipt);
    assert!(!target.join(".local").exists());
    // `confirm_tree` 会将受管研发需求自动从 `new` 推进至 `active`，须回读最新主记录后再继续下一步预览。
    let req_key = page.document.key.clone();
    let page = vault
        .refresh(None, false)?
        .library
        .find(&req_key)
        .cloned()
        .ok_or_else(|| io::Error::other("建树后未找到最新需求记录"))?;
    assert_eq!(page.document.state.as_deref(), Some("active"));
    let preview = || preview_tree(&reader, page.clone(), "service", false);
    let next = preview()?;
    assert!(matches!(next.data().step, Step::Seed(_, false, _)));
    confirm_tree(&reader, &next)?;
    assert_eq!(
        fs::read(target.join(".local"))?,
        fs::read(repo.join(".local"))?
    );
    let restarted = LocalWorkspace::new(db.clone(), db.load()?);
    assert_eq!(
        preview_tree(&restarted, page.clone(), "service", false)?
            .data()
            .step,
        Step::Ready
    );
    if deliver {
        return delivery_fixture(&base, &repo, &target, &restarted, page);
    }
    review_fixture(&base, &target, &restarted, page.clone())?;
    fs::write(target.join(".local"), "local edit\n")?;
    assert!(preview_tree(&restarted, page, "service", false).is_err());
    assert_eq!(fs::read_to_string(target.join(".local"))?, "local edit\n");
    Ok(())
}

/// A08、A09 共用隔离任务树。仅模拟用户在外部 Git 中暂存与改名，绝不接触登记之外的路径。
fn review_fixture(
    base: &Path,
    root: &Path,
    reader: &LocalWorkspace,
    page: std::sync::Arc<gitspace_application::documents::Page>,
) -> io::Result<()> {
    use gitspace_application::review::{Edit, confirm, open, respond};
    use gitspace_domain::{
        history::Side,
        review::{NoteState, Position, Selection},
    };
    let path = root.join("sample.txt");
    let load = |file, note| open(reader, page.clone(), "service", file, note);
    let need = || io::Error::other("缺少预期差异或批注");
    fs::write(&path, "original\nleft\ntarget\nright\nend\n")?;
    setup(base, root, &["add", "--", "sample.txt"])?;
    fs::write(
        &path,
        "original\nleft\ntarget\nright\nend\nchosen\nremaining\n",
    )?;
    let first = load(None, None)?;
    let c = first
        .facts
        .changes
        .iter()
        .find(|c| c.side == Side::Working)
        .ok_or_else(need)?;
    let mixed = load(Some(c), None)?;
    assert!(mixed.staging(&Selection::File).is_err());
    confirm(reader, &mixed, Edit::Stage(Selection::Lines([5].into())))?;
    let now = load(None, None)?;
    let index = now
        .facts
        .changes
        .iter()
        .find(|c| c.side == Side::Index)
        .ok_or_else(need)?;
    let staged = load(Some(index), None)?;
    let lines = &staged.lines.as_ref().ok_or_else(need)?.0;
    assert_eq!(
        lines.iter().map(|l| l.text.as_str()).collect::<String>(),
        "original\nleft\ntarget\nright\nend\nchosen\n"
    );
    confirm(reader, &staged, Edit::Reject(2, "复查此行".into()))?;
    let marked = load(Some(index), None)?;
    let id = marked.comments().next().ok_or_else(need)?.id;
    setup(base, root, &["mv", "sample.txt", "new.txt"])?;
    fs::write(
        root.join("new.txt"),
        "original\nleft\nfixed\nright\nleft\nfixed\nright\n",
    )?;
    assert!(confirm(reader, &marked, Edit::Accept).is_err());
    let changed = load(None, None)?;
    assert!(changed.stale());
    let work = changed
        .facts
        .changes
        .iter()
        .find(|c| c.side == Side::Working)
        .ok_or_else(need)?;
    let ambiguous = load(Some(work), Some(id))?;
    assert_eq!(
        ambiguous.rework.as_ref().ok_or_else(need)?.position,
        Position::Ambiguous
    );
    assert!(ambiguous.rework.as_ref().is_some_and(|r| r.delta.is_some()));
    respond(reader, &ambiguous, id, "已调整，待复查".into())?;
    let pending = load(Some(work), Some(id))?;
    assert!(pending.stale());
    assert_eq!(
        pending.comments().next().ok_or_else(need)?.state,
        NoteState::Answered
    );
    confirm(reader, &pending, Edit::Recheck)?;
    let pending = load(Some(work), Some(id))?;
    assert!(confirm(reader, &pending, Edit::Resolve(id)).is_err());
    assert!(!pending.blockers().is_empty());
    Ok(())
}

/// 对照两个本地目标独立核验，任何一个未完成时都不能进入清理。
fn delivery_fixture(
    base: &Path,
    repo: &Path,
    root: &Path,
    port: &LocalWorkspace,
    mut page: std::sync::Arc<gitspace_application::documents::Page>,
) -> io::Result<()> {
    use gitspace_application::{
        delivery::{self, DeliveryPort, Event},
        review::{self, Edit},
    };
    use gitspace_domain::{
        delivery::{ResultKind, Status, Track},
        history::Side,
        review::Selection,
    };
    let step = |page: std::sync::Arc<gitspace_application::documents::Page>, event| {
        let board = delivery::inspect(port, page.clone())?;
        let plan = delivery::prepare(port, page, &board, "service", event)?;
        port.deliver(&plan)
    };
    setup(base, repo, &["config", "user.name", "Fixture"])?;
    setup(base, repo, &["config", "user.email", "fixture@localhost"])?;
    assert_eq!(page.document.state.as_deref(), Some("active"));
    let board = delivery::inspect(port, page.clone())?;
    let baseline = board.rows["service"].tree.base.clone();
    fs::create_dir(root.join("tests"))?;
    for name in ["entry.txt", "tests/case.txt"] {
        fs::write(root.join(name), format!("{name}\n"))?;
        let view = review::open(port, page.clone(), "service", None, None)?;
        if view.stale() {
            review::confirm(port, &view, Edit::Recheck)?
        }
        let view = review::open(port, page.clone(), "service", None, None)?;
        let file = view
            .facts
            .changes
            .iter()
            .find(|c| c.path == Path::new(name) && c.side == Side::New)
            .ok_or_else(|| io::Error::other("缺少新增文件"))?;
        let view = review::open(port, page.clone(), "service", Some(file), None)?;
        review::confirm(port, &view, Edit::Stage(Selection::File))?;
    }
    let view = review::open(port, page.clone(), "service", None, None)?;
    for c in &view.facts.changes {
        let selected = review::open(port, page.clone(), "service", Some(c), None)?;
        review::confirm(port, &selected, Edit::Accept)?;
    }
    page = step(page, Event::Submit)?;
    page = step(page, Event::Record(ResultKind::Tests(0), "zero".into()))?;
    page = step(
        page,
        Event::Record(ResultKind::Human, "fixture only".into()),
    )?;
    let business = Event::Commit(Track::Business, "entry".into(), "fixture".into());
    assert!(step(page.clone(), business.clone()).is_err());
    page = step(
        page,
        Event::Record(ResultKind::Tests(2), "two fixture assertions".into()),
    )?;
    page = step(page, business)?;
    assert!(
        step(
            page.clone(),
            Event::Commit(Track::Tests, "tests".into(), "incomplete".into())
        )
        .is_err()
    );
    page = step(
        page,
        Event::Commit(Track::Tests, "tests".into(), "测试代码".into()),
    )?;
    page = step(page, Event::Target("source".into(), None))?;
    page = step(page, Event::Target("second".into(), Some(baseline)))?;
    let view = delivery::inspect(port, page.clone())?;
    let row = &view.rows["service"];
    let [first, test] = row.actual.sources.as_slice() else {
        return Err(io::Error::other("预期独立双轨提交"));
    };
    assert_eq!(row.status("source", &test.oid), Status::Excluded);
    page = step(page, Event::Pick("source".into(), first.oid.clone()))?;
    let view = delivery::inspect(port, page.clone())?;
    assert_eq!(
        view.rows["service"].status("source", &first.oid),
        Status::Applied
    );
    assert_eq!(
        view.rows["service"].status("second", &first.oid),
        Status::Pending
    );
    assert!(!repo.join("tests/case.txt").exists());
    let finish = Event::Finish(false, "保留本地材料".into());
    assert!(step(page.clone(), finish.clone()).is_err());
    setup(base, repo, &["switch", "second"])?;
    page = step(page, Event::Pick("second".into(), first.oid.clone()))?;
    page = step(page, finish)?;
    assert_eq!(page.document.state.as_deref(), Some("done"));
    assert!(root.join("tests/case.txt").is_file());
    // A13 先临时改名模拟缺失，再恢复保留点。准备失败不得改变旧轮次。
    use gitspace_application::{
        rounds,
        trees::{Step, confirm_tree, preview_reopen},
    };
    let retained = &row.tree.branch;
    setup(base, root, &["branch", "-m", "moved-away"])?;
    assert!(preview_reopen(port, page.clone(), "service", false).is_err());
    assert_eq!(page.document.round, Some(1));
    setup(base, root, &["branch", "-m", retained])?;
    let preview = || preview_reopen(port, page.clone(), "service", false);
    let create = preview()?;
    assert_eq!(create.data().step, Step::Create);
    assert_eq!(create.data().task.round, 2);
    confirm_tree(port, &create)?;
    assert!(rounds::prepare(port, page.clone()).is_err());
    let init = preview()?;
    assert!(matches!(init.data().step, Step::Seed(..)));
    confirm_tree(port, &init)?;
    let ready = rounds::prepare(port, page.clone())?;
    assert_eq!(ready.prior().origins["service"].carried.len(), 1);
    let next = port.reopen(&ready)?;
    assert_eq!(next.document.round, Some(2));
    assert_eq!(next.document.state.as_deref(), Some("active"));
    assert!(
        delivery::inspect(port, next)?.rows["service"]
            .actual
            .sources
            .is_empty()
    );
    assert!(port.reopen(&ready).is_err());
    Ok(())
}
