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
        "refs/heads/team/main\0{a}\0commit\0\0\0refs/remotes/team/main\0\nrefs/tags/v1\0{b}\0tag\0{a}\0commit\0\0\n"
    );
    let refs = references(data.as_bytes())?;
    assert_eq!(refs[0].short(), "team/main");
    assert_eq!(refs[1].commit, Oid::parse(&a));
    assert_eq!(refs[1].oid.as_str(), b);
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
