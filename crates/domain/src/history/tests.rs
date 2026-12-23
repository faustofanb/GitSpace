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
            ahead_behind: None,
            upstream_gone: false,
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

/// 优选提交允许无关未暂存修改和未跟踪文件，但仍须阻断已暂存条目、冲突与进行中操作。
#[test]
fn pick_allows_working_and_untracked_but_blocks_staged_and_conflict() -> Result<(), String> {
    let mut h = snapshot()?;
    let target = h.oid.clone().ok_or("对象")?;
    let pick_intent = Intent {
        action: GitAction::Pick,
        parameter: String::new(),
        commit: Some(target),
    };
    h.status.changes.push(Change {
        side: Side::Working,
        code: 'M',
        path: "dirty.txt".into(),
        previous: None,
    });
    h.status.changes.push(Change {
        side: Side::New,
        code: '?',
        path: "untracked.txt".into(),
        previous: None,
    });
    assert!(blockers(&h, &pick_intent).is_empty());

    h.status.changes.push(Change {
        side: Side::Index,
        code: 'M',
        path: "staged.txt".into(),
        previous: None,
    });
    assert!(!blockers(&h, &pick_intent).is_empty());

    h.status.changes.pop();
    h.status.changes.push(Change {
        side: Side::Conflict,
        code: 'U',
        path: "conflict.txt".into(),
        previous: None,
    });
    assert!(!blockers(&h, &pick_intent).is_empty());

    h.status.changes.pop();
    h.status.operation = Some("合并".into());
    assert!(!blockers(&h, &pick_intent).is_empty());
    Ok(())
}

/// 多分支并行与合并时，主干保持原分支色，次分支拥有独立颜色并在泳道左移时保持不串色。
#[test]
fn lanes_preserve_distinct_branch_colors_across_merges() -> Result<(), String> {
    let mk_oid = |ch: char| Oid::parse(&ch.to_string().repeat(40)).ok_or("对象");
    let c_merge = mk_oid('a')?;
    let c_main_1 = mk_oid('b')?;
    let c_feat_a = mk_oid('c')?;
    let c_feat_b = mk_oid('d')?;
    let c_base = mk_oid('e')?;
    let make = |oid: &Oid, parents: Vec<Oid>| Commit {
        oid: oid.clone(),
        parents,
        subject: String::new(),
        body: String::new(),
        author: String::new(),
        time: String::new(),
    };
    let graph = lanes(&[
        make(&c_merge, vec![c_main_1.clone(), c_feat_a.clone()]),
        make(&c_feat_a, vec![c_feat_b.clone()]),
        make(&c_main_1, vec![c_base.clone()]),
        make(&c_feat_b, vec![c_base.clone()]),
        make(&c_base, vec![]),
    ]);
    assert_eq!(graph.len(), 5);
    let main_color = graph[0].node_color;
    let feat_color = graph[0].parent_colors[1];
    assert_ne!(main_color % 8, feat_color % 8);
    // 次分支节点 c_feat_a 与 c_feat_b 均保持 feat_color
    assert_eq!(graph[1].node_color, feat_color);
    assert_eq!(graph[3].node_color, feat_color);
    // 主干 c_main_1 与共同基线 c_base 保持 main_color
    assert_eq!(graph[2].node_color, main_color);
    assert_eq!(graph[4].node_color, main_color);
    // 在 c_feat_a 行，主干泳道继续传递时保持 main_color
    assert_eq!(graph[1].continuing, vec![(0, 0)]);
    assert_eq!(graph[1].continuing_colors, vec![main_color]);
    // 在 c_main_1 行，次分支泳道继续传递时保持 feat_color
    assert_eq!(graph[2].continuing, vec![(1, 1)]);
    assert_eq!(graph[2].continuing_colors, vec![feat_color]);
    assert_eq!(graph[0].kind, NodeKind::Merge);
    assert_eq!(graph[1].kind, NodeKind::Regular);
    assert_eq!(graph[4].kind, NodeKind::Root);
    Ok(())
}

/// 增量 `GraphState::push_commits` 分批计算应与全量 `lanes()` 完全一致。
#[test]
fn graph_state_incremental_matches_full_lanes() -> Result<(), String> {
    let mk_oid = |ch: char| Oid::parse(&ch.to_string().repeat(40)).ok_or("对象");
    let c0 = mk_oid('a')?;
    let c1 = mk_oid('b')?;
    let c2 = mk_oid('c')?;
    let c3 = mk_oid('d')?;
    let c4 = mk_oid('e')?;
    let make = |oid: &Oid, parents: Vec<Oid>| Commit {
        oid: oid.clone(),
        parents,
        subject: String::new(),
        body: String::new(),
        author: String::new(),
        time: String::new(),
    };
    let all = vec![
        make(&c0, vec![c1.clone(), c2.clone()]),
        make(&c2, vec![c3.clone()]),
        make(&c1, vec![c4.clone()]),
        make(&c3, vec![c4.clone()]),
        make(&c4, vec![]),
    ];
    let full = lanes(&all);
    let mut state = GraphState::new();
    let mut inc = state.push_commits(&all[..2]);
    inc.extend(state.push_commits(&all[2..]));
    assert_eq!(inc, full);
    assert!(state.max_lane() >= 2);
    Ok(())
}

