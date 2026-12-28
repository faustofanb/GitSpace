//! Git 视图页签分组、工作树定位与筛选单元测试。

use super::*;
/// 统计完整成对的 Git 冲突块数量（兼容标准二路与 diff3 三路标记）。
#[cfg(test)]
fn count_conflict_blocks(text: &str) -> usize {
    gitspace_domain::review::parse_conflict_hunks(text).len()
}

/// 模拟筛选与暂存结果回流，不启动桌面或触碰实际 Git 索引。
#[::core::prelude::v1::test]
fn filtered_review_keeps_hidden_files_out_of_index_and_navigation() {
    use gitspace_domain::history::ReviewFilter;
    let change = |side, path: &str| Change {
        side,
        code: 'M',
        path: PathBuf::from(path),
        previous: None,
    };
    let files = [
        change(Side::Index, "src/a.rs"),
        change(Side::Working, "tests/file.rs"),
        change(Side::New, "src/b.rs"),
        change(Side::Working, "build/out.js"),
        change(Side::Conflict, "source.rs"),
    ];
    let visible: Vec<_> = files
        .iter()
        .enumerate()
        .filter(|(_, c)| ReviewFilter::WithoutTests.includes(&c.path))
        .map(|(i, _)| i)
        .collect();
    let generated = vec!["build/out.js".to_owned()];
    assert_eq!(
        filtered_index_paths(&files, &visible, true, &generated),
        vec![PathBuf::from("src/b.rs")]
    );
    assert_eq!(
        filtered_index_paths(&files, &visible, false, &generated),
        vec![PathBuf::from("src/a.rs")]
    );
    assert_eq!(
        next_review_row(&files, &visible, 1, Some(false), Some(&files[0])),
        Some(2)
    );
    assert_eq!(
        next_review_row(&files, &[0], 1, Some(false), Some(&files[0])),
        Some(0)
    );
    assert_eq!(next_review_row(&files, &[], 0, None, None), None);
}

/// 验证冲突块计数、批量解决（含 diff3 与未闭合块保护）及环绕定位。
#[::core::prelude::v1::test]
fn conflict_marker_helpers_handle_standard_diff3_and_unclosed() {
    let sample = "head\n<<<<<<< HEAD\nours\n||||||| base\nold\n=======\ntheirs\n>>>>>>> topic\nmid\n<<<<<<< HEAD\na\n=======\nb\n>>>>>>> feat\ntail\n";
    assert!(has_conflict_markers(sample));
    assert_eq!(count_conflict_blocks(sample), 2);
    assert_eq!(next_conflict_line(sample, 0), Some(2));
    assert_eq!(next_conflict_line(sample, 2), Some(10));
    assert_eq!(next_conflict_line(sample, 10), Some(2));

    let ours = resolve_conflict_markers(sample, ConflictBatchMode::Ours);
    assert_eq!(ours, "head\nours\nmid\na\ntail\n");
    assert!(!has_conflict_markers(&ours));

    let theirs = resolve_conflict_markers(sample, ConflictBatchMode::Theirs);
    assert_eq!(theirs, "head\ntheirs\nmid\nb\ntail\n");

    let both = resolve_conflict_markers(sample, ConflictBatchMode::Both);
    assert_eq!(both, "head\nours\ntheirs\nmid\na\nb\ntail\n");

    let unclosed = "top\n<<<<<<< HEAD\nkeep me\n";
    assert_eq!(
        resolve_conflict_markers(unclosed, ConflictBatchMode::Ours),
        unclosed
    );
}

fn test_checkout(rel: &str, primary: bool) -> CheckoutIdentity {
    let ws = gitspace_domain::WorkspaceKey::fresh();
    let common_path = PathBuf::from(format!("/tmp/ws-demo/.git/{rel}"));
    let git_dir = if primary {
        common_path.clone()
    } else {
        PathBuf::from(format!("/tmp/ws-demo/.git/worktrees/{rel}"))
    };
    CheckoutIdentity {
        repo: gitspace_domain::RepoKey {
            workspace: ws,
            common: gitspace_domain::DirectoryIdentity {
                path: common_path,
                inode: 1,
                created: None,
            },
        },
        git_dir,
        relative_path: PathBuf::from(rel),
    }
}

