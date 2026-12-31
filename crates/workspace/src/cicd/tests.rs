//! 本地 CI/CD 引擎与 Git 原语的隔离集成单元测试。
//! 全部使用 `tempfile` 临时仓库与本地 stub 脚本运行，无网络访问，不使用 `.unwrap()` / `.expect()`。

use super::{
    discovery::base_target_config,
    process::{resolve_js_preflight_commands, summarize_command_failure},
    *,
};
use gitspace_git::cicd::{
    CommitDeployStatus, ReleaseBranchOutcome, ReleaseCheckoutMode,
    assemble_selective_release_branch, compare_branch_with_deployed, delete_local_branch,
    fetch_remote_branch, list_recent_commits, resolve_commit_oid, sync_reusable_deploy_dir,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, atomic::AtomicBool},
};

/// 在临时仓库中执行一次确定性 Git 命令（固定作者、关闭钩子与签名）。
fn run_git(dir: &Path, args: &[&str]) -> io::Result<String> {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// 在目录中写入一个文件并提交，返回完整 commit OID。
fn commit_file(dir: &Path, rel: &str, content: &str, msg: &str) -> io::Result<String> {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, content)?;
    run_git(dir, &["add", "--", rel])?;
    run_git(dir, &["commit", "-m", msg])?;
    resolve_commit_oid(dir, "HEAD")
}

/// 创建包含 `main` 分支的本地 bare 远端与克隆工作仓。
fn setup_bare_and_clone(root: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let bare = root.join("origin.git");
    fs::create_dir_all(&bare)?;
    run_git(&bare, &["init", "--bare", "-b", "main"])?;
    let work = root.join("repo");
    run_git(root, &["clone", &bare.display().to_string(), "repo"])?;
    run_git(&work, &["checkout", "-B", "main"])?;
    Ok((bare, work))
}

/// 写一个可执行 shell 脚本。
fn write_exec_script(path: &Path, content: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// 供隔离测试使用的回环 HTTP Git CGI 服务（避免削弱生产端协议白名单）。
pub(super) struct LoopbackGitHttp {
    port: u16,
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl LoopbackGitHttp {
    pub(super) fn start(project_root: &Path) -> io::Result<Self> {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        use std::process::Stdio;
        let exec_out = Command::new("git").arg("--exec-path").output()?;
        let backend = PathBuf::from(String::from_utf8_lossy(&exec_out.stdout).trim())
            .join("git-http-backend");
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let root = project_root.to_path_buf();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let join = std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stop_bg.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
                let mut reader = BufReader::new(match stream.try_clone() {
                    Ok(s) => s,
                    Err(_) => continue,
                });
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                    continue;
                }
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_owned();
                let target = parts.next().unwrap_or("/").to_owned();
                let (path_info, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
                let mut content_len: usize = 0;
                let mut content_type = String::new();
                let mut chunked = false;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        match k.trim().to_ascii_lowercase().as_str() {
                            "content-length" => content_len = v.trim().parse().unwrap_or(0),
                            "content-type" => content_type = v.trim().to_owned(),
                            "transfer-encoding" => {
                                chunked = v.trim().to_ascii_lowercase().contains("chunked")
                            }
                            _ => {}
                        }
                    }
                }
                let mut body = Vec::new();
                if chunked {
                    loop {
                        let mut sz_line = String::new();
                        if reader.read_line(&mut sz_line).unwrap_or(0) == 0 {
                            break;
                        }
                        let sz = usize::from_str_radix(
                            sz_line.trim().split(';').next().unwrap_or("0"),
                            16,
                        )
                        .unwrap_or(0);
                        if sz == 0 {
                            break;
                        }
                        let mut buf = vec![0u8; sz];
                        if reader.read_exact(&mut buf).is_err() {
                            break;
                        }
                        body.extend_from_slice(&buf);
                        let mut crlf = [0u8; 2];
                        let _ = reader.read_exact(&mut crlf);
                    }
                } else if content_len > 0 {
                    body.resize(content_len, 0);
                    let _ = reader.read_exact(&mut body);
                }
                let mut cmd = Command::new(&backend);
                cmd.env("GIT_PROJECT_ROOT", &root)
                    .env("GIT_HTTP_EXPORT_ALL", "1")
                    .env("REQUEST_METHOD", &method)
                    .env("PATH_INFO", path_info)
                    .env("QUERY_STRING", query)
                    .env("CONTENT_TYPE", &content_type)
                    .env("CONTENT_LENGTH", body.len().to_string())
                    .env("REMOTE_USER", "tester")
                    .env("REMOTE_ADDR", "127.0.0.1")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());
                let Ok(mut child) = cmd.spawn() else { continue };
                if let Some(mut sin) = child.stdin.take() {
                    let _ = sin.write_all(&body);
                }
                let Ok(out) = child.wait_with_output() else {
                    continue;
                };
                let sep = out
                    .stdout
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|i| (i, 4))
                    .or_else(|| {
                        out.stdout
                            .windows(2)
                            .position(|w| w == b"\n\n")
                            .map(|i| (i, 2))
                    });
                let (hdr_bytes, resp_body) = match sep {
                    Some((i, d)) => (&out.stdout[..i], &out.stdout[i + d..]),
                    None => (&b""[..], &out.stdout[..]),
                };
                let mut status = "200 OK".to_owned();
                let mut out_hdrs = Vec::new();
                for line in String::from_utf8_lossy(hdr_bytes).lines() {
                    let trimmed = line.trim();
                    if let Some(st) = trimmed
                        .strip_prefix("Status:")
                        .or_else(|| trimmed.strip_prefix("status:"))
                    {
                        status = st.trim().to_owned();
                    } else if !trimmed.is_empty() {
                        out_hdrs.push(trimmed.to_owned());
                    }
                }
                let _ = write!(stream, "HTTP/1.1 {status}\r\n");
                for h in out_hdrs {
                    let _ = write!(stream, "{h}\r\n");
                }
                let _ = write!(
                    stream,
                    "Content-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_body.len()
                );
                let _ = stream.write_all(resp_body);
                let _ = stream.flush();
            }
        });
        Ok(Self {
            port,
            stop,
            join: Some(join),
        })
    }

    pub(super) fn url(&self, repo_name: &str) -> String {
        format!("http://127.0.0.1:{}/{repo_name}", self.port)
    }
}

impl Drop for LoopbackGitHttp {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn git_fetches_remote_and_syncs_reusable_deploy_dir_preserving_ignored() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let (bare, dev_repo) = setup_bare_and_clone(temp.path())?;
    run_git(&bare, &["config", "http.receivepack", "true"])?;
    let srv = LoopbackGitHttp::start(temp.path())?;
    let remote_url = srv.url("origin.git");
    run_git(&dev_repo, &["remote", "set-url", "origin", &remote_url])?;
    commit_file(&dev_repo, ".gitignore", "node_modules/\n", "chore: ignore")?;
    let oid1 = commit_file(&dev_repo, "a.txt", "v1\n", "feat: v1")?;
    run_git(&dev_repo, &["push", "-u", "origin", "main"])?;

    let deploy_dir = temp.path().join("deploy-clone");
    run_git(temp.path(), &["clone", &remote_url, "deploy-clone"])?;
    fs::create_dir_all(deploy_dir.join("node_modules"))?;
    fs::write(deploy_dir.join("node_modules/marker"), "keep-me")?;
    fs::write(deploy_dir.join("a.txt"), "dirty-change\n")?;

    // 开发仓推送新提交
    let oid2 = commit_file(&dev_repo, "a.txt", "v2\n", "feat: v2")?;
    run_git(&dev_repo, &["push", "origin", "main"])?;

    let fetched = fetch_remote_branch(&deploy_dir, "origin", "main")?;
    assert_eq!(fetched, oid2);
    assert_ne!(fetched, oid1);

    // 未授权清理时，脏目录必须拒绝覆盖
    assert!(sync_reusable_deploy_dir(&deploy_dir, "main", &fetched, false).is_err());

    // 授权清理后，同步至最新提交且保留 .gitignore 内的 node_modules/marker
    let synced = sync_reusable_deploy_dir(&deploy_dir, "main", &fetched, true)?;
    assert_eq!(synced, oid2);
    assert_eq!(fs::read_to_string(deploy_dir.join("a.txt"))?, "v2\n");
    assert_eq!(
        fs::read_to_string(deploy_dir.join("node_modules/marker"))?,
        "keep-me"
    );
    Ok(())
}

#[test]
fn git_selective_release_branch_drops_middle_commit_and_detects_patch_match() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let (_, repo) = setup_bare_and_clone(temp.path())?;
    let oid_a = commit_file(&repo, "a.txt", "A\n", "feat: A")?;
    let oid_b = commit_file(&repo, "b.txt", "B\n", "feat: B")?;
    let oid_c = commit_file(&repo, "c.txt", "C\n", "feat: C")?;
    let oid_d = commit_file(&repo, "d.txt", "D\n", "feat: D")?;

    let recent = list_recent_commits(&repo, &oid_d, 20)?;
    let dropped = BTreeSet::from([oid_b.clone()]);
    let deploy_dir = temp.path().join("deploy-dir");
    run_git(
        temp.path(),
        &["clone", &repo.display().to_string(), "deploy-dir"],
    )?;

    let outcome = assemble_selective_release_branch(
        &repo,
        &ReleaseCheckoutMode::ReusableDir {
            dir: deploy_dir.clone(),
            allow_clean_reset: true,
        },
        &oid_d,
        &recent,
        &dropped,
        "release/test/r1",
        true,
    )?;

    let release_oid = match outcome {
        ReleaseBranchOutcome::Ready {
            branch,
            oid,
            picked_oids,
            dropped_oids,
            ..
        } => {
            assert_eq!(branch, "release/test/r1");
            assert_eq!(picked_oids, vec![oid_c.clone(), oid_d.clone()]);
            assert_eq!(dropped_oids, vec![oid_b.clone()]);
            assert!(deploy_dir.join("a.txt").exists());
            assert!(!deploy_dir.join("b.txt").exists());
            assert!(deploy_dir.join("c.txt").exists());
            assert!(deploy_dir.join("d.txt").exists());
            oid
        }
        ReleaseBranchOutcome::Conflict(cf) => {
            return Err(io::Error::other(format!("unexpected conflict: {:?}", cf)));
        }
    };

    // 拉取该发布提交回开发仓对象库，模拟后续开发分支继续提交 E
    run_git(
        &repo,
        &["fetch", &deploy_dir.display().to_string(), &release_oid],
    )?;
    let oid_e = commit_file(&repo, "e.txt", "E\n", "feat: E")?;

    let report = compare_branch_with_deployed(
        &repo,
        &oid_e,
        Some(&release_oid),
        std::slice::from_ref(&oid_b),
        20,
    )?;
    assert!(report.deployed_reachable);
    let status_of = |oid: &str| {
        report
            .commits
            .iter()
            .find(|i| i.commit.oid == oid)
            .map(|i| (i.status, i.previously_dropped))
    };
    assert_eq!(
        status_of(&oid_a),
        Some((CommitDeployStatus::DeployedExact, false))
    );
    assert_eq!(
        status_of(&oid_c),
        Some((CommitDeployStatus::DeployedPatchMatch, false))
    );
    assert_eq!(
        status_of(&oid_d),
        Some((CommitDeployStatus::DeployedPatchMatch, false))
    );
    assert_eq!(
        status_of(&oid_b),
        Some((CommitDeployStatus::PendingNew, true))
    );
    assert_eq!(
        status_of(&oid_e),
        Some((CommitDeployStatus::PendingNew, false))
    );
    assert!(report.server_only.is_empty());
    Ok(())
}

