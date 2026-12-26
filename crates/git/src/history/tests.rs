//! 机器输出协议用合成字节验证，不创建或调用外部 Git 仓库。

use super::*;

/// 双区修改保留两行，空格与换行不破坏 NUL 文件名；重命名原路径独立。
#[test]
fn two_sides_rename_and_conflict_are_distinct() -> io::Result<()> {
    let data = concat!(
        "# branch.upstream upstream/topic\0# branch.ab +2 -3\0",
        "1 MM N... 100644 100644 100644 aa bb 路径 带空格\n文件\0",
        "2 R. N... 100644 100644 100644 aa bb R100 新文件\0原文件\0",
        "u UU N... 100644 100644 100644 100644 aa bb cc 冲突\0? 未跟踪\0"
    );
    let s = status(data.as_bytes())?;
    assert_eq!(s.ahead_behind, Some((2, 3)));
    assert_eq!(s.changes.len(), 5);
    assert_eq!(s.changes[0].side, Side::Index);
    assert_eq!(s.changes[1].side, Side::Working);
    assert_eq!(s.changes[1].path, Path::new("路径 带空格\n文件"));
    assert_eq!(s.changes[2].previous.as_deref(), Some(Path::new("原文件")));
    assert_eq!(s.changes[3].side, Side::Conflict);
    assert_eq!(s.changes[4].side, Side::New);
    Ok(())
}

/// 不完整协议与越界路径不得退回损失式文件读取。
#[test]
fn incomplete_or_escaping_output_fails_closed() {
    for data in [
        "? ../bad\0",
        "? .git/config\0",
        "? /tmp/out\0",
        "? missing",
        "2 R. N... x x x x x R100 new\0",
        "u UU\0",
    ] {
        assert!(status(data.as_bytes()).is_err());
    }
    assert!(commits(b"missing\0").is_err());
    assert!(Oid::parse("-x").is_none());
    assert!(Oid::parse(&"0".repeat(40)).is_none());
    assert!(Oid::parse(&"a".repeat(64)).is_some());
}

/// 标签对象和提交对象分开。分支名多段，日志使用真实对象 ID。
#[test]
fn annotated_tags_and_log_targets() -> io::Result<()> {
    let a = "a".repeat(40);
    let b = "b".repeat(40);
    let data = format!(
        "refs/heads/team/main\0{a}\0commit\0\0\0refs/remotes/team/main\0\0ahead 2, behind 1\nrefs/tags/v1\0{b}\0tag\0{a}\0commit\0\0\0\n"
    );
    let refs = references(data.as_bytes())?;
    assert_eq!(refs[0].short(), "team/main");
    assert_eq!(refs[0].ahead_behind, Some((2, 1)));
    assert!(!refs[0].upstream_gone);
    assert_eq!(refs[1].commit, Oid::parse(&a));
    assert_eq!(refs[1].oid.as_str(), b);
    assert_eq!(refs[1].ahead_behind, None);
    let log = log_entries(format!("{b}\0stash@{{0}}\0time\0工作说明\0").as_bytes())?;
    assert_eq!(log[0].selector, "stash@{0}");
    assert_eq!(log[0].oid.as_str(), b);
    Ok(())
}

/// 两父节点的提交图先分叉，祖先重合时归并，初始提交没有伪造的父对象。
#[test]
fn commit_graph_connects_shared_parents() -> io::Result<()> {
    let a = "a".repeat(40);
    let b = "b".repeat(40);
    let c = "c".repeat(40);
    let data = format!(
        "{a}\0{b} {c}\0作者\0time\0merge\0{b}\0{c}\0作者\0time\0second\0{c}\0\0作者\0time\0first\0"
    );
    let commits = commits(data.as_bytes())?;
    let graph = lanes(&commits);
    assert_eq!(graph[0].parents, [0, 1]);
    assert_eq!(graph[1].continuing, [(1, 0)]);
    assert!(graph[2].parents.is_empty());
    assert_eq!(
        pair(&commits[0], 1)?,
        Side::Commit {
            parent: Some(commits[2].oid.clone()),
            oid: commits[0].oid.clone()
        }
    );
    assert!(pair(&commits[0], 2).is_err());
    Ok(())
}

