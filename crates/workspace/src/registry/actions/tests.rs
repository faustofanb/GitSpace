//! 单仓动作、归属登记、冲突守卫与复合工作流单元测试。

use super::plan::verify_after;
use super::*;
/// 缺少后态或仍有冲突时，即便记录被标为 verified 也必须提示待核。
#[test]
fn recovery_requires_readback() {
    let stamp = Stamp {
        head: None,
        refs: Fingerprint::bytes(b"refs"),
        index: Fingerprint::bytes(b"index"),
        work: Fingerprint::bytes(b"work"),
        dirty: 0,
        conflict: false,
    };
    let mut record = Receipt {
        checkout: Fingerprint::bytes(b"checkout"),
        operation: Uuid::new_v4(),
        action: Fetch.key().into(),
        before: stamp.clone(),
        after: None,
        plan: Fingerprint::bytes(b"plan"),
        target: None,
        started: SystemTime::now(),
        state: "started".into(),
    };
    assert!(record.display().pending);
    record.state = "verified".into();
    assert!(record.display().pending);
    record.after = Some(Stamp {
        conflict: true,
        ..stamp.clone()
    });
    assert!(record.display().pending);
    record.after = Some(stamp);
    assert!(!record.display().pending);
}

/// 丢弃全部变更并拉取须清理工作区与未跟踪文件、保留忽略项并快进到远端；策略禁丢弃时必须拦截。
#[test]
fn discard_all_and_pull_clears_dirty_keeps_ignored_and_pulls() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let bare = temp.path().join("origin.git");
    let run_git = |cwd: &Path, args: &[&str]| -> io::Result<()> {
        let status = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!("git {args:?} failed: {status}")));
        }
        Ok(())
    };
    std::fs::create_dir_all(&bare)?;
    run_git(&bare, &["init", "--bare", "-b", "main"])?;

    let ws_root = temp.path().join("ws");
    let repo = ws_root.join("backend");
    std::fs::create_dir_all(&repo)?;
    run_git(
        temp.path(),
        &[
            "clone",
            &bare.display().to_string(),
            &repo.display().to_string(),
        ],
    )?;
    run_git(&repo, &["checkout", "-B", "main"])?;
    std::fs::write(repo.join(".gitignore"), "ignored.log\n")?;
    std::fs::write(repo.join("app.txt"), "v1\n")?;
    run_git(&repo, &["add", ".gitignore", "app.txt"])?;
    run_git(&repo, &["commit", "-m", "v1"])?;
    run_git(&repo, &["push", "-u", "origin", "main"])?;

    // 从另一克隆推送新提交到 origin/main
    let other = temp.path().join("other");
    run_git(
        temp.path(),
        &[
            "clone",
            &bare.display().to_string(),
            &other.display().to_string(),
        ],
    )?;
    std::fs::write(other.join("app.txt"), "v2\n")?;
    run_git(&other, &["add", "app.txt"])?;
    run_git(&other, &["commit", "-m", "v2"])?;
    run_git(&other, &["push", "origin", "main"])?;

    // 在本地仓登记真实 Workspace + CheckoutIdentity
    use crate::LocalRegistry;
    use gitspace_application::{
        Catalog, Registration, WorkspaceRef,
        policy::{confirm_policy, preview_policy},
    };
    use gitspace_domain::{CheckoutIdentity, RepoKey};
    use std::path::PathBuf;

    let db = LocalRegistry::at(temp.path().join("native"));
    db.initialize()?;
    let ws_id = crate::identity(&ws_root)?;
    let common_id = crate::identity(&repo.join(".git"))?;
    let git_dir = common_id.path.clone();
    let ws_key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
    let co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: common_id,
        },
        relative_path: PathBuf::from("backend"),
        git_dir,
    };
    let profile = Registration {
        workspace: WorkspaceRef {
            key: ws_key,
            root: ws_id,
            version: Uuid::new_v4(),
        },
        repositories: vec![co.clone()],
    };
    let catalog = Catalog {
        active: Some(ws_key),
        workspaces: vec![profile.workspace.clone()],
    };
    db.publish(&Catalog::default(), &catalog, Some(&profile))?;

    // 制造脏工作区：已修改 + 已暂存 + 未跟踪 + 忽略文件
    std::fs::write(repo.join("app.txt"), "dirty\n")?;
    std::fs::write(repo.join("staged.txt"), "staged\n")?;
    run_git(&repo, &["add", "staged.txt"])?;
    std::fs::write(repo.join("untracked.txt"), "tmp\n")?;
    std::fs::write(repo.join("ignored.log"), "keep-me\n")?;

    // 策略拒绝 DiscardFile 时必须阻止丢弃与拉取
    let denied_policy_raw =
        r#"{"schema_version":1,"workspace":{"git.actions":{"set":["fetch","pull"]}}}"#;
    std::fs::write(db.policy_path(ws_key), denied_policy_raw)?;
    let lw_denied = LocalWorkspace::new(db.clone(), catalog.clone());
    let preview = preview_policy(&db, &lw_denied, &catalog, Source::Draft)?;
    assert!(preview.can_apply());
    confirm_policy(&db, &lw_denied, preview)?;
    let Err(err) = lw_denied.discard_all_and_pull(&co, "origin", &[], 50) else {
        return Err(io::Error::other("策略禁止丢弃时必须拒绝执行"));
    };
    assert!(err.to_string().contains("策略不允许丢弃变更"));
    assert_eq!(std::fs::read_to_string(repo.join("app.txt"))?, "dirty\n");

    // 使用默认放行策略的独立登记库校验：未知远端须在丢弃前被拦截；
    // 本地裸路径远端须先完成安全丢弃（保留忽略文件），再进入 Pull 的严格远端地址校验。
    let db2 = LocalRegistry::at(temp.path().join("native-allow"));
    db2.initialize()?;
    db2.publish(&Catalog::default(), &catalog, Some(&profile))?;
    let lw = LocalWorkspace::new(db2, catalog);
    let Err(missing_err) = lw.discard_all_and_pull(&co, "missing-remote", &[], 50) else {
        return Err(io::Error::other("未知远端应在丢弃前被拦截"));
    };
    assert!(
        missing_err.to_string().contains("已登记"),
        "unexpected missing_err: {missing_err}"
    );
    assert_eq!(std::fs::read_to_string(repo.join("app.txt"))?, "dirty\n");

    let Err(url_err) = lw.discard_all_and_pull(&co, "origin", &[], 50) else {
        return Err(io::Error::other("本地裸路径远端应由 Pull 地址校验拦截"));
    };
    assert!(
        url_err
            .to_string()
            .contains("不支持或存在风险的远端地址格式"),
        "unexpected url_err: {url_err}"
    );
    assert_eq!(std::fs::read_to_string(repo.join("app.txt"))?, "v1\n");
    assert!(!repo.join("staged.txt").exists());
    assert!(!repo.join("untracked.txt").exists());
    assert_eq!(
        std::fs::read_to_string(repo.join("ignored.log"))?,
        "keep-me\n"
    );
    Ok(())
}