#[test]
fn git_selective_release_branch_reports_conflict_cleanly() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let (_, repo) = setup_bare_and_clone(temp.path())?;
    commit_file(&repo, "shared.txt", "line1\n", "feat: base")?;
    let oid_b = commit_file(&repo, "shared.txt", "line1\nline2-from-B\n", "feat: B")?;
    let oid_c = commit_file(
        &repo,
        "shared.txt",
        "line1\nline2-from-B\nline3-from-C\n",
        "feat: C",
    )?;
    let recent = list_recent_commits(&repo, &oid_c, 20)?;
    let dropped = BTreeSet::from([oid_b]);
    let wt_dir = temp.path().join("conflict-wt");

    let outcome = assemble_selective_release_branch(
        &repo,
        &ReleaseCheckoutMode::TempWorktree {
            dir: wt_dir.clone(),
        },
        &oid_c,
        &recent,
        &dropped,
        "release/test/conflict",
        true,
    )?;

    match outcome {
        ReleaseBranchOutcome::Conflict(cf) => {
            assert_eq!(cf.commit_oid, oid_c);
            assert!(cf.conflict_files.iter().any(|f| f == "shared.txt"));
            assert!(!wt_dir.exists(), "abort_on_conflict 应清理临时工作树");
        }
        ReleaseBranchOutcome::Ready { .. } => {
            return Err(io::Error::other("预期发生 cherry-pick 冲突但实际成功"));
        }
    }
    Ok(())
}

#[test]
fn git_selective_release_branch_temp_worktree_and_branch_cleanup() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let (_, repo) = setup_bare_and_clone(temp.path())?;
    commit_file(&repo, "a.txt", "A\n", "feat: A")?;
    let oid_b = commit_file(&repo, "b.txt", "B\n", "feat: B")?;
    let oid_c = commit_file(&repo, "c.txt", "C\n", "feat: C")?;
    let recent = list_recent_commits(&repo, &oid_c, 20)?;
    let wt_dir = temp.path().join("temp-wt");
    let dropped = BTreeSet::from([oid_b]);

    let outcome = assemble_selective_release_branch(
        &repo,
        &ReleaseCheckoutMode::TempWorktree {
            dir: wt_dir.clone(),
        },
        &oid_c,
        &recent,
        &dropped,
        "release/test/tmp-wt",
        true,
    )?;
    assert!(matches!(outcome, ReleaseBranchOutcome::Ready { .. }));
    assert!(wt_dir.join("c.txt").exists());
    gitspace_git::remove_detached_worktree(&repo, &wt_dir)?;
    delete_local_branch(&repo, "release/test/tmp-wt")?;
    assert!(resolve_commit_oid(&repo, "refs/heads/release/test/tmp-wt").is_err());
    Ok(())
}

#[test]
fn archive_packages_dir_fixes_permissions_checks_entry_and_rejects_symlinks() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let dist = temp.path().join("dist");
    fs::create_dir_all(dist.join("assets"))?;
    let index = dist.join("index.html");
    fs::write(&index, "<script src=\"/app/assets/main.js\"></script>")?;
    fs::set_permissions(&index, fs::Permissions::from_mode(0o600))?;
    fs::write(dist.join("assets/main.js"), "console.log(1);")?;

    let zip_out = temp.path().join("out/dist.zip");
    let verified = archive::verify_and_prepare_artifact(
        &dist,
        Some(&zip_out),
        true,
        true,
        Some("index.html"),
        Some("/app/"),
    )?;
    assert_eq!(verified.path, zip_out);
    assert!(verified.bytes > 0);
    assert!(verified.sha256.is_some());
    // 确认打包前权限已修复为全局可读（0644+）
    let mode = fs::metadata(&index)?.permissions().mode() & 0o777;
    assert_eq!(mode & 0o444, 0o444);

    // 前缀不匹配时拒绝
    assert!(
        archive::verify_and_prepare_artifact(
            &dist,
            Some(&temp.path().join("out/bad.zip")),
            true,
            true,
            Some("index.html"),
            Some("/other/"),
        )
        .is_err()
    );

    // 存在符号链接且 forbid_symlinks = true 时拒绝
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dist.join("assets/main.js"), dist.join("link.js"))?;
        assert!(
            archive::verify_and_prepare_artifact(
                &dist,
                Some(&temp.path().join("out/sym.zip")),
                true,
                true,
                Some("index.html"),
                None,
            )
            .is_err()
        );
    }
    Ok(())
}

#[test]
fn log_pruning_keeps_configured_count_and_preserves_unrelated_files() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let log_root = temp.path().join("logs");
    for i in 1..=5 {
        let dir = log_root.join(format!("run-100{i}-000-0"));
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("run.log"), format!("run {i}\n"))?;
        // 错开修改时间确保排序稳定
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    let notes_dir = log_root.join("notes");
    fs::create_dir_all(&notes_dir)?;
    fs::write(notes_dir.join("keep.txt"), "do not delete")?;

    let removed = logs::prune_old_entries(&log_root, 2, "run-")?;
    assert_eq!(removed, 3);
    assert!(notes_dir.join("keep.txt").is_file());
    let remaining: Vec<String> = fs::read_dir(&log_root)?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("run-"))
        .collect();
    assert_eq!(remaining.len(), 2);
    Ok(())
}

#[test]
fn legacy_cicd_config_json_deserializes_with_defaults() -> io::Result<()> {
    let legacy = r#"{
        "schema_version": 1,
        "environments": [{
            "id": "test",
            "name": "测试环境",
            "production": false,
            "require_0600": true,
            "deploy_args": ["{env}", "{target}"]
        }],
        "targets": [{
            "id": "api",
            "label": "API",
            "repo_rel": "api",
            "enabled": true,
            "build_cmd": ["mvn", "package"],
            "artifact_path": "target/*.jar"
        }],
        "resources": {
            "build_jobs": 1,
            "build_workers": 2,
            "node_heap_mb": 4096,
            "jvm_heap_mb": 2048,
            "background_nice": true,
            "use_cache": true
        }
    }"#;
    let cfg: CicdWorkspaceConfig =
        serde_json::from_str(legacy).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    assert_eq!(cfg.keep_runs, 5);
    assert_eq!(cfg.keep_logs, 30);
    assert!(!cfg.cache_enabled);
    assert_eq!(cfg.targets[0].remote_name, "origin");
    assert!(!cfg.targets[0].package_as_zip);
    assert!(!cfg.targets[0].use_build_cache);
    Ok(())
}

// ============================================================================
// Stage 2：外部 0600 .conf 同步与原生 SSH/SCP/sudo 服务器 CD 协议桩测试
// ============================================================================

/// 构造测试用密钥认证 `ServerSshConfig`（使用保留测试占位域名，不含真实内网地址）。
fn test_server_cfg(auth_mode: SshAuthMode) -> ServerSshConfig {
    ServerSshConfig {
        host: "deploy-host.example.invalid".into(),
        port: 2222,
        user: "deploy".into(),
        auth_mode,
        ssh_key_path: None,
        use_sudo: false,
        conf_prefix: "TEST".into(),
        remote_app_dir: "/opt/demo-app".into(),
        remote_upload_dir: "/tmp/demo-upload".into(),
        keep_uploaded_artifact: false,
        remote_script: "/opt/demo-app/deploy.sh".into(),
        remote_script_args: vec![
            "deploy".into(),
            "{target}".into(),
            "{remote_artifact}".into(),
        ],
        preflight_cmd: None,
        health_check_url: None,
        health_timeout_secs: 10,
        remote_ops: RemoteOpsTemplates::default(),
    }
}

#[test]
fn external_conf_roundtrip_preserves_comments_other_envs_and_enforces_0600() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let conf_path = temp.path().join("deploy.conf");
    let initial = "# 顶部注释\nPROD_SERVER_HOST='prod.example.invalid'\nPROD_SERVER_PASSWORD='prod-keep-secret'\n\n# 测试环境\nTEST_SERVER_HOST='old.example.invalid'\nTEST_SERVER_PASSWORD='old-secret'\n";
    fs::write(&conf_path, initial)?;
    fs::set_permissions(&conf_path, fs::Permissions::from_mode(0o644))?;

    // require_0600 = true 时必须拒绝 0644 文件
    assert!(read_external_conf(&conf_path, true).is_err());

    // 更新非密字段但留空密码，keep_existing_passwords_if_none=true 应保留原密码与 PROD 配置
    let srv = test_server_cfg(SshAuthMode::Password);
    sync_env_to_conf(
        &conf_path,
        "TEST",
        &srv,
        &EnvServerCredentials {
            ssh_password: None,
            sudo_password: None,
            ssh_key_path: None,
        },
        true,
    )?;

    let mode = fs::metadata(&conf_path)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let raw = fs::read_to_string(&conf_path)?;
    assert!(raw.contains("# 顶部注释"));
    assert!(raw.contains("PROD_SERVER_HOST='prod.example.invalid'"));
    assert!(raw.contains("PROD_SERVER_PASSWORD='prod-keep-secret'"));

    let (loaded, creds) = load_env_from_conf(&conf_path, "TEST", true)?;
    assert_eq!(loaded.host, "deploy-host.example.invalid");
    assert_eq!(loaded.port, 2222);
    assert_eq!(loaded.auth_mode, SshAuthMode::Password);
    assert_eq!(creds.ssh_password.as_deref(), Some("old-secret"));

    // 更新包含单引号的新密码并确认无损往返且 Debug 脱敏
    let tricky_pw = "pa'ss$word!1";
    sync_env_to_conf(
        &conf_path,
        "TEST",
        &srv,
        &EnvServerCredentials {
            ssh_password: Some(tricky_pw.into()),
            sudo_password: Some("sudo-val".into()),
            ssh_key_path: None,
        },
        true,
    )?;
    let (_, creds2) = load_env_from_conf(&conf_path, "TEST", true)?;
    assert_eq!(creds2.ssh_password.as_deref(), Some(tricky_pw));
    assert_eq!(creds2.sudo_password.as_deref(), Some("sudo-val"));
    let dbg = format!("{creds2:?}");
    assert!(!dbg.contains(tricky_pw));
    assert!(!dbg.contains("sudo-val"));
    assert!(dbg.contains("***"));
    Ok(())
}

#[test]
fn server_ssh_config_validation_rejects_shell_injection() -> io::Result<()> {
    let valid = test_server_cfg(SshAuthMode::Key);
    validate_server_ssh_config(&valid)?;

    let mut bad_host = valid.clone();
    bad_host.host = "host;id".into();
    assert!(validate_server_ssh_config(&bad_host).is_err());

    let mut dash_host = valid.clone();
    dash_host.host = "-oProxyCommand=id".into();
    assert!(validate_server_ssh_config(&dash_host).is_err());

    let mut bad_user = valid.clone();
    bad_user.user = "user$(whoami)".into();
    assert!(validate_server_ssh_config(&bad_user).is_err());

    let mut zero_port = valid.clone();
    zero_port.port = 0;
    assert!(validate_server_ssh_config(&zero_port).is_err());

    let mut rel_upload = valid.clone();
    rel_upload.remote_upload_dir = "tmp/relative".into();
    assert!(validate_server_ssh_config(&rel_upload).is_err());

    let mut dotdot_script = valid.clone();
    dotdot_script.remote_script = "/opt/app/../evil.sh".into();
    assert!(validate_server_ssh_config(&dotdot_script).is_err());

    let mut bad_url = valid;
    bad_url.health_check_url = Some("file:///etc/passwd".into());
    assert!(validate_server_ssh_config(&bad_url).is_err());
    Ok(())
}