/// 验证同需求工作树自动插入到既有页签组末尾，并且只有 ≥2 成员时才成组。
#[::core::prelude::v1::test]
fn git_tab_grouping_inserts_adjacent_and_dissolves_singletons() {
    let req_map = |co: &CheckoutIdentity| -> Option<(String, String)> {
        let s = co.relative_path.display().to_string();
        if s.contains("REQ-20261222-001") {
            Some(("REQ-20261222-001".to_owned(), "联调".to_owned()))
        } else if s.contains("REQ-20261222-002") {
            Some(("REQ-20261222-002".to_owned(), "单仓".to_owned()))
        } else {
            None
        }
    };
    let a1 = test_checkout(".worktrees/REQ-20261222-001__联调/repo-a", false);
    let primary = test_checkout("repo-main", true);
    let a2 = test_checkout(".worktrees/REQ-20261222-001__联调/repo-b", false);
    let b1 = test_checkout(".worktrees/REQ-20261222-002__单仓/repo-c", false);

    let mut tabs = vec![];
    insert_tab_grouped(&mut tabs, a1.clone(), |c| req_map(c).map(|(id, _)| id));
    insert_tab_grouped(&mut tabs, primary.clone(), |c| req_map(c).map(|(id, _)| id));
    insert_tab_grouped(&mut tabs, a2.clone(), |c| req_map(c).map(|(id, _)| id));
    insert_tab_grouped(&mut tabs, b1.clone(), |c| req_map(c).map(|(id, _)| id));
    // a2 应紧跟在 a1 后面，位于 primary 之前。
    assert_eq!(tabs, vec![a1.clone(), a2.clone(), primary, b1]);

    let items = plan_tab_strip(&tabs, req_map);
    assert_eq!(
        items,
        vec![
            TabStripItem::Group {
                req_id: "REQ-20261222-001".to_owned(),
                title: "联调".to_owned(),
                members: vec![0, 1],
            },
            TabStripItem::Standalone(2),
            TabStripItem::Standalone(3),
        ]
    );

    // 移除 a2 后，REQ-20261222-001 只剩 1 个成员，应自动退回独立页签。
    tabs.retain(|t| t != &a2);
    let items_after = plan_tab_strip(&tabs, req_map);
    assert_eq!(
        items_after,
        vec![
            TabStripItem::Standalone(0),
            TabStripItem::Standalone(1),
            TabStripItem::Standalone(2),
        ]
    );
}

/// 验证页签组短标题与颜色映射稳定且处理空标题回退。
#[::core::prelude::v1::test]
fn short_req_group_label_and_color_index() {
    assert_eq!(
        short_req_group_label("REQ-20261222-006", "工艺卡补选"),
        "#006 工艺卡补选"
    );
    assert_eq!(
        short_req_group_label("REQ-20261222-006", "   "),
        "REQ-20261222-006"
    );
    assert!(req_group_color_index("REQ-20261222-006") < 6);
    assert_eq!(
        req_group_color_index("REQ-20261222-006"),
        req_group_color_index("REQ-20261222-006")
    );
}

/// 验证刷新信号仓库提示能匹配主仓相对路径、工作树末段名与绝对路径。
#[::core::prelude::v1::test]
fn checkout_matches_hint_handles_rel_short_and_abs_paths() {
    let wt = test_checkout(".worktrees/REQ-20261222-001__demo/app", false);
    assert!(checkout_matches_hint(
        &wt,
        ".worktrees/REQ-20261222-001__demo/app"
    ));
    assert!(checkout_matches_hint(&wt, "app"));
    assert!(!checkout_matches_hint(&wt, "other-repo"));
    let primary = test_checkout("backend", true);
    assert!(checkout_matches_hint(&primary, "backend"));
    assert!(checkout_matches_hint(&primary, "backend/"));
}

/// 验证多仓并发 AI 提交说明任务的胶囊文案与状态流转隔离。
#[::core::prelude::v1::test]
fn ai_commit_jobs_track_concurrent_repos_and_labels() {
    let mut jobs = BTreeMap::new();
    assert_eq!(format_running_ai_commit_label(&jobs), None);

    jobs.insert(
        PathBuf::from("/tmp/repo-a/.git"),
        AiCommitJobState::Running {
            job_id: 1,
            repo_label: "repo-a".to_owned(),
            cancel: gitspace_workspace::CancelToken::new(),
            stream_preview: Arc::new(std::sync::Mutex::new(String::new())),
        },
    );
    assert_eq!(
        format_running_ai_commit_label(&jobs).as_deref(),
        Some("AI 生成提交说明 · repo-a")
    );

    jobs.insert(
        PathBuf::from("/tmp/repo-b/.git"),
        AiCommitJobState::Ready {
            agent_name: "demo".to_owned(),
            message: "feat: demo".to_owned(),
        },
    );
    // Ready 状态不计入正在运行个数。
    assert_eq!(
        format_running_ai_commit_label(&jobs).as_deref(),
        Some("AI 生成提交说明 · repo-a")
    );

    jobs.insert(
        PathBuf::from("/tmp/repo-c/.git"),
        AiCommitJobState::Running {
            job_id: 2,
            repo_label: "repo-c".to_owned(),
            cancel: gitspace_workspace::CancelToken::new(),
            stream_preview: Arc::new(std::sync::Mutex::new(String::new())),
        },
    );
    assert_eq!(
        format_running_ai_commit_label(&jobs).as_deref(),
        Some("AI 生成提交说明 (2 个仓库)")
    );
}