/// 工作区存在无关未暂存修改与未跟踪文件时，拣选提交须可通过完整审计预览与后态校验。
#[test]
fn pick_action_succeeds_and_verifies_with_unrelated_dirty_worktree() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let run_git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };

    let ws_root = temp.path().join("ws");
    let repo = ws_root.join("backend");
    std::fs::create_dir_all(&repo)?;
    run_git(&repo, &["init", "-b", "main"])?;
    run_git(&repo, &["config", "user.name", "test"])?;
    run_git(&repo, &["config", "user.email", "test@example.invalid"])?;
    std::fs::write(repo.join("base.txt"), "base\n")?;
    std::fs::write(repo.join("unrelated.txt"), "u1\n")?;
    run_git(&repo, &["add", "-A"])?;
    run_git(&repo, &["commit", "-m", "base"])?;

    run_git(&repo, &["checkout", "-b", "topic"])?;
    std::fs::write(repo.join("picked.txt"), "picked\n")?;
    run_git(&repo, &["add", "picked.txt"])?;
    run_git(&repo, &["commit", "-m", "add picked"])?;
    let pick_oid = Oid::parse(&run_git(&repo, &["rev-parse", "HEAD"])?)
        .ok_or_else(|| io::Error::other("bad oid"))?;

    run_git(&repo, &["checkout", "main"])?;
    std::fs::write(repo.join("unrelated.txt"), "u-dirty\n")?;
    std::fs::write(repo.join("note.tmp"), "untracked\n")?;

    use crate::LocalRegistry;
    use gitspace_application::{Catalog, Registration, WorkspaceRef};
    use gitspace_domain::{CheckoutIdentity, RepoKey};
    use std::path::PathBuf;

    let db = LocalRegistry::at(temp.path().join("native"));
    db.initialize()?;
    let ws_id = crate::identity(&ws_root)?;
    let common_id = crate::identity(&repo.join(".git"))?;
    let git_dir = common_id.path.clone();
    let ws_key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
    let co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: common_id,
        },
        relative_path: PathBuf::from("backend"),
        git_dir,
    };
    let profile = Registration {
        workspace: WorkspaceRef {
            key: ws_key,
            root: ws_id,
            version: Uuid::new_v4(),
        },
        repositories: vec![co.clone()],
    };
    let catalog = Catalog {
        active: Some(ws_key),
        workspaces: vec![profile.workspace.clone()],
    };
    db.publish(&Catalog::default(), &catalog, Some(&profile))?;

    let lw = LocalWorkspace::new(db, catalog);
    let shown = std::sync::Arc::new(lw.history_tips(&co, &[], 50)?);
    let plan = lw.prepare_action_tips(
        shown,
        vec![],
        50,
        Intent {
            action: Pick,
            parameter: String::new(),
            commit: Some(pick_oid),
        },
    )?;
    assert!(
        plan.preview().reasons.is_empty(),
        "unexpected blockers: {:?}",
        plan.preview().reasons
    );
    let msg = lw.execute_action(&plan)?;
    assert!(msg.contains("拣选提交"), "unexpected msg: {msg}");
    assert_eq!(
        std::fs::read_to_string(repo.join("picked.txt"))?,
        "picked\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("unrelated.txt"))?,
        "u-dirty\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("note.tmp"))?,
        "untracked\n"
    );
    Ok(())
}