/// 在本地独立目录执行实际生成的预检、占位、交付和清理命令。只替换传输与身份切换。
fn isolated_cd_transport(
    root: &Path,
    script: &str,
    passwords: Option<(&str, &str)>,
) -> io::Result<(ServerSshConfig, CdToolOverrides)> {
    let root = root.canonicalize()?;
    let ssh = root.join("fake-ssh");
    let scp = root.join("fake-scp");
    let deploy = root.join("deploy.sh");
    let events = root.join("events.log");
    let mut server = test_server_cfg(if passwords.is_some() {
        SshAuthMode::Password
    } else {
        SshAuthMode::Key
    });
    server.remote_upload_dir = root.display().to_string();
    server.remote_app_dir = root.display().to_string();
    server.remote_script = deploy.display().to_string();
    server.use_sudo = passwords.is_some();
    let login = passwords.map_or_else(String::new, |(pw, _)| {
        format!("printf 'Password: '\nIFS= read -r pw\ntest \"$pw\" = '{pw}' || exit 5\necho 'SSH_OK {pw}'")
    });
    let elevate = passwords.map_or_else(String::new, |(pw, sudo)| {
        format!(
            r#"case "$last" in
  *GITSPACE_SUDO_PROMPT*)
    marker=$(printf '%s' "$last" | sed -n 's/.*sudo -S -p \([^ ]*\).*/\1/p')
    printf '%s' "${{marker:-GITSPACE_SUDO_PROMPT:}}"
    IFS= read -r spw
    test "$spw" = '{sudo}' || exit 6
    echo 'SSH_SUDO_OK {pw} {sudo}' ;;
esac
sudo() {{ shift 3; "$@"; }}"#
        )
    });
    write_exec_script(
        &ssh,
        &format!("#!/bin/sh\nset -e\n{login}\nfor last do :; done\n{elevate}\neval \"$last\"\n"),
    )?;
    write_exec_script(
        &scp,
        &format!(
            r#"#!/bin/sh
set -e
{login}
while [ "$#" -gt 2 ]; do shift; done
dest=${{2#*:}}
case "$dest" in '{root}/gitspace-'*) ;; *) exit 2 ;; esac
echo "UPLOAD_START $dest" >> '{events}'
sleep 0.15
cp "$1" "$dest"
echo "UPLOAD_END $dest" >> '{events}'
"#,
            root = root.display(),
            events = events.display(),
        ),
    )?;
    write_exec_script(
        &deploy,
        &format!(
            "#!/bin/sh\nset -e\ntest -f \"$3\"\necho \"DEPLOY_START $2\" >> '{0}'\nsleep 0.05\necho \"DEPLOY_END $2\" >> '{0}'\n{script}\n",
            events.display(),
        ),
    )?;
    Ok((
        server,
        CdToolOverrides {
            ssh_bin: Some(ssh),
            scp_bin: Some(scp),
            curl_bin: None,
            expect_bin: passwords.map(|_| PathBuf::from("/usr/bin/expect")),
        },
    ))
}

#[cfg(unix)]
#[test]
fn cd_expect_uses_dynamic_sudo_nonce_and_unsets_password_env() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let (server, tools) = isolated_cd_transport(
        temp.path(),
        "echo deployed",
        Some(("ssh-pw-1", "sudo-pw-2")),
    )?;
    let creds = EnvServerCredentials {
        ssh_password: Some("ssh-pw-1".into()),
        sudo_password: Some("sudo-pw-2".into()),
        ..Default::default()
    };
    let scrubber = SecretScrubber::from_credentials(&creds);
    let cancel = Arc::new(AtomicBool::new(false));
    let lines = std::sync::Mutex::new(Vec::new());
    let res = preflight_remote_server(&server, &creds, &tools, &scrubber, &cancel, &|l| {
        if let Ok(mut g) = lines.lock() {
            g.push(l);
        }
    });
    if Path::new("/usr/bin/expect").is_file() {
        assert!(
            res.is_ok(),
            "preflight with dynamic sudo nonce failed: {res:?}"
        );
    }
    // 验证 Expect 脚本在 spawn 前清空密码环境变量且不再硬编码静态 sudo 提示符
    let cd_src = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cicd/cd.rs"))?;
    assert!(cd_src.contains("unset env(GITSPACE_SSH_PASSWORD)"));
    assert!(cd_src.contains("unset env(GITSPACE_SUDO_PASSWORD)"));
    assert!(cd_src.contains("GITSPACE_SUDO_PROMPT_MARKER"));
    Ok(())
}

#[test]
fn remote_health_probe_and_remote_quick_ops() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let count_file = temp.path().join("curl-count.txt");
    let fake_curl = temp.path().join("fake-curl");
    write_exec_script(
        &fake_curl,
        &format!(
            "#!/bin/sh\ncnt=0\nif [ -f \"{cf}\" ]; then cnt=$(cat \"{cf}\"); fi\ncnt=$((cnt+1))\necho \"$cnt\" > \"{cf}\"\nif [ \"$cnt\" -eq 1 ]; then printf '503'; exit 22; fi\nprintf '200'\nexit 0\n",
            cf = count_file.display()
        ),
    )?;
    let cmd_log = temp.path().join("ops.log");
    let fake_ssh = temp.path().join("fake-ssh");
    write_exec_script(
        &fake_ssh,
        &format!(
            "#!/bin/sh\nlast=''\nfor a in \"$@\"; do last=\"$a\"; done\necho \"$last\" >> \"{ol}\"\necho \"op-out:$last\"\nexit 0\n",
            ol = cmd_log.display()
        ),
    )?;

    let tools = CdToolOverrides {
        ssh_bin: Some(fake_ssh),
        scp_bin: None,
        curl_bin: Some(fake_curl),
        expect_bin: None,
    };
    let srv = test_server_cfg(SshAuthMode::Key);
    let creds = EnvServerCredentials::default();
    let scrubber = SecretScrubber::default();
    let cancel = Arc::new(AtomicBool::new(false));

    wait_for_http_health("http://127.0.0.1:9999/health", 10, &tools, &cancel, &|_| {})?;
    assert_eq!(fs::read_to_string(&count_file)?.trim(), "2");

    let (c1, _) = execute_remote_op(
        &srv,
        &creds,
        &tools,
        &scrubber,
        RemoteOpKind::Status,
        &cancel,
    )?;
    assert_eq!(c1, 0);
    let (c2, _) = execute_remote_op(
        &srv,
        &creds,
        &tools,
        &scrubber,
        RemoteOpKind::ListBackups,
        &cancel,
    )?;
    assert_eq!(c2, 0);
    let (c3, _) = execute_remote_op(
        &srv,
        &creds,
        &tools,
        &scrubber,
        RemoteOpKind::Rollback {
            version: Some("v2026.12.20".into()),
        },
        &cancel,
    )?;
    assert_eq!(c3, 0);
    let (c4, _) = execute_remote_op(
        &srv,
        &creds,
        &tools,
        &scrubber,
        RemoteOpKind::ServiceLogs,
        &cancel,
    )?;
    assert_eq!(c4, 0);

    // 注入式回滚版本号必须拦截
    assert!(
        execute_remote_op(
            &srv,
            &creds,
            &tools,
            &scrubber,
            RemoteOpKind::Rollback {
                version: Some("v1;rm -rf /".into()),
            },
            &cancel,
        )
        .is_err()
    );

    let logged = fs::read_to_string(&cmd_log)?;
    assert!(logged.contains("status"));
    assert!(logged.contains("list-backups"));
    assert!(logged.contains("rollback 'v2026.12.20'"));
    assert!(logged.contains("service logs"));
    Ok(())
}

// ============================================================================
// Stage 3：外部独立 Bash CI/CD 脚本静态解析、发现、建议、执行与日志读取测试
// ============================================================================

#[test]
fn bash_parser_extracts_envs_targets_flags_conf_and_dirs_statically() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let deploy_dir = temp.path().join("deploy");
    fs::create_dir_all(&deploy_dir)?;
    let side_effect = temp.path().join("must-not-exist.flag");
    let script_path = deploy_dir.join("pipeline.sh");
    let content = format!(
        r#"#!/usr/bin/env bash
# 多仓本地 CI/CD 一体化发布脚本
# 支持按环境与目标构建并上传
set -euo pipefail
touch "{flag}"
exit 99

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
CONF_FILE="$SCRIPT_DIR/deploy.conf"
LOG_DIR="${{LOG_DIR:-$SCRIPT_DIR/logs}}"
ARTIFACT_DIR="$SCRIPT_DIR/artifacts"
REPOS_DIR="$SCRIPT_DIR/repos"
TARGETS=(api web admin)

# --env <ENV> 目标环境
# --dry-run 预演
# --build-only 仅构建
# --deploy-only 仅发布
case "${{1:-}}" in
  test|prod) echo "$1" ;;
esac
case "${{1:-}}" in
  --env)
    shift 2 ;;
  --build-only)
    BUILD_ONLY=1 ;;
  --deploy-only)
    DEPLOY_ONLY=1 ;;
  --dry-run)
    DRY_RUN=1 ;;
esac
echo "$TEST_SERVER_HOST"
echo "$PROD_SERVER_HOST"
scp out.zip user@host:/tmp/
"#,
        flag = side_effect.display()
    );
    write_exec_script(&script_path, &content)?;

    let parsed = parse_bash_deploy_script(temp.path(), &script_path)?;
    assert!(
        !side_effect.exists(),
        "静态解析绝不能执行脚本或产生任何副作用"
    );
    assert_eq!(parsed.role, BashScriptRole::FullCicd);
    assert!(parsed.executable);
    assert!(parsed.environments.contains(&"test".to_owned()));
    assert!(parsed.environments.contains(&"prod".to_owned()));
    assert_eq!(parsed.targets, vec!["admin", "api", "web"]);
    let env_flag = parsed
        .flags
        .iter()
        .find(|f| f.flag == "--env")
        .ok_or_else(|| io::Error::other("缺少 --env 标志"))?;
    assert!(env_flag.takes_value);
    assert!(parsed.flags.iter().any(|f| f.flag == "--dry-run"));
    assert!(parsed.flags.iter().any(|f| f.flag == "--build-only"));
    assert!(parsed.flags.iter().any(|f| f.flag == "--deploy-only"));
    assert!(
        parsed
            .referenced_conf_files
            .iter()
            .any(|p| p.ends_with("deploy/deploy.conf"))
    );
    assert!(parsed.log_dirs.iter().any(|p| p.ends_with("deploy/logs")));
    assert!(
        parsed
            .artifact_dirs
            .iter()
            .any(|p| p.ends_with("deploy/artifacts"))
    );
    assert!(
        parsed
            .deploy_repos_dirs
            .iter()
            .any(|p| p.ends_with("deploy/repos"))
    );
    Ok(())
}

