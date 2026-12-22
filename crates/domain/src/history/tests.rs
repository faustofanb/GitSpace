//! 合成不可变快照，只检查单仓操作边界。

use super::*;
use crate::{DirectoryIdentity, RepoKey, WorkspaceKey};
use uuid::Uuid;

/// 构造真实命令能表达的状态组合。
fn snapshot() -> Result<History, String> {
    let id = Oid::parse(&"a".repeat(40)).ok_or("对象")?;
    let checkout = CheckoutIdentity {
        repo: RepoKey {
            workspace: WorkspaceKey(Uuid::nil()),
            common: DirectoryIdentity {
                path: "repo/.git".into(),
                inode: 7,
                created: None,
            },
        },
        relative_path: "repo".into(),
        git_dir: "repo/.git".into(),
    };
    Ok(History {
        checkout,
        head: Head::Branch("current".into()),
        oid: Some(id.clone()),
        remotes: vec!["up".into()],
        occupied: vec![Occupancy {
            path: "other".into(),
            head: Some(Head::Branch("busy".into())),
            locked: false,
            prunable: true,
        }],
        refs: vec![Reference {
            name: "refs/heads/busy".into(),
            oid: id.clone(),
            commit: Some(id.clone()),
            upstream: None,
            symbolic: None,
        }],
        status: Status::default(),
        has_more: false,
        stashes: vec![],
        reflog: vec![],
        commits: vec![Commit {
            oid: id,
            parents: vec![],
            subject: String::new(),
            body: String::new(),
            author: String::new(),
            time: String::new(),
        }],
    })
}

/// 失效注册也不能抢占，同一短名在标签与分支空间互不相干。
#[test]
fn previews_bind_to_confirmed_targets() -> Result<(), String> {
    use GitAction::*;
    let h = snapshot()?;
    let why = |action, parameter: &str| {
        blockers(
            &h,
            &Intent {
                action,
                parameter: parameter.into(),
                commit: h.oid.clone(),
            },
        )
    };
    assert!(!why(Switch, "busy").is_empty());
    assert!(!why(DeleteBranch, "busy").is_empty());
    assert!(why(CreateTag, "busy").is_empty());
    assert!(!why(NewBranch, "--orphan").is_empty());
    assert!(!why(PopStash, "stash@{0}").is_empty());
    assert!(why(Fetch, "up").is_empty());
    assert!(!why(Pull, "up").is_empty());
    assert!(!why(Push, "unknown").is_empty());
    assert!(why(ResetSoft, "").is_empty());
    assert!(Oid::parse("HEAD~1").is_none());
    assert!(Oid::parse(&"0".repeat(64)).is_none());
    assert!(!work_path(Path::new("dir/.Git/config")));
    Ok(())
}

/// 工作区漂移、未合并索引和合并主线不能由批准覆盖。
#[test]
fn dirty_reset_conflict_and_missing_mainline_are_blocked() -> Result<(), String> {
    use GitAction::*;
    let mut h = snapshot()?;
    let intent = |action| Intent {
        action,
        parameter: String::new(),
        commit: h.oid.clone(),
    };
    let mut stale = intent(ResetHard);
    stale.commit = Oid::parse(&"e".repeat(40));
    assert!(!blockers(&h, &stale).is_empty());
    h.commits[0].parents = vec![
        Oid::parse(&"c".repeat(40)).ok_or("父")?,
        Oid::parse(&"b".repeat(40)).ok_or("父")?,
    ];
    assert!(!blockers(&h, &intent(Revert)).is_empty());
    assert!(!blockers(&h, &intent(Pick)).is_empty());
    h.status.changes.push(Change {
        side: Side::Index,
        code: 'M',
        path: "changed".into(),
        previous: None,
    });
    assert!(!blockers(&h, &intent(ResetHard)).is_empty());
    assert!(blockers(&h, &intent(SaveStash)).is_empty());
    h.status.changes[0].side = Side::Conflict;
    for action in GitAction::ALL {
        assert!(!blockers(&h, &intent(action)).is_empty())
    }
    Ok(())
}

/// 单仓动作不能从任务树入口绕开暂存保护。
#[test]
fn protected_writes() -> Result<(), String> {
    let mut h = snapshot()?;
    h.status.changes.push(Change {
        path: "file".into(),
        previous: None,
        side: Side::Index,
        code: 'M',
    });
    for action in [
        GitAction::ResetSoft,
        GitAction::ResetMixed,
        GitAction::ResetHard,
    ] {
        assert!(
            !blockers(
                &h,
                &Intent {
                    action,
                    parameter: String::new(),
                    commit: h.oid.clone()
                }
            )
            .is_empty()
        )
    }
    // v0.1.0 起支持在关联工作树中执行暂存/提交等单仓动作，但无效目标与非法参数仍须被阻断。
    h.checkout.git_dir = "linked".into();
    for (action, parameter) in [
        (GitAction::Stage, "missing.rs"),
        (GitAction::CommitIndex, " "),
        (GitAction::ResetHard, ""),
        (GitAction::Pull, "unknown-remote"),
    ] {
        assert!(
            !blockers(
                &h,
                &Intent {
                    action,
                    parameter: parameter.into(),
                    commit: None,
                }
            )
            .is_empty(),
            "{action:?} should still be blocked"
        );
    }
    Ok(())
}

/// 文件侧、引用上下文和提交说明都必须与主检出当前状态相符。
#[test]
fn stage_and_commit_require_the_correct_side() -> Result<(), String> {
    use GitAction::*;
    let mut h = snapshot()?;
    h.status.changes.push(Change {
        path: "src/file".into(),
        side: Side::Working,
        code: 'M',
        previous: None,
    });
    let allowed = |h: &History, action, parameter: &str| {
        blockers(
            h,
            &Intent {
                action,
                parameter: parameter.into(),
                commit: None,
            },
        )
        .is_empty()
    };
    assert!(allowed(&h, Stage, "src/file"));
    assert!(!allowed(&h, Stage, "src/other"));
    assert!(!allowed(&h, Unstage, "src/file"));
    assert!(!allowed(&h, CommitIndex, "说明"));
    h.status.changes[0].side = Side::Index;
    assert!(allowed(&h, Unstage, "src/file"));
    assert!(!allowed(&h, Stage, "src/file"));
    assert!(allowed(&h, CommitIndex, "说明"));
    assert!(!allowed(&h, CommitIndex, " "));
    assert!(allowed(&h, CommitIndex, "第一行\n第二行"));
    assert!(!allowed(&h, CommitIndex, "第一行\u{0007}第二行"));
    h.status.operation = Some("合并".into());
    assert!(!allowed(&h, CommitIndex, "说明"));
    Ok(())
}

/// 跨分支的引用菜单可以指向首屏以外的已核对目标，破坏性动作仍须显式选中提交。
#[test]
fn ref_menu_is_bound_to_known_targets() -> Result<(), String> {
    let mut h = snapshot()?;
    let oid = Oid::parse(&"f".repeat(40)).ok_or("对象")?;
    let mut i = Intent {
        action: GitAction::NewBranch,
        parameter: "new-topic".into(),
        commit: Some(oid.clone()),
    };
    assert!(!blockers(&h, &i).is_empty());
    h.refs[0].commit = Some(oid.clone());
    h.refs[0].oid = oid;
    assert!(blockers(&h, &i).is_empty());
    i.action = GitAction::ResetHard;
    assert!(!blockers(&h, &i).is_empty());
    Ok(())
}