/// 行作者协议以完整对象和目标行号定位，缩进的正文即使形似元信息也保留原归属。
#[test]
fn origin_rows_preserve_positions() -> io::Result<()> {
    let id = "b".repeat(40);
    let data = format!(
        "{id} 5 1 2\nauthor 甲\nsummary 首次引入\n\tauthor 乙\n{id} 6 2\nauthor 甲\n\t正文\n"
    );
    let lines = parse_origins(data.as_bytes())?;
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].author, "甲");
    assert_eq!(lines[0].subject, "首次引入");
    assert!(parse_origins(data.replace("6 2", "6 3").as_bytes()).is_err());
    assert!(parse_origins(data.trim_end().as_bytes()).is_err());
    Ok(())
}

/// 哈希形状的文件名不能被解释为下一条提交。增删行搜索仅收录有匹配路径的记录。
#[test]
fn history_matches_respect_nul_boundaries() -> io::Result<()> {
    let a = "a".repeat(40);
    let b = "b".repeat(40);
    let data = format!("\0{a}\0\nsrc/文件\nA.rs\0{b}\0\0{b}\0\ntests/B.rs\0");
    let paths = search_records(data.as_bytes(), HistorySearch::Path, "文件")?;
    assert_eq!(paths.len(), 1);
    assert!(paths.iter().any(|id| id.as_str() == a));
    assert_eq!(
        search_records(data.as_bytes(), HistorySearch::Delta, "x")?.len(),
        2
    );
    assert!(search_records(b"file\0", HistorySearch::Path, "file").is_err());
    Ok(())
}

/// 行来源应解析 `author-time`/`author-tz` 日期，并对全 0 未提交行给出明确标识。
#[test]
fn parse_origins_formats_date_and_uncommitted_lines() -> io::Result<()> {
    let id = "c".repeat(40);
    let zero = "0".repeat(40);
    let data = format!(
        "{id} 1 1 1\nauthor Alice\nauthor-time 1700000000\nauthor-tz +0800\nsummary init\n\tlet x = 1;\n{zero} 2 2 1\nauthor Not Committed Yet\nauthor-time 1700000100\nauthor-tz +0000\nsummary WIP\n\tlet y = 2;\n"
    );
    let rows = parse_origins(data.as_bytes())?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].author, "Alice");
    assert_eq!(rows[0].time, "2023-11-15");
    assert!(!rows[0].is_uncommitted());
    assert!(rows[1].is_uncommitted());
    assert_eq!(rows[1].author, "未提交");
    assert!(rows[1].time.is_empty());
    Ok(())
}