#[test]
fn bash_parser_detects_server_cd_script_and_repos_lock_with_credential_redaction() -> io::Result<()>
{
    let temp = tempfile::tempdir()?;
    let deploy_dir = temp.path().join("deploy");
    fs::create_dir_all(&deploy_dir)?;
    let lock_path = deploy_dir.join("repos.lock.conf");
    fs::write(
        &lock_path,
        "# 锁定仓库清单\napi|https://alice:top-secret-pw@git.example.invalid/org/api.git|main|repos/api\nweb ssh://bob:pw2@git.example.invalid/org/web.git develop repos/web\n",
    )?;
    let entries = parse_repos_lock_file(&lock_path)?;
    assert_eq!(entries.len(), 2);
    let api = &entries[0];
    assert_eq!(api.key, "api");
    assert_eq!(api.branch.as_deref(), Some("main"));
    let hint = api
        .remote_hint
        .as_deref()
        .ok_or_else(|| io::Error::other("缺少 remote_hint"))?;
    assert!(!hint.contains("top-secret-pw"));
    assert!(hint.contains("://***@git.example.invalid"));
    assert!(
        entries[1]
            .remote_hint
            .as_deref()
            .is_some_and(|u| !u.contains("pw2") && u.contains("://***@"))
    );

    let srv_script = deploy_dir.join("server-deploy.sh");
    write_exec_script(
        &srv_script,
        r#"#!/usr/bin/env bash
# 远端部署脚本
LOCK_FILE="$SCRIPT_DIR/repos.lock.conf"
flock -n 9 || exit 1
case "${1:-}" in
  deploy) systemctl restart app ;;
  rollback) echo rollback ;;
  list-backups) ls -1 ;;
  status) systemctl status app ;;
  service) echo svc ;;
esac
"#,
    )?;
    let parsed = parse_bash_deploy_script(temp.path(), &srv_script)?;
    assert_eq!(parsed.role, BashScriptRole::ServerDeploy);
    assert!(parsed.subcommands.contains(&"deploy".to_owned()));
    assert!(parsed.subcommands.contains(&"rollback".to_owned()));
    assert!(parsed.subcommands.contains(&"list-backups".to_owned()));
    assert!(parsed.subcommands.contains(&"status".to_owned()));
    assert_eq!(parsed.lock_entries.len(), 2);
    assert!(parsed.lock_entries.iter().all(|e| {
        e.remote_hint
            .as_deref()
            .is_none_or(|u| !u.contains("top-secret-pw") && !u.contains("pw2"))
    }));
    Ok(())
}

#[test]
fn bash_discovery_scans_conventional_dirs_skips_tests_and_honors_extra_paths() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let d1 = temp.path().join("deploy");
    let d2 = temp.path().join("scripts/deploy");
    let custom = temp.path().join("custom-ops");
    fs::create_dir_all(&d1)?;
    fs::create_dir_all(&d2)?;
    fs::create_dir_all(&custom)?;

    write_exec_script(&d1.join("deploy-all.sh"), "#!/bin/sh\n# --build-only\n")?;
    write_exec_script(&d1.join("test-deploy.sh"), "#!/bin/sh\necho skip\n")?;
    write_exec_script(&d2.join("publish.sh"), "#!/bin/sh\n# deploy\n")?;
    let extra_script = custom.join("extra-cd.sh");
    write_exec_script(&extra_script, "#!/bin/sh\n# systemctl restart x\n")?;

    let found = discover_bash_deploy_scripts(temp.path(), &[custom.display().to_string()]);
    let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"deploy-all.sh"));
    assert!(names.contains(&"publish.sh"));
    assert!(names.contains(&"extra-cd.sh"));
    assert!(!names.contains(&"test-deploy.sh"));
    Ok(())
}

#[test]
fn execute_external_bash_script_streams_scrubbed_logs_and_respects_manual_guard() -> io::Result<()>
{
    let temp = tempfile::tempdir()?;
    let secret = "bash-run-secret-42";
    let script = temp.path().join("run-me.sh");
    write_exec_script(
        &script,
        &format!("#!/bin/sh\necho \"args=$*\"\necho \"leak={secret}\"\nexit 0\n"),
    )?;
    let log_root = temp.path().join("bash-logs");
    let scrubber = SecretScrubber::new([secret.to_owned()]);
    let cancel = Arc::new(AtomicBool::new(false));

    // 人工验收保护期拦截未带安全参数的运行
    let blocked = execute_external_bash_script(
        &script,
        &["--env".into(), "prod".into()],
        temp.path(),
        &log_root,
        10,
        true,
        &scrubber,
        &cancel,
        &|_| {},
    );
    assert!(blocked.is_err());

    // 携带 --dry-run 允许运行并脱敏输出
    let streamed = Arc::new(Mutex::new(Vec::<String>::new()));
    let streamed_cb = Arc::clone(&streamed);
    let res = execute_external_bash_script(
        &script,
        &["--env".into(), "test".into(), "--dry-run".into()],
        temp.path(),
        &log_root,
        10,
        true,
        &scrubber,
        &cancel,
        &move |l| {
            if let Ok(mut g) = streamed_cb.lock() {
                g.push(l);
            }
        },
    )?;
    assert!(res.passed);
    assert_eq!(res.exit_code, 0);
    let tail_text = res.log_tail.join("\n");
    assert!(tail_text.contains("args=--env test --dry-run"));
    assert!(tail_text.contains("leak=***"));
    assert!(!tail_text.contains(secret));
    let log_path = res
        .run_log_path
        .as_deref()
        .ok_or_else(|| io::Error::other("缺少 bash 运行日志路径"))?;
    let file_text = fs::read_to_string(log_path)?;
    assert!(!file_text.contains(secret));
    assert!(
        streamed
            .lock()
            .map(|g| !g.is_empty() && g.iter().all(|l| !l.contains(secret)))
            .unwrap_or(false)
    );
    Ok(())
}

#[test]
fn suggest_config_from_bash_script_maps_paths_cleanly() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let deploy_dir = temp.path().join("deploy");
    fs::create_dir_all(&deploy_dir)?;
    let existing_conf = deploy_dir.join("prod.conf");
    fs::write(&existing_conf, "# placeholder\n")?;
    let script = deploy_dir.join("deploy.sh");
    write_exec_script(
        &script,
        r#"#!/usr/bin/env bash
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
CONF_A="$SCRIPT_DIR/missing.conf"
CONF_B="$SCRIPT_DIR/prod.conf"
LOG_DIR="$SCRIPT_DIR/logs"
ARTIFACT_DIR="$SCRIPT_DIR/dist"
REPOS_DIR="$SCRIPT_DIR/repos"
TARGETS=(svc-a svc-b)
case "${1:-}" in test|prod) ;; esac
"#,
    )?;
    let parsed = parse_bash_deploy_script(temp.path(), &script)?;
    let sug = suggest_config_from_bash_script(&parsed);
    assert_eq!(
        sug.conf_path.as_deref(),
        Some(existing_conf.display().to_string()).as_deref()
    );
    assert!(
        sug.log_dir
            .as_deref()
            .is_some_and(|p| p.ends_with("deploy/logs"))
    );
    assert!(
        sug.artifact_dir
            .as_deref()
            .is_some_and(|p| p.ends_with("deploy/dist"))
    );
    assert!(
        sug.deploy_repos_root
            .as_deref()
            .is_some_and(|p| p.ends_with("deploy/repos"))
    );
    assert_eq!(sug.targets, vec!["svc-a", "svc-b"]);
    assert_eq!(sug.environments, vec!["prod", "test"]);
    Ok(())
}

#[test]
fn read_log_tail_lines_returns_bounded_tail() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let log = temp.path().join("sample.log");
    let content: String = (1..=12).map(|i| format!("line-{i}\n")).collect();
    fs::write(&log, content)?;
    let tail = read_log_tail_lines(&log, 4)?;
    assert_eq!(tail, vec!["line-9", "line-10", "line-11", "line-12"]);
    assert!(read_log_tail_lines(&temp.path().join("missing.log"), 10).is_err());
    Ok(())
}

// ============================================================================
// Stage 4：服务器预览水合、脚本编辑/模板创建、配置提取与工具链环境装配测试
// ============================================================================

#[test]
fn load_env_from_conf_infers_default_remote_script_from_app_dir() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let conf_path = temp.path().join("deploy.conf");
    fs::write(
        &conf_path,
        concat!(
            "TEST_SERVER_HOST='demo-host.example.invalid'\n",
            "TEST_SERVER_PORT='2222'\n",
            "TEST_SERVER_USER='deployer'\n",
            "TEST_REMOTE_APP_DIR='/opt/demo-app/'\n",
        ),
    )?;
    fs::set_permissions(&conf_path, fs::Permissions::from_mode(0o600))?;

    let (srv, creds) = load_env_from_conf(&conf_path, "TEST", true)?;
    assert_eq!(srv.host, "demo-host.example.invalid");
    assert_eq!(srv.port, 2222);
    assert_eq!(srv.user, "deployer");
    assert_eq!(srv.remote_app_dir, "/opt/demo-app/");
    assert_eq!(srv.remote_script, "/opt/demo-app/deploy.sh");
    assert!(creds.ssh_password.is_none());
    Ok(())
}

#[test]
fn resolve_env_server_preview_hydrates_from_conf_without_exposing_passwords() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let conf_path = temp.path().join("deploy.conf");
    let secret = "stub-ssh-secret-value";
    let sudo_secret = "stub-sudo-secret-value";
    fs::write(
        &conf_path,
        format!(
            "TEST_SERVER_HOST='preview.example.invalid'\n\
             TEST_SERVER_PORT='2200'\n\
             TEST_SERVER_USER='ops'\n\
             TEST_SERVER_PASSWORD='{secret}'\n\
             TEST_SERVER_SUDO_PASSWORD='{sudo_secret}'\n\
             TEST_REMOTE_APP_DIR='/srv/sample'\n"
        ),
    )?;
    fs::set_permissions(&conf_path, fs::Permissions::from_mode(0o600))?;

    let env = DeployEnv {
        id: "test".into(),
        name: "测试环境".into(),
        production: false,
        config_path: Some(conf_path.display().to_string()),
        require_0600: true,
        deploy_script: None,
        deploy_args: vec![],
        server: None,
    };

    let preview = resolve_env_server_preview(&env)
        .ok_or_else(|| io::Error::other("预期能从外部 .conf 自动水合服务器预览"))?;
    assert!(preview.from_conf_fallback);
    assert!(preview.conf_exists);
    assert!(preview.conf_is_0600);
    assert!(preview.has_ssh_password);
    assert!(preview.has_sudo_password);
    assert_eq!(preview.server.host, "preview.example.invalid");
    assert_eq!(preview.server.port, 2200);
    assert_eq!(preview.server.user, "ops");
    assert_eq!(preview.server.remote_script, "/srv/sample/deploy.sh");
    let debug_str = format!("{preview:?}");
    assert!(!debug_str.contains(secret));
    assert!(!debug_str.contains(sudo_secret));
    Ok(())
}

#[test]
fn bash_discovery_skips_hidden_dotfiles_and_parses_quoted_lock_array() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let deploy_dir = temp.path().join("deploy");
    fs::create_dir_all(&deploy_dir)?;
    let visible = deploy_dir.join("deploy-demo.sh");
    let hidden = deploy_dir.join(".codex-temp-build.sh");
    write_exec_script(
        &visible,
        "#!/usr/bin/env bash\nTARGET_KEYS=(api web)\necho ok\n",
    )?;
    write_exec_script(&hidden, "#!/usr/bin/env bash\necho hidden\n")?;

    let lock_file = deploy_dir.join("repos.lock.conf");
    fs::write(
        &lock_file,
        concat!(
            "REPOSITORY_LOCKS=(\n",
            "  'backend/demo-api|https://example.invalid/org/demo-api.git|demo/develop'\n",
            "  'frontend/demo-web|https://example.invalid/org/demo-web.git|main'\n",
            ")\n",
        ),
    )?;

    let found = discover_bash_deploy_scripts(temp.path(), &[]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "deploy-demo.sh");
    assert_eq!(found[0].targets, vec!["api", "web"]);

    let locks = parse_repos_lock_file(&lock_file)?;
    assert_eq!(locks.len(), 2);
    assert_eq!(locks[0].key, "demo-api");
    assert_eq!(locks[0].rel_dir.as_deref(), Some("backend/demo-api"));
    assert_eq!(locks[0].branch.as_deref(), Some("demo/develop"));
    assert_eq!(locks[1].key, "demo-web");
    assert_eq!(locks[1].branch.as_deref(), Some("main"));
    Ok(())
}