#[test]
fn verify_after_pull_distinguishes_rebase_and_merge_and_plan_digest() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let run_git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };

    let ws_root = temp.path().join("ws");
    let bare = temp.path().join("origin.git");
    let repo = ws_root.join("app");
    std::fs::create_dir_all(&bare)?;
    std::fs::create_dir_all(&repo)?;
    run_git(&bare, &["init", "--bare", "-b", "main"])?;
    run_git(&repo, &["init", "-b", "main"])?;
    run_git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/org/app.git",
        ],
    )?;
    std::fs::write(repo.join("base.txt"), "base\n")?;
    run_git(&repo, &["add", "-A"])?;
    run_git(&repo, &["commit", "-m", "base"])?;
    let base_oid = run_git(&repo, &["rev-parse", "HEAD"])?;

    // 模拟远端提交 refs/remotes/origin/main
    run_git(&repo, &["checkout", "-b", "remote-tip"])?;
    std::fs::write(repo.join("remote.txt"), "r\n")?;
    run_git(&repo, &["add", "remote.txt"])?;
    run_git(&repo, &["commit", "-m", "remote"])?;
    let remote_oid = run_git(&repo, &["rev-parse", "HEAD"])?;
    run_git(
        &repo,
        &["update-ref", "refs/remotes/origin/main", &remote_oid],
    )?;

    // 本地分叉提交
    run_git(&repo, &["checkout", "main"])?;
    run_git(&repo, &["reset", "--hard", &base_oid])?;
    std::fs::write(repo.join("local.txt"), "l\n")?;
    run_git(&repo, &["add", "local.txt"])?;
    run_git(&repo, &["commit", "-m", "local"])?;
    run_git(&repo, &["branch", "--set-upstream-to=origin/main", "main"])?;

    use crate::LocalRegistry;
    use gitspace_application::{Catalog, Registration, WorkspaceRef};
    use gitspace_domain::{CheckoutIdentity, RepoKey};
    use std::path::PathBuf;

    let db = LocalRegistry::at(temp.path().join("native"));
    db.initialize()?;
    let ws_id = crate::identity(&ws_root)?;
    let common_id = crate::identity(&repo.join(".git"))?;
    let git_dir = common_id.path.clone();
    let ws_key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
    let co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: common_id,
        },
        relative_path: PathBuf::from("app"),
        git_dir,
    };
    let profile = Registration {
        workspace: WorkspaceRef {
            key: ws_key,
            root: ws_id,
            version: Uuid::new_v4(),
        },
        repositories: vec![co.clone()],
    };
    let catalog = Catalog {
        active: Some(ws_key),
        workspaces: vec![profile.workspace.clone()],
    };
    db.publish(&Catalog::default(), &catalog, Some(&profile))?;
    let lw = LocalWorkspace::new(db, catalog);
    let before = std::sync::Arc::new(lw.history_tips(&co, &[], 50)?);

    let intent = Intent {
        action: Pull,
        parameter: "origin".into(),
        commit: None,
    };
    let plan_rebase = lw.prepare_action_tips_with_options(
        before.clone(),
        vec![],
        50,
        intent.clone(),
        FetchScope::CurrentBranch,
        PullStrategy::Rebase,
    )?;
    let plan_merge = lw.prepare_action_tips_with_options(
        before.clone(),
        vec![],
        50,
        intent,
        FetchScope::CurrentBranch,
        PullStrategy::Merge,
    )?;
    assert_ne!(plan_rebase.preview().digest, plan_merge.preview().digest);
    assert!(plan_rebase.detail().iter().any(|l| l.contains("变基")));
    assert!(plan_merge.detail().iter().any(|l| l.contains("合并")));

    // 真实执行变基，旧本地 OID 不再是新 HEAD 的祖先
    run_git(&repo, &["rebase", &remote_oid])?;
    let after = lw.history_tips(&co, &[], 50)?;
    assert!(verify_after(
        &repo,
        &before,
        &after,
        plan_rebase.preview(),
        PullStrategy::Rebase
    )?);
    assert!(!verify_after(
        &repo,
        &before,
        &after,
        plan_merge.preview(),
        PullStrategy::Merge
    )?);
    Ok(())
}