/// 在临时仓库验证工作区 Blame、暂存区 Blame 与 `--follow` 文件提交历史。
#[test]
fn file_history_and_working_index_blame_work_on_temp_repo() -> io::Result<()> {
    use std::process::Command;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "gitspace-blame-hist-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root)?;
    let run_git = |args: &[&str]| -> io::Result<()> {
        let ok = Command::new("git")
            .current_dir(&root)
            .args(args)
            .status()?
            .success();
        if !ok {
            return Err(io::Error::other(format!("git {:?} failed", args)));
        }
        Ok(())
    };
    let res = (|| -> io::Result<()> {
        run_git(&["init", "-b", "main"])?;
        run_git(&["config", "user.name", "Tester"])?;
        run_git(&["config", "user.email", "tester@example.invalid"])?;
        std::fs::write(root.join("a.txt"), "line1\nline2\n")?;
        run_git(&["add", "a.txt"])?;
        run_git(&["commit", "-m", "initial commit"])?;
        run_git(&["mv", "a.txt", "b.txt"])?;
        run_git(&["commit", "-m", "rename a to b"])?;

        // 1. `--follow` 文件历史应追踪重命名拿到 2 笔提交
        let hist = file_history_cancellable(&root, Path::new("b.txt"), 50, None)?;
        assert_eq!(hist.len(), 2);
        assert_eq!(hist[0].subject, "rename a to b");
        assert_eq!(hist[1].subject, "initial commit");

        // 2. 工作区 Blame 识别未提交新增行
        std::fs::write(root.join("b.txt"), "line1\nline2\nworking\n")?;
        let wb = origins_working_cancellable(&root, Path::new("b.txt"), None)?;
        assert_eq!(wb.len(), 3);
        assert!(!wb[0].is_uncommitted());
        assert!(wb[2].is_uncommitted());

        // 3. 暂存区 Blame 识别已暂存但未提交的修改行
        std::fs::write(root.join("b.txt"), "line1\nline2\nstaged\n")?;
        run_git(&["add", "b.txt"])?;
        let ib = origins_index_cancellable(&root, Path::new("b.txt"), None)?;
        assert_eq!(ib.len(), 3);
        assert!(!ib[0].is_uncommitted());
        assert!(ib[2].is_uncommitted());
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&root);
    res
}

#[test]
fn split_commit_message_preserves_multiline_body() {
    let (subj, body) =
        split_commit_message("feat: 标题行\n\n第一段说明\n  缩进行\n\n第二段说明\n\n");
    assert_eq!(subj, "feat: 标题行");
    assert_eq!(body, "第一段说明\n  缩进行\n\n第二段说明");

    let (subj2, body2) =
        split_commit_message("  \r\nfix: CRLF 标题\r\n\r\n正文第一行\r\n正文第二行\r\n");
    assert_eq!(subj2, "fix: CRLF 标题");
    assert_eq!(body2, "正文第一行\n正文第二行");

    let (subj3, body3) = split_commit_message("chore: 单行提交\n");
    assert_eq!(subj3, "chore: 单行提交");
    assert!(body3.is_empty());
}

#[test]
fn parse_upstream_track_covers_all_states() {
    assert_eq!(parse_upstream_track(false, "ahead 1"), (None, false));
    assert_eq!(parse_upstream_track(true, ""), (Some((0, 0)), false));
    assert_eq!(parse_upstream_track(true, "ahead 3"), (Some((3, 0)), false));
    assert_eq!(
        parse_upstream_track(true, "behind 2"),
        (Some((0, 2)), false)
    );
    assert_eq!(
        parse_upstream_track(true, "ahead 3, behind 2"),
        (Some((3, 2)), false)
    );
    assert_eq!(parse_upstream_track(true, "gone"), (None, true));
}

#[test]
fn diff_numstat_and_commit_context_on_temp_repo() -> io::Result<()> {
    use std::process::Command;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "gitspace-numstat-ctx-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root)?;
    let res = (|| -> io::Result<()> {
        let run_git = |args: &[&str]| -> io::Result<()> {
            let ok = Command::new("git")
                .current_dir(&root)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Tester")
                .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
                .env("GIT_COMMITTER_NAME", "Tester")
                .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
                .status()?
                .success();
            if !ok {
                return Err(io::Error::other(format!("git {args:?} failed")));
            }
            Ok(())
        };
        run_git(&["init", "-b", "main"])?;
        std::fs::write(root.join("old name.txt"), "line1\nline2\n")?;
        std::fs::write(root.join("bin.dat"), [0u8, 1, 2, 3])?;
        run_git(&["add", "."])?;
        run_git(&["commit", "-m", "feat: initial"])?;

        // 暂存重命名 + 新增文本 + 二进制修改
        run_git(&["mv", "old name.txt", "new name.txt"])?;
        std::fs::write(root.join("added.txt"), "hello\nworld\n")?;
        std::fs::write(root.join("bin.dat"), [0u8, 9, 8, 7, 6])?;
        run_git(&["add", "added.txt", "bin.dat"])?;

        let stats = diff_numstat(&root, true, None)?;
        assert!(stats.iter().any(|e| e.path == Path::new("new name.txt")));
        assert!(
            stats
                .iter()
                .any(|e| e.path == Path::new("added.txt") && e.added == Some(2) && !e.binary)
        );
        assert!(
            stats
                .iter()
                .any(|e| e.path == Path::new("bin.dat") && e.binary && e.added.is_none())
        );

        let ctx = read_commit_context(&root, 8, None)?;
        assert!(!ctx.staged_diff.is_empty());
        assert!(ctx.recent_subjects.iter().any(|s| s == "feat: initial"));
        assert_eq!(ctx.head_message, "feat: initial");
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&root);
    res
}

/// 在临时仓库验证全仓历史检索（说明、作者、路径、增删内容、前导短横线与条数截断）。
#[test]
fn search_full_cancellable_supports_all_modes_and_limit() -> io::Result<()> {
    use std::process::Command;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "gitspace-search-full-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root)?;
    let res = (|| -> io::Result<()> {
        let run_git = |args: &[&str], author: &str| -> io::Result<()> {
            let ok = Command::new("git")
                .current_dir(&root)
                .args(args)
                .env("GIT_AUTHOR_NAME", author)
                .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
                .env("GIT_COMMITTER_NAME", author)
                .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
                .status()?
                .success();
            if !ok {
                return Err(io::Error::other(format!("git {args:?} failed")));
            }
            Ok(())
        };
        run_git(&["init", "-b", "main"], "Alice")?;
        std::fs::write(root.join("alpha.rs"), "fn start() {}\n")?;
        run_git(&["add", "."], "Alice")?;
        run_git(&["commit", "-m", "feat: add alpha"], "Alice")?;

        std::fs::write(root.join("beta.txt"), "flag --special-token\n")?;
        run_git(&["add", "."], "Bob")?;
        run_git(&["commit", "-m", "fix: -dash-subject note"], "Bob")?;

        std::fs::write(root.join("gamma.md"), "docs\n")?;
        run_git(&["add", "."], "Alice")?;
        run_git(&["commit", "-m", "docs: gamma guide"], "Alice")?;

        // Message (with leading dash)
        let (msg_hits, trunc) = search_full_cancellable(
            &root,
            &[],
            FullHistorySearch::Message,
            "-dash-subject",
            50,
            None,
        )?;
        assert!(!trunc);
        assert_eq!(msg_hits.len(), 1);
        assert_eq!(msg_hits[0].subject, "fix: -dash-subject note");

        // Author + limit truncation
        let (alice_hits, trunc) =
            search_full_cancellable(&root, &[], FullHistorySearch::Author, "alice", 1, None)?;
        assert!(trunc);
        assert_eq!(alice_hits.len(), 1);
        assert_eq!(alice_hits[0].author, "Alice");

        // Path (case-insensitive substring)
        let (path_hits, trunc) =
            search_full_cancellable(&root, &[], FullHistorySearch::Path, "BETA", 50, None)?;
        assert!(!trunc);
        assert_eq!(path_hits.len(), 1);
        assert_eq!(path_hits[0].subject, "fix: -dash-subject note");

        // Delta (leading dash literal string)
        let (delta_hits, trunc) = search_full_cancellable(
            &root,
            &[],
            FullHistorySearch::Delta,
            "--special-token",
            50,
            None,
        )?;
        assert!(!trunc);
        assert_eq!(delta_hits.len(), 1);
        assert_eq!(delta_hits[0].subject, "fix: -dash-subject note");

        // Empty query returns immediately
        let (empty, trunc) =
            search_full_cancellable(&root, &[], FullHistorySearch::Message, "   ", 50, None)?;
        assert!(empty.is_empty());
        assert!(!trunc);
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&root);
    res
}

/// 验证第一父链提交枚举排除已合并的侧枝提交，且 `stash_show_stat` 正确解析含未跟踪文件的储藏列表。
#[test]
fn first_parent_commits_excludes_merged_side_branch_and_stash_show_works() -> io::Result<()> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root =
        std::env::temp_dir().join(format!("gitspace-fp-stash-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&root)?;
    let res = (|| -> io::Result<()> {
        let git = |args: &[&str]| -> io::Result<String> {
            let out = std::process::Command::new("git")
                .current_dir(&root)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Tester")
                .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
                .env("GIT_COMMITTER_NAME", "Tester")
                .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
                .output()?;
            if !out.status.success() {
                return Err(io::Error::other(format!("git {args:?} failed")));
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };
        let _ = git(&["init", "-b", "main"])?;
        std::fs::write(root.join("a.txt"), "base\n")?;
        let _ = git(&["add", "."])?;
        let _ = git(&["commit", "-m", "base"])?;
        let base_oid = Oid::parse(&git(&["rev-parse", "HEAD"])?)
            .ok_or_else(|| io::Error::other("bad base oid"))?;

        let _ = git(&["checkout", "-b", "side"])?;
        std::fs::write(root.join("side.txt"), "side\n")?;
        let _ = git(&["add", "."])?;
        let _ = git(&["commit", "-m", "side-only"])?;

        let _ = git(&["checkout", "main"])?;
        std::fs::write(root.join("main1.txt"), "m1\n")?;
        let _ = git(&["add", "."])?;
        let _ = git(&["commit", "-m", "main-1"])?;
        let _ = git(&["merge", "--no-ff", "-m", "merge-side", "side"])?;
        std::fs::write(root.join("main2.txt"), "m2\n")?;
        let _ = git(&["add", "."])?;
        let _ = git(&["commit", "-m", "main-2"])?;
        let head_oid = Oid::parse(&git(&["rev-parse", "HEAD"])?)
            .ok_or_else(|| io::Error::other("bad head oid"))?;

        let fp = first_parent_commits(&root, &base_oid, &head_oid, 32)?;
        let subjects: Vec<&str> = fp.iter().map(|(_, s)| s.as_str()).collect();
        assert_eq!(subjects, vec!["main-1", "merge-side", "main-2"]);

        std::fs::write(root.join("a.txt"), "edited\n")?;
        std::fs::write(root.join("untracked.txt"), "new\n")?;
        let _ = git(&["stash", "push", "-u", "-m", "preview-test"])?;
        let preview = stash_show_stat(&root, "stash@{0}")?;
        let paths: Vec<String> = preview
            .iter()
            .map(|c| c.path.display().to_string())
            .collect();
        assert!(paths.iter().any(|p| p == "a.txt"));
        assert!(paths.iter().any(|p| p == "untracked.txt"));
        assert!(stash_show_stat(&root, "HEAD").is_err());
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&root);
    res
}

/// 验证轻量引用映射、无提交图元数据读取、仅 HEAD 单笔提交读取与 `read_single_commit`。
#[test]
fn metadata_head_only_single_commit_and_ref_oids_work() -> io::Result<()> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base = std::env::temp_dir().join(format!(
        "gitspace-meta-head-single-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&base)?;
    let res = (|| -> io::Result<()> {
        let root = base.canonicalize()?;
        let git = |args: &[&str]| -> io::Result<String> {
            let out = std::process::Command::new("git")
                .current_dir(&root)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .output()?;
            if !out.status.success() {
                return Err(io::Error::other(format!(
                    "git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                )));
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };
        let _ = git(&["init", "-b", "main"])?;
        std::fs::write(root.join("a.txt"), "1\n")?;
        let _ = git(&["add", "."])?;
        let _ = git(&["commit", "-m", "first"])?;
        std::fs::write(root.join("a.txt"), "2\n")?;
        let _ = git(&["add", "."])?;
        let _ = git(&["commit", "-m", "second"])?;
        let head =
            Oid::parse(&git(&["rev-parse", "HEAD"])?).ok_or_else(|| io::Error::other("bad oid"))?;
        let git_dir = root.join(".git");
        let co = CheckoutIdentity {
            repo: gitspace_domain::RepoKey {
                workspace: gitspace_domain::WorkspaceKey::fresh(),
                common: gitspace_domain::DirectoryIdentity {
                    path: git_dir.clone(),
                    inode: 1,
                    created: None,
                },
            },
            git_dir: git_dir.clone(),
            relative_path: PathBuf::from("."),
        };
        let refs = current_ref_oids_cancellable(&root, &git_dir, None)?;
        assert_eq!(refs.get("refs/heads/main"), Some(&head));

        let meta = read_metadata_cancellable(&root, &co, std::slice::from_ref(&head), None)?;
        assert!(meta.commits.is_empty());
        assert!(!meta.has_more);
        assert_eq!(meta.oid.as_ref(), Some(&head));

        let head_only = read_head_commit_only(&root, &co, None)?;
        assert_eq!(head_only.commits.len(), 1);
        assert_eq!(head_only.commits[0].subject, "second");

        let single = read_single_commit(&root, &head)?;
        assert_eq!(single.as_ref().map(|c| c.subject.as_str()), Some("second"));
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&base);
    res
}