#[test]
fn bash_script_create_read_save_preserves_executable_mode() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let created = create_bash_script_from_template(
        temp.path(),
        "deploy/custom",
        BashScriptTemplate::LocalDeploy,
    )?;
    assert!(created.ends_with("deploy/custom.sh"));
    assert!(created.is_file());
    let mode_before = fs::metadata(&created)?.permissions().mode() & 0o777;
    assert_ne!(mode_before & 0o111, 0);

    // 禁止覆盖已存在脚本与包含 .. 路径穿越
    assert!(
        create_bash_script_from_template(
            temp.path(),
            "deploy/custom.sh",
            BashScriptTemplate::Blank
        )
        .is_err()
    );
    assert!(
        create_bash_script_from_template(temp.path(), "../escape.sh", BashScriptTemplate::Blank)
            .is_err()
    );

    let initial = read_bash_script_content(&created)?;
    assert!(initial.contains("#!/usr/bin/env bash"));
    let updated = format!("{initial}\n# custom-marker\n");
    save_bash_script_content(&created, &updated, false)?;
    assert_eq!(read_bash_script_content(&created)?, updated);
    let mode_after = fs::metadata(&created)?.permissions().mode() & 0o777;
    assert_ne!(mode_after & 0o111, 0);
    Ok(())
}

#[test]
fn extract_cicd_config_from_deploy_dir_populates_non_secret_server_and_branches() -> io::Result<()>
{
    let temp = tempfile::tempdir()?;
    let deploy_dir = temp.path().join("deploy");
    let logs_dir = deploy_dir.join("logs");
    let artifacts_dir = deploy_dir.join("artifacts");
    let repos_dir = deploy_dir.join("repos");
    let api_reusable = repos_dir.join("backend/demo-api");
    fs::create_dir_all(&logs_dir)?;
    fs::create_dir_all(&artifacts_dir)?;
    fs::create_dir_all(api_reusable.join(".git"))?;

    let conf_path = deploy_dir.join("deploy.conf");
    let secret = "extract-never-persist-secret";
    fs::write(
        &conf_path,
        format!(
            "TEST_SERVER_HOST='extract.example.invalid'\n\
             TEST_SERVER_PORT='22'\n\
             TEST_SERVER_USER='ops'\n\
             TEST_SERVER_PASSWORD='{secret}'\n\
             TEST_REMOTE_APP_DIR='/opt/extract-app'\n"
        ),
    )?;
    fs::set_permissions(&conf_path, fs::Permissions::from_mode(0o600))?;

    fs::write(
        deploy_dir.join("repos.lock.conf"),
        "REPOSITORY_LOCKS=(\n  'backend/demo-api|https://example.invalid/org/demo-api.git|release/dev'\n)\n",
    )?;
    write_exec_script(
        &deploy_dir.join("deploy-local.sh"),
        "#!/usr/bin/env bash\nCONF_FILE=\"$SCRIPT_DIR/deploy.conf\"\necho ok\n",
    )?;

    let mut cfg = CicdWorkspaceConfig {
        environments: vec![DeployEnv {
            id: "test".into(),
            name: "测试环境".into(),
            production: false,
            config_path: None,
            require_0600: true,
            deploy_script: None,
            deploy_args: vec![],
            server: None,
        }],
        targets: vec![
            CicdTargetConfig {
                id: "demo-api".into(),
                label: "demo-api".into(),
                repo_rel: "demo-api".into(),
                build_cmd: vec!["mvn".into(), "package".into()],
                artifact_path: "target/app.jar".into(),
                ..base_target_config("demo-api", "demo-api".into())
            },
            CicdTargetConfig {
                id: "demo-web".into(),
                label: "demo-web".into(),
                repo_rel: "demo-web".into(),
                build_cmd: vec!["pnpm".into(), "build".into()],
                artifact_path: "dist".into(),
                ..base_target_config("demo-web", "demo-web".into())
            },
        ],
        ..CicdWorkspaceConfig::default()
    };

    let mut cur_branches = BTreeMap::new();
    cur_branches.insert("demo-web".into(), "web/develop".into());
    let summary = extract_cicd_config_from_deploy_dir(temp.path(), &mut cfg, &cur_branches);
    assert_eq!(summary.environments_updated, 1);
    assert_eq!(summary.targets_updated, 2);
    assert!(summary.dirs_updated);
    assert_eq!(summary.lock_entries_found, 1);

    let srv = cfg.environments[0]
        .server
        .as_ref()
        .ok_or_else(|| io::Error::other("预期环境已填充非密 server 配置"))?;
    assert_eq!(srv.host, "extract.example.invalid");
    assert_eq!(srv.remote_script, "/opt/extract-app/deploy.sh");
    assert_eq!(cfg.targets[0].dev_branch.as_deref(), Some("release/dev"));
    assert!(cfg.targets[0].reusable_deploy_dir.is_some());
    assert!(cfg.targets[0].use_build_cache);
    assert!(!cfg.targets[0].package_as_zip);
    assert_eq!(cfg.targets[1].dev_branch.as_deref(), Some("web/develop"));
    assert!(cfg.targets[1].package_as_zip);
    assert!(cfg.targets[1].forbid_symlinks);

    let serialized =
        serde_json::to_string(&cfg).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    assert!(!serialized.contains(secret));
    Ok(())
}

#[test]
fn toolchain_env_merges_extra_paths_mise_and_resolves_executable() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let custom_bin = temp.path().join("custom-bin");
    fs::create_dir_all(&custom_bin)?;
    let tool = custom_bin.join("fake-gitspace-tool");
    write_exec_script(&tool, "#!/bin/sh\necho ok\n")?;

    let conf_bin = temp.path().join("conf-bin");
    fs::create_dir_all(&conf_bin)?;
    let conf_tool = conf_bin.join("fake-conf-tool");
    write_exec_script(&conf_tool, "#!/bin/sh\necho conf\n")?;

    let cfg = CicdToolchainConfig {
        inherit_login_shell_env: false,
        use_mise: false,
        mise_bin_override: None,
        extra_path_dirs: vec![custom_bin.display().to_string()],
        env_overrides: BTreeMap::from([("DEMO_TOOLCHAIN_FLAG".into(), "enabled".into())]),
    };
    let (path_val, env_map) = build_effective_toolchain_env(&cfg, &[conf_tool]);
    let parts: Vec<&str> = path_val.split(':').collect();
    assert_eq!(parts[0], custom_bin.display().to_string());
    assert!(parts.contains(&conf_bin.display().to_string().as_str()));
    assert_eq!(
        env_map.get("DEMO_TOOLCHAIN_FLAG").map(String::as_str),
        Some("enabled")
    );
    let resolved = resolve_executable_in_path("fake-gitspace-tool", &path_val);
    assert_eq!(resolved, tool.display().to_string());
    assert_eq!(
        resolve_executable_in_path("nonexistent-gitspace-tool-xyz", &path_val),
        "nonexistent-gitspace-tool-xyz"
    );
    Ok(())
}

/// 验证目录级工具链环境构建会忽略不存在的目录且保留显式环境变量覆写。
#[test]
fn toolchain_env_for_dir_honors_overrides_and_skips_missing_dir() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let cfg = CicdToolchainConfig {
        inherit_login_shell_env: false,
        use_mise: true,
        mise_bin_override: None,
        extra_path_dirs: vec![],
        env_overrides: BTreeMap::from([("JAVA_HOME".into(), "/custom/jdk".into())]),
    };
    let (_, env_map) = build_effective_toolchain_env_for_dir(&cfg, &[], Some(tmp.path()));
    assert_eq!(
        env_map.get("JAVA_HOME").map(String::as_str),
        Some("/custom/jdk")
    );
    let (_, missing_env) =
        build_effective_toolchain_env_for_dir(&cfg, &[], Some(&tmp.path().join("nope")));
    assert_eq!(
        missing_env.get("JAVA_HOME").map(String::as_str),
        Some("/custom/jdk")
    );
    Ok(())
}

/// 验证登录 Shell 环境输出解析会忽略前置噪音、仅取最后一个标记，并按白名单过滤敏感变量。
#[test]
fn parse_shell_env_output_uses_last_marker_and_allowlist() {
    let raw = b"welcome banner\n__GITSPACE_ENV__\0PATH=/old\0__GITSPACE_ENV__\0PATH=/usr/bin:/opt/homebrew/bin\0JAVA_HOME=/Library/Java/jdk21\0SECRET_TOKEN=should_drop\0EMPTY=\0";
    let parsed = super::toolchain::parse_shell_env_output(raw);
    assert_eq!(
        parsed.get("PATH").map(String::as_str),
        Some("/usr/bin:/opt/homebrew/bin")
    );
    assert_eq!(
        parsed.get("JAVA_HOME").map(String::as_str),
        Some("/Library/Java/jdk21")
    );
    assert!(!parsed.contains_key("SECRET_TOKEN"));
    assert!(!parsed.contains_key("EMPTY"));
}

#[test]
#[cfg(unix)]
fn summarize_command_failure_extracts_pnpm_maven_and_missing_hints() {
    use std::os::unix::process::ExitStatusExt;
    let make_status = |code: i32| std::process::ExitStatus::from_raw(code << 8);

    let pnpm_lines = vec![
        "undefined".to_owned(),
        "\u{1b}[31mERR_PNPM_RECURSIVE_EXEC_FIRST_FAIL\u{1b}[0m Command \"cross-env\" not found"
            .to_owned(),
        "Exit status 254".to_owned(),
        "WARN  Local package.json exists, but node_modules missing, did you mean to install?"
            .to_owned(),
    ];
    let pnpm_msg = summarize_command_failure("pnpm", make_status(254), &[], &pnpm_lines);
    assert!(pnpm_msg.contains("退出码 254"));
    assert!(pnpm_msg.contains("cross-env"));
    assert!(pnpm_msg.contains("node_modules missing"));
    assert!(pnpm_msg.contains("缺少依赖"));
    assert!(!pnpm_msg.contains("\u{1b}["));

    let mvn_lines = vec![
        "[INFO] Building demo-api".to_owned(),
        "[ERROR] Failed to execute goal org.apache.maven.plugins:maven-compiler-plugin".to_owned(),
    ];
    let mvn_msg = summarize_command_failure("mvn", make_status(1), &mvn_lines, &mvn_lines);
    assert!(mvn_msg.contains("[ERROR]"));

    let remote_msg = describe_remote_failure("远端服务器预检", 11, &[]);
    assert!(remote_msg.contains("SSH 密码认证失败"));
    let remote_24 = describe_remote_failure("远端服务器预检", 24, &[]);
    assert!(remote_24.contains("可执行权限"));
}

