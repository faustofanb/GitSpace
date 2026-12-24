//! 仅在独立临时目录内运行传输层实际生成的命令，替代网络和身份切换。
use super::*;
use std::os::unix::fs::PermissionsExt;

/// 写入仅测试用户可执行的本地夹具。
fn fixture(path: &Path, body: &str) -> io::Result<()> {
    fs::write(path, format!("#!/bin/sh\n{body}\n"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

/// 模拟受限上传用户无法遍历目标目录，同时注入上传清理失败。
fn exercise(exit: i32, atomic: bool) -> io::Result<()> {
    let tmp = tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?;
    let root = tmp.path();
    let ssh = root.join("transport");
    let script = root.join("deploy");
    let staged = root.join("gitspace-test-upload");
    let target = root.join("final");
    let trace = root.join("trace");
    let args = root.join("args");
    fs::write(&staged, "payload")?;
    fixture(
        &script,
        &format!("printf '%s\\n' \"$@\" > '{}'\nexit {exit}", args.display()),
    )?;
    fixture(
        &ssh,
        &format!(
            r#"
for cmd do :; done
sudo() {{ shift; printf 'as-sudo %s\n' "$*" >> '{0}'; command "$@"; }}
rm() {{ printf 'as-user %s\n' "$*" >> '{0}'; echo 'rm: Permission denied' >&2; return 1; }}
eval "$cmd"
"#,
            trace.display()
        ),
    )?;
    let server = ServerSshConfig {
        host: "isolated.invalid".into(),
        user: "test".into(),
        use_sudo: true,
        remote_upload_dir: root.display().to_string(),
        remote_script: script.display().to_string(),
        remote_script_args: vec![
            "{remote_artifact}".into(),
            "{remote_staged}".into(),
            "中文 ' $()".into(),
        ],
        ..Default::default()
    };
    let staged = staged.display().to_string();
    let dest = target.display().to_string();
    let guard = RemoteStagingGuard::new(
        server.clone(),
        Default::default(),
        CdToolOverrides {
            ssh_bin: Some(ssh.clone()),
            ..Default::default()
        },
        Arc::default(),
        false,
    );
    guard.register(staged.clone());
    let (receipt, lines) = delivery::deliver(
        &server,
        &EnvServerCredentials::default(),
        &CdToolOverrides {
            ssh_bin: Some(ssh),
            ..Default::default()
        },
        &SecretScrubber::default(),
        "test",
        "sample",
        &staged,
        atomic.then_some(dest.as_str()),
        None,
        &[],
        "",
        "",
        None,
        &Arc::new(AtomicBool::new(false)),
        &|_| {},
        delivery::DeliveryOptions {
            policy: &Default::default(),
            owner: Some(&guard),
            connection: "test",
            artifact_name: None,
        },
    )?;
    assert_eq!(receipt.warnings.len(), 1, "{receipt:?}");
    assert_eq!(receipt.consumed, atomic);
    assert_eq!(receipt.allows_downstream(), exit == 0);
    assert_eq!(receipt.script_code, Some(exit));
    let actual = receipt.main_code.unwrap_or(-1);
    let effective = if atomic { &dest } else { &staged };
    assert_eq!(
        fs::read_to_string(args)?,
        format!("{effective}\n{staged}\n中文 ' $()\n")
    );
    assert_eq!(actual, exit, "主退出码被清理覆盖 {lines:?}");
    let log = fs::read_to_string(trace)?;
    assert!(!log.contains(".gitspace-tmp"), "{log}");
    if atomic {
        assert_eq!(fs::read_to_string(target)?, "payload");
        assert!(log.contains("as-sudo mv"));
        assert!(log.contains("as-sudo rmdir -- "), "{log}");
        assert!(
            !log.contains("as-sudo rm -- ") && !log.contains("as-sudo rm -"),
            "{log}"
        );
    } else {
        assert!(!log.contains("as-sudo cp"));
        assert!(!log.contains("as-sudo mv"));
    }
    Ok(())
}

/// 旧版公共上传入口与 v2 共用占位。遇到历史文件时，不得启动复制或交给守卫删除。
#[test]
fn existing_stage_never_becomes_owned_by_uploader() -> io::Result<()> {
    let dir = tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?;
    let root = dir.path();
    let ssh = root.join("transport");
    let scp = root.join("upload");
    fixture(&ssh, "for cmd do :; done\nexec /bin/sh -c \"$cmd\"")?;
    fixture(&scp, &format!("touch '{}'", root.join("started").display()))?;
    let tools = CdToolOverrides {
        ssh_bin: Some(ssh),
        scp_bin: Some(scp),
        ..Default::default()
    };
    let server = ServerSshConfig {
        user: "tester".into(),
        host: "fixture.invalid".into(),
        remote_upload_dir: root.display().to_string(),
        ..Default::default()
    };
    let guard = RemoteStagingGuard::new(
        server.clone(),
        Default::default(),
        tools.clone(),
        Arc::default(),
        false,
    );
    let source = root.join("source");
    let old = root.join("gitspace-existing");
    fs::write(&source, "new")?;
    fs::write(&old, "existing")?;
    let item = UploadItem {
        idx: 0,
        target_id: "test".into(),
        repo_rel: ".".into(),
        local_artifact: source,
        remote_staged_path: old.display().to_string(),
        upload_log_path: None,
    };
    let (ok, cancelled, paths) = upload_artifacts_parallel(
        &[item],
        1,
        false,
        &server,
        &Default::default(),
        &tools,
        &Default::default(),
        &guard,
        &Arc::default(),
        &|_, _| {},
        &|_, _, _| {},
        &|_| {},
    );
    guard.cleanup_now();
    assert!(!ok && !cancelled && paths.is_empty());
    assert!(!root.join("started").exists());
    assert_eq!(fs::read_to_string(old)?, "existing");
    Ok(())
}

/// 主流程与双重清理同时失败时必须保留所有证据，且历史同名文件不被复用。
#[test]
fn failed_move_releases_only_own_temporary_file() -> io::Result<()> {
    let dir = tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?;
    let root = dir.path();
    let ssh = root.join("transport");
    let trace = root.join("trace");
    fixture(
        &ssh,
        &format!(
            r#"
for cmd do :; done
sudo() {{
 shift
 case "$1" in
  mv) return 47 ;;
  rm) echo "$4" >> '{}'; return 19 ;;
  *) command "$@";;
 esac
}}
rm() {{ return 2; }}
eval "$cmd"
"#,
            trace.display()
        ),
    )?;
    let tools = CdToolOverrides {
        ssh_bin: Some(ssh),
        ..Default::default()
    };
    let server = ServerSshConfig {
        user: "tester".into(),
        host: "fixture.invalid".into(),
        use_sudo: true,
        ..Default::default()
    };
    let dest = root.join("final");
    fs::write(&dest, "old")?;
    let guard = RemoteStagingGuard::new(
        server.clone(),
        Default::default(),
        tools.clone(),
        Arc::default(),
        false,
    );
    for n in 0..2 {
        let f = root.join(format!("upload{n}"));
        fs::write(&f, "new")?;
        let path = f.display().to_string();
        guard.register(path.clone());
        let (r, _) = delivery::deliver(
            &server,
            &Default::default(),
            &tools,
            &Default::default(),
            "sandbox",
            "node",
            &path,
            dest.to_str(),
            None,
            &[],
            "",
            "",
            None,
            &Arc::default(),
            &|_| {},
            delivery::DeliveryOptions {
                policy: &Default::default(),
                owner: Some(&guard),
                connection: "a",
                artifact_name: None,
            },
        )?;
        assert_eq!(r.main_code, Some(47));
        assert_eq!(r.warnings.len(), 2);
        assert!(!r.consumed);
        assert_eq!(r.failed_phase.as_deref(), Some("install"));
        assert_eq!(fs::read_to_string(&dest)?, "old");
    }
    let targets = fs::read_to_string(trace)?;
    let paths = targets.lines().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(paths.len(), 2);
    assert!(
        paths
            .iter()
            .all(|p| Path::new(p).parent() == Some(root) && Path::new(p).is_file())
    );
    Ok(())
}