#[test]
fn worktree_dirty_pull_provenance_conflict_guards_and_destructive_receipt() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let run_git = |cwd: &Path, args: &[&str]| -> io::Result<(bool, String)> {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()?;
        Ok((
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).trim().to_owned(),
        ))
    };
    let ws_root = temp.path().join("ws");
    let repo = ws_root.join("app");
    let wt = ws_root.join("app-wt");
    std::fs::create_dir_all(&repo)?;
    assert!(run_git(&repo, &["init", "-b", "main"])?.0);
    std::fs::write(repo.join("shared.txt"), "base\n")?;
    assert!(run_git(&repo, &["add", "."])?.0);
    assert!(run_git(&repo, &["commit", "-m", "base"])?.0);
    assert!(
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "wt-branch",
                &wt.display().to_string(),
                "main",
            ],
        )?
        .0
    );
    // 在 main 上制造远端与工作树分支冲突提交
    assert!(run_git(&repo, &["checkout", "-b", "conflict-src"])?.0);
    std::fs::write(repo.join("shared.txt"), "from-src\n")?;
    assert!(run_git(&repo, &["add", "shared.txt"])?.0);
    assert!(run_git(&repo, &["commit", "-m", "src"])?.0);
    let src_oid = Oid::parse(&run_git(&repo, &["rev-parse", "HEAD"])?.1)
        .ok_or_else(|| io::Error::other("bad src oid"))?;
    assert!(run_git(&repo, &["checkout", "main"])?.0);
    std::fs::write(repo.join("shared.txt"), "from-main\n")?;
    assert!(run_git(&repo, &["add", "shared.txt"])?.0);
    assert!(run_git(&repo, &["commit", "-m", "main change"])?.0);

    use crate::LocalRegistry;
    use gitspace_application::{Catalog, Registration, WorkspaceRef};
    use gitspace_domain::{CheckoutIdentity, RepoKey};
    let db = LocalRegistry::at(temp.path().join("native"));
    db.initialize()?;
    let ws_id = crate::identity(&ws_root)?;
    let common_id = crate::identity(&repo.join(".git"))?;
    let ws_key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
    let primary_co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: common_id.clone(),
        },
        relative_path: PathBuf::from("app"),
        git_dir: common_id.path.clone(),
    };
    let profile = Registration {
        workspace: WorkspaceRef {
            key: ws_key,
            root: ws_id,
            version: Uuid::new_v4(),
        },
        repositories: vec![primary_co.clone()],
    };
    let catalog = Catalog {
        active: Some(ws_key),
        workspaces: vec![profile.workspace.clone()],
    };
    db.publish(&Catalog::default(), &catalog, Some(&profile))?;
    let lw = LocalWorkspace::new(db.clone(), catalog.clone());

    // 1. 关联工作树上调用 discard_all_and_pull_with_options 不应报「非主检出位置」
    let wt_co = lw.resolve_worktree(&primary_co, &wt)?;
    let wt_err = lw
        .discard_all_and_pull_with_options(
            &wt_co,
            "missing-remote",
            &[],
            50,
            FetchScope::CurrentBranch,
            PullStrategy::Rebase,
        )
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(
        !wt_err.contains("非主检出位置"),
        "linked worktree must not fail with primary_only: {wt_err}"
    );

    // 2. 破坏性批量丢弃生成审计 Receipt
    std::fs::write(repo.join("shared.txt"), "dirty-for-receipt\n")?;
    let _ = lw.quick_index_action(
        &primary_co,
        true,
        QuickIndexOp::DiscardTrackedPaths(vec![PathBuf::from("shared.txt")]),
    )?;
    let records = lw.action_records(&primary_co)?;
    assert!(
        records.iter().any(|r| r.title.contains("丢弃")),
        "expected discard receipt in action_records"
    );

    // 3. 外部未登记 MERGE_HEAD 应标记 operation_external=true 并被 control_git_operation 拒绝
    assert!(!run_git(&repo, &["merge", "--no-edit", src_oid.as_str()])?.0);
    let st_ext = lw.read_checkout_status(&primary_co)?;
    assert_eq!(st_ext.operation.as_deref(), Some("合并"));
    assert!(st_ext.operation_external);
    let ext_err = lw
        .control_git_operation(&primary_co, actions::OperationAction::Abort, None)
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(ext_err.contains("外部"), "unexpected: {ext_err}");

    // 4. manual() 保护应拦截 save_conflict_file 与 resolve_conflict_side
    db.protect_acceptance(ws_key, false)?;
    let man_save = lw.save_conflict_file(&primary_co, Path::new("shared.txt"), "x\n", false);
    let man_side = lw.resolve_conflict_side(&primary_co, Path::new("shared.txt"), "ours");
    assert!(man_save.is_err() && man_side.is_err());
    db.protect_acceptance(ws_key, true)?;

    // 5. 策略禁止 Stage 时应拦截冲突写入
    let deny_raw = r#"{"schema_version":1,"workspace":{"git.actions":{"set":["fetch"]}}}"#;
    std::fs::write(db.policy_path(ws_key), deny_raw)?;
    let preview = gitspace_application::policy::preview_policy(&db, &lw, &catalog, Source::Draft)?;
    gitspace_application::policy::confirm_policy(&db, &lw, preview)?;
    assert!(
        lw.save_conflict_file(&primary_co, Path::new("shared.txt"), "x\n", false)
            .is_err()
    );
    assert!(
        lw.resolve_conflict_side(&primary_co, Path::new("shared.txt"), "ours")
            .is_err()
    );
    // 恢复默认策略
    let allow_raw = r#"{"schema_version":1}"#;
    std::fs::write(db.policy_path(ws_key), allow_raw)?;
    let preview2 = gitspace_application::policy::preview_policy(&db, &lw, &catalog, Source::Draft)?;
    gitspace_application::policy::confirm_policy(&db, &lw, preview2)?;

    // 同一仓内被外部替换的同类型操作不应继承旧登记。
    lw.record_op_provenance_entry(
        &primary_co,
        "merge",
        Some(gitspace_domain::history::GitOperationKind::Merge),
        None,
        Some("0000000000000000000000000000000000000000"),
        false,
    )?;
    assert!(lw.read_checkout_status(&primary_co)?.operation_external);
    assert!(
        lw.control_git_operation(&primary_co, actions::OperationAction::Abort, None)
            .is_err()
    );

    // 6. 模拟 GitSpace 登记归属后，Abort 可正常执行并清理归属记录
    lw.record_op_provenance(&primary_co, "合并")?;
    let st_owned = lw.read_checkout_status(&primary_co)?;
    assert!(!st_owned.operation_external);
    let abort_msg = lw.control_git_operation(&primary_co, actions::OperationAction::Abort, None)?;
    assert!(abort_msg.contains("已放弃") || abort_msg.contains("已中止"));
    assert!(lw.read_checkout_status(&primary_co)?.operation.is_none());

    // 7. index.lock 恒视为外部占用并被拒绝
    std::fs::write(primary_co.git_dir.join("index.lock"), b"lock")?;
    let st_lock = lw.read_checkout_status(&primary_co)?;
    assert!(st_lock.operation_external);
    assert!(
        lw.control_git_operation(&primary_co, actions::OperationAction::Abort, None)
            .is_err()
    );
    let _ = std::fs::remove_file(primary_co.git_dir.join("index.lock"));
    Ok(())
}