#[test]
fn module_command_validates_tokens_and_strips_ansi_output() -> io::Result<()> {
    use crate::cicd::cd::validate_remote_token;
    assert!(validate_remote_token("jar", "模块名").is_ok());
    assert!(validate_remote_token("web-shell_01.prod", "目标参数").is_ok());
    assert!(validate_remote_token("", "模块名").is_err());
    assert!(validate_remote_token("-rf", "目标参数").is_err());
    assert!(validate_remote_token("jar;id", "模块名").is_err());
    assert!(validate_remote_token("app/$(whoami)", "目标参数").is_err());

    let temp = tempfile::tempdir()?;
    let ssh_stub = temp.path().join("ssh");
    write_exec_script(
        &ssh_stub,
        "#!/bin/sh\nprintf '\\033[32mOK\\033[0m %s\\n' \"$*\"\n",
    )?;
    let server = ServerSshConfig {
        host: "127.0.0.1".into(),
        port: 22,
        user: "deploy".into(),
        auth_mode: SshAuthMode::Key,
        remote_script: "/opt/app/deploy.sh".into(),
        ..ServerSshConfig::default()
    };
    let creds = EnvServerCredentials::default();
    let tools = CdToolOverrides {
        ssh_bin: Some(ssh_stub),
        ..CdToolOverrides::default()
    };
    let scrubber = SecretScrubber::from_credentials(&creds);
    let cancel = Arc::new(AtomicBool::new(false));

    let bad = execute_remote_op(
        &server,
        &creds,
        &tools,
        &scrubber,
        RemoteOpKind::ModuleCommand {
            module: "jar;rm".into(),
            action: "status".into(),
            target: None,
            extra: None,
        },
        &cancel,
    );
    assert!(bad.is_err());

    let (code, lines) = execute_remote_op(
        &server,
        &creds,
        &tools,
        &scrubber,
        RemoteOpKind::ModuleCommand {
            module: "frontend".into(),
            action: "list-backups".into(),
            target: Some("web-app".into()),
            extra: None,
        },
        &cancel,
    )?;
    assert_eq!(code, 0);
    let joined = lines.join("\n");
    assert!(!joined.contains('\x1b'), "ANSI escape leaked: {joined:?}");
    assert!(joined.contains("OK"), "missing expected stdout: {joined:?}");
    assert!(
        joined.contains("frontend"),
        "missing module arg: {joined:?}"
    );
    assert!(
        joined.contains("list-backups"),
        "missing action arg: {joined:?}"
    );
    assert!(joined.contains("web-app"), "missing target arg: {joined:?}");
    Ok(())
}

#[test]
fn resolve_js_preflight_detects_missing_deps_and_pnpm_monorepo_build_deps() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::write(
        root.join("package.json"),
        r#"{"name":"demo-monorepo","scripts":{"build:deps":"turbo run build --filter=\"!@demo/web\""}}"#,
    )?;
    fs::write(root.join("pnpm-workspace.yaml"), "packages:\n  - apps/*\n")?;
    fs::write(root.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n")?;

    let build_cmd = vec![
        "/usr/local/bin/pnpm".into(),
        "-F".into(),
        "@demo/web".into(),
        "run".into(),
        "build".into(),
    ];
    // 缺少 node_modules 时应先安装再预构建 build:deps（并透传 --concurrency，保留显式路径）
    let steps = resolve_js_preflight_commands(root, &build_cmd, &[], 3);
    assert_eq!(steps.len(), 2);
    assert_eq!(
        steps[0].1,
        vec![
            "/usr/local/bin/pnpm",
            "install",
            "--frozen-lockfile",
            "--prefer-offline"
        ]
    );
    assert_eq!(
        steps[1].1,
        vec![
            "/usr/local/bin/pnpm",
            "run",
            "build:deps",
            "--concurrency=3"
        ]
    );

    // 已有完整 node_modules 后仅保留 build:deps
    fs::create_dir_all(root.join("node_modules"))?;
    fs::write(root.join("node_modules/.modules.yaml"), "packages: {}\n")?;
    let steps2 = resolve_js_preflight_commands(root, &build_cmd, &[], 2);
    assert_eq!(steps2.len(), 1);
    assert_eq!(
        steps2[0].1,
        vec![
            "/usr/local/bin/pnpm",
            "run",
            "build:deps",
            "--concurrency=2"
        ]
    );

    // 显式携带 ... 依赖过滤或顶层 pnpm run build 不重复生成 build:deps
    let with_deps_filter = vec![
        "pnpm".into(),
        "--filter".into(),
        "@demo/web...".into(),
        "run".into(),
        "build".into(),
    ];
    assert!(resolve_js_preflight_commands(root, &with_deps_filter, &[], 2).is_empty());
    let root_build = vec!["pnpm".into(), "run".into(), "build".into()];
    assert!(resolve_js_preflight_commands(root, &root_build, &[], 2).is_empty());

    // 显式 pre_build_cmd 优先于自动探测
    let explicit = vec!["pnpm".into(), "run".into(), "custom:pre".into()];
    let steps3 = resolve_js_preflight_commands(root, &build_cmd, &explicit, 2);
    assert_eq!(steps3.len(), 1);
    assert_eq!(steps3[0].1, explicit);
    Ok(())
}

#[test]
fn summarize_command_failure_adds_monorepo_hint_for_missing_stylesheet() {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        let status = std::process::ExitStatus::from_raw(1 << 8);
        let lines = vec!["Error: Can't find stylesheet to import.".to_owned()];
        let msg = summarize_command_failure("pnpm", status, &[], &lines);
        assert!(msg.contains("Monorepo 工作区内部依赖"));
    }
}

#[test]
fn resolve_js_preflight_handles_incomplete_nm_abs_bin_filters_and_compound_scripts()
-> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::write(root.join("pnpm-workspace.yaml"), "packages:\n  - apps/*\n")?;
    fs::write(root.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n")?;
    fs::write(
        root.join("package.json"),
        r#"{"name":"demo-monorepo","scripts":{"build:deps":"turbo run build --filter=@demo/*"}}"#,
    )?;
    // 仅存在空 node_modules（缺少 .modules.yaml）仍应触发依赖安装。
    fs::create_dir_all(root.join("node_modules"))?;
    let abs_pnpm = "/custom/bin/pnpm".to_owned();
    let steps = resolve_js_preflight_commands(
        root,
        &[
            abs_pnpm.clone(),
            "-F".into(),
            "@demo/web".into(),
            "run".into(),
            "build".into(),
        ],
        &[],
        3,
    );
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].1[0], abs_pnpm);
    assert_eq!(steps[0].1[1], "install");
    assert_eq!(
        steps[1].1,
        vec![
            abs_pnpm.clone(),
            "run".to_owned(),
            "build:deps".to_owned(),
            "--concurrency=3".to_owned(),
        ]
    );

    // 补齐 .modules.yaml 后不再重复安装。
    fs::write(root.join("node_modules/.modules.yaml"), "packages: {}\n")?;
    let steps_after = resolve_js_preflight_commands(
        root,
        &[
            abs_pnpm.clone(),
            "--filter=@demo/web...".into(),
            "--filter".into(),
            "!@demo/e2e".into(),
            "build".into(),
        ],
        &[],
        2,
    );
    assert!(steps_after.is_empty(), "带 ... 过滤不应触发重复 build:deps");

    // 目标本身就是 build:deps 时不能递归追加前置 build:deps。
    let self_steps = resolve_js_preflight_commands(
        root,
        &[
            abs_pnpm.clone(),
            "-F=@demo/web".into(),
            "run".into(),
            "build:deps".into(),
        ],
        &[],
        2,
    );
    assert!(self_steps.is_empty());

    // 复合脚本含 && 时不得在末尾误追加 --concurrency。
    fs::write(
        root.join("package.json"),
        r#"{"name":"demo-monorepo","scripts":{"build:deps":"turbo run build && echo done"}}"#,
    )?;
    let cmp_steps = resolve_js_preflight_commands(
        root,
        &[
            abs_pnpm.clone(),
            "-F".into(),
            "@demo/web".into(),
            "run".into(),
            "build".into(),
        ],
        &[],
        4,
    );
    assert_eq!(cmp_steps.len(), 1);
    assert_eq!(
        cmp_steps[0].1,
        vec![abs_pnpm, "run".to_owned(), "build:deps".to_owned()]
    );

    // Yarn PnP 跳过 node_modules 安装。
    let pnp = tempfile::tempdir()?;
    fs::write(pnp.path().join("package.json"), r#"{"name":"pnp"}"#)?;
    fs::write(pnp.path().join("yarn.lock"), "")?;
    fs::write(pnp.path().join(".pnp.cjs"), "")?;
    assert!(
        resolve_js_preflight_commands(pnp.path(), &["yarn".into(), "build".into()], &[], 1)
            .is_empty()
    );

    // Yarn Berry (.yarnrc.yml) 使用 --immutable。
    let berry = tempfile::tempdir()?;
    fs::write(berry.path().join("package.json"), r#"{"name":"berry"}"#)?;
    fs::write(berry.path().join("yarn.lock"), "")?;
    fs::write(
        berry.path().join(".yarnrc.yml"),
        "nodeLinker: node-modules\n",
    )?;
    let berry_steps =
        resolve_js_preflight_commands(berry.path(), &["yarn".into(), "build".into()], &[], 1);
    assert_eq!(berry_steps[0].1, vec!["yarn", "install", "--immutable"]);
    Ok(())
}

// ============================================================================
// CD 部署逻辑提取、模板展开、诊断优先级与 Stage 5b 原子性收敛测试
// ============================================================================

#[test]
fn extract_cicd_config_parses_modular_server_and_local_cd_rules() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let deploy_dir = temp.path().join("deploy");
    fs::create_dir_all(&deploy_dir)?;
    let conf_path = deploy_dir.join("deploy.conf");
    fs::write(
        &conf_path,
        concat!(
            "TEST_SERVER_HOST='deploy-test.example.invalid'\n",
            "TEST_SERVER_PORT='22'\n",
            "TEST_SERVER_USER='ops'\n",
            "TEST_REMOTE_APP_DIR='/opt/demo-app'\n",
        ),
    )?;
    fs::set_permissions(&conf_path, fs::Permissions::from_mode(0o600))?;

    write_exec_script(
        &deploy_dir.join("deploy.sh"),
        r#"#!/usr/bin/env bash
# 统一部署脚本
# 用法: ./deploy.sh [-y] <模块> <动作> [参数...]
# JAR 后端:
#   ./deploy.sh jar deploy [jar路径]
#   ./deploy.sh jar rollback [版本号]
#   ./deploy.sh jar list-backups
# 前端 (上传 dist.zip 到 frontend/<项目>/temp/ 后执行):
#   ./deploy.sh frontend deploy <项目> [目录]
#   项目列表: pc | pad | mes_pad | qms_pad
case "${1:-}" in
  -y) shift ;;
esac
case "${1:-}" in
  jar) ;;
  frontend) ;;
  service) systemctl status app ;;