/// 断连、返回 0 却没有回执、伪造文本成功和本地取消均不放行。
#[test]
fn missing_receipt_never_means_success() -> io::Result<()> {
    let dir = tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?;
    let ssh = dir.path().join("transport");
    let server = ServerSshConfig {
        user: "tester".into(),
        host: "fixture.invalid".into(),
        remote_script: "/virtual/script".into(),
        ..Default::default()
    };
    for (code, cancel) in [(0, false), (255, false), (0, true)] {
        fixture(&ssh, &format!("echo 'deployment completed'\nexit {code}"))?;
        let (r, _) = delivery::deliver(
            &server,
            &Default::default(),
            &CdToolOverrides {
                ssh_bin: Some(ssh.clone()),
                ..Default::default()
            },
            &Default::default(),
            "sandbox",
            "node",
            "",
            None,
            None,
            &[],
            "",
            "",
            None,
            &Arc::new(AtomicBool::new(cancel)),
            &|_| {},
            delivery::DeliveryOptions {
                policy: &Default::default(),
                owner: None,
                connection: "a",
                artifact_name: None,
            },
        )?;
        assert_eq!(r.cancelled, cancel);
        assert!(!r.allows_downstream());
        assert!(r.main_code.is_none());
        assert!(r.health_passed.is_none());
    }
    Ok(())
}

