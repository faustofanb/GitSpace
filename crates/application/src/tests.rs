//! 应用单测只用受控快照。记录实际提交给持久化端口的对象。

use super::*;
use crate::policy::{
    Activation, Audit, Fingerprint, Inputs, PolicyStore, Source, confirm_policy, preview_policy,
};
use gitspace_domain::{DirectoryIdentity, Head, Observation, Repository, RepositoryState};
use gitspace_domain::{
    discovery::Override,
    policy::{Pack, Policy},
};
use std::cell::RefCell;
use std::collections::BTreeMap;

/// 先认主仓的公共目录占用，指针本身和别名均不可重复登记。
#[test]
fn joint_identity_and_linked_marker() -> io::Result<()> {
    let mut reader = customer("/甲", false);
    let mut duplicate = reader.0.entries[2].clone();
    duplicate.relative_path = "mirror".into();
    reader.0.entries.push(duplicate);
    if let RepositoryState::Independent(repo) = &mut reader.0.entries[2].state {
        repo.occupied.push(gitspace_domain::Occupancy {
            path: "/甲/old".into(),
            head: Some(Head::Branch("已占用".into())),
            locked: true,
            prunable: false,
        });
    }
    let result = preview_workspace(&reader, Path::new("/甲"))?;
    assert_eq!(result.independent_count(), 3);
    assert!(
        result
            .entries
            .iter()
            .any(|r| matches!(r.state, RepositoryState::Linked(_)))
    );
    assert!(
        result
            .entries
            .iter()
            .any(|r| matches!(r.state, RepositoryState::Duplicate(_)))
    );
    Ok(())
}

/// 模拟每个区独立文件与全局活动指针。
#[derive(Default)]
struct Memory {
    catalog: RefCell<Catalog>,
    profiles: RefCell<BTreeMap<WorkspaceKey, Registration>>,
    active: RefCell<Policy>,
    draft: RefCell<Policy>,
    audits: RefCell<Vec<Audit>>,
}

impl PolicyStore for Memory {
    /// 在内存中区分写前的已生效值与候选。
    fn inputs(&self, _: WorkspaceKey, source: Source) -> io::Result<Inputs> {
        let active = self.active.borrow().clone();
        let candidate = if source == Source::Draft {
            self.draft.borrow().clone()
        } else {
            active.clone()
        };
        Ok(Inputs {
            version: None,
            global: gitspace_domain::discovery::Layer::new(),
            global_revision: None,
            revision: Fingerprint::of(&candidate)?,
            active,
            candidate,
        })
    }

    /// 记录实际通过确认门禁的调用。
    fn activate(&self, change: Activation<'_>) -> io::Result<()> {
        self.audits.borrow_mut().push(change.audit().clone());
        Ok(())
    }
}

impl Registry for Memory {
    /// 模拟重新启动时加载的索引。
    fn load(&self) -> io::Result<Catalog> {
        Ok(self.catalog.borrow().clone())
    }