esac
"#,
    )?;
    write_exec_script(
        &deploy_dir.join("deploy-local.sh"),
        r#"#!/usr/bin/env bash
CONF_FILE="$SCRIPT_DIR/deploy.conf"
ssh ops@host "$REMOTE_APP_DIR/deploy.sh" -y frontend deploy pc
"#,
    )?;

    let mut cfg = CicdWorkspaceConfig {
        environments: vec![DeployEnv {
            id: "test".into(),
            name: "测试环境".into(),
            production: false,
            config_path: Some(conf_path.display().to_string()),
            require_0600: true,
            deploy_script: None,
            deploy_args: vec![],
            server: Some(ServerSshConfig {
                host: "deploy-test.example.invalid".into(),
                port: 22,
                user: "ops".into(),
                remote_app_dir: "/opt/demo-app".into(),
                remote_script: "/opt/demo-app/deploy.sh".into(),
                remote_script_args: vec![
                    "deploy".into(),
                    "{target}".into(),
                    "{remote_artifact}".into(),
                ],
                ..ServerSshConfig::default()
            }),
        }],
        targets: vec![
            CicdTargetConfig {
                id: "demo-api".into(),
                label: "demo-api".into(),
                repo_rel: "demo-api".into(),
                build_cmd: vec!["mvn".into(), "package".into()],
                artifact_path: "target/app.jar".into(),
                remote_script_args_override: vec![
                    "deploy".into(),
                    "{target}".into(),
                    "{remote_artifact}".into(),
                ],
                ..base_target_config("demo-api", "demo-api".into())
            },
            CicdTargetConfig {
                id: "demo-mes-pad".into(),
                label: "demo-mes-pad".into(),
                repo_rel: "demo-mes-pad".into(),
                build_cmd: vec!["pnpm".into(), "run".into(), "build".into()],
                artifact_path: "dist".into(),
                ..base_target_config("demo-mes-pad", "demo-mes-pad".into())
            },
            CicdTargetConfig {
                id: "demo-web-portal".into(),
                label: "demo-web-portal".into(),
                repo_rel: "demo-web-portal".into(),
                build_cmd: vec!["pnpm".into(), "run".into(), "build".into()],
                artifact_path: "dist".into(),
                ..base_target_config("demo-web-portal", "demo-web-portal".into())
            },
        ],
        ..CicdWorkspaceConfig::default()
    };

    let summary = extract_cicd_config_from_deploy_dir(temp.path(), &mut cfg, &BTreeMap::new());
    assert_eq!(summary.cd_targets_updated, 3);
    let srv = cfg.environments[0]
        .server
        .as_ref()
        .ok_or_else(|| io::Error::other("missing server"))?;
    assert!(
        srv.remote_script_args.is_empty(),
        "modular CLI should clear legacy default args, got {:?}",
        srv.remote_script_args
    );
    assert_eq!(
        cfg.targets[0].remote_script_args_override,
        vec!["-y", "jar", "deploy", "{remote_artifact}"]
    );
    assert_eq!(cfg.targets[1].deploy_target_key, "mes_pad");
    assert_eq!(
        cfg.targets[1].remote_dest_path.as_deref(),
        Some("{remote_app_dir}/frontend/{target}/temp/dist.zip")
    );
    assert_eq!(
        cfg.targets[1].remote_script_args_override,
        vec!["-y", "frontend", "deploy", "{target}"]
    );
    assert_eq!(cfg.targets[2].deploy_target_key, "pc");
    assert_eq!(
        cfg.targets[2].remote_dest_path.as_deref(),
        Some("{remote_app_dir}/frontend/{target}/temp/dist.zip")
    );
    assert_eq!(
        cfg.targets[2].remote_script_args_override,
        vec!["-y", "frontend", "deploy", "{target}"]
    );
    Ok(())
}

#[test]
fn resolve_remote_dest_path_expands_env_and_target_and_rejects_bad_placeholders() -> io::Result<()>
{
    let tpl = "{remote_app_dir}/frontend/{target}/temp/dist.zip";
    assert_eq!(
        resolve_remote_dest_path(tpl, "test", "mes_pad", "/opt/demo-test/", "app.zip")?,
        "/opt/demo-test/frontend/mes_pad/temp/dist.zip"
    );
    assert_eq!(
        resolve_remote_dest_path(tpl, "prod", "pc", "/srv/demo-prod", "app.zip")?,
        "/srv/demo-prod/frontend/pc/temp/dist.zip"
    );
    assert!(
        resolve_remote_dest_path(
            "{remote_app_dir}/{unknown}/dist.zip",
            "test",
            "pc",
            "/opt/demo",
            "app.zip"
        )
        .is_err()
    );
    assert!(
        resolve_remote_dest_path(
            "{remote_app_dir}/../escape/dist.zip",
            "test",
            "pc",
            "/opt/demo",
            "app.zip"
        )
        .is_err()
    );
    assert!(resolve_remote_dest_path(tpl, "test", "pc", "", "app.zip").is_err());
    Ok(())
}

#[test]
fn describe_remote_failure_prioritizes_error_line_over_usage_tail() {
    let mut tail = vec!["[ERROR] 未知模块: deploy".to_owned()];
    for i in 1..=25 {
        tail.push(format!("./deploy.sh example-usage-{i} [arg]"));
    }
    let diag = describe_remote_failure("远端 CD 部署", 1, &tail);
    assert!(
        diag.contains("[ERROR] 未知模块: deploy"),
        "expected root error line, got: {diag}"
    );
    assert!(
        !diag.contains("example-usage-25"),
        "should not show usage tail instead of [ERROR]: {diag}"
    );
}

#[test]
#[cfg(unix)]
fn summarize_and_remote_failure_preserve_full_multiline_output_without_truncation() {
    use std::os::unix::process::ExitStatusExt;
    let status = std::process::ExitStatus::from_raw(1 << 8);

    let mut build_lines = vec!["[INFO] compiling module".to_owned()];
    build_lines.push("[ERROR] Compilation failure:".to_owned());
    for i in 1..=18 {
        build_lines.push(format!(
            "  at src/module/service_{i}.rs:{i}:12 -> detailed error description padding text"
        ));
    }
    let build_msg = summarize_command_failure("mvn", status, &build_lines, &build_lines);
    assert!(!build_msg.contains('…'), "should not truncate: {build_msg}");
    assert!(build_msg.contains("Compilation failure:"));
    assert!(build_msg.contains("service_1.rs:1:12"));
    assert!(build_msg.contains("service_18.rs:18:12"));
    assert!(build_msg.len() > 500);

    let mut remote_lines = Vec::new();
    for i in 1..=16 {
        remote_lines.push(format!(
            "[ERROR] remote step {i} failed: extended diagnostic message for full output verification"
        ));
    }
    let remote_msg = describe_remote_failure("远端 CD 部署", 1, &remote_lines);
    assert!(
        !remote_msg.contains('…'),
        "should not truncate: {remote_msg}"
    );
    assert!(remote_msg.contains("remote step 1 failed"));
    assert!(remote_msg.contains("remote step 16 failed"));
    assert!(remote_msg.len() > 500);
}

#[test]
fn resolve_deploy_plan_orders_backend_before_frontend_by_default() -> Result<(), String> {
    let web = CicdTargetConfig {
        id: "alpha-web".into(),
        label: "Alpha Web".into(),
        repo_rel: "alpha-web".into(),
        build_cmd: vec!["pnpm".into(), "run".into(), "build".into()],
        artifact_path: "dist".into(),
        ..base_target_config("alpha-web", "pc".into())
    };
    let api = CicdTargetConfig {
        id: "zeta-api".into(),
        label: "Zeta API".into(),
        repo_rel: "zeta-api".into(),
        build_cmd: vec!["mvn".into(), "package".into()],
        artifact_path: "target/app.jar".into(),
        ..base_target_config("zeta-api", "backend".into())
    };
    let infra = CicdTargetConfig {
        id: "mid-db".into(),
        label: "DB Migration".into(),
        repo_rel: "mid-db".into(),
        deploy_stage: DeployStage::Infra,
        ..base_target_config("mid-db", "db".into())
    };
    let post = CicdTargetConfig {
        id: "beta-smoke".into(),
        label: "Smoke Check".into(),
        repo_rel: "beta-smoke".into(),
        deploy_stage: DeployStage::Post,
        ..base_target_config("beta-smoke", "smoke".into())
    };
    let targets = [&web, &post, &infra, &api];
    let plan = resolve_deploy_plan(&targets, true)?;
    let order: Vec<&str> = plan
        .ordered_indices
        .iter()
        .map(|&i| targets[i].id.as_str())
        .collect();
    assert_eq!(order, vec!["mid-db", "zeta-api", "alpha-web", "beta-smoke"]);
    assert_eq!(plan.waves.len(), 4);
    Ok(())
}

#[test]
fn resolve_deploy_plan_handles_explicit_deps_cycles_and_unselected() {
    let web = CicdTargetConfig {
        id: "web".into(),
        label: "Web".into(),
        build_cmd: vec!["pnpm".into(), "build".into()],
        artifact_path: "dist".into(),
        deploy_depends_on: vec!["missing-svc".into()],
        ..base_target_config("web", "web".into())
    };
    let api = CicdTargetConfig {
        id: "api".into(),
        label: "API".into(),
        build_cmd: vec!["mvn".into(), "package".into()],
        artifact_path: "target/a.jar".into(),
        deploy_depends_on: vec!["web".into()],
        ..base_target_config("api", "api".into())
    };
    // 显式反向依赖应覆盖隐式“后端先于前端”闸门，不产生假环。
    let rev_plan = resolve_deploy_plan(&[&web, &api], true);
    assert!(rev_plan.is_ok(), "unexpected error: {rev_plan:?}");
    if let Ok(plan) = rev_plan {
        assert_eq!(plan.ordered_indices, vec![0, 1]);
        assert_eq!(
            plan.ignored_unselected_deps,
            vec![("Web".to_owned(), "missing-svc".to_owned())]
        );
    }

    // 真实显式环路应报可读中文错误。
    let cyc_a = CicdTargetConfig {
        id: "a".into(),
        label: "SvcA".into(),
        deploy_depends_on: vec!["b".into()],
        ..base_target_config("a", "a".into())
    };
    let cyc_b = CicdTargetConfig {
        id: "b".into(),
        label: "SvcB".into(),
        deploy_depends_on: vec!["a".into()],
        ..base_target_config("b", "b".into())
    };
    let err = resolve_deploy_plan(&[&cyc_a, &cyc_b], true);
    assert!(err.is_err());
    if let Err(msg) = err {
        assert!(msg.contains("循环依赖"), "unexpected cycle msg: {msg}");
    }
}

#[test]
fn bash_parser_backfills_deploy_order_preserving_script_sequence() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let deploy_dir = temp.path().join("deploy");
    fs::create_dir_all(&deploy_dir)?;
    write_exec_script(
        &deploy_dir.join("deploy-all.sh"),
        "#!/usr/bin/env bash\nTARGET_KEYS=(backend pc pad)\necho ok\n",
    )?;
    let mut cfg = CicdWorkspaceConfig {
        targets: vec![
            CicdTargetConfig {
                id: "pad".into(),
                label: "pad".into(),
                repo_rel: "pad".into(),
                build_cmd: vec!["pnpm".into(), "build".into()],
                artifact_path: "dist".into(),
                deploy_target_key: "pad".into(),
                ..base_target_config("pad", "pad".into())
            },
            CicdTargetConfig {
                id: "api".into(),
                label: "api".into(),
                repo_rel: "api".into(),
                build_cmd: vec!["mvn".into(), "package".into()],
                artifact_path: "target/a.jar".into(),
                deploy_target_key: "backend".into(),
                ..base_target_config("api", "backend".into())
            },
            CicdTargetConfig {
                id: "pc".into(),
                label: "pc".into(),
                repo_rel: "pc".into(),
                build_cmd: vec!["pnpm".into(), "build".into()],
                artifact_path: "dist".into(),
                deploy_target_key: "pc".into(),
                deploy_order: 99,
                ..base_target_config("pc", "pc".into())
            },
        ],
        ..CicdWorkspaceConfig::default()
    };
    let _ = bash_parser::backfill_cd_rules_from_deploy_dir(temp.path(), &mut cfg);
    assert_eq!(cfg.targets[0].deploy_order, 30);
    assert_eq!(cfg.targets[1].deploy_order, 10);
    // 手动设置的非零 deploy_order 不会被覆盖。
    assert_eq!(cfg.targets[2].deploy_order, 99);
    Ok(())
}