#[test]
fn partial_stage_unstage_discard_and_stale_evidence_guard() -> io::Result<()> {
    use crate::LocalRegistry;
    use gitspace_application::{Catalog, Registration, WorkspaceRef};
    use gitspace_domain::{CheckoutIdentity, RepoKey, WorkspaceKey};
    let run_git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    };
    let dir = tempfile::tempdir()?;
    let ws_root = dir.path().join("ws");
    let repo = ws_root.join("app");
    std::fs::create_dir_all(&repo)?;
    let _ = run_git(&repo, &["init", "-b", "main"])?;
    let _ = run_git(&repo, &["config", "user.name", "Tester"])?;
    let _ = run_git(&repo, &["config", "user.email", "tester@example.invalid"])?;
    let base = "head\nold1\n1\n2\n3\n4\n5\n6\nold2\n";
    std::fs::write(repo.join("doc.txt"), base)?;
    let _ = run_git(&repo, &["add", "doc.txt"])?;
    let _ = run_git(&repo, &["commit", "-m", "init"])?;

    let db = LocalRegistry::at(dir.path().join("data"));
    db.initialize()?;
    let ws_id = crate::identity(&ws_root)?;
    let common_id = crate::identity(&repo.join(".git"))?;
    let git_dir = common_id.path.clone();
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let primary_co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: common_id,
        },
        relative_path: PathBuf::from("app"),
        git_dir,
    };
    let profile = Registration {
        workspace: WorkspaceRef {
            key: ws_key,
            root: ws_id,
            version: Uuid::new_v4(),
        },
        repositories: vec![primary_co.clone()],
    };
    let catalog = Catalog {
        active: Some(ws_key),
        workspaces: vec![profile.workspace.clone()],
    };
    db.publish(&Catalog::default(), &catalog, Some(&profile))?;
    let lw = LocalWorkspace::new(db, catalog);

    let working_edit = "head\nnew1\n1\n2\n3\n4\n5\n6\nnew2\n";
    std::fs::write(repo.join("doc.txt"), working_edit)?;
    let w_change = Change {
        side: Side::Working,
        code: 'M',
        path: PathBuf::from("doc.txt"),
        previous: None,
    };
    let sides_w = lw.checkout_sides(&primary_co, None, &w_change)?;
    let cmp_w = Comparison::text(&sides_w.left, &sides_w.right)
        .ok_or_else(|| io::Error::other("missing cmp_w"))?;
    let ev_w = sides_w.identity(Some(&cmp_w))?;

    // 1. 局部暂存 Hunk 1（保留 Hunk 2 未暂存）
    let _ = lw.quick_index_action(
        &primary_co,
        true,
        QuickIndexOp::StageSelection {
            change: w_change.clone(),
            selection: Selection::Hunk(1),
            evidence: ev_w.clone(),
        },
    )?;
    let staged_1 = run_git(&repo, &["show", ":doc.txt"])?;
    assert!(staged_1.contains("new1") && staged_1.contains("old2"));

    // 2. 过期 evidence 必须被拒绝
    let stale_res = lw.quick_index_action(
        &primary_co,
        true,
        QuickIndexOp::StageSelection {
            change: w_change.clone(),
            selection: Selection::Hunk(2),
            evidence: ev_w,
        },
    );
    assert!(stale_res.is_err());

    // 3. 局部丢弃剩余工作区 Hunk 2，并确认写入审计收据
    let sides_w2 = lw.checkout_sides(&primary_co, None, &w_change)?;
    let cmp_w2 = Comparison::text(&sides_w2.left, &sides_w2.right)
        .ok_or_else(|| io::Error::other("missing cmp_w2"))?;
    let ev_w2 = sides_w2.identity(Some(&cmp_w2))?;
    let _ = lw.quick_index_action(
        &primary_co,
        true,
        QuickIndexOp::DiscardSelection {
            change: w_change,
            selection: Selection::Hunk(1),
            evidence: ev_w2,
        },
    )?;
    assert_eq!(std::fs::read_to_string(repo.join("doc.txt"))?, staged_1);
    assert!(
        lw.action_records(&primary_co)?
            .iter()
            .any(|r| r.title.contains("丢弃"))
    );

    // 4. 再暂存 Hunk 2 后执行局部取消暂存 Lines
    let working_edit2 = "head\nnew1\n1\n2\n3\n4\n5\n6\nnew2\n";
    std::fs::write(repo.join("doc.txt"), working_edit2)?;
    let _ = run_git(&repo, &["add", "doc.txt"])?;
    let i_change = Change {
        side: Side::Index,
        code: 'M',
        path: PathBuf::from("doc.txt"),
        previous: None,
    };
    let head_oid = gitspace_git::head_status(&repo)?
        .1
        .and_then(|s| Oid::parse(&s));
    let sides_i = lw.checkout_sides(&primary_co, head_oid.as_ref(), &i_change)?;
    assert!(sides_i.ordinary);
    let cmp_i = Comparison::text(&sides_i.left, &sides_i.right)
        .ok_or_else(|| io::Error::other("missing cmp_i"))?;
    let ev_i = sides_i.identity(Some(&cmp_i))?;
    let _ = lw.quick_index_action(
        &primary_co,
        true,
        QuickIndexOp::UnstageSelection {
            change: i_change,
            selection: Selection::Hunk(1),
            evidence: ev_i,
        },
    )?;
    let staged_after_unstage = run_git(&repo, &["show", ":doc.txt"])?;
    assert!(
        staged_after_unstage.contains("old1") && staged_after_unstage.contains("new2"),
        "unexpected index after partial unstage: {staged_after_unstage}"
    );
    Ok(())
}