/// 超过 64 条活跃并行泳道时不塌陷为空列表，超出硬上限后仅折叠新增远端泳道。
#[test]
fn graph_state_handles_wide_graphs_without_cliff() -> Result<(), String> {
    let make_oid = |n: usize| -> Result<Oid, String> {
        Oid::parse(&format!("{:040x}", n + 1)).ok_or_else(|| "对象".into())
    };
    let tip = make_oid(0)?;
    let mut parents = Vec::new();
    for i in 1..=70 {
        parents.push(make_oid(i)?);
    }
    let commits = vec![
        Commit {
            oid: tip,
            parents: parents.clone(),
            subject: String::new(),
            body: String::new(),
            author: String::new(),
            time: String::new(),
        },
        Commit {
            oid: parents[0].clone(),
            parents: vec![],
            subject: String::new(),
            body: String::new(),
            author: String::new(),
            time: String::new(),
        },
    ];
    let graph = lanes(&commits);
    assert_eq!(graph.len(), 2);
    assert_eq!(graph[0].kind, NodeKind::Merge);
    assert!(!graph[0].overflowed);
    assert_eq!(graph[1].kind, NodeKind::Root);

    // 超过 MAX_TRACKED_LANES (128) 时依然保留所有行并标记 overflowed
    let mut huge_parents = Vec::new();
    for i in 1..=140 {
        huge_parents.push(make_oid(i)?);
    }
    let huge = vec![Commit {
        oid: make_oid(0)?,
        parents: huge_parents,
        subject: String::new(),
        body: String::new(),
        author: String::new(),
        time: String::new(),
    }];
    let huge_graph = lanes(&huge);
    assert_eq!(huge_graph.len(), 1);
    assert!(huge_graph[0].overflowed);
    Ok(())
}

/// 过滤子图连接应区分直接父子（实线）与跨越隐藏提交（虚线）。
#[test]
fn filtered_lanes_distinguish_direct_and_skipped_links() -> Result<(), String> {
    let mk_oid = |ch: char| Oid::parse(&ch.to_string().repeat(40)).ok_or("对象");
    let a = mk_oid('a')?;
    let b = mk_oid('b')?;
    let c = mk_oid('c')?;
    let make = |oid: &Oid, parents: Vec<Oid>| Commit {
        oid: oid.clone(),
        parents,
        subject: String::new(),
        body: String::new(),
        author: String::new(),
        time: String::new(),
    };
    let commits = vec![
        make(&a, vec![b.clone()]),
        make(&b, vec![c.clone()]),
        make(&c, vec![]),
    ];
    let graph = lanes(&commits);
    let skipped = filtered_lanes(&commits, &[0, 2], &graph);
    assert_eq!(skipped.len(), 2);
    assert!(!skipped[0].down_direct);
    assert!(skipped[0].down_dashed);
    assert!(skipped[1].up_dashed);
    assert!(!skipped[1].down_dashed);
    assert_eq!(skipped[1].kind, NodeKind::Root);

    let direct = filtered_lanes(&commits, &[0, 1], &graph);
    assert!(direct[0].down_direct);
    assert!(!direct[0].down_dashed);
    assert!(!direct[1].up_dashed);
    Ok(())
}

/// 工作树路径须先去空白再校验相对路径，且泳道最大宽度须覆盖续连与新建父泳道。
#[test]
fn worktree_add_trims_leading_whitespace_and_max_lane_tracks_active_width() -> Result<(), String> {
    let mk_oid = |ch: char| Oid::parse(&ch.to_string().repeat(40)).ok_or("对象");
    let c0 = mk_oid('a')?;
    let c1 = mk_oid('b')?;
    let c2 = mk_oid('c')?;
    let mut state = GraphState::new();
    let rows = state.push_commits(&[Commit {
        oid: c0,
        parents: vec![c1, c2],
        subject: String::new(),
        body: String::new(),
        author: String::new(),
        time: String::new(),
    }]);
    assert_eq!(rows.len(), 1);
    assert!(state.max_lane() >= 2);

    let history = snapshot()?;
    let intent = Intent {
        action: GitAction::WorktreeAdd,
        parameter: " /tmp/escape|feat/x".into(),
        commit: None,
    };
    let reasons = blockers(&history, &intent);
    assert!(!reasons.is_empty());
    let dot_git = Intent {
        action: GitAction::WorktreeAdd,
        parameter: " .git/escape|feat/y".into(),
        commit: None,
    };
    assert!(!blockers(&history, &dot_git).is_empty());
    Ok(())
}