/// 验证工作树最新提交解析覆盖本地分支、未提交分支、游离提交与无头记录。
#[::core::prelude::v1::test]
fn resolve_worktree_tip_handles_branch_detached_and_unborn() {
    let sha_main = "1111111111111111111111111111111111111111";
    let sha_det = "2222222222222222222222222222222222222222";
    let oid_main = Oid::parse(sha_main);
    let oid_det = Oid::parse(sha_det);
    assert!(oid_main.is_some() && oid_det.is_some());
    let refs_list = vec![gitspace_domain::history::Reference {
        name: "refs/heads/main".to_owned(),
        oid: oid_main.clone().unwrap_or_else(Oid::uncommitted),
        commit: oid_main.clone(),
        upstream: None,
        symbolic: None,
        ahead_behind: None,
        upstream_gone: false,
    }];
    let branch_head = gitspace_domain::Head::Branch("main".to_owned());
    assert_eq!(
        refs::resolve_worktree_tip(Some(&branch_head), &refs_list),
        (oid_main, Some("refs/heads/main".to_owned()))
    );
    let unborn_head = gitspace_domain::Head::Branch("unborn".to_owned());
    assert_eq!(
        refs::resolve_worktree_tip(Some(&unborn_head), &refs_list),
        (None, Some("refs/heads/unborn".to_owned()))
    );
    let detached_head = gitspace_domain::Head::Detached(sha_det.to_owned());
    assert_eq!(
        refs::resolve_worktree_tip(Some(&detached_head), &refs_list),
        (oid_det, None)
    );
    assert_eq!(refs::resolve_worktree_tip(None, &refs_list), (None, None));
}

/// 验证当前历史查询范围判定覆盖全选、黑名单、白名单以及储藏/引用日志选择器。
#[::core::prelude::v1::test]
fn ref_included_in_query_handles_all_blacklist_whitelist_and_stash() {
    let co = test_checkout("repo-a", true);
    let oid =
        Oid::parse("3333333333333333333333333333333333333333").unwrap_or_else(Oid::uncommitted);
    let q_all = Query::new(co.clone());
    assert!(refs::ref_included_in_query("refs/heads/main", &q_all));
    assert!(!refs::ref_included_in_query("stash@{0}", &q_all));

    let mut q_black = Query::new(co.clone());
    q_black
        .excluded_ref_names
        .insert("refs/heads/tmp/".to_owned());
    q_black
        .excluded_ref_names
        .insert("refs/heads/old".to_owned());
    assert!(!refs::ref_included_in_query("refs/heads/tmp/a", &q_black));
    assert!(!refs::ref_included_in_query("refs/heads/old", &q_black));
    assert!(refs::ref_included_in_query("refs/heads/main", &q_black));
    assert!(!refs::ref_included_in_query("HEAD@{1}", &q_black));

    let mut q_white = Query::new(co);
    q_white.anchors.push(Anchor {
        name: "refs/heads/dev".to_owned(),
        oid: oid.clone(),
    });
    q_white.anchors.push(Anchor {
        name: "stash@{0}".to_owned(),
        oid,
    });
    assert!(refs::ref_included_in_query("refs/heads/dev", &q_white));
    assert!(!refs::ref_included_in_query("refs/heads/main", &q_white));
    assert!(refs::ref_included_in_query("stash@{0}", &q_white));
    assert!(!refs::ref_included_in_query("stash@{1}", &q_white));
}