/// 验证主检出脏变更迁移至新工作树、含未跟踪文件自定义说明储藏以及三阶段冲突读取。
#[test]
fn migrate_dirty_to_worktree_stash_options_and_conflict_three_way() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let run_git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let ws_root = temp.path().join("ws");
    let repo = ws_root.join("app");
    std::fs::create_dir_all(&repo)?;
    let _ = run_git(&repo, &["init", "-b", "main"])?;
    let _ = run_git(&repo, &["config", "user.name", "test"])?;
    let _ = run_git(&repo, &["config", "user.email", "test@example.invalid"])?;
    std::fs::write(repo.join("f.txt"), "base\n")?;
    let _ = run_git(&repo, &["add", "."])?;
    let _ = run_git(&repo, &["commit", "-m", "base"])?;

    use crate::LocalRegistry;
    use gitspace_application::{Catalog, Registration, WorkspaceRef};
    use gitspace_domain::{CheckoutIdentity, RepoKey};
    let db = LocalRegistry::at(temp.path().join("native"));
    db.initialize()?;
    let ws_id = crate::identity(&ws_root)?;
    let common_id = crate::identity(&repo.join(".git"))?;
    let ws_key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
    let primary_co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: common_id.clone(),
        },
        relative_path: PathBuf::from("app"),
        git_dir: common_id.path,
    };
    let profile = Registration {
        workspace: WorkspaceRef {
            key: ws_key,
            root: ws_id,
            version: Uuid::new_v4(),
        },
        repositories: vec![primary_co.clone()],
    };
    let catalog = Catalog {
        active: Some(ws_key),
        workspaces: vec![profile.workspace.clone()],
    };
    db.publish(&Catalog::default(), &catalog, Some(&profile))?;
    let lw = LocalWorkspace::new(db, catalog);

    // 1. 仅存在未跟踪文件时，StashOptions(include_untracked = true, message = "wip") 须放行并写入自定义说明。
    std::fs::write(repo.join("only-new.txt"), "draft\n")?;
    let h_new = std::sync::Arc::new(lw.history(&primary_co, None, 32)?);
    let plan_stash = lw.prepare_action_with(
        h_new,
        vec![],
        32,
        Intent {
            action: SaveStash,
            parameter: String::new(),
            commit: None,
        },
        ActionPlanOptions {
            fetch_scope: FetchScope::CurrentBranch,
            pull_strategy: PullStrategy::Rebase,
            push_options: PushOptions::default(),
            transfer: gitspace_domain::history::RemoteTransferOptions::default(),
            stash_options: StashOptions {
                message: "wip-untracked".into(),
                include_untracked: true,
                keep_index: true,
            },
            rebase_messages: BTreeMap::new(),
            pure_git: false,
        },
    )?;
    assert!(
        plan_stash.preview().reasons.is_empty(),
        "{:?}",
        plan_stash.preview().reasons
    );
    let _ = lw.execute_action(&plan_stash)?;
    assert!(!repo.join("only-new.txt").exists());
    assert!(run_git(&repo, &["stash", "list"])?.contains("wip-untracked"));

    // 2. 主检出脏变更（含已修改与未跟踪）一键迁移至新工作树，主检出恢复干净。
    std::fs::write(repo.join("f.txt"), "edited-in-primary\n")?;
    std::fs::write(repo.join("extra.txt"), "untracked-migrated\n")?;
    let migrated = lw.migrate_dirty_to_worktree(
        &primary_co,
        "feat/migrated",
        Path::new(".worktrees/migrated"),
    )?;
    assert!(migrated.popped_cleanly);
    assert_eq!(std::fs::read_to_string(repo.join("f.txt"))?, "base\n");
    assert!(!repo.join("extra.txt").exists());
    let wt_dir = ws_root.join(".worktrees/migrated");
    assert_eq!(
        std::fs::read_to_string(wt_dir.join("f.txt"))?,
        "edited-in-primary\n"
    );
    assert_eq!(
        std::fs::read_to_string(wt_dir.join("extra.txt"))?,
        "untracked-migrated\n"
    );

    // 3. 在主检出制造文本冲突并验证 read_conflict_three_way 返回完整 base/ours/theirs/working。
    let _ = run_git(&repo, &["checkout", "-b", "theirs"])?;
    std::fs::write(repo.join("f.txt"), "theirs\n")?;
    let _ = run_git(&repo, &["add", "f.txt"])?;
    let _ = run_git(&repo, &["commit", "-m", "theirs"])?;
    let _ = run_git(&repo, &["checkout", "main"])?;
    std::fs::write(repo.join("f.txt"), "ours\n")?;
    let _ = run_git(&repo, &["add", "f.txt"])?;
    let _ = run_git(&repo, &["commit", "-m", "ours"])?;
    let _ = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["merge", "--no-edit", "theirs"])
        .output()?;
    let three_way = lw.read_conflict_three_way(&primary_co, Path::new("f.txt"))?;
    assert!(three_way.has_base && three_way.has_ours && three_way.has_theirs);
    assert!(!three_way.binary_or_oversize);
    assert_eq!(three_way.base.as_deref(), Some("base\n"));
    assert_eq!(three_way.ours.as_deref(), Some("ours\n"));
    assert_eq!(three_way.theirs.as_deref(), Some("theirs\n"));
    assert!(
        three_way
            .working
            .as_deref()
            .is_some_and(|w| w.contains("<<<<<<<"))
    );
    Ok(())
}