#[test]
fn generate_mise_pipeline_toml_emits_stage_depends_without_secrets() {
    let cfg = CicdWorkspaceConfig {
        targets: vec![
            CicdTargetConfig {
                id: "web".into(),
                label: "Web App".into(),
                repo_rel: "web".into(),
                build_cmd: vec!["pnpm".into(), "run".into(), "build".into()],
                artifact_path: "dist".into(),
                deploy_target_key: "pc".into(),
                ..base_target_config("web", "pc".into())
            },
            CicdTargetConfig {
                id: "api".into(),
                label: "API Server".into(),
                repo_rel: "api".into(),
                build_cmd: vec!["mvn".into(), "package".into()],
                artifact_path: "target/app.jar".into(),
                deploy_target_key: "backend".into(),
                ..base_target_config("api", "backend".into())
            },
        ],
        enforce_backend_before_frontend: true,
        ..CicdWorkspaceConfig::default()
    };
    let toml = generate_mise_pipeline_toml(&cfg, None);
    assert!(toml.contains("[tasks.\"build:api\"]"));
    assert!(toml.contains("[tasks.\"deploy:web\"]"));
    assert!(toml.contains("depends = [\"deploy:api\"]"));
    assert!(toml.contains("[tasks.\"pipeline:deploy\"]"));
    assert!(!toml.to_ascii_lowercase().contains("password"));
}

#[test]
fn bash_parser_ignores_comments_heredocs_and_splits_url_branch_safely() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let lock = dir.join("repos.lock.conf");
    fs::write(
        &lock,
        "\
APP1=https://user@git.example.com/org/app1.git
APP2=https://user@git.example.com/org/app2.git@release/1.0
APP3=git@git.example.com:org/app3.git@main
",
    )?;
    let parsed = parse_repos_lock_file(&lock)?;
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed[0].branch, None);
    assert_eq!(
        parsed[0].remote_hint.as_deref(),
        Some("https://***@git.example.com/org/app1.git")
    );
    assert_eq!(parsed[1].branch.as_deref(), Some("release/1.0"));
    assert_eq!(
        parsed[1].remote_hint.as_deref(),
        Some("https://***@git.example.com/org/app2.git")
    );
    assert_eq!(parsed[2].branch.as_deref(), Some("main"));

    let script = dir.join("deploy.sh");
    fs::write(
        &script,
        r#"#!/usr/bin/env bash
# STAGING_SERVER_HOST="ignored.local"
# prod) echo "commented case" ;;
cat <<'EOF'
UAT_SERVER_HOST="ignored.local"
staging) echo "inside heredoc" ;;
EOF
TEST_SERVER_HOST="127.0.0.1" # prod) trailing comment
case "$1" in
  dev) echo "ok" ;;
esac
"#,
    )?;
    let info = parse_bash_deploy_script(dir, &script)?;
    assert!(
        info.environments.contains(&"test".to_owned()),
        "{:?}",
        info.environments
    );
    assert!(
        info.environments.contains(&"dev".to_owned()),
        "{:?}",
        info.environments
    );
    assert!(
        !info.environments.contains(&"staging".to_owned()),
        "{:?}",
        info.environments
    );
    assert!(
        !info.environments.contains(&"uat".to_owned()),
        "{:?}",
        info.environments
    );
    assert!(
        !info.environments.contains(&"prod".to_owned()),
        "{:?}",
        info.environments
    );
    Ok(())
}

/// 验证逆向 64 KiB 分块读取在超过单块且含中文多字节字符时精确返回最后 N 行。
#[test]
fn read_log_tail_lines_handles_multibyte_across_64k_chunks() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let log_path = temp.path().join("build.log");
    let mut content = String::new();
    for i in 0..2500 {
        content.push_str(&format!(
            "第 {i:04} 行：构建步骤正在输出中文日志内容 ABCDEFGHIJKLMNOPQRSTUVWXYZ\n"
        ));
    }
    assert!(content.len() > 150 * 1024);
    fs::write(&log_path, &content)?;
    let tail = super::logs::read_log_tail_lines(&log_path, 15)?;
    assert_eq!(tail.len(), 15);
    assert!(tail[0].starts_with("第 2485 行："));
    assert!(tail[14].starts_with("第 2499 行："));
    Ok(())
}

#[test]
fn resolve_effective_node_options_covers_all_sources_and_clamps_heap() {
    let mut resources = CicdResources {
        node_heap_mb: 8192,
        ..Default::default()
    };
    let empty = std::collections::BTreeMap::new();

    // 1. 全局 runner.node_heap_mb
    let (opts, src) =
        super::process::resolve_effective_node_options(&resources, None, &empty, None, None);
    assert_eq!(opts, "--max-old-space-size=8192");
    assert_eq!(src, "全局 runner.node_heap_mb");

    // 1b. 全局值超出上下限会被 clamp 到 512..=16384
    resources.node_heap_mb = 128;
    let (opts_low, src_low) =
        super::process::resolve_effective_node_options(&resources, None, &empty, None, None);
    assert_eq!(opts_low, "--max-old-space-size=512");
    assert_eq!(src_low, "全局 runner.node_heap_mb");

    resources.node_heap_mb = 32768;
    let (opts_high, src_high) =
        super::process::resolve_effective_node_options(&resources, None, &empty, None, None);
    assert_eq!(opts_high, "--max-old-space-size=16384");
    assert_eq!(src_high, "全局 runner.node_heap_mb");

    // 2. 步骤覆写 node_heap_override_mb（含 clamp 边界与拼接原有非堆参数）
    resources.node_heap_mb = 8192;
    let mut target = base_target_config("pc-build", "pc".into());
    target.node_heap_override_mb = Some(256);
    let (opts_ov_low, src_ov_low) = super::process::resolve_effective_node_options(
        &resources,
        Some(&target),
        &empty,
        Some("--enable-source-maps"),
        None,
    );
    assert_eq!(opts_ov_low, "--enable-source-maps --max-old-space-size=512");
    assert_eq!(src_ov_low, "步骤覆写 node_heap_override_mb");

    target.node_heap_override_mb = Some(65536);
    let (opts_ov_high, src_ov_high) = super::process::resolve_effective_node_options(
        &resources,
        Some(&target),
        &empty,
        None,
        None,
    );
    assert_eq!(opts_ov_high, "--max-old-space-size=16384");
    assert_eq!(src_ov_high, "步骤覆写 node_heap_override_mb");

    // 3. 继承工具链/宿主 NODE_OPTIONS（已有 max-old-space-size 时优先保留）
    let mut tool_env = std::collections::BTreeMap::new();
    tool_env.insert("NODE_OPTIONS".into(), "--max-old-space-size=6144".into());
    target.node_heap_override_mb = Some(4096);
    let (opts_tool, src_tool) = super::process::resolve_effective_node_options(
        &resources,
        Some(&target),
        &tool_env,
        Some("--max-old-space-size=2048"),
        None,
    );
    assert_eq!(opts_tool, "--max-old-space-size=6144");
    assert_eq!(src_tool, "继承工具链/宿主 NODE_OPTIONS");

    let (opts_host, src_host) = super::process::resolve_effective_node_options(
        &resources,
        Some(&target),
        &empty,
        Some("--max-old-space-size=3072"),
        None,
    );
    assert_eq!(opts_host, "--max-old-space-size=3072");
    assert_eq!(src_host, "继承工具链/宿主 NODE_OPTIONS");

    // 4. 步骤环境变量 env 优先级最高
    let mut extra_env = std::collections::BTreeMap::new();
    extra_env.insert("NODE_OPTIONS".into(), "--max-old-space-size=10240".into());
    let (opts_extra, src_extra) = super::process::resolve_effective_node_options(
        &resources,
        Some(&target),
        &tool_env,
        Some("--max-old-space-size=2048"),
        Some(&extra_env),
    );
    assert_eq!(opts_extra, "--max-old-space-size=10240");
    assert_eq!(src_extra, "步骤环境变量 env");
}

#[cfg(unix)]
#[test]
fn run_streaming_cmd_with_env_logs_effective_build_resources() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let log_path = temp.path().join("step.log");
    let resources = CicdResources {
        build_workers: 2,
        node_heap_mb: 8192,
        ..Default::default()
    };
    let mut target = base_target_config("web", "web".into());
    target.workers_override = Some(1);
    let mut extra_env = std::collections::BTreeMap::new();
    extra_env.insert("NODE_OPTIONS".into(), "--max-old-space-size=12288".into());
    let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let lines_cb = std::sync::Arc::clone(&lines);
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let scrubber = SecretScrubber::new(std::iter::empty());
    let tc = CicdToolchainConfig::default();
    super::process::run_streaming_cmd_with_env(
        &["/usr/bin/true".into()],
        temp.path(),
        &resources,
        Some(&target),
        &tc,
        &[],
        Some(&extra_env),
        Some(&log_path),
        true,
        &scrubber,
        &cancel,
        None,
        &|line| {
            if let Ok(mut guard) = lines_cb.lock() {
                guard.push(line);
            }
        },
    )?;
    let logged = lines.lock().map(|g| g.join("\n")).unwrap_or_default();
    assert!(
        logged.contains("[GitSpace] 构建资源 · workers=1（步骤覆写）· NODE_OPTIONS=--max-old-space-size=12288（步骤环境变量 env）"),
        "unexpected log output: {logged}"
    );
    let file_text = fs::read_to_string(&log_path)?;
    assert!(
        file_text.contains("[GitSpace] 构建资源 · workers=1（步骤覆写）· NODE_OPTIONS=--max-old-space-size=12288（步骤环境变量 env）"),
        "unexpected step log file: {file_text}"
    );
    Ok(())
}

#[test]
fn open_private_log_file_env_sanitization_and_flock_contention() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let log_path = tmp.path().join("private").join("run.log");
    let mut f = super::process::open_private_log_file(&log_path)?;
    use std::io::Write as _;
    writeln!(f, "ok")?;
    drop(f);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(tmp.path().join("private"))?
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(fs::metadata(&log_path)?.permissions().mode() & 0o777, 0o600);
    }

    // 工具链与代理环境变量应保留，AI / 云凭据必须剔除。
    for keep in ["JAVA_HOME", "PNPM_HOME", "MISE_DATA_DIR", "HTTP_PROXY"] {
        assert!(
            super::process::is_allowed_host_env_key(keep),
            "should keep {keep}"
        );
    }
    for strip in [
        "OPENAI_API_KEY",
        "AWS_SECRET_ACCESS_KEY",
        "GH_TOKEN",
        "DB_PASSWORD",
    ] {
        assert!(
            !super::process::is_allowed_host_env_key(strip),
            "should strip {strip}"
        );
    }

    // flock 争用：先持有 `cicd.lock`（250ms 超时），第二次获取必须失败；释放后恢复成功。
    let lock_base = tmp.path().join("cicd.lock");
    let g1 = super::process::DirLockGuard::acquire(lock_base.clone())?;
    assert!(super::process::DirLockGuard::acquire(lock_base.clone()).is_err());
    drop(g1);
    let _g2 = super::process::DirLockGuard::acquire(lock_base)?;
    Ok(())
}

#[test]
fn for_each_bounded_line_preserves_lines_after_overlong_and_exact_limit() {
    let overlong = "a".repeat(super::process::MAX_OUTPUT_LINE_BYTES + 200);
    let exact = "b".repeat(super::process::MAX_OUTPUT_LINE_BYTES);
    let input = format!("{overlong}\nafter_overlong\n{exact}\nafter_exact\n");
    let mut lines = Vec::new();
    super::process::for_each_bounded_line(input.as_bytes(), |line| lines.push(line));
    assert_eq!(lines.len(), 4);
    assert!(lines[0].contains("单行过长已截断"));
    assert_eq!(lines[1], "after_overlong");
    assert!(lines[2].contains("单行过长已截断"));
    assert_eq!(lines[3], "after_exact");
}