/// 验证主仓键解析支持直匹配、工作树公共目录路径、同工作区非零 inode 及跨工作区隔离。
#[::core::prelude::v1::test]
fn resolve_primary_repo_rel_matches_path_inode_and_workspace_boundary() {
    let ws = gitspace_domain::WorkspaceKey::fresh();
    let other_ws = gitspace_domain::WorkspaceKey::fresh();
    let primary = CheckoutIdentity {
        repo: gitspace_domain::RepoKey {
            workspace: ws,
            common: gitspace_domain::DirectoryIdentity {
                path: PathBuf::from("/tmp/ws-demo/repo-a/.git"),
                inode: 42,
                created: None,
            },
        },
        git_dir: PathBuf::from("/tmp/ws-demo/repo-a/.git"),
        relative_path: PathBuf::from("repo-a"),
    };
    let repos = [primary.clone()];

    // 主仓直匹配
    assert_eq!(resolve_primary_repo_rel(&repos, &primary), "repo-a");

    // 工作树按公共目录路径匹配（即便 inode 为 0）
    let mut wt_by_path = primary.clone();
    wt_by_path.git_dir = PathBuf::from("/tmp/ws-demo/repo-a/.git/worktrees/wt-a");
    wt_by_path.relative_path = PathBuf::from(".worktrees/REQ-001/wt-a");
    wt_by_path.repo.common.inode = 0;
    assert_eq!(resolve_primary_repo_rel(&repos, &wt_by_path), "repo-a");

    // 符号链接导致公共目录路径不同但同工作区非零 inode 一致
    let mut wt_by_inode = primary.clone();
    wt_by_inode.git_dir = PathBuf::from("/tmp/ws-link/repo-a/.git/worktrees/wt-b");
    wt_by_inode.relative_path = PathBuf::from(".worktrees/REQ-001/wt-b");
    wt_by_inode.repo.common.path = PathBuf::from("/tmp/ws-link/repo-a/.git");
    assert_eq!(resolve_primary_repo_rel(&repos, &wt_by_inode), "repo-a");

    // 跨工作区相同 inode 严禁串配，回退到自身相对路径
    let mut other_ws_co = wt_by_inode;
    other_ws_co.repo.workspace = other_ws;
    assert_eq!(
        resolve_primary_repo_rel(&repos, &other_ws_co),
        ".worktrees/REQ-001/wt-b"
    );

    // 未登记且路径与 inode 均不匹配时回退自身相对路径
    let unknown = CheckoutIdentity {
        repo: gitspace_domain::RepoKey {
            workspace: ws,
            common: gitspace_domain::DirectoryIdentity {
                path: PathBuf::from("/tmp/ws-demo/repo-b/.git"),
                inode: 99,
                created: None,
            },
        },
        git_dir: PathBuf::from("/tmp/ws-demo/repo-b/.git"),
        relative_path: PathBuf::from("repo-b"),
    };
    assert_eq!(resolve_primary_repo_rel(&repos, &unknown), "repo-b");
}

/// 校验关闭标签页守卫在 `running_job`（含 CI/CD 运行中）为真时报告硬阻断。
#[::core::prelude::v1::test]
fn close_guards_reports_hard_block_for_running_job_or_write() {
    let clean = CloseGuards::default();
    assert!(clean.is_clean());
    assert!(!clean.has_hard_block());

    let running = CloseGuards {
        running_job: true,
        ..CloseGuards::default()
    };
    assert!(!running.is_clean());
    assert!(running.has_hard_block());

    let writing = CloseGuards {
        writing: Some("保存策略"),
        ..CloseGuards::default()
    };
    assert!(writing.has_hard_block());
}

/// 校验纯新增/纯删除 hunk 标题锚定前一条上下文行号，不再错误显示 `-0,0` / `+0,0`。
#[::core::prelude::v1::test]
fn format_hunk_header_anchors_pure_insertion_and_deletion() {
    use gitspace_domain::review::Line;
    let lines = vec![
        Line {
            old: Some(220),
            new: Some(220),
            text: "ctx".into(),
            hunk: None,
        },
        Line {
            old: None,
            new: Some(221),
            text: "added".into(),
            hunk: Some(0),
        },
        Line {
            old: Some(221),
            new: Some(222),
            text: "after".into(),
            hunk: None,
        },
        Line {
            old: Some(222),
            new: None,
            text: "removed".into(),
            hunk: Some(1),
        },
    ];
    assert_eq!(
        diff::format_hunk_header(&lines, 0),
        ("@@ -220,0 +221,1 @@".into(), 1, 0)
    );
    assert_eq!(
        diff::format_hunk_header(&lines, 1),
        ("@@ -222,1 +222,0 @@".into(), 0, 1)
    );
}