/// 验证 `execute_action_with_after` 支持复用自定义后态、`CommitIndex` 过滤视图兜底验单笔提交，
/// 以及非索引操作跳过全量 `ls-files` 且正确落盘收据。
#[test]
fn execute_action_with_after_reuses_snapshot_and_verifies_filtered_commit() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let run_git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let ws_root = temp.path().join("ws");
    let repo = ws_root.join("app");
    std::fs::create_dir_all(&repo)?;
    let _ = run_git(&repo, &["init", "-b", "main"])?;
    let _ = run_git(&repo, &["config", "user.name", "test"])?;
    let _ = run_git(&repo, &["config", "user.email", "test@example.invalid"])?;
    std::fs::write(repo.join("f.txt"), "base\n")?;
    let _ = run_git(&repo, &["add", "."])?;
    let _ = run_git(&repo, &["commit", "-m", "base"])?;

    use crate::LocalRegistry;
    use gitspace_application::{Catalog, Registration, WorkspaceRef};
    use gitspace_domain::{CheckoutIdentity, RepoKey};
    let db = LocalRegistry::at(temp.path().join("native"));
    db.initialize()?;
    let ws_id = crate::identity(&ws_root)?;
    let common_id = crate::identity(&repo.join(".git"))?;
    let ws_key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
    let primary_co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: common_id.clone(),
        },
        relative_path: PathBuf::from("app"),
        git_dir: common_id.path,
    };
    let entry = WorkspaceRef {
        key: ws_key,
        root: ws_id,
        version: Uuid::new_v4(),
    };
    let catalog = Catalog {
        active: Some(ws_key),
        workspaces: vec![entry.clone()],
    };
    let profile = Registration {
        workspace: entry,
        repositories: vec![primary_co.clone()],
    };
    db.publish(&Catalog::default(), &catalog, Some(&profile))?;
    let lw = LocalWorkspace::new(db, catalog);

    let h0 = std::sync::Arc::new(lw.history(&primary_co, None, 32)?);
    let br_plan = lw.prepare_action(
        h0,
        None,
        32,
        Intent {
            action: NewBranch,
            parameter: "topic".into(),
            commit: lw.history(&primary_co, None, 32)?.oid,
        },
    )?;
    let mut callback_called = false;
    let (msg, after_h) = lw.execute_action_with_after(&br_plan, |reader, succeeded| {
        callback_called = succeeded;
        Some(reader.history_after_action(&primary_co, false))
    })?;
    assert!(callback_called);
    assert!(msg.contains("创建分支"));
    assert!(after_h.commits.is_empty());

    // 模拟过滤视图下提交后 `h.commits` 为空，`verify_after` 仍通过 `read_single_commit` 核实新提交。
    std::fs::write(repo.join("f.txt"), "changed\n")?;
    let _ = run_git(&repo, &["add", "f.txt"])?;
    let h1 = std::sync::Arc::new(lw.history(&primary_co, None, 32)?);
    let commit_plan = lw.prepare_action(
        h1,
        None,
        32,
        Intent {
            action: CommitIndex,
            parameter: "feat: filtered verify".into(),
            commit: None,
        },
    )?;
    let (cmsg, _) = lw.execute_action_with_after(&commit_plan, |reader, _| {
        Some(reader.history_after_action(&primary_co, false))
    })?;
    assert!(cmsg.contains("提交暂存区"));
    Ok(())
}