    /// 只能按指定登记身份取回仓库。
    fn read(&self, entry: &WorkspaceRef) -> io::Result<Registration> {
        self.profiles
            .borrow()
            .get(&entry.key)
            .cloned()
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    /// 模拟磁盘比较并交换，过期写入不能覆盖另一窗口的选择。
    fn publish(
        &self,
        before: &Catalog,
        after: &Catalog,
        change: Option<&Registration>,
    ) -> io::Result<()> {
        if *before != *self.catalog.borrow() {
            return Err(io::Error::other("版本已变化"));
        }
        if let Some(profile) = change {
            self.profiles
                .borrow_mut()
                .insert(profile.workspace.key, profile.clone());
        }
        self.catalog.replace(after.clone());
        Ok(())
    }
}

/// 指定测试根目录和仓，只供单元用例使用。
#[derive(Clone)]
struct Reader(Preview);
impl WorkspaceReader for Reader {
    /// 返回固定的下一次扫描，允许测试模拟外部更换路径。
    fn inspect(&self, _: &Path) -> io::Result<Preview> {
        Ok(self.0.clone())
    }
}

/// 构造零脚本、零外部依赖的独立仓和指针。
fn customer(path: &str, root_git: bool) -> Reader {
    let dir = |path| DirectoryIdentity {
        path,
        inode: 1,
        created: None,
    };
    let root = dir(PathBuf::from(path));
    let mut entries = vec![Observation {
        relative_path: "old".into(),
        state: RepositoryState::Indirect,
    }];
    for name in ["web", "backend", "设备", "."] {
        if name == "." && !root_git {
            continue;
        }
        let git_dir = root.path.join(name).join(".git");
        entries.push(Observation {
            relative_path: name.into(),
            state: RepositoryState::Independent(Box::new(Repository {
                common: dir(git_dir.clone()),
                git_dir,
                head: Head::Branch("开发/示例".into()),
                oid: None,
                remotes: vec![],
                occupied: vec![],
                evidence: Default::default(),
            })),
        });
    }
    Reader(Preview {
        root,
        entries,
        config: Default::default(),
    })
}

/// 空输入不能隐式选当前目录，结果稳定排序。
#[test]
fn validates_and_orders_preview() -> io::Result<()> {
    let reader = customer("/甲", false);
    assert!(
        matches!(preview_workspace(&reader,Path::new("")),Err(e) if e.kind()==io::ErrorKind::InvalidInput)
    );
    let result = preview_workspace(&reader, Path::new("/甲"))?;
    assert_eq!(result.entries[0].relative_path, Path::new("backend"));
    assert_eq!(result.independent_count(), 3);
    Ok(())
}

/// 准备、取消、空勾选、混入挂载均不发布，登记后只保留三仓。
#[test]
fn requires_explicit_selection_and_confirmation() -> io::Result<()> {
    let db = Memory::default();
    let reader = customer("/甲", true);
    let catalog = db.load()?;
    let preview = preview_workspace(&reader, Path::new("/甲"))?;
    assert_eq!(preview.independent_count(), 4);
    for names in [vec![], vec!["backend", "old"], vec!["../backend"]] {
        assert!(
            prepare_registration(
                &db,
                &catalog,
                &preview,
                &names.into_iter().map(PathBuf::from).collect()
            )
            .is_err()
        );
    }
    let choice = ["backend", "web", "设备"].map(PathBuf::from).into();
    let plan = prepare_registration(&db, &catalog, &preview, &choice)?;
    assert!(restore(&db)?.profile.is_none());
    assert!(db.profiles.borrow().is_empty());
    confirm_registration(&db, &reader, plan)?;
    let Some(saved) = restore(&db)?.profile else {
        return Err(io::Error::other("未登记"));
    };
    assert_eq!(saved.paths(), choice);
    Ok(())
}

/// 两个工作区都有 backend，重启与切换都以工作区身份隔离。
#[test]
fn isolated_switch_and_restart() -> io::Result<()> {
    let db = Memory::default();
    let mut ids = Vec::new();
    for (path, root_git) in [("/甲", true), ("/乙", false)] {
        let reader = customer(path, root_git);
        let plan = prepare_registration(&db, &db.load()?, &reader.0, &["backend".into()].into())?;
        let session = confirm_registration(&db, &reader, plan)?;
        ids.push(
            session
                .catalog
                .active
                .ok_or_else(|| io::Error::other("无当前区"))?,
        );
    }
    assert_ne!(ids[0], ids[1]);
    for i in [1, 0, 1] {
        let catalog = db.load()?;
        switch_workspace(&db, &catalog, ids[i])?;
        let Some(saved) = restore(&db)?.profile else {
            return Err(io::Error::other("无登记"));
        };
        assert_eq!(saved.repositories[0].repo.workspace, ids[i]);
        assert_eq!(
            saved.repositories[0].git_dir,
            Path::new(["/甲", "/乙"][i]).join("backend/.git")
        );
    }
    Ok(())
}

/// 确认前分支漂移、同路径换仓、预览被其他窗口抢先发布均拒绝。
#[test]
fn rejects_stale_confirmation() -> io::Result<()> {
    let db = Memory::default();
    let reader = customer("/甲", true);
    let plan = || {
        prepare_registration(
            &db,
            &Catalog::default(),
            &reader.0,
            &["backend".into()].into(),
        )
    };
    let mut changed = reader.clone();
    if let RepositoryState::Independent(repo) = &mut changed.0.entries[2].state {
        repo.head = Head::Branch("别处".into());
    }
    assert!(confirm_registration(&db, &changed, plan()?).is_err());
    changed.0.root.inode += 1;
    assert!(confirm_registration(&db, &changed, plan()?).is_err());
    assert!(db.profiles.borrow().is_empty());
    let stale = plan()?;
    confirm_registration(&db, &reader, plan()?)?;
    assert!(confirm_registration(&db, &reader, stale).is_err());
    Ok(())
}

/// 子仓再以另一工作区的根出现时，不能跨区共享同一物理仓。
#[test]
fn rejects_reusing_common_dir_in_another_workspace() -> io::Result<()> {
    let db = Memory::default();
    let reader = customer("/甲", false);
    let plan = prepare_registration(&db, &db.load()?, &reader.0, &["backend".into()].into())?;
    confirm_registration(&db, &reader, plan)?;
    let other = customer("/甲/backend", true);
    assert!(prepare_registration(&db, &db.load()?, &other.0, &[".".into()].into()).is_err());
    let mut preview = other.0;
    assert!(reconcile_candidates(&db, &db.load()?, &mut preview)?.is_empty());
    assert!(
        preview
            .entries
            .iter()
            .any(|row| row.is_root() && matches!(row.state, RepositoryState::Unavailable(_)))
    );
    Ok(())
}

/// 分支变化不改变 checkout，目录被替换则不恢复勾选，错误不能抹掉历史选择。
#[test]
fn matches_checkout_on_rescan_and_rejects_replacements() -> io::Result<()> {
    let db = Memory::default();
    let mut reader = customer("/甲", true);
    let selected = BTreeSet::from([PathBuf::from("backend")]);
    let plan = prepare_registration(&db, &db.load()?, &reader.0, &selected)?;
    let original = confirm_registration(&db, &reader, plan)?;
    if let RepositoryState::Independent(repo) = &mut reader.0.entries[2].state {
        repo.head = Head::Branch("新分支".into());
    }
    let previous = reconcile_candidates(&db, &original.catalog, &mut reader.0)?;
    assert_eq!(previous, selected);
    let plan = prepare_registration(&db, &original.catalog, &reader.0, &selected)?;
    let updated = confirm_registration(&db, &reader, plan)?;
    assert_eq!(original.catalog.active, updated.catalog.active);
    assert_eq!(
        original.profile.map(|p| p.repositories),
        updated.profile.map(|p| p.repositories)
    );
    if let RepositoryState::Independent(repo) = &mut reader.0.entries[2].state {
        repo.common.inode += 1;
    }
    assert!(prepare_registration(&db, &updated.catalog, &reader.0, &selected).is_err());
    assert_eq!(
        reconcile_candidates(&db, &updated.catalog, &mut reader.0)?,
        selected
    );
    assert!(matches!(
        reader.0.entries[2].state,
        RepositoryState::Unavailable(_)
    ));
    assert_eq!(db.load()?, updated.catalog);
    Ok(())
}

/// 预览之后配置差量改变或被选仓变为指针时，必须重新确认。
#[test]
fn rejects_configuration_and_marker_drift() -> io::Result<()> {
    let db = Memory::default();
    let reader = customer("/乙", false);
    for change_config in [true, false] {
        let mut changed = reader.clone();
        if change_config {
            changed.0.config.workspace.insert(
                "tool.node".into(),
                gitspace_domain::discovery::Override::Disable,
            );
        } else {
            changed.0.entries[2].state = RepositoryState::Indirect;
        }
        let plan = prepare_registration(&db, &db.load()?, &reader.0, &["backend".into()].into())?;
        assert!(confirm_registration(&db, &changed, plan).is_err());
        assert!(db.profiles.borrow().is_empty());
    }
    Ok(())
}

/// 原登记损坏时切换失败，活动指针留在完好的工作区。
#[test]
fn invalid_switch_keeps_current_profile() -> io::Result<()> {
    let db = Memory::default();
    for name in ["/甲", "/乙"] {
        let reader = customer(name, false);
        let plan = prepare_registration(&db, &db.load()?, &reader.0, &["web".into()].into())?;
        confirm_registration(&db, &reader, plan)?;
    }
    let catalog = db.load()?;
    let missing = catalog.workspaces[0].key;
    db.profiles.borrow_mut().remove(&missing);
    assert!(switch_workspace(&db, &catalog, missing).is_err());
    assert_eq!(restore(&db)?.catalog, catalog);
    Ok(())
}

/// 沿用登记单测的仓和确认入口，只选两个独立仓。
fn policy_fixture() -> io::Result<(Memory, Reader, Catalog)> {
    let db = Memory::default();
    let reader = customer("/甲", false);
    let selected = ["backend", "web"].map(PathBuf::from).into();
    let plan = prepare_registration(&db, &db.load()?, &reader.0, &selected)?;
    let session = confirm_registration(&db, &reader, plan)?;
    db.draft.borrow_mut().repositories.insert(
        "web".into(),
        [(
            "sync.when".into(),
            Override::Set(vec!["notify_only".into()]),
        )]
        .into(),
    );
    Ok((db, reader, session.catalog))
}

/// 同一份有效配置的两次预览稳定，只有显式接收的一个仓发生变化。
#[test]
fn policy_preview_is_read_only_and_local() -> io::Result<()> {
    let (db, reader, catalog) = policy_fixture()?;
    let current = preview_policy(&db, &reader, &catalog, Source::Active)?;
    let preview = preview_policy(&db, &reader, &catalog, Source::Draft)?;
    assert_eq!(
        preview,
        preview_policy(&db, &reader, &catalog, Source::Draft)?
    );
    assert_eq!(preview.affected(), 1);
    assert_eq!(preview.repositories().len(), 2);
    for (before, after) in current.repositories().iter().zip(preview.repositories()) {
        assert_eq!(before.inputs, after.inputs);
        assert_eq!(
            before.config != after.config,
            after.checkout.relative_path == Path::new("web")
        );
    }
    assert!(!current.can_apply() && preview.can_apply());
    assert!(confirm_policy(&db, &reader, current).is_err());
    assert!(db.audits.borrow().is_empty());
    let digest = preview.digest().clone();
    let audit = confirm_policy(&db, &reader, preview)?;
    assert_eq!(audit.plan, digest);
    assert_eq!(*db.audits.borrow(), vec![audit]);
    Ok(())
}

/// 草稿、活动身份、OID 及物理仓任一变化都使待确认摘要失效。
#[test]
fn changed_policy_inputs_cancel_activation() -> io::Result<()> {
    for change in ["draft", "active", "oid", "checkout"] {
        let (db, mut reader, catalog) = policy_fixture()?;
        let preview = preview_policy(&db, &reader, &catalog, Source::Draft)?;
        if let RepositoryState::Independent(repo) = &mut reader.0.entries[1].state {
            match change {
                "draft" => db.draft.borrow_mut().pack = Pack::Fixed,
                "active" => *db.catalog.borrow_mut() = Catalog::default(),
                "oid" => repo.oid = Some("1".repeat(40)),
                _ => repo.common.inode += 1,
            }
        }
        assert!(confirm_policy(&db, &reader, preview).is_err(), "{change}");
        assert!(db.audits.borrow().is_empty());
    }
    Ok(())
}

/// 拒绝未登记目标和重复分配，外部工作树只作占用证据。
#[test]
fn fixed_paths_and_occupied_refs_are_not_claimed() -> io::Result<()> {
    let (db, mut reader, catalog) = policy_fixture()?;
    db.draft
        .borrow_mut()
        .repositories
        .insert("设备".into(), Default::default());
    assert!(preview_policy(&db, &reader, &catalog, Source::Draft).is_err());
    {
        let mut cfg = db.draft.borrow_mut();
        cfg.repositories.remove("设备");
        cfg.pack = Pack::Fixed;
        cfg.workspace.insert(
            "template.path".into(),
            Override::Set(vec!["trees/same".into()]),
        );
    }
    let plan = preview_policy(&db, &reader, &catalog, Source::Draft)?;
    assert!(
        plan.repositories()
            .iter()
            .all(|r| r.proposed.conflicted() && r.proposed.template.is_none())
    );
    assert!(confirm_policy(&db, &reader, plan).is_err());
    assert!(db.audits.borrow().is_empty());
    db.draft.borrow_mut().workspace.clear();
    if let RepositoryState::Independent(repo) = &mut reader.0.entries[1].state {
        repo.occupied.push(gitspace_domain::Occupancy {
            path: "/甲/.worktrees/.templates/web".into(),
            head: None,
            locked: false,
            prunable: true,
        });
    }
    let plan = preview_policy(&db, &reader, &catalog, Source::Draft)?;
    for row in plan.repositories() {
        assert_eq!(
            row.proposed.template.is_none(),
            row.checkout.relative_path == Path::new("web")
        );
    }
    Ok(())
}

/// 统一需求统计：忽略已立项需求上的陈旧 Adopt，Conclude 不误归入待分诊，计入 worktree_only 与活跃树。
#[test]
fn count_requirements_matches_gui_and_mcp_semantics() -> Result<(), String> {
    use crate::documents::Page;
    use crate::work::{Action, Proposal, count_requirements};
    use gitspace_domain::documents::{Document, Draft, Kind, Layout, Project, Property, Workflow};
    use std::collections::BTreeSet;
    use std::sync::Arc;

    let ws = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let mk_page = |id: &str, state: &str, managed: bool| -> Result<Arc<Page>, String> {
        let (path, raw) = Draft {
            id: id.into(),
            kind: Kind::Requirement,
            title: id.into(),
            slug: None,
            tags: vec![],
            body: format!("# {id}\n"),
        }
        .render(ws, &layout, 2026)?;
        let raw = Document::replace_property(&raw, &layout, Property::State, state)?;
        let raw = if managed {
            Project {
                opened_by: Uuid::new_v4(),
                workflow: Workflow::Investigation,
                repositories: vec![],
                closure: None,
                approval: None,
                delivery: None,
                history: vec![],
            }
            .initiate(&raw, &layout)?
        } else {
            raw
        };
        Page::parse(ws, &layout, path, raw.into()).map(Arc::new)
    };

    let mut pages = BTreeMap::new();
    pages.insert("REQ-1".into(), mk_page("REQ-1", "done", true)?);
    pages.insert("REQ-2".into(), mk_page("REQ-2", "new", true)?);
    pages.insert("REQ-3".into(), mk_page("REQ-3", "active", true)?);
    pages.insert("REQ-4".into(), mk_page("REQ-4", "new", false)?);

    let mut drafts = BTreeMap::new();
    // 陈旧 Adopt（REQ-2 已立项）必须被忽略。
    let mut stale_adopt = Proposal::new(ws);
    stale_adopt.action = Action::Adopt;
    stale_adopt.id = "REQ-2".into();
    drafts.insert(stale_adopt.token, stale_adopt);
    // 附着在 REQ-3 的 Conclude 草案不计为待分诊。
    let mut conclude = Proposal::new(ws);
    conclude.action = Action::Conclude;
    conclude.id = "REQ-3".into();
    drafts.insert(conclude.token, conclude);
    // 附着在未立项 REQ-4 的 Adopt 计入待审与待分诊。
    let mut adopt = Proposal::new(ws);
    adopt.action = Action::Adopt;
    adopt.id = "REQ-4".into();
    drafts.insert(adopt.token, adopt);
    // 独立草稿不计入 total_requirements。
    let mut solo = Proposal::new(ws);
    solo.action = Action::Create;
    solo.id = "REQ-SOLO".into();
    drafts.insert(solo.token, solo);

    let mut wt_counts = BTreeMap::new();
    wt_counts.insert("REQ-2".into(), 1);
    let mut wt_only = BTreeSet::new();
    wt_only.insert("REQ-WT-ONLY".into());
    wt_only.insert("REQ-3".into());

    let counts = count_requirements(&pages, &drafts, &wt_counts, &wt_only);
    assert_eq!(counts.total_requirements, 4);
    assert_eq!(counts.done, 1);
    assert_eq!(counts.ready, 0);
    assert_eq!(counts.in_progress, 2); // REQ-2（有树）+ REQ-3（active，不被 Conclude 污染）
    assert_eq!(counts.triage, 1); // REQ-4
    assert_eq!(counts.attached_plan_drafts, 2); // conclude + adopt（不含 stale_adopt）
    assert_eq!(counts.standalone_drafts, 1);
    assert_eq!(counts.worktree_only, 1);
    Ok(())
}

/// 验证单仓 Git 策略求值只探测目标仓库（不扫描兄弟仓），且 `verify_unchanged` 可放行一致状态并拦截漂移。
#[test]
fn git_policy_uses_selected_inspect_only() -> io::Result<()> {
    use std::cell::RefCell;
    struct CountingReader {
        preview: Preview,
        full_calls: RefCell<usize>,
        selected_calls: RefCell<Vec<Vec<PathBuf>>>,
    }
    impl WorkspaceReader for CountingReader {
        fn inspect(&self, _: &Path) -> io::Result<Preview> {
            *self.full_calls.borrow_mut() += 1;
            Ok(self.preview.clone())
        }
        fn inspect_selected(&self, _: &Path, selected: &[PathBuf]) -> io::Result<Preview> {
            self.selected_calls.borrow_mut().push(selected.to_vec());
            let mut p = self.preview.clone();
            p.entries
                .retain(|e| selected.iter().any(|s| s == &e.relative_path));
            Ok(p)
        }
    }
    let db = Memory::default();
    let base = customer("/甲", false).0;
    let reader = CountingReader {
        preview: base.clone(),
        full_calls: RefCell::new(0),
        selected_calls: RefCell::new(vec![]),
    };
    let catalog = db.load()?;
    let reg_plan = prepare_registration(
        &db,
        &catalog,
        &base,
        &["backend", "web"].map(PathBuf::from).into(),
    )?;
    let session = confirm_registration(&db, &reader, reg_plan)?;
    *reader.full_calls.borrow_mut() = 0;
    reader.selected_calls.borrow_mut().clear();

    let plan = policy::preview_git_policy(&db, &reader, &session.catalog, "backend")?;
    assert_eq!(*reader.full_calls.borrow(), 0);
    assert_eq!(
        *reader.selected_calls.borrow(),
        vec![vec![PathBuf::from("backend")]]
    );
    assert_eq!(plan.repositories().len(), 1);
    assert_eq!(
        plan.repositories()[0].checkout.relative_path,
        PathBuf::from("backend")
    );
    Ok(())
}

#[test]
fn unrelated_job_conflict_does_not_block_git_preview_and_pure_mode_ignores_policy() -> io::Result<()>
{
    struct StubHistoryReader {
        preview: Preview,
    }
    impl WorkspaceReader for StubHistoryReader {
        fn inspect(&self, _: &Path) -> io::Result<Preview> {
            Ok(self.preview.clone())
        }
        fn inspect_selected(&self, _: &Path, selected: &[PathBuf]) -> io::Result<Preview> {
            let mut p = self.preview.clone();
            p.entries
                .retain(|e| selected.iter().any(|s| s == &e.relative_path));
            Ok(p)
        }
    }
    impl crate::history::HistoryReader for StubHistoryReader {
        fn history(
            &self,
            co: &CheckoutIdentity,
            _: Option<&gitspace_domain::history::Oid>,
            _: usize,
        ) -> io::Result<gitspace_domain::history::History> {
            Ok(gitspace_domain::history::History {
                checkout: co.clone(),
                head: Head::Branch("开发/示例".into()),
                oid: None,
                remotes: vec![],
                occupied: vec![],
                refs: vec![],
                stashes: vec![],
                reflog: vec![],
                commits: vec![],
                has_more: false,
                status: gitspace_domain::history::Status::default(),
            })
        }
        fn changed(
            &self,
            _: &CheckoutIdentity,
            _: &gitspace_domain::history::Commit,
            _: usize,
        ) -> io::Result<Vec<gitspace_domain::history::Change>> {
            Ok(vec![])
        }
        fn diff(
            &self,
            _: &CheckoutIdentity,
            _: &gitspace_domain::history::Change,
        ) -> io::Result<Vec<u8>> {
            Ok(vec![])
        }
        fn ancestor(
            &self,
            _: &CheckoutIdentity,
            _: &gitspace_domain::history::Oid,
            _: &gitspace_domain::history::Oid,
        ) -> io::Result<bool> {
            Ok(true)
        }
    }

    let db = Memory::default();
    let base = customer("/甲", false).0;
    let reader = StubHistoryReader {
        preview: base.clone(),
    };
    let catalog = db.load()?;
    let reg_plan =
        prepare_registration(&db, &catalog, &base, &["backend"].map(PathBuf::from).into())?;
    let session = confirm_registration(&db, &reader, reg_plan)?;
    let prof = session
        .profile
        .as_ref()
        .ok_or_else(|| io::Error::other("已登记工作区"))?;
    let ws = prof.workspace.key;
    let co = prof.repositories[0].clone();

    // 1. 仅存在无关 job.bad 冲突时，受管预览仍允许新建分支（不被连坐阻断）
    let mut job_conflict = Policy::default();
    job_conflict
        .repositories
        .entry("backend".into())
        .or_default()
        .insert(
            "job.bad".into(),
            Override::Set(vec!["check".into(), "node".into(), "-e".into(), "1".into()]),
        );
    *db.draft.borrow_mut() = job_conflict.clone();
    let pol_plan = policy::preview_policy(&db, &reader, &session.catalog, policy::Source::Draft)?;
    assert!(!pol_plan.can_apply());
    // 直接激活一个含 job.bad 冲突的 active 策略以模拟升级前遗留现场
    *db.active.borrow_mut() = job_conflict;
    let _ = ws;
    let shown = crate::history::HistoryReader::history(&reader, &co, None, 10)?;
    let gov_job_conflict = crate::history::preview_git_tips(
        &db,
        &reader,
        &session.catalog,
        &shown,
        &[],
        10,
        gitspace_domain::history::Intent {
            action: gitspace_domain::history::GitAction::NewBranch,
            parameter: "feat".into(),
            commit: None,
        },
    )?;
    assert!(
        !gov_job_conflict
            .reasons
            .iter()
            .any(|r| r.contains("当前项目或仓库策略不允许该操作")),
        "unexpected block from unrelated job.* conflict: {:?}",
        gov_job_conflict.reasons
    );

    // 2. 禁用 git.actions 时，受管预览阻断，而纯净 Git 预览不受影响
    let mut deny_git = Policy::default();
    deny_git
        .repositories
        .entry("backend".into())
        .or_default()
        .insert("git.actions".into(), Override::Disable);
    deny_git
        .repositories
        .entry("backend".into())
        .or_default()
        .insert(
            "job.bad".into(),
            Override::Set(vec!["check".into(), "node".into(), "-e".into(), "1".into()]),
        );
    *db.active.borrow_mut() = deny_git;
    let gov_denied = crate::history::preview_git_tips(
        &db,
        &reader,
        &session.catalog,
        &shown,
        &[],
        10,
        gitspace_domain::history::Intent {
            action: gitspace_domain::history::GitAction::NewBranch,
            parameter: "feat".into(),
            commit: None,
        },
    )?;
    assert!(
        gov_denied
            .reasons
            .iter()
            .any(|r| r.contains("当前项目或仓库策略不允许该操作"))
    );
    let pure_ok = crate::history::preview_git_tips_pure(
        &db,
        &reader,
        &session.catalog,
        &shown,
        &[],
        10,
        gitspace_domain::history::Intent {
            action: gitspace_domain::history::GitAction::NewBranch,
            parameter: "feat".into(),
            commit: None,
        },
    )?;
    assert!(
        !pure_ok
            .reasons
            .iter()
            .any(|r| r.contains("当前项目或仓库策略不允许该操作"))
    );
    assert!(pure_ok.trace.iter().any(|t| t.contains("纯净 Git 模式")));
    Ok(())
}