/// 另一个客户端持锁时停止，不能清理其锁或暂存；连接的保留设置也优先于本次策略。
#[test]
fn lock_and_keep_uploaded_are_independent() -> io::Result<()> {
    let dir = tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?;
    let root = dir.path();
    let staged = root.join("upload");
    fs::write(&staged, "new")?;
    let dest = root.join("final");
    fs::write(&dest, "old")?;
    let ssh = root.join("transport");
    fixture(&ssh, "for cmd do :; done\nexec /bin/sh -c \"$cmd\"")?;
    let tools = CdToolOverrides {
        ssh_bin: Some(ssh),
        ..Default::default()
    };
    let server = ServerSshConfig {
        user: "tester".into(),
        host: "fixture.invalid".into(),
        keep_uploaded_artifact: true,
        ..Default::default()
    };
    let guard = RemoteStagingGuard::new(
        server.clone(),
        Default::default(),
        tools.clone(),
        Arc::default(),
        true,
    );
    let target = dest.display().to_string();
    let stage = staged.display().to_string();
    let lock = delivery::lock_path(&target, &root.display().to_string());
    fs::create_dir(&lock)?;
    let run = || {
        guard.register(stage.clone());
        delivery::deliver(
            &server,
            &Default::default(),
            &tools,
            &Default::default(),
            "sandbox",
            "node",
            &stage,
            Some(&target),
            None,
            &[],
            "",
            "",
            None,
            &Arc::default(),
            &|_| {},
            delivery::DeliveryOptions {
                policy: &Default::default(),
                owner: Some(&guard),
                connection: "a",
                artifact_name: None,
            },
        )
    };
    let (busy, _) = run()?;
    assert_eq!(busy.failed_phase.as_deref(), Some("directory"));
    assert!(!busy.allows_downstream());
    assert!(Path::new(&lock).is_dir());
    assert_eq!(fs::read_to_string(&dest)?, "old");
    fs::remove_dir(&lock)?;
    let (done, _) = run()?;
    assert!(done.allows_downstream());
    assert!(done.keep_uploaded && done.consumed);
    assert_eq!(done.script_code, None);
    assert!(done.phases.iter().all(|p| !p.name.starts_with("cleanup_")));
    assert_eq!(fs::read_to_string(&dest)?, "new");
    drop(guard);
    assert_eq!(fs::read_to_string(&staged)?, "new");
    Ok(())
}

/// 上传内容与源摘要不一致时，必须在复制、替换、脚本执行之前停止。
#[test]
fn remote_digest_mismatch_stops_installation() -> io::Result<()> {
    let dir = tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?;
    let root = dir.path();
    let ssh = root.join("transport");
    fixture(&ssh, "for cmd do :; done\nexec /bin/sh -c \"$cmd\"")?;
    let tools = CdToolOverrides {
        ssh_bin: Some(ssh),
        ..Default::default()
    };
    let server = ServerSshConfig {
        user: "tester".into(),
        host: "fixture.invalid".into(),
        ..Default::default()
    };
    let guard = RemoteStagingGuard::new(
        server.clone(),
        Default::default(),
        tools.clone(),
        Arc::default(),
        false,
    );
    let source = root.join("source");
    let staged = root.join("gitspace-attempt");
    let dest = root.join("target");
    fs::write(&source, "correct")?;
    fs::write(&dest, "existing")?;
    let item = UploadItem {
        idx: 0,
        target_id: "test".into(),
        repo_rel: ".".into(),
        local_artifact: source,
        remote_staged_path: staged.display().to_string(),
        upload_log_path: None,
    };
    guard.reserve(&item, &Arc::default())?;
    fs::write(&staged, "changed")?;
    let (r, _) = delivery::deliver(
        &server,
        &Default::default(),
        &tools,
        &Default::default(),
        "sandbox",
        "node",
        &item.remote_staged_path,
        dest.to_str(),
        None,
        &[],
        "",
        "",
        None,
        &Arc::default(),
        &|_| {},
        delivery::DeliveryOptions {
            policy: &Default::default(),
            owner: Some(&guard),
            connection: "a",
            artifact_name: None,
        },
    )?;
    assert_eq!(r.failed_phase.as_deref(), Some("checksum"));
    assert_eq!(r.main_code, Some(74));
    assert!(r.remote_sha256.is_some() && r.remote_sha256 != r.artifact_sha256);
    assert!(!r.consumed && !r.allows_downstream());
    assert_eq!(fs::read_to_string(dest)?, "existing");
    assert_eq!(fs::read_to_string(staged)?, "changed");
    assert_eq!(r.warnings.len(), 1);
    Ok(())
}

/// 成功后清理告警不阻断。
#[test]
fn success_survives_cleanup_failure() -> io::Result<()> {
    exercise(0, true)
}

/// 业务错误优先。
#[test]
fn script_failure_survives_cleanup_failure() -> io::Result<()> {
    exercise(42, true)
}

/// 直接传递暂存文件，保持位置参数。
#[test]
fn staged_delivery_does_not_copy() -> io::Result<()> {
    exercise(0, false)
}