/// 纯净 Git 模式下，非验收期可绕过 `git.actions` 策略门禁；一旦开启 `manual()` 人工验收保护，受管与纯净模式均须拦截。
#[test]
fn pure_git_mode_bypasses_policy_but_enforces_manual_guard() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let run_git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let ws_root = temp.path().join("ws");
    let repo = ws_root.join("app");
    std::fs::create_dir_all(&repo)?;
    let _ = run_git(&repo, &["init", "-b", "main"])?;
    std::fs::write(repo.join("a.txt"), "base\n")?;
    let _ = run_git(&repo, &["add", "a.txt"])?;
    let _ = run_git(&repo, &["commit", "-m", "init"])?;

    use crate::LocalRegistry;
    use gitspace_application::{
        Catalog, Registration, WorkspaceRef,
        policy::{confirm_policy, preview_policy},
    };
    use gitspace_domain::{CheckoutIdentity, RepoKey};
    let db = LocalRegistry::at(temp.path().join("native"));
    db.initialize()?;
    let ws_id = crate::identity(&ws_root)?;
    let common_id = crate::identity(&repo.join(".git"))?;
    let ws_key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
    let primary_co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: common_id.clone(),
        },
        relative_path: PathBuf::from("app"),
        git_dir: common_id.path.clone(),
    };
    let profile = Registration {
        workspace: WorkspaceRef {
            key: ws_key,
            root: ws_id,
            version: Uuid::new_v4(),
        },
        repositories: vec![primary_co.clone()],
    };
    let catalog = Catalog {
        active: Some(ws_key),
        workspaces: vec![profile.workspace.clone()],
    };
    db.publish(&Catalog::default(), &catalog, Some(&profile))?;
    let lw = LocalWorkspace::new(db.clone(), catalog.clone());

    // 禁用全部 git.actions（尚未开启 manual 保护）
    let deny_raw = r#"{"schema_version":1,"workspace":{"git.actions":"disable"}}"#;
    std::fs::write(db.policy_path(ws_key), deny_raw)?;
    let prev = preview_policy(&db, &lw, &catalog, Source::Draft)?;
    confirm_policy(&db, &lw, prev)?;

    std::fs::write(repo.join("a.txt"), "pure-edit\n")?;
    // 受管模式必须被拦截
    assert!(
        lw.quick_index_action_with_mode(&primary_co, true, QuickIndexOp::StageAll, false)
            .is_err()
    );
    // 非验收期，纯净模式允许绕过策略门禁暂存并提交
    let staged =
        lw.quick_index_action_with_mode(&primary_co, true, QuickIndexOp::StageAll, true)?;
    assert!(staged.status.changes.iter().any(|c| c.side == Side::Index));

    let h = std::sync::Arc::new(lw.history(&primary_co, None, 32)?);
    let gov_plan = lw.prepare_action_with(
        h.clone(),
        vec![],
        32,
        Intent {
            action: CommitIndex,
            parameter: "feat: blocked".into(),
            commit: None,
        },
        ActionPlanOptions::default(),
    )?;
    assert!(!gov_plan.preview().reasons.is_empty());

    let pure_plan = lw.prepare_action_with(
        h,
        vec![],
        32,
        Intent {
            action: CommitIndex,
            parameter: "feat: pure commit".into(),
            commit: None,
        },
        ActionPlanOptions {
            pure_git: true,
            ..ActionPlanOptions::default()
        },
    )?;
    assert!(pure_plan.pure_git());
    assert!(
        pure_plan.preview().reasons.is_empty(),
        "{:?}",
        pure_plan.preview().reasons
    );
    let msg = lw.execute_action(&pure_plan)?;
    assert!(msg.contains("提交暂存区"));

    // 开启 manual() 人工验收保护后，受管模式与纯净模式都必须被拦截（硬不变量）。
    db.protect_acceptance(ws_key, false)?;
    std::fs::write(repo.join("a.txt"), "manual-edit\n")?;
    assert!(
        lw.quick_index_action_with_mode(&primary_co, true, QuickIndexOp::StageAll, false)
            .is_err()
    );
    assert!(
        lw.quick_index_action_with_mode(&primary_co, true, QuickIndexOp::StageAll, true)
            .is_err()
    );
    let h2 = std::sync::Arc::new(lw.history(&primary_co, None, 32)?);
    let pure_blocked = lw.prepare_action_with(
        h2,
        vec![],
        32,
        Intent {
            action: StageAll,
            parameter: String::new(),
            commit: None,
        },
        ActionPlanOptions {
            pure_git: true,
            ..ActionPlanOptions::default()
        },
    )?;
    assert!(!pure_blocked.preview().reasons.is_empty());
    Ok(())
}
