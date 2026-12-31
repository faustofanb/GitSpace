//! 工作区级 MCP 协议、生命周期、刷新信号与参数 DTO 单元测试。

use super::*;
use crate::identity;
use gitspace_application::{Catalog, Registration};
use gitspace_domain::{CheckoutIdentity, DirectoryIdentity, RepoKey, discovery::Override};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn run_git(dir: &Path, args: &[&str]) -> io::Result<()> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(())
}

fn send(db: &LocalRegistry, reqs: &[Value]) -> io::Result<Vec<Value>> {
    let mut input = String::new();
    for r in reqs {
        input.push_str(&serde_json::to_string(r)?);
        input.push('\n');
    }
    let mut output = Vec::new();
    serve_workspace(db, io::Cursor::new(input.as_bytes()), &mut output)?;
    let text = String::from_utf8(output).map_err(io::Error::other)?;
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).map_err(io::Error::other))
        .collect()
}

fn send_multi(db: &LocalRegistry, reqs: &[Value]) -> io::Result<Vec<Value>> {
    let mut input = String::new();
    for r in reqs {
        input.push_str(&serde_json::to_string(r)?);
        input.push('\n');
    }
    let mut output = Vec::new();
    serve_workspace_multi(db, io::Cursor::new(input.as_bytes()), &mut output)?;
    let text = String::from_utf8(output).map_err(io::Error::other)?;
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).map_err(io::Error::other))
        .collect()
}

fn call_payload(resp: &Value) -> Result<Value, String> {
    if resp["result"]["isError"].as_bool() == Some(true) {
        return Err(resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("unknown error")
            .to_owned());
    }
    let txt = resp["result"]["content"][0]["text"]
        .as_str()
        .ok_or_else(|| "missing content text".to_owned())?;
    serde_json::from_str(txt).map_err(|e| e.to_string())
}

#[test]
fn full_workspace_mcp_lifecycle_on_temp_git_repo() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("DemoWS");
    fs::create_dir_all(&ws_dir)?;
    let ws_canon = ws_dir.canonicalize()?;

    run_git(&ws_canon, &["init", "-b", "main"])?;
    fs::write(ws_canon.join("README.md"), "# DemoWS\n\n架构说明文档\n")?;
    run_git(&ws_canon, &["add", "README.md"])?;
    run_git(&ws_canon, &["commit", "-m", "init"])?;

    let db = LocalRegistry::at(data_dir);
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let common: DirectoryIdentity = identity(&ws_canon.join(".git"))?;
    let co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: common.clone(),
        },
        git_dir: ws_canon.join(".git"),
        relative_path: PathBuf::from("."),
    };
    let entry = WorkspaceRef {
        key: ws_key,
        root: identity(&ws_canon)?,
        version: Uuid::new_v4(),
    };
    let profile = Registration {
        workspace: entry.clone(),
        repositories: vec![co],
    };
    let before = db.load()?;
    let mut next = before.clone();
    next.active = Some(ws_key);
    next.workspaces.push(entry.clone());
    db.publish(&before, &next, Some(&profile))?;

    let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("expected proposed vault"));
    };
    let _vault = db.enable_vault(plan)?;

    let replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workspace_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_create","arguments":{"id":"REQ-20261220-101","workflow":"lightweight","title":"MCP自测需求","body":"验证创建需求文档","state":"active"}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"requirement_list","arguments":{"state":"active"}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"requirement_get","arguments":{"id":"REQ-20261220-101"}}}),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"requirement_set_state","arguments":{"id":"REQ-20261220-101","state":"review"}}}),
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"KNOW-001","title":"协议笔记","body":"常驻 MCP 说明"}}}),
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"KNOW-001","title":"协议笔记","body":"常驻 MCP 已更新说明"}}}),
            json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"doc_search","arguments":{"query":"MCP"}}}),
            json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"doc_read","arguments":{"id_or_path":"KNOW-001"}}}),
            json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261220-101","slug":"mcp_smoke"}}}),
            json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261220-101","slug":"mcp_smoke"}}}),
            json!({"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"worktree_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"repo_status","arguments":{"repo":"."}}}),
            json!({"jsonrpc":"2.0","id":17,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":"not-registered"}}}),
            json!({"jsonrpc":"2.0","id":18,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"@project/README.md","title":"hack","body":"nope"}}}),
        ],
    )?;

    assert_eq!(replies.len(), 18);
    assert_eq!(
        replies[1]["result"]["tools"].as_array().map(Vec::len),
        Some(gitspace_application::mcp::workspace::tool_names().len())
    );

    let ws_list = call_payload(&replies[2]).map_err(io::Error::other)?;
    assert_eq!(ws_list["total"], 1);

    let created = call_payload(&replies[4]).map_err(io::Error::other)?;
    assert_eq!(created["id"], "REQ-20261220-101");
    assert_eq!(created["state"], "active");

    let req_list = call_payload(&replies[5]).map_err(io::Error::other)?;
    assert_eq!(req_list["total"], 1);

    let req_get = call_payload(&replies[6]).map_err(io::Error::other)?;
    assert_eq!(req_get["state"], "active");

    let set_st = call_payload(&replies[7]).map_err(io::Error::other)?;
    assert_eq!(set_st["state"], "review");

    let doc_create = call_payload(&replies[8]).map_err(io::Error::other)?;
    assert_eq!(doc_create["action"], "created");
    let doc_update = call_payload(&replies[9]).map_err(io::Error::other)?;
    assert_eq!(doc_update["action"], "updated");

    let search = call_payload(&replies[10]).map_err(io::Error::other)?;
    assert!(search["total"].as_u64().unwrap_or(0) >= 1);

    let read = call_payload(&replies[11]).map_err(io::Error::other)?;
    assert!(read["body"].as_str().unwrap_or("").contains("已更新"));

    let wt1 = call_payload(&replies[12]).map_err(io::Error::other)?;
    assert_eq!(wt1["reused"], false);
    assert_eq!(wt1["branch"], "task/REQ-20261220-101__mcp_smoke");

    let wt2 = call_payload(&replies[13]).map_err(io::Error::other)?;
    assert_eq!(wt2["reused"], true);

    let wt_list = call_payload(&replies[14]).map_err(io::Error::other)?;
    assert_eq!(wt_list["total"], 2);

    let status = call_payload(&replies[15]).map_err(io::Error::other)?;
    assert_eq!(status["branch"], "main");

    // 未登记工作区与 @project 写入均须被拒绝
    assert!(call_payload(&replies[16]).is_err());
    assert!(call_payload(&replies[17]).is_err());

    // 验证写入审计已落盘
    let audit = db.mcp_history(ws_key)?;
    assert!(
        audit
            .iter()
            .any(|e| e.command == "requirement_create" && e.state == "ok")
    );
    assert!(
        audit
            .iter()
            .any(|e| e.command == "requirement_set_state" && e.state == "ok")
    );
    assert!(
        audit
            .iter()
            .any(|e| e.command == "doc_upsert" && e.state == "ok")
    );
    assert!(
        audit
            .iter()
            .any(|e| e.command == "worktree_create" && e.state == "ok")
    );

    Ok(())
}

#[test]
fn mcp_enforces_zh_short_slug_and_allows_non_active_workspace() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_a_dir = temp.path().join("AlphaWS");
    let ws_b_dir = temp.path().join("BetaWS");
    fs::create_dir_all(&ws_a_dir)?;
    fs::create_dir_all(&ws_b_dir)?;
    let ws_a = ws_a_dir.canonicalize()?;
    let ws_b = ws_b_dir.canonicalize()?;
    run_git(&ws_a, &["init", "-b", "main"])?;
    fs::write(ws_a.join("README.md"), "# AlphaWS\n")?;
    run_git(&ws_a, &["add", "README.md"])?;
    run_git(&ws_a, &["commit", "-m", "init"])?;
    run_git(&ws_b, &["init", "-b", "main"])?;
    fs::write(ws_b.join("README.md"), "# BetaWS\n")?;
    run_git(&ws_b, &["add", "README.md"])?;
    run_git(&ws_b, &["commit", "-m", "init"])?;

    let db = LocalRegistry::at(data_dir);
    let key_a = WorkspaceKey(Uuid::new_v4());
    let key_b = WorkspaceKey(Uuid::new_v4());
    let entry_a = WorkspaceRef {
        key: key_a,
        root: identity(&ws_a)?,
        version: Uuid::new_v4(),
    };
    let entry_b = WorkspaceRef {
        key: key_b,
        root: identity(&ws_b)?,
        version: Uuid::new_v4(),
    };
    let co_a = CheckoutIdentity {
        repo: RepoKey {
            workspace: key_a,
            common: identity(&ws_a.join(".git"))?,
        },
        git_dir: ws_a.join(".git"),
        relative_path: PathBuf::from("."),
    };
    let co_b = CheckoutIdentity {
        repo: RepoKey {
            workspace: key_b,
            common: identity(&ws_b.join(".git"))?,
        },
        git_dir: ws_b.join(".git"),
        relative_path: PathBuf::from("."),
    };
    let before = db.load()?;
    let mut next_a = before.clone();
    next_a.active = Some(key_a);
    next_a.workspaces.push(entry_a.clone());
    db.publish(
        &before,
        &next_a,
        Some(&Registration {
            workspace: entry_a.clone(),
            repositories: vec![co_a],
        }),
    )?;
    let before2 = db.load()?;
    let mut next_b = before2.clone();
    next_b.active = Some(key_b);
    next_b.workspaces.push(entry_b.clone());
    db.publish(
        &before2,
        &next_b,
        Some(&Registration {
            workspace: entry_b.clone(),
            repositories: vec![co_b],
        }),
    )?;
    let VaultStatus::Proposed(plan) = db.scoped(entry_a.clone()).inspect_vault(&entry_a)? else {
        return Err(io::Error::other("expected proposed vault"));
    };
    let _vault = db.scoped(entry_a.clone()).enable_vault(plan)?;

    // 配置 AlphaWS 策略草稿为强制简短中文（上限 10 字）与 feature/{id}__{slug}
    let mut pol = Policy::default();
    pol.workspace.insert(
        "task.slug_style".into(),
        Override::Set(vec!["zh_short".into()]),
    );
    pol.workspace.insert(
        "task.slug_max_chars".into(),
        Override::Set(vec!["10".into()]),
    );
    pol.workspace.insert(
        "task.branch".into(),
        Override::Set(vec!["feature/{id}__{slug}".into()]),
    );
    pol.workspace.insert(
        "task.path".into(),
        Override::Set(vec![".worktrees/{id}__{slug}".into()]),
    );
    db.save_policy_draft_text(key_a, &LocalRegistry::format_policy(&pol))?;
    let scoped_a = db.scoped(entry_a.clone());
    let cat_a = scoped_a.load()?;
    let port_a = crate::LocalWorkspace::new(scoped_a.clone(), cat_a.clone());
    let pol_plan_a = gitspace_application::policy::preview_policy(
        &scoped_a,
        &port_a,
        &cat_a,
        gitspace_application::policy::Source::Draft,
    )?;
    gitspace_application::policy::confirm_policy(&scoped_a, &port_a, pol_plan_a)?;
    assert_eq!(db.load()?.active, Some(key_b));

    // 显式 Pinned(key_b) 必须拦截对 AlphaWS 的访问。
    let pinned_input = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"workspace":"AlphaWS","id":"REQ-20261220-200","title":"越界验证","body":"不应成功"}}}),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n")
        + "\n";
    let mut pinned_out = Vec::new();
    serve_workspace_with_scope(
        &db,
        WorkspaceMcpScope::Pinned(key_b.0.to_string()),
        io::Cursor::new(pinned_input.as_bytes()),
        &mut pinned_out,
    )?;
    let pinned_replies: Vec<Value> = String::from_utf8_lossy(&pinned_out)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()
        .map_err(io::Error::other)?;
    assert_eq!(pinned_replies[1]["result"]["isError"], true);

    // 默认 ActiveOnly 首次显式访问 BetaWS 后自动锁区，后续跨区访问 AlphaWS 必须被拒绝。
    let active_only_replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":"BetaWS"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_create","arguments":{"workspace":"AlphaWS","id":"REQ-20261220-200","title":"越界验证","body":"不应成功"}}}),
        ],
    )?;
    assert_eq!(active_only_replies[1]["result"]["isError"], false);
    assert_eq!(active_only_replies[2]["result"]["isError"], true);

    let replies = send_multi(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"workspace":"AlphaWS","id":"REQ-20261220-201","title":"工作树简述强校验，支持配置","slug":"cicd-upgrade","body":"验证"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_create","arguments":{"workspace":"AlphaWS","id":"REQ-20261220-201","title":"工作树简述强校验，支持配置","body":"验证"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"worktree_create","arguments":{"workspace":"AlphaWS","req_id":"REQ-20261220-201","slug":"cicd-upgrade"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"worktree_create","arguments":{"workspace":"AlphaWS","req_id":"REQ-20261220-201","slug":"超过十个字上限的中文需求简称"}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"worktree_create","arguments":{"workspace":"AlphaWS","req_id":"REQ-20261220-201"}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"worktree_list","arguments":{"workspace":"AlphaWS"}}}),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"repo_status","arguments":{"workspace":"AlphaWS","repo":"."}}}),
        ],
    )?;

    assert_eq!(replies[1]["result"]["isError"], true);
    assert!(
        replies[1]["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("不含中文")
    );
    let created = call_payload(&replies[2]).map_err(io::Error::other)?;
    assert_eq!(created["slug"], "工作树简述强校验");
    assert_eq!(
        replies[3]["result"]["isError"], true,
        "replies[3]={}",
        replies[3]
    );
    assert!(
        replies[3]["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("重新生成")
    );
    assert_eq!(replies[4]["result"]["isError"], true);
    assert!(
        replies[4]["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("不超过 10 字")
    );
    let wt = call_payload(&replies[5]).map_err(io::Error::other)?;
    assert_eq!(wt["slug"], "工作树简述强校验");
    assert_eq!(wt["branch"], "feature/REQ-20261220-201__工作树简述强校验");
    assert_eq!(wt["reused"], false);
    let wt_list = call_payload(&replies[6]).map_err(io::Error::other)?;
    assert_eq!(wt_list["total"], 2);
    let status = call_payload(&replies[7]).map_err(io::Error::other)?;
    assert_eq!(status["branch"], "main");
    Ok(())
}

#[test]
fn mcp_ops_command_list_upsert_run_and_guards() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("OpsWS");
    fs::create_dir_all(&ws_dir)?;
    let ws_canon = ws_dir.canonicalize()?;

    run_git(&ws_canon, &["init", "-b", "main"])?;
    fs::write(ws_canon.join("README.md"), "# OpsWS\n")?;
    run_git(&ws_canon, &["add", "README.md"])?;
    run_git(&ws_canon, &["commit", "-m", "init"])?;

    // 创建一条独立工作树，验证在非主检出目录执行命令
    let wt_dir = ws_canon.join(".worktrees").join("REQ-20261221-901__smoke");
    fs::create_dir_all(wt_dir.parent().unwrap_or(&ws_canon))?;
    run_git(
        &ws_canon,
        &[
            "worktree",
            "add",
            "-b",
            "task/REQ-20261221-901__smoke",
            &wt_dir.display().to_string(),
            "main",
        ],
    )?;

    let db = LocalRegistry::at(data_dir);
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let common = identity(&ws_canon.join(".git"))?;
    let co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common,
        },
        git_dir: ws_canon.join(".git"),
        relative_path: PathBuf::from("."),
    };
    let entry = WorkspaceRef {
        key: ws_key,
        root: identity(&ws_canon)?,
        version: Uuid::new_v4(),
    };
    let before = db.load()?;
    let mut next = before.clone();
    next.active = Some(ws_key);
    next.workspaces.push(entry.clone());
    db.publish(
        &before,
        &next,
        Some(&Registration {
            workspace: entry,
            repositories: vec![co],
        }),
    )?;

    let outside_dir = temp.path().join("outside");
    fs::create_dir_all(&outside_dir)?;

    // 激活策略 helper（严格遵循仅从 Source::Active 执行的新安全边界）
    struct TestWsReader(Registration);
    impl gitspace_application::WorkspaceReader for TestWsReader {
        fn inspect(&self, _root: &Path) -> io::Result<gitspace_domain::Preview> {
            let item = &self.0.repositories[0];
            Ok(gitspace_domain::Preview {
                root: self.0.workspace.root.clone(),
                config: Default::default(),
                entries: vec![gitspace_domain::Observation {
                    relative_path: item.relative_path.clone(),
                    state: gitspace_domain::RepositoryState::Independent(Box::new(
                        gitspace_domain::Repository {
                            common: item.repo.common.clone(),
                            git_dir: item.git_dir.clone(),
                            head: gitspace_domain::Head::Branch("main".into()),
                            oid: None,
                            remotes: vec![],
                            occupied: vec![],
                            evidence: Default::default(),
                        },
                    )),
                }],
            })
        }
    }
    let reg_entry = db.load()?.find(ws_key)?.clone();
    let reg = db.read(&reg_entry)?;
    let ws_reader = TestWsReader(reg);
    let activate = || -> io::Result<()> {
        let cat = db.load()?;
        let p = gitspace_application::policy::preview_policy(
            &db,
            &ws_reader,
            &cat,
            gitspace_application::policy::Source::Draft,
        )?;
        gitspace_application::policy::confirm_policy(&db, &ws_reader, p)?;
        Ok(())
    };

    let replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            // 2. 新增白名单 compile 命令（写入草稿，尚未激活）
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"smoke_build","kind":"compile","args":["cargo","--version"],"temporary":true,"requirement_id":"REQ-20261221-901","purpose":"仅验证本次需求"}}}),
            // 3. 编辑同一命令
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"smoke_build","kind":"compile","args":["cargo","--version"]}}}),
            // 4. 新增 check 命令（用于测试人工验收保护拦截）
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"smoke_check","kind":"check","args":["cargo","--version"],"temporary":false}}}),
            // 5. 新增 service 命令（用于测试长驻进程拦截）
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"dev_srv","kind":"service","args":["cargo","--version"]}}}),
            // 6. 拒绝禁用 shell 包装器与解释器
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"bad_sh","kind":"check","args":["bash","-c","echo hi"]}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"bad_py","kind":"compile","args":["python3","-c","print(1)"]}}}),
            // 7. 列出命令
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"ops_command_list","arguments":{}}}),
            // 8. 未激活草稿命令禁止执行（Fail-Closed）
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"job.smoke_build"}}}),
        ],
    )?;

    let created = call_payload(&replies[1]).map_err(io::Error::other)?;
    assert_eq!(created["action"], "created");
    assert_eq!(created["policy_key"], "job.smoke_build");
    assert_eq!(created["requires_policy_activation"], true);
    let updated = call_payload(&replies[2]).map_err(io::Error::other)?;
    assert_eq!(updated["action"], "updated");
    assert_eq!(created["origin"], "ai");
    assert_eq!(updated["command"]["origin"], "ai");
    assert_eq!(updated["command"]["temporary"], true);
    assert_eq!(updated["command"]["show_in_shortcuts"], false);
    assert_eq!(updated["command"]["requirement_id"], "REQ-20261221-901");
    assert_eq!(
        call_payload(&replies[3]).map_err(io::Error::other)?["temporary"],
        false
    );
    assert_eq!(
        call_payload(&replies[4]).map_err(io::Error::other)?["temporary"],
        true
    );
    // 禁止 bash 与 python3
    assert!(call_payload(&replies[5]).is_err());
    assert!(call_payload(&replies[6]).is_err());

    let listed = call_payload(&replies[7]).map_err(io::Error::other)?;
    assert_eq!(
        listed["repos"][0]["commands"].as_array().map(Vec::len),
        Some(3)
    );
    // 未激活草稿不可执行
    assert!(call_payload(&replies[8]).is_err());

    // 激活策略后允许执行白名单命令
    activate()?;
    let run_replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"job.smoke_build"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"smoke_build","worktree_path":wt_dir.display().to_string()}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"job.smoke_build","worktree_path":outside_dir.display().to_string()}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"service.dev_srv"}}}),
        ],
    )?;
    let run_primary = call_payload(&run_replies[1]).map_err(io::Error::other)?;
    assert_eq!(run_primary["passed"], true);
    assert_eq!(run_primary["is_primary"], true);
    assert!(
        run_primary["output"]
            .as_str()
            .unwrap_or("")
            .contains("cargo")
    );

    let run_wt = call_payload(&run_replies[2]).map_err(io::Error::other)?;
    assert_eq!(run_wt["passed"], true);
    assert_eq!(run_wt["is_primary"], false);

    // 拒绝工作区外路径与 service 命令
    assert!(call_payload(&run_replies[3]).is_err());
    assert!(call_payload(&run_replies[4]).is_err());

    // 开启人工验收保护：允许已激活 compile，拦截 check 及任何 upsert / set_state
    db.protect_acceptance(ws_key, false)?;
    let guard_replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"job.smoke_build"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"job.smoke_check"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ops_command_set_state","arguments":{"key":"smoke_build","action":"disable"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"sneaky","kind":"compile","args":["cargo","--version"]}}}),
        ],
    )?;
    assert_eq!(
        call_payload(&guard_replies[1]).map_err(io::Error::other)?["passed"],
        true
    );
    assert!(call_payload(&guard_replies[2]).is_err());
    assert!(call_payload(&guard_replies[3]).is_err());
    assert!(call_payload(&guard_replies[4]).is_err());

    // 复核回归：解除保护后验证 disable / reset 与元数据回显。
    db.protect_acceptance(ws_key, true)?;
    let extra = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ops_command_set_state","arguments":{"key":"smoke_build","action":"disable"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ops_command_set_state","arguments":{"key":"job.smoke_build","action":"reset"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"bad_temp","kind":"check","args":["cargo","--version"],"temporary":"false"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"scope":"workspace","name":"ws_echo","kind":"check","args":["cargo","--version"],"temporary":true,"requirement_id":"REQ-20261224-005","purpose":"回显元数据验证"}}}),
        ],
    )?;
    assert_eq!(
        call_payload(&extra[1]).map_err(io::Error::other)?["action"],
        "disable"
    );
    let reset = call_payload(&extra[2]).map_err(io::Error::other)?;
    assert_eq!(reset["action"], "reset");
    assert_eq!(reset["changed"], true);
    assert!(call_payload(&extra[3]).is_err_and(|e| e.contains("布尔值")));
    let ws_echo = call_payload(&extra[4]).map_err(io::Error::other)?;
    assert_eq!(ws_echo["scope"], "workspace");
    assert_eq!(ws_echo["temporary"], true);
    assert_eq!(ws_echo["requirement_id"], "REQ-20261224-005");
    assert_eq!(ws_echo["purpose"], "回显元数据验证");

    // 验证三项写工具均记录审计
    let audit = db.mcp_history(ws_key)?;
    assert!(
        audit
            .iter()
            .any(|e| e.command == "ops_command_upsert" && e.state == "ok")
    );
    assert!(
        audit
            .iter()
            .any(|e| e.command == "ops_command_set_state" && e.state == "ok")
    );
    assert!(
        audit
            .iter()
            .any(|e| e.command == "ops_command_run" && e.state == "ok")
    );
    Ok(())
}

#[test]
fn mcp_session_docs_numbering_scripts_and_extra_dirs() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("DocsWS");
    fs::create_dir_all(&ws_dir)?;
    let ws_canon = ws_dir.canonicalize()?;

    run_git(&ws_canon, &["init", "-b", "main"])?;
    fs::write(ws_canon.join("README.md"), "# DocsWS\n")?;
    run_git(&ws_canon, &["add", "README.md"])?;
    run_git(&ws_canon, &["commit", "-m", "init"])?;

    // 创建工作区内额外脚本目录
    let extra_sql = ws_canon.join("sql-scripts");
    fs::create_dir_all(&extra_sql)?;
    fs::write(extra_sql.join("00-seed.sql"), "SELECT 'seed';\n")?;

    let db = LocalRegistry::at(data_dir);
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: identity(&ws_canon.join(".git"))?,
        },
        git_dir: ws_canon.join(".git"),
        relative_path: PathBuf::from("."),
    };
    let entry = WorkspaceRef {
        key: ws_key,
        root: identity(&ws_canon)?,
        version: Uuid::new_v4(),
    };
    let before = db.load()?;
    let mut next = before.clone();
    next.active = Some(ws_key);
    next.workspaces.push(entry.clone());
    db.publish(
        &before,
        &next,
        Some(&Registration {
            workspace: entry.clone(),
            repositories: vec![co],
        }),
    )?;
    let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("expected proposed vault"));
    };
    let _vault = db.enable_vault(plan)?;

    // 配置 extra_dirs（只读）与自定义编号
    db.mutate_document_layout(ws_key, |layout| {
        layout
            .extra_dirs
            .push(gitspace_domain::documents::ExtraDocDir {
                id: "sql_repo".into(),
                label: "SQL脚本".into(),
                path: "sql-scripts".into(),
                writable: false,
                visible: true,
                extensions: vec!["sql".into()],
            });
        Ok(())
    })?;

    let replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"doc_config_get","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_create","arguments":{"id":"REQ-20261221-010","title":"会话目录化验证","body":"测试会话目录"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_doc_upsert","arguments":{"req_id":"REQ-20261221-010","name":"调研分析","content":"第一篇调研","link_from_primary":true}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_doc_upsert","arguments":{"req_id":"REQ-20261221-010","name":"存量清理","extension":"sql","content":"-- 关联 [[REQ-20261221-010]]\nSELECT 1;\n","link_from_primary":true}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"requirement_doc_upsert","arguments":{"req_id":"REQ-20261221-010","name":"存量清理","extension":"sql","content":"-- 关联 [[REQ-20261221-010]]\nSELECT 2;\n"}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"requirement_doc_list","arguments":{"req_id":"REQ-20261221-010"}}}),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"doc_search","arguments":{"query":"SELECT 2","format":"script","req_id":"REQ-20261221-010"}}}),
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"try_ro","title":"ro","extension":"sql","dir":"@extra/sql_repo","body":"SELECT 3;"}}}),
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"doc_read","arguments":{"id_or_path":"@extra/sql_repo/00-seed.sql"}}}),
        ],
    )?;

    let cfg = call_payload(&replies[1]).map_err(io::Error::other)?;
    assert_eq!(cfg["layout"]["session_docs"]["number_width"], 2);
    assert_eq!(
        cfg["layout"]["extra_dirs"].as_array().map(Vec::len),
        Some(1)
    );

    assert!(call_payload(&replies[2]).is_ok());

    let doc1 = call_payload(&replies[3]).map_err(io::Error::other)?;
    assert_eq!(doc1["action"], "created");
    assert!(
        doc1["path"]
            .as_str()
            .unwrap_or("")
            .ends_with("01-调研分析.md")
    );
    assert_eq!(doc1["linked_from_primary"], true);

    let sql1 = call_payload(&replies[4]).map_err(io::Error::other)?;
    assert_eq!(sql1["action"], "created");
    assert_eq!(sql1["format"], "script");
    assert!(
        sql1["path"]
            .as_str()
            .unwrap_or("")
            .ends_with("02-存量清理.sql")
    );

    let sql2 = call_payload(&replies[5]).map_err(io::Error::other)?;
    assert_eq!(sql2["action"], "updated");

    let list = call_payload(&replies[6]).map_err(io::Error::other)?;
    assert_eq!(list["total"], 4); // 主文、首版存档、两份编号文档
    assert_eq!(list["next_seq"], 3);

    let search = call_payload(&replies[7]).map_err(io::Error::other)?;
    assert_eq!(search["total"], 1);
    assert_eq!(search["results"][0]["format"], "script");

    // 只读 extra_dirs 必须拒绝写入，但允许读取
    assert!(call_payload(&replies[8]).is_err());
    let ro_seed = call_payload(&replies[9]).map_err(io::Error::other)?;
    assert_eq!(ro_seed["readonly"], true);
    assert!(ro_seed["body"].as_str().unwrap_or("").contains("seed"));

    // 验证脚本文件内容原样保存，无 YAML 或 H1 污染
    let sql_disk = PathBuf::from(sql2["disk_path"].as_str().unwrap_or(""));
    let sql_raw = fs::read_to_string(&sql_disk)?;
    assert!(sql_raw.starts_with("-- 关联"));
    assert!(!sql_raw.contains("schema_version"));
    Ok(())
}

/// 验证 `requirement_plan_draft` 仅写入待人工确认草案、支持幂等更新且绝不自批 `vault.approved`。
#[test]
fn mcp_requirement_plan_draft_persists_without_self_approval() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let db = LocalRegistry::at(root.join("registry"));
    let ws = root.join("ws");
    let backend = ws.join("backend");
    let web = ws.join("web");
    fs::create_dir_all(&backend)?;
    fs::create_dir_all(&web)?;
    for repo in [&backend, &web] {
        let status = std::process::Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(repo)
            .status()?;
        assert!(status.success());
    }
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let entry = WorkspaceRef {
        key: ws_key,
        root: crate::identity(&ws)?,
        version: Uuid::new_v4(),
    };
    let profile = gitspace_application::Registration {
        workspace: entry.clone(),
        repositories: vec![
            CheckoutIdentity {
                repo: gitspace_domain::RepoKey {
                    workspace: ws_key,
                    common: crate::identity(&backend.join(".git"))?,
                },
                git_dir: backend.join(".git"),
                relative_path: "backend".into(),
            },
            CheckoutIdentity {
                repo: gitspace_domain::RepoKey {
                    workspace: ws_key,
                    common: crate::identity(&web.join(".git"))?,
                },
                git_dir: web.join(".git"),
                relative_path: "web".into(),
            },
        ],
    };
    let catalog = gitspace_application::Catalog {
        active: Some(ws_key),
        workspaces: vec![entry.clone()],
    };
    db.publish(
        &gitspace_application::Catalog::default(),
        &catalog,
        Some(&profile),
    )?;
    let plan = match db.inspect_vault(&entry)? {
        VaultStatus::Proposed(p) => p,
        VaultStatus::Ready(_) => return Err(io::Error::other("预期尚未初始化文档库")),
    };
    let vault = db.enable_vault(plan)?;
    // 显式开启全局「需求立项必须人工审核」，验证强制人工审核模式下绝不自批。
    let mut manual_layer = gitspace_domain::discovery::Layer::new();
    manual_layer.insert(
        "workflow.require_manual_project_approval".into(),
        gitspace_domain::discovery::Override::Set(vec!["true".into()]),
    );
    db.save_global_policy_layer(&manual_layer)?;

    let init_msg = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
    let create_req = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"跨仓立项测试","slug":"立项测试","workflow":"development","state":"new","body":"跨仓诉求"}}});
    let first_lines = send(&db, &[init_msg.clone(), create_req])?;
    let created = call_payload(&first_lines[1]).map_err(io::Error::other)?;
    assert_eq!(created["plan"]["status"], "needs_repos");
    assert_eq!(created["archive"]["source"], "body_snapshot");
    let more = send(
        &db,
        &[
            init_msg.clone(),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"只读调查","slug":"只读调查","body":"调查说明","workflow":"investigation","original_text":"请保留这一行","image_paths":["missing.png"]}}}),
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"简短记录","slug":"简短记录","body":"仅记事","workflow":"lightweight"}}}),
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"双仓研发","slug":"双仓研发","body":"研发说明","repos":["backend: 实现","web: 联动"]}}}),
        ],
    )?;
    let investigation = call_payload(&more[1]).map_err(io::Error::other)?;
    assert_eq!(investigation["archive"]["status"], "images_pending");
    assert!(
        fs::read_to_string(investigation["archive"]["path"].as_str().unwrap_or(""))?
            .contains("请保留这一行")
    );
    assert_eq!(investigation["plan"]["workflow"], "investigation");
    let brief = call_payload(&more[2]).map_err(io::Error::other)?;
    assert_eq!(brief["plan"]["status"], "lightweight");
    let multi = call_payload(&more[3]).map_err(io::Error::other)?;
    assert_eq!(multi["plan"]["repos"].as_array().map(Vec::len), Some(2));
    let req_id = created["id"].as_str().unwrap_or("").to_owned();
    assert!(!req_id.is_empty());

    let d1_msg = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":req_id,"repos":["backend: 新增接口","web: 对接页面"]}}});
    let d2_msg = json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":req_id,"repos":["backend: 补充单测"]}}});
    let d_bad = json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":req_id,"repos":["nonexistent: bad"]}}});
    let lines2 = send(&db, &[init_msg.clone(), d1_msg, d2_msg, d_bad])?;
    let r1 = call_payload(&lines2[1]).map_err(io::Error::other)?;
    assert_eq!(r1["action"], "updated");
    assert_eq!(created["plan"]["draft_token"], r1["draft_token"]);
    assert_eq!(r1["status"], "draft_pending_human_confirmation");
    assert_eq!(r1["repos"].as_array().map(Vec::len), Some(2));
    let r2 = call_payload(&lines2[2]).map_err(io::Error::other)?;
    assert_eq!(r2["action"], "updated");
    assert_eq!(r2["draft_token"], r1["draft_token"]);
    assert_eq!(r2["repos"].as_array().map(Vec::len), Some(1));
    assert!(call_payload(&lines2[3]).is_err());

    // 绝不签发审批收据或篡改原文为已立项
    let book = vault.notebook()?;
    assert_eq!(book.drafts.len(), 3);
    assert!(!book.drafts.values().any(|d| brief["id"] == d.id));
    let shelf = vault.refresh(None, false)?;
    let page = &shelf.library.pages[&req_id];
    assert!(page.document.project.is_none());
    assert!(!gitspace_application::work::WorkStore::approved(
        &vault, page
    )?);

    // 切回默认关闭强制人工审核后，续办历史待审草案（无需重传 repos）应自动立项且保留原分工。
    db.save_global_policy_layer(&gitspace_domain::discovery::Layer::new())?;
    let resume_msg = json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":req_id}}});
    let replay_msg = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":req_id}}});
    let lines3 = send(&db, &[init_msg, resume_msg, replay_msg])?;
    let resumed = call_payload(&lines3[1]).map_err(io::Error::other)?;
    assert_eq!(resumed["status"], "auto_approved");
    assert_eq!(resumed["approval_mode"], "auto_policy");
    assert_eq!(resumed["managed"], true);
    let replayed = call_payload(&lines3[2]).map_err(io::Error::other)?;
    assert_eq!(replayed["status"], "already_initiated");
    assert_eq!(replayed["idempotent"], true);
    let shelf2 = vault.refresh(None, false)?;
    let page2 = &shelf2.library.pages[&req_id];
    assert_eq!(
        page2.document.project.as_ref().and_then(|p| p.approval),
        Some(gitspace_domain::documents::ProjectApproval::AutoPolicy)
    );
    assert!(gitspace_application::work::WorkStore::approved(
        &vault, page2
    )?);
    Ok(())
}

#[test]
fn mcp_handoff_assets_git_and_cicd_tools() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let ws = temp.path().join("ws");
    fs::create_dir_all(&ws)?;
    let ws = ws.canonicalize()?;
    let repo = ws.join("app");
    fs::create_dir_all(&repo)?;
    run_git(&repo, &["init", "-b", "main"])?;
    run_git(&repo, &["config", "user.email", "t@example.com"])?;
    run_git(&repo, &["config", "user.name", "Tester"])?;
    fs::write(repo.join("README.md"), "# Demo\n")?;
    run_git(&repo, &["add", "."])?;
    run_git(&repo, &["commit", "-m", "feat: initial"])?;
    fs::write(repo.join("README.md"), "# Demo\nupdated\n")?;

    let db = LocalRegistry::at(temp.path().join("data"));
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let entry = WorkspaceRef {
        key: ws_key,
        root: crate::identity(&ws)?,
        version: Uuid::new_v4(),
    };
    let profile = gitspace_application::Registration {
        workspace: entry.clone(),
        repositories: vec![CheckoutIdentity {
            repo: gitspace_domain::RepoKey {
                workspace: ws_key,
                common: crate::identity(&repo.join(".git"))?,
            },
            git_dir: repo.join(".git"),
            relative_path: "app".into(),
        }],
    };
    let catalog = gitspace_application::Catalog {
        active: Some(ws_key),
        workspaces: vec![entry.clone()],
    };
    db.publish(
        &gitspace_application::Catalog::default(),
        &catalog,
        Some(&profile),
    )?;
    let plan = match db.inspect_vault(&entry)? {
        VaultStatus::Proposed(p) => p,
        VaultStatus::Ready(_) => return Err(io::Error::other("预期尚未初始化文档库")),
    };
    let _vault = db.enable_vault(plan)?;

    // 构造含敏感密码的 `.conf` 与 ANSI 日志，验证 `cicd_status` 不泄露密码且 `cicd_run_logs` 脱敏去 ANSI。
    let secret_pw = "SUPER_SECRET_PW_987";
    let conf_path = temp.path().join("deploy.conf");
    fs::write(
        &conf_path,
        format!(
            "TEST_SERVER_HOST=127.0.0.1\nTEST_SERVER_USER=deploy\nTEST_SERVER_PASSWORD={secret_pw}\n"
        ),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&conf_path, fs::Permissions::from_mode(0o600))?;
    }
    let log_dir = db.cicd_log_root(ws_key);
    fs::create_dir_all(&log_dir)?;
    let log_file = log_dir.join("run-1.log");
    fs::write(&log_file, format!("\x1b[32mOK\x1b[0m pw={secret_pw}\n"))?;
    let mut cfg = crate::cicd::CicdWorkspaceConfig::default();
    cfg.environments[0].config_path = Some(conf_path.display().to_string());
    db.save_cicd_config(ws_key, &cfg)?;
    let rec = crate::cicd::CicdRunRecord {
        run_id: "run-1".into(),
        env_id: "test".into(),
        env_name: "测试环境".into(),
        mode: crate::cicd::CicdRunMode::BuildOnly,
        started_at: "2026-12-21 21:00:00".into(),
        passed: false,
        cancelled: false,
        targets: vec![],
        log_tail: vec![],
        run_log_path: Some(log_file.display().to_string()),
        log_dir: Some(log_dir.display().to_string()),
        artifact_dir: None,
    };
    db.append_cicd_run(ws_key, rec)?;

    let img = ws.join("shot.png");
    fs::write(&img, b"\x89PNG\r\n\x1a\nimg")?;
    let outside_img = temp.path().join("outside.png");
    fs::write(&outside_img, b"\x89PNG\r\n\x1a\noutside")?;

    let init_msg = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
    let create_req = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"新工具测试","slug":"新工具","workflow":"development","state":"new","body":"测试","original_text":"  用户原文\n第二行  ","image_paths":[img.display().to_string()]}}});
    let r_init = send(&db, &[init_msg.clone(), create_req])?;
    let created = call_payload(&r_init[1]).map_err(io::Error::other)?;
    assert_eq!(created["plan"]["status"], "auto_approved");
    assert_eq!(created["plan"]["approval_mode"], "auto_policy");
    assert_eq!(created["plan"]["managed"], true);
    assert_eq!(created["archive"]["source"], "original_text");
    assert_eq!(
        created["archive"]["images"].as_array().map(Vec::len),
        Some(1)
    );
    let raw = fs::read_to_string(created["archive"]["path"].as_str().unwrap_or(""))?;
    assert!(raw.contains("  用户原文\n第二行  "));
    let req_id = created["id"].as_str().unwrap_or("").to_owned();

    let calls = vec![
        init_msg,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_handoff_compact","arguments":{"req_id":req_id,"goal":"完成 8 个 MCP 工具","completed":["handoff"],"decisions":[],"next_actions":["验证"]}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_handoff_get","arguments":{"req_id":req_id}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_asset_attach","arguments":{"req_id":req_id,"text":"原始说明","image_paths":[img.display().to_string()]}}}),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"git_sync_status","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"git_diff_summary","arguments":{"repo":"app","staged":false}}}),
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"git_log_recent","arguments":{"repo":"app","limit":5}}}),
        json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"cicd_status","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"cicd_run_logs","arguments":{"run_id":"run-1","kind":"summary","tail":50}}}),
        json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"requirement_asset_attach","arguments":{"req_id":req_id,"text":"越界附件","image_paths":[outside_img.display().to_string()]}}}),
    ];
    let replies = send(&db, &calls)?;
    let h_compact = call_payload(&replies[1]).map_err(io::Error::other)?;
    assert!(h_compact["handoff_lines"].as_u64().unwrap_or(999) <= 120);
    let h_get = call_payload(&replies[2]).map_err(io::Error::other)?;
    assert_eq!(h_get["exists"], true);
    let attached = call_payload(&replies[3]).map_err(io::Error::other)?;
    assert_eq!(attached["saved_assets"].as_array().map(Vec::len), Some(1));
    let sync = call_payload(&replies[4]).map_err(io::Error::other)?;
    assert_eq!(sync["repos"][0]["dirty_count"], 1);
    let diff = call_payload(&replies[5]).map_err(io::Error::other)?;
    assert_eq!(diff["total_files"], 1);
    let log = call_payload(&replies[6]).map_err(io::Error::other)?;
    assert_eq!(log["commits"].as_array().map(Vec::len), Some(1));
    let cicd_st = call_payload(&replies[7]).map_err(io::Error::other)?;
    assert!(!cicd_st.to_string().contains(secret_pw));
    let cicd_logs = call_payload(&replies[8]).map_err(io::Error::other)?;
    let log_str = cicd_logs["lines"].to_string();
    assert!(!log_str.contains(secret_pw), "secret leaked: {log_str}");
    assert!(!log_str.contains("\\u001b"), "ANSI leaked: {log_str}");
    assert!(log_str.contains("OK"));
    assert_eq!(replies[9]["result"]["isError"], true);
    Ok(())
}

#[test]
fn mcp_requirement_business_tags_create_filter_relate_and_update() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("ws");
    fs::create_dir_all(&root)?;
    let root = root.canonicalize()?;
    let app = root.join("app");
    fs::create_dir_all(&app)?;
    run_git(&app, &["init", "-b", "main"])?;
    run_git(&app, &["config", "user.email", "t@example.com"])?;
    run_git(&app, &["config", "user.name", "Tester"])?;
    fs::write(app.join("README.md"), "hello\n")?;
    run_git(&app, &["add", "."])?;
    run_git(&app, &["commit", "-m", "init"])?;

    let db = LocalRegistry::at(temp.path().canonicalize()?.join("native"));
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let entry = WorkspaceRef {
        key: ws_key,
        root: crate::identity(&root)?,
        version: Uuid::new_v4(),
    };
    let profile = gitspace_application::Registration {
        workspace: entry.clone(),
        repositories: vec![CheckoutIdentity {
            repo: gitspace_domain::RepoKey {
                workspace: ws_key,
                common: crate::identity(&app.join(".git"))?,
            },
            git_dir: app.join(".git"),
            relative_path: "app".into(),
        }],
    };
    let catalog = gitspace_application::Catalog {
        active: Some(ws_key),
        workspaces: vec![entry.clone()],
    };
    db.publish(
        &gitspace_application::Catalog::default(),
        &catalog,
        Some(&profile),
    )?;
    let plan = match db.inspect_vault(&entry)? {
        VaultStatus::Proposed(p) => p,
        VaultStatus::Ready(_) => return Err(io::Error::other("预期尚未初始化文档库")),
    };
    let _vault = db.enable_vault(plan)?;
    let init_msg = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
    let replies = send(
        &db,
        &[
            init_msg,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"质检报工防重","slug":"质检防重","tags":["质检","报工"],"body":"内容一"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"质检看板筛选","slug":"质检看板","tags":["质检"],"body":"内容二"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_list","arguments":{"tag":"质检"}}}),
        ],
    )?;
    let c1 = call_payload(&replies[1]).map_err(io::Error::other)?;
    let c2 = call_payload(&replies[2]).map_err(io::Error::other)?;
    let r1_id = c1["id"].as_str().unwrap_or("").to_owned();
    let r2_id = c2["id"].as_str().unwrap_or("").to_owned();
    assert_eq!(c1["tags"], json!(["质检", "报工"]));
    let list = call_payload(&replies[3]).map_err(io::Error::other)?;
    assert_eq!(list["total"], 2);
    assert_eq!(list["available_tags"]["质检"], 2);
    assert_eq!(list["available_tags"]["报工"], 1);

    let init2 = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
    let replies2 = send(
        &db,
        &[
            init2,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_get","arguments":{"id":r1_id}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_set_tags","arguments":{"id":r2_id,"tags":["库存","盘点"]}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_list","arguments":{"tag":"库存"}}}),
        ],
    )?;
    let detail = call_payload(&replies2[1]).map_err(io::Error::other)?;
    assert_eq!(detail["related_by_tags"][0]["id"], r2_id);
    let upd = call_payload(&replies2[2]).map_err(io::Error::other)?;
    assert_eq!(upd["tags"], json!(["库存", "盘点"]));
    let inv = call_payload(&replies2[3]).map_err(io::Error::other)?;
    assert_eq!(inv["total"], 1);
    assert_eq!(inv["requirements"][0]["id"], r2_id);

    // 省略 tags 或传 null 必须被拒绝，不能误清空既有标签；空数组可显式清空。
    let init3 = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
    let replies3 = send(
        &db,
        &[
            init3,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_set_tags","arguments":{"id":r2_id}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_set_tags","arguments":{"id":r2_id,"tags":null}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_set_tags","arguments":{"id":r2_id,"tags":[]}}}),
        ],
    )?;
    assert_eq!(replies3[1]["result"]["isError"], true);
    assert_eq!(replies3[2]["result"]["isError"], true);
    let cleared = call_payload(&replies3[3]).map_err(io::Error::other)?;
    assert_eq!(cleared["tags"], json!([]));

    // 写工具应自动递增刷新信号；workspace_refresh 支持显式指定范围并拒绝非法范围。
    let before_write = db.load_refresh_signal(entry.key)?;
    assert!(before_write.as_ref().is_some_and(|s| s.seq >= 1));
    let prev_seq = before_write.map_or(0, |s| s.seq);

    let init4 = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
    let replies4 = send(
        &db,
        &[
            init4,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_refresh","arguments":{"scopes":["git"],"repo":"app","reason":"code updated"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workspace_refresh","arguments":{"scopes":["invalid_scope"]}}}),
        ],
    )?;
    let refreshed = call_payload(&replies4[1]).map_err(io::Error::other)?;
    assert_eq!(refreshed["notified"], true);
    assert_eq!(refreshed["seq"], prev_seq + 1);
    assert_eq!(refreshed["scopes"], json!(["git"]));
    assert_eq!(refreshed["repo"], "app");
    assert_eq!(replies4[2]["result"]["isError"], true);
    Ok(())
}

/// 验证 SQLite FTS5 段落检索、章节/行号切片读取、CAS 冲突拦截、只读挂载目录写拒绝、
/// `refresh-signal` 相对路径及 `doc_config_get` 索引与健康统计。
#[test]
fn mcp_v2_section_search_slice_read_cas_readonly_and_stats() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("ws");
    let ro_extra = temp.path().join("ro_notes");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(&ro_extra)?;
    fs::write(ro_extra.join("ref.sql"), "SELECT 42;\n")?;
    let root = root.canonicalize()?;
    let app = root.join("app");
    fs::create_dir_all(&app)?;
    run_git(&app, &["init", "-b", "main"])?;
    run_git(&app, &["config", "user.email", "t@example.com"])?;
    run_git(&app, &["config", "user.name", "Tester"])?;
    fs::write(app.join("README.md"), "# 应用\n")?;
    run_git(&app, &["add", "."])?;
    run_git(&app, &["commit", "-m", "init"])?;

    let db = LocalRegistry::at(temp.path().canonicalize()?.join("native"));
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let entry = WorkspaceRef {
        key: ws_key,
        root: crate::identity(&root)?,
        version: Uuid::new_v4(),
    };
    let profile = gitspace_application::Registration {
        workspace: entry.clone(),
        repositories: vec![CheckoutIdentity {
            repo: gitspace_domain::RepoKey {
                workspace: ws_key,
                common: crate::identity(&app.join(".git"))?,
            },
            git_dir: app.join(".git"),
            relative_path: "app".into(),
        }],
    };
    let catalog = gitspace_application::Catalog {
        active: Some(ws_key),
        workspaces: vec![entry.clone()],
    };
    db.publish(
        &gitspace_application::Catalog::default(),
        &catalog,
        Some(&profile),
    )?;
    let plan = match db.inspect_vault(&entry)? {
        VaultStatus::Proposed(p) => p,
        VaultStatus::Ready(_) => return Err(io::Error::other("预期尚未初始化文档库")),
    };
    let _vault = db.enable_vault(plan)?;
    db.mutate_document_layout(ws_key, |layout| {
        layout
            .extra_dirs
            .push(gitspace_domain::documents::ExtraDocDir {
                id: "readonly_sql".into(),
                label: "只读参考".into(),
                path: ro_extra.display().to_string(),
                writable: false,
                visible: true,
                extensions: vec!["sql".into()],
            });
        Ok(())
    })?;

    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
    let replies = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"doc_upsert","arguments":{
                "id":"DOC-V2-001",
                "title":"架构手册",
                "tags":["架构","检索"],
                "aliases":["手册甲"],
                "body":"# 架构手册\n\n## 索引模型\n\n采用三元组倒排索引支撑毫秒检索。\n\n## 同步策略\n\n采用乐观锁与文件指纹校验。\n"
            }}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"doc_search","arguments":{"query":"三元组倒排","mode":"section","writable_only":true}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"doc_read","arguments":{"id_or_path":"DOC-V2-001","section":"索引模型"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"doc_read","arguments":{"id_or_path":"DOC-V2-001","line_start":1,"line_end":3}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"DOC-V2-001","title":"架构手册","body":"# 架构手册\n\n覆盖尝试","expected_version":"stale-ver"}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"ref","title":"越权","body":"SELECT 0;","extension":"sql","dir":"@extra/readonly_sql"}}}),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"doc_config_get","arguments":{}}}),
        ],
    )?;
    let created = call_payload(&replies[1]).map_err(io::Error::other)?;
    assert_eq!(created["tags"], json!(["架构", "检索"]));
    assert_eq!(created["aliases"], json!(["手册甲"]));
    assert!(created["version"].as_str().is_some_and(|s| !s.is_empty()));

    let sig = db.load_refresh_signal(ws_key)?;
    assert!(sig.as_ref().is_some_and(|s| !s.paths.is_empty()));

    let searched = call_payload(&replies[2]).map_err(io::Error::other)?;
    assert_eq!(searched["mode"], "section");
    assert_eq!(searched["results"][0]["id"], "DOC-V2-001");
    assert_eq!(searched["results"][0]["readonly"], false);

    let sec_read = call_payload(&replies[3]).map_err(io::Error::other)?;
    assert!(
        sec_read["body"]
            .as_str()
            .unwrap_or("")
            .contains("三元组倒排")
    );
    assert!(!sec_read["body"].as_str().unwrap_or("").contains("乐观锁"));

    let line_read = call_payload(&replies[4]).map_err(io::Error::other)?;
    assert!(line_read["body"].as_str().unwrap_or("").lines().count() <= 3);

    // CAS 错误版本与只读 @extra 写入必须被拒绝。
    assert_eq!(replies[5]["result"]["isError"], true);
    assert_eq!(replies[6]["result"]["isError"], true);

    let cfg = call_payload(&replies[7]).map_err(io::Error::other)?;
    assert_eq!(cfg["index_status"]["schema_version"], 4, "cfg={cfg}");
    assert!(cfg["health_summary"]["total"].is_u64());

    // 回归：@project Frontmatter 含敏感凭据时，line_start/line_end 切片读取也必须拒绝；
    // 新建传入 expected_version 必须拒绝；脚本分支同 ID 禁止覆盖 Markdown；tags/aliases 支持 [] 清空。
    fs::write(
        app.join("README.md"),
        "---\napi_key: sk-secret-value-123456789012\n---\n# 应用\n",
    )?;
    let reg_replies = send(
        &db,
        &[
            init,
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"doc_read","arguments":{"id_or_path":"@project/app/README.md","line_start":1,"line_end":5}}}),
            json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"DOC-NOEXIST","title":"不存在","body":"# 不存在\n","expected_version":"v1"}}}),
            json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"DOC-V2-001","title":"SQL","body":"SELECT 0;","extension":"sql"}}}),
            json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"DOC-V2-001","title":"架构手册","body":"# 架构手册\n\n更新正文\n","tags":[],"aliases":[]}}}),
        ],
    )?;
    assert_eq!(reg_replies[1]["result"]["isError"], true);
    assert_eq!(reg_replies[2]["result"]["isError"], true);
    // 脚本创建不得覆盖已有 Markdown DOC-V2-001，后续仍可读取 DOC-V2-001 并清空 tags/aliases。
    let cleared = call_payload(&reg_replies[4]).map_err(io::Error::other)?;
    assert_eq!(cleared["tags"], json!([]));
    assert_eq!(cleared["aliases"], json!([]));
    Ok(())
}

/// 验证类型化 DTO 参数解析与必填字段校验行为。
#[test]
fn helpers_parse_args_and_require_arg_validate_inputs() {
    #[derive(serde::Deserialize, Debug, PartialEq, Eq)]
    struct Sample {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        limit: Option<u64>,
    }
    let empty: Sample = super::helpers::parse_args(&serde_json::Value::Null)
        .unwrap_or_else(|e| panic!("null should parse: {e}"));
    assert_eq!(
        empty,
        Sample {
            id: None,
            limit: None
        }
    );
    let parsed: Sample = super::helpers::parse_args(&json!({"id": " REQ-1 ", "limit": 10}))
        .unwrap_or_else(|e| panic!("valid json should parse: {e}"));
    assert_eq!(
        super::helpers::require_arg(parsed.id, "id"),
        Ok("REQ-1".to_owned())
    );
    assert_eq!(parsed.limit, Some(10));
    assert!(super::helpers::require_arg(Some("   ".to_owned()), "id").is_err());
    assert!(super::helpers::parse_args::<Sample>(&json!({"limit": "bad"})).is_err());
}

#[test]
fn mcp_worktree_status_diff_summary_and_create_guards() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("GuardWS");
    fs::create_dir_all(&ws_dir)?;
    let ws_canon = ws_dir.canonicalize()?;
    run_git(&ws_canon, &["init", "-b", "main"])?;
    fs::write(ws_canon.join("app.txt"), "one\n")?;
    run_git(&ws_canon, &["add", "app.txt"])?;
    run_git(&ws_canon, &["commit", "-m", "init"])?;

    let wt_dir = ws_canon.join(".worktrees").join("REQ-20261222-888__wt");
    fs::create_dir_all(wt_dir.parent().unwrap_or(&ws_canon))?;
    run_git(
        &ws_canon,
        &[
            "worktree",
            "add",
            "-b",
            "task/REQ-20261222-888__wt",
            &wt_dir.display().to_string(),
            "main",
        ],
    )?;
    fs::write(wt_dir.join("app.txt"), "one\ntwo\n")?;
    fs::write(ws_canon.join("app.txt"), "one\nthree\nfour\n")?;

    let db = LocalRegistry::at(data_dir);
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let common = identity(&ws_canon.join(".git"))?;
    let co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common,
        },
        git_dir: ws_canon.join(".git"),
        relative_path: PathBuf::from("."),
    };
    let entry = WorkspaceRef {
        key: ws_key,
        root: identity(&ws_canon)?,
        version: Uuid::new_v4(),
    };
    let profile = Registration {
        workspace: entry.clone(),
        repositories: vec![co],
    };
    let before = db.load()?;
    let mut next = before.clone();
    next.active = Some(ws_key);
    next.workspaces.push(entry.clone());
    db.publish(&before, &next, Some(&profile))?;

    let replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"repo_status","arguments":{"workspace":"GuardWS","worktree_path":wt_dir.display().to_string()}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"git_diff_summary","arguments":{"workspace":"GuardWS","repo":".","staged":false}}}),
        ],
    )?;
    let wt_st = call_payload(&replies[1]).map_err(io::Error::other)?;
    assert_eq!(wt_st["branch"], "task/REQ-20261222-888__wt");
    assert_eq!(wt_st["change_count"], 1);

    let diff_sum = call_payload(&replies[2]).map_err(io::Error::other)?;
    assert_eq!(diff_sum["total_files"], 1);
    assert_eq!(diff_sum["files"][0]["path"], "app.txt");
    assert_eq!(diff_sum["files"][0]["added"], 2);

    // 开启 manual() 应阻止 worktree_create
    db.protect_acceptance(ws_key, false)?;
    let manual_replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"worktree_create","arguments":{"workspace":"GuardWS","req_id":"REQ-20261222-889","slug":"blocked"}}}),
        ],
    )?;
    assert_eq!(manual_replies[1]["result"]["isError"], true);
    db.protect_acceptance(ws_key, true)?;

    // 策略移除 mount 权限应阻止 worktree_create
    let mut pol = Policy::default();
    pol.workspace.insert(
        "permissions".into(),
        Override::Set(vec![
            "mcp_read".into(),
            "mcp_edit".into(),
            "git_write".into(),
        ]),
    );
    let raw_pol = LocalRegistry::format_policy(&pol);
    fs::write(db.policy_path(ws_key), raw_pol)?;
    let catalog = db.load()?;
    let lw = crate::LocalWorkspace::new(db.clone(), catalog.clone());
    let preview = gitspace_application::policy::preview_policy(&db, &lw, &catalog, Source::Draft)?;
    gitspace_application::policy::confirm_policy(&db, &lw, preview)?;
    let policy_replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"worktree_create","arguments":{"workspace":"GuardWS","req_id":"REQ-20261222-890","slug":"no-mount"}}}),
        ],
    )?;
    assert_eq!(policy_replies[1]["result"]["isError"], true);
    assert!(
        policy_replies[1]["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("mount")
    );
    Ok(())
}

/// 验证：MCP `worktree_create` 在未立项时写 `linked_observed`，在已立项研发需求下写受管 `Journal`；
/// 观测树可经两阶段显式认领转为 `claimed: true` 并通过 `preview_tree`；
/// 清理预检拒绝脏树与受管树，仅对干净观测树安全删目录并保留分支；
/// 并覆盖 `git_diff_summary(worktree_path)`、`requirement_list` 新筛选、`requirement_get` 富字段、
/// `requirement_plan_draft(rationale/uncertainties)` 以及 `done` 收尾提醒。
#[test]
fn mcp_managed_bridge_claim_cleanup_and_enriched_queries() -> io::Result<()> {
    use crate::LocalWorkspace;
    use gitspace_application::work::{Proposal, TaskInput};

    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("BridgeWS");
    let api_dir = ws_dir.join("api");
    fs::create_dir_all(&api_dir)?;
    let ws_canon = ws_dir.canonicalize()?;
    let api_canon = ws_canon.join("api");

    run_git(&api_canon, &["init", "-b", "main"])?;
    fs::write(api_canon.join("lib.rs"), "pub fn v1() {}\n")?;
    run_git(&api_canon, &["add", "lib.rs"])?;
    run_git(&api_canon, &["commit", "-m", "init"])?;

    let db = LocalRegistry::at(data_dir);
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: identity(&api_canon.join(".git"))?,
        },
        git_dir: api_canon.join(".git"),
        relative_path: PathBuf::from("api"),
    };
    let entry = WorkspaceRef {
        key: ws_key,
        root: identity(&ws_canon)?,
        version: Uuid::new_v4(),
    };
    let before = db.load()?;
    let mut next = before.clone();
    next.active = Some(ws_key);
    next.workspaces.push(entry.clone());
    db.publish(
        &before,
        &next,
        Some(&Registration {
            workspace: entry.clone(),
            repositories: vec![co.clone()],
        }),
    )?;
    let VaultStatus::Proposed(vplan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("expected proposed vault"));
    };
    let vault = db.enable_vault(vplan)?;
    let catalog = db.load()?;
    let port = LocalWorkspace::new(db.clone(), catalog.clone());

    // 显式启用工作区强制人工审核，以验证未立项开发需求的轻量观测工作树桥接路径。
    let mut manual_pol = Policy::default();
    manual_pol.workspace.insert(
        "workflow.require_manual_project_approval".into(),
        Override::Set(vec!["true".into()]),
    );
    db.save_policy_draft_text(ws_key, &LocalRegistry::format_policy(&manual_pol))?;
    let pol_plan = gitspace_application::policy::preview_policy(
        &db,
        &port,
        &catalog,
        gitspace_application::policy::Source::Draft,
    )?;
    gitspace_application::policy::confirm_policy(&db, &port, pol_plan)?;

    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
    let setup_replies = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"id":"REQ-20261222-301","title":"观测桥接测试","slug":"观测桥接","tags":["桥接"],"body":"正文"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261222-301","repo":"api","slug":"obs_a"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":"REQ-20261222-301","repos":["api: 补充桥接"],"rationale":"先做最小可行方案","uncertainties":["待确认旧分支命名"]}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_create","arguments":{"id":"REQ-20261222-302","workflow":"lightweight","title":"认领桥接测试","slug":"认领桥接","tags":["桥接"],"body":"正文"}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261222-302","repo":"api","slug":"claim_me"}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"requirement_create","arguments":{"id":"REQ-20261222-303","workflow":"lightweight","title":"受管创建测试","slug":"受管创建","tags":["受管"],"body":"正文"}}}),
        ],
    )?;
    let wt_a = call_payload(&setup_replies[2]).map_err(io::Error::other)?;
    assert_eq!(wt_a["binding_kind"], "linked_observed");
    assert!(wt_a["cleanup_hint"].as_str().is_some());
    let wt_a_path = PathBuf::from(wt_a["path"].as_str().unwrap_or(""));
    let wt_a_branch = wt_a["branch"].as_str().unwrap_or("").to_owned();
    let wt_a_rel = wt_a_path
        .strip_prefix(&ws_canon)
        .map_err(io::Error::other)?
        .to_path_buf();

    let draft_res = call_payload(&setup_replies[3]).map_err(io::Error::other)?;
    assert_eq!(draft_res["source"], "external_mcp");
    assert_eq!(draft_res["rationale"], "先做最小可行方案");
    assert_eq!(draft_res["uncertainties"], json!(["待确认旧分支命名"]));
    let book = vault.notebook()?;
    let stored_draft = book
        .drafts
        .values()
        .find(|d| d.id == "REQ-20261222-301")
        .ok_or_else(|| io::Error::other("missing stored draft"))?;
    assert_eq!(
        stored_draft.source,
        gitspace_application::work::ProposalSource::ExternalMcp
    );

    let wt_b = call_payload(&setup_replies[5]).map_err(io::Error::other)?;
    assert_eq!(wt_b["binding_kind"], "linked_observed");
    let wt_b_path = PathBuf::from(wt_b["path"].as_str().unwrap_or(""));
    let wt_b_branch = wt_b["branch"].as_str().unwrap_or("").to_owned();
    let wt_b_rel = wt_b_path
        .strip_prefix(&ws_canon)
        .map_err(io::Error::other)?
        .to_path_buf();

    // 在 wt_b 认领前制造 1 笔提交，验证 merge_base 保留历史且不误判零改动闲置。
    let base_oid = gitspace_git::trees::resolve(&api_canon, "main")?;
    fs::write(wt_b_path.join("claim.rs"), "pub fn c() {}\n")?;
    run_git(&wt_b_path, &["add", "claim.rs"])?;
    run_git(&wt_b_path, &["commit", "-m", "pre-claim commit"])?;

    fs::write(wt_a_path.join("lib.rs"), "pub fn v2() {}\n")?;
    let query_replies = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"git_diff_summary","arguments":{"worktree_path":wt_a_path.display().to_string()}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_list","arguments":{"repo":"api","year":"2026","has_worktree":true,"only_triage":true}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_get","arguments":{"id":"REQ-20261222-301"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_set_state","arguments":{"id":"REQ-20261222-301","state":"done"}}}),
        ],
    )?;
    let diff_wt = call_payload(&query_replies[1]).map_err(io::Error::other)?;
    assert_eq!(diff_wt["repo"], "api");
    assert_eq!(diff_wt["total_files"], 1);

    let triage_list = call_payload(&query_replies[2]).map_err(io::Error::other)?;
    assert_eq!(triage_list["total"], 1);
    assert_eq!(triage_list["requirements"][0]["id"], "REQ-20261222-301");
    assert_eq!(triage_list["requirements"][0]["governance_mode"], "triage");
    assert_eq!(triage_list["requirements"][0]["has_plan_draft"], true);

    let detail_a = call_payload(&query_replies[3]).map_err(io::Error::other)?;
    assert_eq!(detail_a["governance_mode"], "triage");
    assert_eq!(detail_a["state_label"], "新建");
    assert_eq!(detail_a["stages"].as_array().map(Vec::len), Some(5));
    assert!(detail_a["dod_summary"].is_object());
    assert!(detail_a["plan_draft"].is_object());
    assert!(detail_a["artifacts"].is_object());
    assert_eq!(detail_a["worktrees"][0]["binding_kind"], "linked_observed");
    assert_eq!(detail_a["worktrees"][0]["dirty_count"], 1);

    let done_a = call_payload(&query_replies[4]).map_err(io::Error::other)?;
    assert_eq!(done_a["state"], "done");
    assert_eq!(
        done_a["cleanup_reminders"].as_array().map(Vec::len),
        Some(1)
    );

    let dirty_plan = gitspace_application::trees::preview_observed_cleanup(
        &port,
        co.clone(),
        &wt_a_rel,
        &wt_a_branch,
    )?;
    assert!(!dirty_plan.allowed());
    assert!(gitspace_application::trees::confirm_observed_cleanup(&port, &dirty_plan).is_err());

    run_git(&wt_a_path, &["checkout", "--", "lib.rs"])?;
    let clean_plan = gitspace_application::trees::preview_observed_cleanup(
        &port,
        co.clone(),
        &wt_a_rel,
        &wt_a_branch,
    )?;
    assert!(clean_plan.allowed());
    gitspace_application::trees::confirm_observed_cleanup(&port, &clean_plan)?;
    assert!(!wt_a_path.exists());
    assert!(gitspace_git::trees::resolve(&api_canon, &wt_a_branch).is_ok());

    let shelf = vault.refresh(None, false)?;
    let adopt_req =
        |req_id: &str| -> io::Result<std::sync::Arc<gitspace_application::documents::Page>> {
            let page = shelf.library.pages[req_id].clone();
            let mut prop = Proposal::from_page(&page)?;
            prop.workflow = gitspace_domain::documents::Workflow::Development;
            let mut task_in = TaskInput::for_checkout(&co)?;
            task_in.item = "实现".into();
            prop.tasks.insert("api".into(), task_in);
            let plan = gitspace_application::work::prepare_work(
                &db,
                &port,
                &vault,
                &catalog,
                &shelf.library,
                prop,
            )?;
            gitspace_application::work::confirm_work(
                &db,
                &port,
                &vault,
                &catalog,
                &shelf.library,
                plan,
            )
            .map_err(|e| match e {
                gitspace_application::documents::SaveError::Refused(io_e) => io_e,
                gitspace_application::documents::SaveError::Conflict(_) => {
                    io::Error::other("conflict")
                }
            })
        };
    let page_b = adopt_req("REQ-20261222-302")?;
    let _page_c = adopt_req("REQ-20261222-303")?;

    // 受管需求分支同样必须遵守 manual() 人工验收保护与 Operation::Mount 策略拦截。
    db.protect_acceptance(ws_key, false)?;
    let managed_manual_replies = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261222-303","repo":"api","slug":"blocked_manual"}}}),
        ],
    )?;
    assert_eq!(managed_manual_replies[1]["result"]["isError"], true);
    db.protect_acceptance(ws_key, true)?;

    let saved_policy = fs::read_to_string(db.policy_path(ws_key)).ok();
    let mut no_mount_pol = Policy::default();
    no_mount_pol.workspace.insert(
        "permissions".into(),
        Override::Set(vec![
            "mcp_read".into(),
            "mcp_edit".into(),
            "git_write".into(),
        ]),
    );
    fs::write(
        db.policy_path(ws_key),
        LocalRegistry::format_policy(&no_mount_pol),
    )?;
    let cat_nomount = db.load()?;
    let lw_nomount = LocalWorkspace::new(db.clone(), cat_nomount.clone());
    let prev_nomount = gitspace_application::policy::preview_policy(
        &db,
        &lw_nomount,
        &cat_nomount,
        Source::Draft,
    )?;
    gitspace_application::policy::confirm_policy(&db, &lw_nomount, prev_nomount)?;
    let managed_pol_replies = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261222-303","repo":"api","slug":"blocked_mount"}}}),
        ],
    )?;
    assert_eq!(managed_pol_replies[1]["result"]["isError"], true);
    assert!(
        managed_pol_replies[1]["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("mount")
    );
    // 恢复默认权限策略以继续后续受管工作树创建断言。
    let restore_pol =
        saved_policy.unwrap_or_else(|| LocalRegistry::format_policy(&Policy::default()));
    fs::write(db.policy_path(ws_key), restore_pol)?;
    let cat_restore = db.load()?;
    let lw_restore = LocalWorkspace::new(db.clone(), cat_restore.clone());
    let prev_restore = gitspace_application::policy::preview_policy(
        &db,
        &lw_restore,
        &cat_restore,
        Source::Draft,
    )?;
    gitspace_application::policy::confirm_policy(&db, &lw_restore, prev_restore)?;

    let claim_plan = gitspace_application::trees::preview_claim_worktree(
        &port,
        page_b.clone(),
        "api",
        &wt_b_rel,
        &wt_b_branch,
    )?;
    assert_eq!(claim_plan.base(), &base_oid);
    let claim_receipt = gitspace_application::trees::confirm_claim_worktree(&port, &claim_plan)?;
    assert_eq!(
        claim_receipt.state,
        gitspace_application::trees::ResultState::Verified
    );
    let page_b_fresh = vault.refresh(None, false)?.library.pages["REQ-20261222-302"].clone();
    assert_eq!(page_b_fresh.document.state.as_deref(), Some("active"));
    let tree_plan_b = gitspace_application::trees::preview_tree(&port, page_b_fresh, "api", false)?;
    assert!(tree_plan_b.data().tree.as_ref().is_some_and(|b| b.claimed));
    let journal_b = gitspace_application::trees::TreePort::journal(&port, &co)?;
    let opt_b = port
        .repo_checkout_options(&co)?
        .into_iter()
        .find(|o| o.branch == wt_b_branch)
        .ok_or_else(|| io::Error::other("missing wt_b checkout"))?;
    let live_b = port.inspect_worktree_live_status(&co, &opt_b, &journal_b);
    assert_eq!(live_b.ahead, 1);
    assert!(!live_b.is_idle_zero_diff);
    let managed_cleanup = gitspace_application::trees::preview_observed_cleanup(
        &port,
        co.clone(),
        &wt_b_rel,
        &wt_b_branch,
    )?;
    assert!(!managed_cleanup.allowed());

    let m_replies = send(
        &db,
        &[
            init,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261222-303","repo":"api"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261222-303","repo":"api"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"worktree_list","arguments":{}}}),
        ],
    )?;
    let mc1 = call_payload(&m_replies[1]).map_err(io::Error::other)?;
    assert_eq!(mc1["binding_kind"], "managed");
    assert_eq!(mc1["is_claimed"], false);
    assert_eq!(mc1["reused"], false);
    assert_eq!(mc1["requirement_state"], "active");
    assert_eq!(mc1["lifecycle_transitioned"], true);
    let mc2 = call_payload(&m_replies[2]).map_err(io::Error::other)?;
    assert_eq!(mc2["binding_kind"], "managed");
    assert_eq!(mc2["reused"], true);
    let wt_list = call_payload(&m_replies[3]).map_err(io::Error::other)?;
    assert!(
        wt_list["worktrees"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|w| w["req_id"] == "REQ-20261222-303"))
    );
    let page_c_fresh = vault.refresh(None, false)?.library.pages["REQ-20261222-303"].clone();
    let tree_plan_c = gitspace_application::trees::preview_tree(&port, page_c_fresh, "api", false)?;
    assert!(tree_plan_c.data().tree.as_ref().is_some_and(|b| !b.claimed));
    Ok(())
}

/// 复核回归：覆盖受管调查/已完成/越界仓拦截、`reused` 磁盘核验、空 `repos` 调查草案、
/// 固定模板（`owner == None`）防误删、以及 `handoff.md` 条件写入冲突保护。
#[test]
fn mcp_audit_fixes_governance_fixed_template_and_handoff_conflict() -> io::Result<()> {
    use crate::{HandoffDigest, LocalWorkspace};
    use gitspace_application::work::Proposal;

    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("AuditWS");
    let api_dir = ws_dir.join("api");
    let web_dir = ws_dir.join("web");
    fs::create_dir_all(&api_dir)?;
    fs::create_dir_all(&web_dir)?;
    let ws_canon = ws_dir.canonicalize()?;
    let api_canon = ws_canon.join("api");
    let web_canon = ws_canon.join("web");
    for repo in [&api_canon, &web_canon] {
        run_git(repo, &["init", "-b", "main"])?;
        fs::write(repo.join("README.md"), "ok\n")?;
        run_git(repo, &["add", "README.md"])?;
        run_git(repo, &["commit", "-m", "init"])?;
    }

    let db = LocalRegistry::at(data_dir);
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let co_api = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: identity(&api_canon.join(".git"))?,
        },
        git_dir: api_canon.join(".git"),
        relative_path: PathBuf::from("api"),
    };
    let co_web = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: identity(&web_canon.join(".git"))?,
        },
        git_dir: web_canon.join(".git"),
        relative_path: PathBuf::from("web"),
    };
    let entry = WorkspaceRef {
        key: ws_key,
        root: identity(&ws_canon)?,
        version: Uuid::new_v4(),
    };
    let before = db.load()?;
    let mut next = before.clone();
    next.active = Some(ws_key);
    next.workspaces.push(entry.clone());
    db.publish(
        &before,
        &next,
        Some(&Registration {
            workspace: entry.clone(),
            repositories: vec![co_api.clone(), co_web],
        }),
    )?;
    let VaultStatus::Proposed(vplan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("expected proposed vault"));
    };
    let vault = db.enable_vault(vplan)?;
    let catalog = db.load()?;
    let port = LocalWorkspace::new(db.clone(), catalog.clone());

    // 显式启用工作区强制人工审核，以验证未立项开发需求的轻量观测工作树桥接路径。
    let mut manual_pol = Policy::default();
    manual_pol.workspace.insert(
        "workflow.require_manual_project_approval".into(),
        Override::Set(vec!["true".into()]),
    );
    db.save_policy_draft_text(ws_key, &LocalRegistry::format_policy(&manual_pol))?;
    let pol_plan = gitspace_application::policy::preview_policy(
        &db,
        &port,
        &catalog,
        gitspace_application::policy::Source::Draft,
    )?;
    gitspace_application::policy::confirm_policy(&db, &port, pol_plan)?;

    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
    let r = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"id":"REQ-20261222-401","title":"只读调查","slug":"只读调查","body":"正文"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":"REQ-20261222-401","workflow":"investigation"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_create","arguments":{"id":"REQ-20261222-402","title":"受管范围","slug":"受管范围","body":"正文"}}}),
        ],
    )?;
    let inv_draft = call_payload(&r[2]).map_err(io::Error::other)?;
    assert_eq!(inv_draft["workflow"], "investigation");
    assert_eq!(inv_draft["status"], "draft_pending_human_confirmation");
    assert_eq!(inv_draft["managed"], false);

    // 正式立项 REQ-401（调查）与 REQ-402（仅分工 api）
    let shelf = vault.refresh(None, false)?;
    let confirm = |id: &str,
                   wf: gitspace_domain::documents::Workflow,
                   with_api: bool|
     -> io::Result<()> {
        let page = shelf.library.pages[id].clone();
        let mut prop = Proposal::from_page(&page)?;
        prop.workflow = wf;
        if with_api {
            let mut t = gitspace_application::work::TaskInput::for_checkout(&co_api)?;
            t.item = "实现".into();
            prop.tasks.insert("api".into(), t);
        }
        let plan = gitspace_application::work::prepare_work(
            &db,
            &port,
            &vault,
            &catalog,
            &shelf.library,
            prop,
        )?;
        gitspace_application::work::confirm_work(
            &db,
            &port,
            &vault,
            &catalog,
            &shelf.library,
            plan,
        )
        .map_err(|e| match e {
            gitspace_application::documents::SaveError::Refused(io_e) => io_e,
            gitspace_application::documents::SaveError::Conflict(_) => io::Error::other("conflict"),
        })?;
        Ok(())
    };
    confirm(
        "REQ-20261222-401",
        gitspace_domain::documents::Workflow::Investigation,
        false,
    )?;
    confirm(
        "REQ-20261222-402",
        gitspace_domain::documents::Workflow::Development,
        true,
    )?;

    let blocked_replies = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261222-401","repo":"api"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261222-402","repo":"web"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261222-402","repo":"api"}}}),
        ],
    )?;
    assert!(call_payload(&blocked_replies[1]).is_err());
    assert!(call_payload(&blocked_replies[2]).is_err());
    let created = call_payload(&blocked_replies[3]).map_err(io::Error::other)?;
    let created_path = PathBuf::from(created["path"].as_str().unwrap_or(""));
    assert!(created_path.exists());

    // 模拟外部误删目录后，worktree_create 不得返回 reused: true
    fs::remove_dir_all(&created_path)?;
    let stale_reply = send(
        &db,
        &[
            init,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261222-402","repo":"api"}}}),
        ],
    )?;
    assert!(call_payload(&stale_reply[1]).is_err());

    // 固定模板（owner == None）必须被 preview_observed_cleanup 拦截
    let tpl_rel = PathBuf::from(".templates/api");
    let tpl_abs = ws_canon.join(&tpl_rel);
    fs::create_dir_all(tpl_abs.parent().ok_or_else(|| io::Error::other("parent"))?)?;
    let base_oid = gitspace_git::trees::resolve(&api_canon, "main")?;
    gitspace_git::trees::mount(&api_canon, &tpl_abs, "template/local", &base_oid, true)?;
    let tpl_git_dir = gitspace_git::inspect_linked(&tpl_abs)?.1;
    let tpl_receipt = Uuid::new_v4();
    let tpl_fp = gitspace_application::policy::Fingerprint::of(&("fixed", &tpl_rel))?;
    let mut j = gitspace_application::trees::TreePort::journal(&port, &co_api)?;
    j.steps.push(gitspace_application::trees::Receipt {
        operation: tpl_receipt,
        task: tpl_fp.clone(),
        plan: tpl_fp.clone(),
        step: "fixed".into(),
        signature: tpl_fp,
        state: gitspace_application::trees::ResultState::Verified,
        at: std::time::SystemTime::now(),
        after: Some(base_oid.clone()),
    });
    j.bindings.push(gitspace_domain::trees::Binding {
        owner: None,
        checkout: CheckoutIdentity {
            repo: co_api.repo.clone(),
            git_dir: tpl_git_dir.clone(),
            relative_path: tpl_rel.clone(),
        },
        location: identity(&tpl_abs)?,
        control: identity(&tpl_git_dir)?,
        branch: "template/local".into(),
        base: base_oid,
        receipt: tpl_receipt,
        claimed: false,
    });
    let tree_file = db.folder(co_api.repo.workspace).join(format!(
        "trees-{}.json",
        gitspace_application::policy::Fingerprint::of(&co_api.repo)?.0
    ));
    fs::write(tree_file, serde_json::to_vec(&j).map_err(io::Error::other)?)?;
    let tpl_cleanup = gitspace_application::trees::preview_observed_cleanup(
        &port,
        co_api.clone(),
        &tpl_rel,
        "template/local",
    )?;
    assert!(!tpl_cleanup.allowed());

    // handoff.md 乐观冲突保护
    let digest = HandoffDigest {
        req_id: "REQ-20261222-401".into(),
        updated_at: String::new(),
        goal: "初始目标".into(),
        completed: vec!["完成 A".into()],
        decisions: vec![],
        blockers_or_risks: vec![],
        next_actions: vec![],
        evidence_refs: vec![],
    };
    vault.compact_requirement_handoff_checked("REQ-20261222-401", &digest, None)?;
    let err = vault.compact_requirement_handoff_checked("REQ-20261222-401", &digest, None);
    assert!(err.is_err());
    Ok(())
}

/// 回归测试：MCP `doc_search` 过滤含敏感串的项目/脚本文档，且纯 `\0` 查询返回 0 条命中。
#[test]
fn doc_search_filters_sensitive_project_snippets_and_nul_query() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let ws_dir = dir.path().join("SecWS");
    let api_dir = ws_dir.join("api");
    fs::create_dir_all(ws_dir.join("docs"))?;
    fs::create_dir_all(&api_dir)?;
    let ws_canon = ws_dir.canonicalize()?;
    let api_canon = ws_canon.join("api");
    run_git(&api_canon, &["init", "-b", "main"])?;
    fs::write(api_canon.join("lib.rs"), "pub fn v1() {}\n")?;
    run_git(&api_canon, &["add", "lib.rs"])?;
    run_git(&api_canon, &["commit", "-m", "init"])?;
    let db = LocalRegistry::at(dir.path().join("data"));
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: identity(&api_canon.join(".git"))?,
        },
        git_dir: api_canon.join(".git"),
        relative_path: PathBuf::from("api"),
    };
    let entry = WorkspaceRef {
        key: ws_key,
        root: identity(&ws_canon)?,
        version: Uuid::new_v4(),
    };
    let before = db.load()?;
    let mut next = before.clone();
    next.active = Some(ws_key);
    next.workspaces.push(entry.clone());
    db.publish(
        &before,
        &next,
        Some(&Registration {
            workspace: entry.clone(),
            repositories: vec![co],
        }),
    )?;
    let VaultStatus::Proposed(vplan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("expected proposed vault"));
    };
    let _vault = db.enable_vault(vplan)?;
    fs::write(
        ws_canon.join("docs/deploy.md"),
        "# 部署说明\n\n使用 api_key=sk-live-secret1234567890 连接服务\n",
    )?;
    let replies = send(
        &db,
        &[
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": "2025-03-26" }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "doc_search",
                    "arguments": { "query": "api_key", "mode": "section" }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "doc_search",
                    "arguments": { "query": "\0\0\0" }
                }
            }),
        ],
    )?;
    let secret_body: Value = serde_json::from_str(
        replies[1]["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("{}"),
    )
    .map_err(io::Error::other)?;
    assert_eq!(secret_body["total"], 0, "{secret_body}");

    let nul_body: Value = serde_json::from_str(
        replies[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("{}"),
    )
    .map_err(io::Error::other)?;
    assert_eq!(nul_body["total"], 0, "{nul_body}");
    Ok(())
}

/// 阶段一端到端单测：编码检查点（新增后删除仍可逐轮查看 + 业务仓零污染 + 幂等）、
/// 需求业务版本追踪（有效规则/替代/否决/两版差异）以及三层上下文交接与过期检测。
#[test]
fn phase1_checkpoints_spec_versions_and_layered_handoff() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("Phase1WS");
    fs::create_dir_all(&ws_dir)?;
    let ws_canon = ws_dir.canonicalize()?;

    run_git(&ws_canon, &["init", "-b", "main"])?;
    fs::write(ws_canon.join("app.rs"), "pub fn verify_password() {}\n")?;
    run_git(&ws_canon, &["add", "app.rs"])?;
    run_git(&ws_canon, &["commit", "-m", "init"])?;

    // 建立隔离工作树 REQ-20261225-900
    let wt_dir = ws_canon.join(".worktrees").join("REQ-20261225-900__demo");
    fs::create_dir_all(ws_canon.join(".worktrees"))?;
    run_git(
        &ws_canon,
        &[
            "worktree",
            "add",
            "-b",
            "task/REQ-20261225-900__demo",
            wt_dir
                .to_str()
                .ok_or_else(|| io::Error::other("non-utf8"))?,
            "main",
        ],
    )?;

    let db = LocalRegistry::at(data_dir);
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let common: DirectoryIdentity = identity(&ws_canon.join(".git"))?;
    let co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common,
        },
        git_dir: ws_canon.join(".git"),
        relative_path: PathBuf::from("."),
    };
    let entry = WorkspaceRef {
        key: ws_key,
        root: identity(&ws_canon)?,
        version: Uuid::new_v4(),
    };
    let before = db.load()?;
    let mut next = before.clone();
    next.active = Some(ws_key);
    next.workspaces.push(entry.clone());
    db.publish(
        &before,
        &next,
        Some(&Registration {
            workspace: entry.clone(),
            repositories: vec![co],
        }),
    )?;
    let VaultStatus::Proposed(vplan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("expected proposed vault"));
    };
    let _vault = db.enable_vault(vplan)?;

    // 1. 创建需求与记录版本 v2（新增 + 否决方案）
    let changes_v2 = json!([
        {
            "kind": "added",
            "status": "active",
            "summary": "保留每轮 AI 修改快照",
            "reason": "首轮审查要求",
            "impact_repos": ["."],
            "impact_acceptance": ["逐轮差异可读"]
        },
        {
            "kind": "rejected_option",
            "status": "rejected",
            "summary": "复制整仓作为检查点",
            "reason": "大仓磁盘开销过高"
        }
    ]);
    let setup = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"id":"REQ-20261225-900","title":"阶段一联合验证","body":"初始需求正文","workflow":"lightweight","original_text":"原话不得覆盖"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_version_record","arguments":{"req_id":"REQ-20261225-900","summary":"补充检查点规则","reason":"评审定稿","coding_round":0,"changes_json":changes_v2.to_string()}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"checkpoint_create","arguments":{"req_id":"REQ-20261225-900","repo":".","is_initial":true,"summary":"初始基线","idempotency_key":"k-init"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"checkpoint_create","arguments":{"req_id":"REQ-20261225-900","repo":".","is_initial":true,"summary":"重复初始基线","idempotency_key":"k-init"}}}),
        ],
    )?;
    let ver_rec = call_payload(&setup[2]).map_err(io::Error::other)?;
    assert_eq!(ver_rec["spec_version"], 2);
    let cp0_resp = call_payload(&setup[3]).map_err(io::Error::other)?;
    assert_eq!(cp0_resp["results"][0]["status"], "created");
    let cp0_id = cp0_resp["results"][0]["checkpoint_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing cp0 id"))?
        .to_owned();
    let cp0_dup = call_payload(&setup[4]).map_err(io::Error::other)?;
    assert_eq!(cp0_dup["results"][0]["status"], "reused");

    // 2. 第一轮改动 -> CP #1，第二轮删回 -> CP #2
    fs::write(
        wt_dir.join("app.rs"),
        "pub fn verify_password() {}\n// round1\n",
    )?;
    let r1 = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"checkpoint_create","arguments":{"req_id":"REQ-20261225-900","repo":".","summary":"第一轮新增"}}}),
        ],
    )?;
    let cp1_id = call_payload(&r1[1]).map_err(io::Error::other)?["results"][0]["checkpoint_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing cp1 id"))?
        .to_owned();

    fs::write(wt_dir.join("app.rs"), "pub fn verify_password() {}\n")?;
    let r2 = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"checkpoint_create","arguments":{"req_id":"REQ-20261225-900","repo":".","summary":"第二轮删除"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"checkpoint_diff","arguments":{"req_id":"REQ-20261225-900","repo":".","mode":"between","from_id":cp0_id,"to_id":cp1_id,"include_patch":true}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_handoff_compact","arguments":{"req_id":"REQ-20261225-900","goal":"验证交接与过期","completed":["CP0-CP2 完成"],"rejected_options":["复制整仓"],"next_actions":["核对工作树"]}}}),
        ],
    )?;
    let cp2_id = call_payload(&r2[1]).map_err(io::Error::other)?["results"][0]["checkpoint_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing cp2 id"))?
        .to_owned();
    let d01 = call_payload(&r2[2]).map_err(io::Error::other)?;
    assert!(
        d01["patch"]
            .as_str()
            .is_some_and(|p| p.contains("+// round1")),
        "expected +// round1 in patch: {d01}"
    );
    let compact = call_payload(&r2[3]).map_err(io::Error::other)?;
    let handoff_ver = compact["handoff_version"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing handoff_version"))?
        .to_owned();

    // 3. 修改工作树后读取 L1/L2/L3 交接，必须检测过期；旧 CAS 必须被拒绝
    fs::write(
        wt_dir.join("app.rs"),
        "pub fn verify_password() {}\n// after handoff\n",
    )?;
    let after = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_handoff_get","arguments":{"req_id":"REQ-20261225-900","level":"full"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"checkpoint_diff","arguments":{"req_id":"REQ-20261225-900","repo":".","mode":"between","from_id":cp1_id,"to_id":cp2_id,"include_patch":true}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_handoff_compact","arguments":{"req_id":"REQ-20261225-900","goal":"stale cas","expected_version":"deadbeef"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_version_history","arguments":{"req_id":"REQ-20261225-900","diff_from":1,"diff_to":2}}}),
        ],
    )?;
    let h_full = call_payload(&after[1]).map_err(io::Error::other)?;
    assert_eq!(h_full["staleness"]["stale"], true, "{h_full}");
    assert_eq!(h_full["handoff_version"], handoff_ver);
    assert!(
        h_full["original_excerpt"]
            .as_str()
            .is_some_and(|s| s.contains("原话不得覆盖"))
    );
    let d12 = call_payload(&after[2]).map_err(io::Error::other)?;
    assert!(
        d12["patch"]
            .as_str()
            .is_some_and(|p| p.contains("-// round1")),
        "expected -// round1 in patch: {d12}"
    );
    assert!(call_payload(&after[3]).is_err(), "stale CAS must fail");
    let vh = call_payload(&after[4]).map_err(io::Error::other)?;
    assert_eq!(
        vh["effective_spec"]["active_items"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(
        vh["effective_spec"]["rejected_options"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    Ok(())
}

/// 连续写入刷新信号不丢失 `scope_seqs` 与 `recent_paths`，且工作区锁具备有界退避与 `WouldBlock` 区分。
#[test]
fn req_20261225_005_signal_coalescing_and_lock_budget() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let db = LocalRegistry::at(root.join("reg"));
    let ws = root.join("ws");
    fs::create_dir_all(&ws)?;
    run_git(&ws, &["init", "-b", "main"])?;
    fs::write(ws.join("README.md"), "# signal test\n")?;
    run_git(&ws, &["add", "README.md"])?;
    run_git(&ws, &["commit", "-m", "init"])?;
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let entry = WorkspaceRef {
        key: ws_key,
        root: crate::identity(&ws)?,
        version: Uuid::new_v4(),
    };
    let co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: crate::identity(&ws.join(".git"))?,
        },
        git_dir: ws.join(".git"),
        relative_path: PathBuf::from("."),
    };
    let catalog = gitspace_application::Catalog {
        active: Some(ws_key),
        workspaces: vec![entry.clone()],
    };
    db.publish(
        &gitspace_application::Catalog::default(),
        &catalog,
        Some(&gitspace_application::Registration {
            workspace: entry,
            repositories: vec![co],
        }),
    )?;
    let s1 = db.emit_refresh_signal_with_paths(
        ws_key,
        &["work", "documents"],
        None,
        Some("requirement_create"),
        &["需求/2026/REQ-1/需求.md"],
    )?;
    let s2 = db.emit_refresh_signal_with_paths(
        ws_key,
        &["git"],
        Some("."),
        Some("workspace_refresh"),
        &[],
    )?;
    assert_eq!(s2.seq, s1.seq + 1);
    assert_eq!(s2.scope_seqs.get("work"), Some(&s1.seq));
    assert_eq!(s2.scope_seqs.get("documents"), Some(&s1.seq));
    assert_eq!(s2.scope_seqs.get("git"), Some(&s2.seq));
    assert!(
        s2.recent_paths
            .iter()
            .any(|p| p.seq == s1.seq && p.path == "需求/2026/REQ-1/需求.md")
    );

    // 持锁期间短超时返回 WouldBlock；无关锁文件互不阻塞。
    let _ws_lock = db.lock_workspace(ws_key)?;
    let other_ws = WorkspaceKey(Uuid::new_v4());
    fs::create_dir_all(db.folder(other_ws))?;
    assert!(db.lock_workspace(other_ws).is_ok());
    let err = match db.try_lock_workspace(ws_key) {
        Ok(_) => return Err(io::Error::other("预期同一工作区短超时争用")),
        Err(e) => e,
    };
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    Ok(())
}

/// 验证默认自动立项、单树按需推进 `new → active`、`requirement_start` 预览与幂等纠正、`requirement_set_state` 保护及 `only_triage` 一致性。
#[test]
fn req_20261225_005_auto_approval_lifecycle_and_triage_parity() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let db = LocalRegistry::at(root.join("registry"));
    let ws = root.join("ws");
    let backend = ws.join("backend");
    let web = ws.join("web");
    fs::create_dir_all(&backend)?;
    fs::create_dir_all(&web)?;
    for repo in [&backend, &web] {
        assert!(
            std::process::Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(repo)
                .status()?
                .success()
        );
        fs::write(repo.join("README.md"), "# demo\n")?;
        assert!(
            std::process::Command::new("git")
                .args(["add", "."])
                .current_dir(repo)
                .status()?
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@example.com",
                    "commit",
                    "-m",
                    "init"
                ])
                .current_dir(repo)
                .status()?
                .success()
        );
    }
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let entry = WorkspaceRef {
        key: ws_key,
        root: crate::identity(&ws)?,
        version: Uuid::new_v4(),
    };
    let make_co = |rel: &str, abs: &Path| -> io::Result<CheckoutIdentity> {
        Ok(CheckoutIdentity {
            repo: gitspace_domain::RepoKey {
                workspace: ws_key,
                common: crate::identity(&abs.join(".git"))?,
            },
            git_dir: abs.join(".git"),
            relative_path: PathBuf::from(rel),
        })
    };
    let profile = gitspace_application::Registration {
        workspace: entry.clone(),
        repositories: vec![make_co("backend", &backend)?, make_co("web", &web)?],
    };
    let catalog = gitspace_application::Catalog {
        active: Some(ws_key),
        workspaces: vec![entry.clone()],
    };
    db.publish(
        &gitspace_application::Catalog::default(),
        &catalog,
        Some(&profile),
    )?;
    let VaultStatus::Proposed(vplan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("预期尚未初始化文档库"));
    };
    let vault = db.enable_vault(vplan)?;

    let init_msg = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
    let r1 = send(
        &db,
        &[
            init_msg.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"双仓自动立项","slug":"自动立项","body":"描述","repos":["backend: 接口","web: 页面"]}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"零仓只读调查","slug":"只读调查","body":"调查","workflow":"investigation"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"缺仓待补","slug":"缺仓待补","workflow":"development","body":"多仓未传"}}}),
        ],
    )?;
    let dev = call_payload(&r1[1]).map_err(io::Error::other)?;
    let dev_id = dev["id"].as_str().unwrap_or("").to_owned();
    assert_eq!(dev["plan"]["status"], "auto_approved");
    assert_eq!(dev["plan"]["approval_mode"], "auto_policy");
    assert_eq!(dev["plan"]["managed"], true);

    let inv = call_payload(&r1[2]).map_err(io::Error::other)?;
    assert_eq!(inv["plan"]["status"], "auto_approved");
    assert_eq!(inv["plan"]["governance_mode"], "investigation");

    let missing = call_payload(&r1[3]).map_err(io::Error::other)?;
    assert_eq!(missing["plan"]["status"], "needs_repos");

    // `requirement_list(only_triage=true)` 仅命中缺仓待审需求，不命中已立项 ready 需求。
    let r_list = send(
        &db,
        &[
            init_msg.clone(),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_list","arguments":{"only_triage":true}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"requirement_set_state","arguments":{"id":dev_id,"state":"active"}}}),
        ],
    )?;
    let triage = call_payload(&r_list[1]).map_err(io::Error::other)?;
    assert_eq!(triage["total"], 1);
    assert_eq!(triage["requirements"][0]["id"], missing["id"]);
    assert!(call_payload(&r_list[2]).is_err());

    // 仅创建一个工作树（2 仓中的 1 仓），自动流转 `new → active` 并签发有效 Decision(Action::Advance)。
    let r_wt = send(
        &db,
        &[
            init_msg.clone(),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":dev_id,"repo":"backend","base_branch":"main"}}}),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"requirement_start","arguments":{"req_id":dev_id,"dry_run":true}}}),
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"requirement_list","arguments":{"only_triage":true}}}),
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
        ],
    )?;
    let wt = call_payload(&r_wt[1]).map_err(io::Error::other)?;
    assert_eq!(wt["binding_kind"], "managed");
    assert_eq!(wt["requirement_state"], "active");
    assert_eq!(wt["lifecycle_transitioned"], true);

    let start_check = call_payload(&r_wt[2]).map_err(io::Error::other)?;
    assert_eq!(start_check["status"], "already_active");

    let triage_after = call_payload(&r_wt[3]).map_err(io::Error::other)?;
    assert_eq!(triage_after["total"], 1);

    let ov = call_payload(&r_wt[4]).map_err(io::Error::other)?;
    assert_eq!(ov["requirement_counts"]["total_requirements"], 3);
    assert_eq!(ov["requirement_counts"]["attached_plan_drafts"], 1);

    let shelf = vault.refresh(None, false)?;
    let dev_page = &shelf.library.pages[&dev_id];
    assert_eq!(dev_page.document.state.as_deref(), Some("active"));
    assert!(gitspace_application::work::WorkStore::approved(
        &vault, dev_page
    )?);

    // 幂等重复立项不产生重复收据。
    let r_idem = send(
        &db,
        &[
            init_msg.clone(),
            json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":dev_id,"repos":["backend: 接口","web: 页面"]}}}),
        ],
    )?;
    let idem = call_payload(&r_idem[1]).map_err(io::Error::other)?;
    assert_eq!(idem["status"], "already_initiated");
    assert_eq!(idem["idempotent"], true);

    // 全局开启强制人工审核后，新需求保持待人工确认并命中 only_triage=true；
    // 关闭后调用 requirement_plan_draft 可直接完成历史待审草案自动立项，不重复建档。
    let mut global_on = gitspace_domain::discovery::Layer::new();
    global_on.insert(
        "workflow.require_manual_project_approval".into(),
        Override::Set(vec!["true".into()]),
    );
    db.save_global_policy_layer(&global_on)?;
    let r_manual = send(
        &db,
        &[
            init_msg.clone(),
            json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"人工审核开关验证","slug":"审核开关","body":"原始正文","repos":["backend: 后端改造"]}}}),
            json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"requirement_list","arguments":{"only_triage":true}}}),
        ],
    )?;
    let manual_req = call_payload(&r_manual[1]).map_err(io::Error::other)?;
    let manual_id = manual_req["id"].as_str().unwrap_or("").to_owned();
    assert_eq!(
        manual_req["plan"]["status"],
        "draft_pending_human_confirmation"
    );
    let triage_manual = call_payload(&r_manual[2]).map_err(io::Error::other)?;
    assert_eq!(triage_manual["total"], 2);

    let mut global_off = gitspace_domain::discovery::Layer::new();
    global_off.insert(
        "workflow.require_manual_project_approval".into(),
        Override::Set(vec!["false".into()]),
    );
    db.save_global_policy_layer(&global_off)?;
    let r_resume = send(
        &db,
        &[
            init_msg.clone(),
            json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":manual_id,"repos":["backend: 后端改造"]}}}),
        ],
    )?;
    let resumed = call_payload(&r_resume[1]).map_err(io::Error::other)?;
    assert_eq!(resumed["status"], "auto_approved");
    assert_eq!(resumed["managed"], true);

    // 真实构造历史异常态（new + 有效立项收据 + 已绑定受管工作树，但未触发 Event::Start）：
    // 验证 requirement_start 预览与正式推进幂等。
    let r_hist_create = send(
        &db,
        &[
            init_msg.clone(),
            json!({"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"历史异常推进验证","slug":"异常推进","body":"历史已立项但未进 active","repos":["backend: 后端"]}}}),
        ],
    )?;
    let hist_req = call_payload(&r_hist_create[1]).map_err(io::Error::other)?;
    let hist_id = hist_req["id"].as_str().unwrap_or("").to_owned();
    assert_eq!(hist_req["plan"]["status"], "auto_approved");
    {
        let shelf_now = vault.refresh(None, false)?;
        let h_page = shelf_now.library.pages[&hist_id].clone();
        let scoped_h = db.scoped(entry.clone());
        let port_h = crate::LocalWorkspace::new(scoped_h, catalog.clone());
        let backend_co = profile.repositories[0].clone();
        let (task_h, _) = gitspace_application::trees::task_for(&port_h, &h_page, "backend")?;
        let wt_rel = PathBuf::from(format!(".worktrees/{hist_id}__异常推进/backend"));
        let wt_abs = ws.join(&wt_rel);
        fs::create_dir_all(wt_abs.parent().ok_or_else(|| io::Error::other("parent"))?)?;
        let base_oid = gitspace_git::trees::resolve(&backend, "main")?;
        gitspace_git::trees::mount(
            &backend,
            &wt_abs,
            &format!("task/{hist_id}__异常推进"),
            &base_oid,
            true,
        )?;
        let op = Uuid::new_v4();
        let fp = gitspace_application::policy::Fingerprint::of(&("hist", &hist_id))?;
        port_h.begin_mcp_managed_step(&backend_co, &task_h, op, &fp)?;
        port_h.finish_mcp_managed_binding(
            &backend_co,
            task_h,
            &wt_rel,
            &format!("task/{hist_id}__异常推进"),
            &base_oid,
            op,
            fp,
        )?;
    }
    let r_recover = send(
        &db,
        &[
            init_msg.clone(),
            json!({"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"requirement_start","arguments":{"req_id":hist_id,"dry_run":true}}}),
            json!({"jsonrpc":"2.0","id":17,"method":"tools/call","params":{"name":"requirement_start","arguments":{"req_id":hist_id,"dry_run":false}}}),
            json!({"jsonrpc":"2.0","id":18,"method":"tools/call","params":{"name":"requirement_start","arguments":{"req_id":hist_id,"dry_run":false}}}),
        ],
    )?;
    let dry = call_payload(&r_recover[1]).map_err(io::Error::other)?;
    assert_eq!(dry["status"], "ready_to_start");
    let applied = call_payload(&r_recover[2]).map_err(io::Error::other)?;
    assert_eq!(applied["status"], "started");
    assert_eq!(applied["current_state"], "active");
    let again = call_payload(&r_recover[3]).map_err(io::Error::other)?;
    assert_eq!(again["status"], "already_active");

    // 模拟无关工作区加入目录索引，不误报「工作区已变化」。
    let other_ws = root.join("other_ws");
    fs::create_dir_all(&other_ws)?;
    run_git(&other_ws, &["init", "-b", "main"])?;
    fs::write(other_ws.join("README.md"), "# other\n")?;
    run_git(&other_ws, &["add", "README.md"])?;
    run_git(&other_ws, &["commit", "-m", "init"])?;
    let other_key = WorkspaceKey(Uuid::new_v4());
    let other_entry = WorkspaceRef {
        key: other_key,
        root: crate::identity(&other_ws)?,
        version: Uuid::new_v4(),
    };
    let other_co = CheckoutIdentity {
        repo: RepoKey {
            workspace: other_key,
            common: crate::identity(&other_ws.join(".git"))?,
        },
        git_dir: other_ws.join(".git"),
        relative_path: PathBuf::from("."),
    };
    let mut updated_catalog = db.load()?;
    updated_catalog.active = Some(other_key);
    updated_catalog.workspaces.push(other_entry.clone());
    db.publish(
        &catalog,
        &updated_catalog,
        Some(&gitspace_application::Registration {
            workspace: other_entry,
            repositories: vec![other_co],
        }),
    )?;
    let scoped = db.scoped(entry);
    let port = crate::LocalWorkspace::new(scoped.clone(), catalog.clone());
    let preview = gitspace_application::policy::preview_policy(
        &scoped,
        &port,
        &catalog,
        gitspace_application::policy::Source::Active,
    )?;
    assert_eq!(preview.repositories().len(), 2);
    // 切回已初始化文档库的目标工作区，确保后续 MCP 回归断言落在目标区。
    let mut restored_catalog = db.load()?;
    restored_catalog.active = Some(ws_key);
    db.publish(&updated_catalog, &restored_catalog, None)?;

    // 复核回归 1：受管研发/调查创建时拒绝非 new/done 状态（防止永久卡死调查或跳过 Event::Start）。
    let r_bad_state = send(
        &db,
        &[
            init_msg.clone(),
            json!({"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"非法状态调查","slug":"非法调查","body":"验证","workflow":"investigation","state":"review"}}}),
            json!({"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"非法状态研发","slug":"非法研发","body":"验证","workflow":"development","repos":["backend: 接口"],"state":"active"}}}),
        ],
    )?;
    assert_eq!(r_bad_state[1]["result"]["isError"], true);
    assert!(call_payload(&r_bad_state[1]).is_err_and(|e| e.contains("初始状态必须为 new")));
    assert_eq!(r_bad_state[2]["result"]["isError"], true);
    assert!(call_payload(&r_bad_state[2]).is_err_and(|e| e.contains("初始状态必须为 new")));

    // 复核回归 2：全局策略拒绝受限句柄写入并强制 CAS 指纹校验。
    let mut g_layer = gitspace_domain::discovery::Layer::new();
    g_layer.insert(
        "workflow.require_manual_project_approval".into(),
        Override::Set(vec!["true".into()]),
    );
    assert!(
        scoped
            .save_global_policy_layer_checked(&g_layer, None)
            .is_err()
    );
    let (_, cur_fp) = db.load_global_policy_layer_with_fingerprint()?;
    let next_fp = db.save_global_policy_layer_checked(&g_layer, Some(&cur_fp))?;
    assert_ne!(cur_fp, next_fp);
    assert!(
        db.save_global_policy_layer_checked(&g_layer, Some(&cur_fp))
            .is_err()
    );
    // 恢复为 false 以便后续切换调查草案测试。
    let mut g_off = gitspace_domain::discovery::Layer::new();
    g_off.insert(
        "workflow.require_manual_project_approval".into(),
        Override::Set(vec!["false".into()]),
    );
    db.save_global_policy_layer_checked(&g_off, Some(&next_fp))?;

    // 复核回归 3：既有含仓研发草案显式切为 investigation + repos:[] 时清空旧仓，不静默继承。
    db.save_global_policy_layer(&g_layer)?;
    let r_switch = send(
        &db,
        &[
            init_msg.clone(),
            json!({"jsonrpc":"2.0","id":23,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"切换调查清空仓","slug":"清空旧仓","body":"验证","repos":["backend: 后端"]}}}),
        ],
    )?;
    let sw_req = call_payload(&r_switch[1]).map_err(io::Error::other)?;
    let sw_id = sw_req["id"].as_str().unwrap_or("").to_owned();
    db.save_global_policy_layer(&g_off)?;
    let r_switch2 = send(
        &db,
        &[
            init_msg.clone(),
            json!({"jsonrpc":"2.0","id":24,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":sw_id,"workflow":"investigation","repos":[]}}}),
        ],
    )?;
    let sw_res = call_payload(&r_switch2[1]).map_err(io::Error::other)?;
    assert_eq!(sw_res["status"], "auto_approved");
    assert_eq!(sw_res["workflow"], "investigation");
    assert_eq!(sw_res["repos"], json!([]));

    // 复核回归 4：workspace_overview 准确计入 worktree_counts（将已建树需求计入 in_progress，而非 ready）
    // 且不会将 Conclude 草案计入 triage。
    let mut nb = vault.notebook()?;
    let mut conclude_d = gitspace_application::work::Proposal::new(ws_key);
    conclude_d.action = gitspace_application::work::Action::Conclude;
    conclude_d.id = sw_id;
    nb.drafts.insert(conclude_d.token, conclude_d);
    vault.save_notebook(nb)?;
    let r_ov2 = send(
        &db,
        &[
            init_msg,
            json!({"jsonrpc":"2.0","id":25,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
        ],
    )?;
    let ov2 = call_payload(&r_ov2[1]).map_err(io::Error::other)?;
    assert_eq!(ov2["requirement_counts"]["triage"], 1); // 仅缺仓待补，Conclude 不算 triage
    assert!(
        ov2["requirement_counts"]["in_progress"]
            .as_u64()
            .unwrap_or(0)
            >= 2
    );
    Ok(())
}

/// 回归：策略包含 `init.copy` 时，经 MCP `worktree_create` 建树并预置自定义忽略文件，
/// `preview_tree` 应返回 `Step::Ready`，`review::open` 与 `delivery::inspect` 均应成功且不覆盖原文件。
#[test]
fn managed_worktree_with_existing_init_copy_opens_review_and_delivery() -> io::Result<()> {
    use crate::LocalWorkspace;
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("SeedWS");
    let web_dir = ws_dir.join("web");
    fs::create_dir_all(&web_dir)?;
    let ws_canon = ws_dir.canonicalize()?;
    let web_canon = ws_canon.join("web");
    run_git(&web_canon, &["init", "-b", "main"])?;
    fs::write(web_canon.join(".gitignore"), ".env.local\n")?;
    fs::write(web_canon.join("README.md"), "ok\n")?;
    run_git(&web_canon, &["add", "."])?;
    run_git(&web_canon, &["commit", "-m", "init"])?;
    fs::write(web_canon.join(".env.local"), "API=primary\n")?;

    let db = LocalRegistry::at(data_dir);
    db.initialize()?;
    let catalog = db.load()?;
    let reader = LocalWorkspace::new(db.clone(), catalog.clone());
    let mut snap = gitspace_application::preview_workspace(&reader, &ws_canon)?;
    gitspace_application::reconcile_candidates(&db, &catalog, &mut snap)?;
    let reg_plan = gitspace_application::prepare_registration(
        &db,
        &catalog,
        &snap,
        &[PathBuf::from("web")].into(),
    )?;
    let session = gitspace_application::confirm_registration(&db, &reader, reg_plan)?;
    let profile = session
        .profile
        .ok_or_else(|| io::Error::other("missing profile"))?;
    let ws_key = profile.workspace.key;
    let VaultStatus::Proposed(vplan) = db.inspect_vault(&profile.workspace)? else {
        return Err(io::Error::other("expected proposed vault"));
    };
    let vault = db.enable_vault(vplan)?;

    // 配置工作区策略启用 `init.copy: [".env.local"]` 并关闭强制人工立项审核。
    let draft_path = db.folder(ws_key).join("policy.json");
    fs::write(
        &draft_path,
        r#"{"schema_version":1,"workspace":{"init.copy":{"set":[".env.local"]},"workflow.require_manual_project_approval":{"set":["false"]}}}"#,
    )?;
    let lw_pol = LocalWorkspace::new(db.clone(), db.load()?);
    let pol_plan = gitspace_application::policy::preview_policy(
        &db,
        &lw_pol,
        &db.load()?,
        gitspace_application::policy::Source::Draft,
    )?;
    gitspace_application::policy::confirm_policy(&db, &lw_pol, pol_plan)?;

    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}});
    let replies = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{
                "title":"白名单初始化复用测试",
                "body":"验证 MCP 建树后已存在忽略文件不阻断交付面板。",
                "workflow":"development",
                "repos":["web: 调整前端配置"]
            }}}),
        ],
    )?;
    let created = call_payload(&replies[1]).map_err(io::Error::other)?;
    let req_id = created["id"].as_str().unwrap_or("").to_owned();
    let wt_replies = send(
        &db,
        &[
            init,
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":req_id,"repo":"web"}}}),
        ],
    )?;
    let wt_payload = call_payload(&wt_replies[1]).map_err(io::Error::other)?;
    let wt_path = PathBuf::from(wt_payload["path"].as_str().unwrap_or(""));
    assert!(wt_path.is_dir());

    // 在工作树内预置自定义 `.env.local`（无 `"seed-..."` Verified 收据）。
    fs::write(wt_path.join(".env.local"), "API=worktree-custom\n")?;

    let page = vault.refresh(None, false)?.library.pages[&req_id].clone();
    let port = LocalWorkspace::new(db.clone(), db.load()?);
    let tree_plan = gitspace_application::trees::preview_tree(&port, page.clone(), "web", false)?;
    assert_eq!(
        tree_plan.data().step,
        gitspace_application::trees::Step::Ready
    );
    let _review = gitspace_application::review::open(&port, page.clone(), "web", None, None)?;
    let _board = gitspace_application::delivery::inspect(&port, page)?;
    assert_eq!(
        fs::read_to_string(wt_path.join(".env.local"))?,
        "API=worktree-custom\n"
    );
    Ok(())
}

/// 综合回归：失效受管绑定、同名残留分支（含等价提交）、外部交付结案/终止关闭、脏树阻断与 Git 删树同步解绑。
#[test]
fn recovery_stale_binding_reattach_external_settle_and_git_remove() -> io::Result<()> {
    use crate::LocalWorkspace;
    use gitspace_application::{
        delivery::ExternalSettleMode,
        history::HistoryReader,
        trees::{
            RepoTreeHealth, confirm_reattach_existing_branch, confirm_release_stale_binding,
            preview_reattach_existing_branch, preview_release_stale_binding,
        },
        work::WorkStore,
    };
    use gitspace_domain::{
        RepoKey,
        history::{GitAction, Intent},
    };

    let tmp_guard = tempfile::tempdir()?;
    let tmp = tmp_guard.path();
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
    let ws_root = tmp.join("ws");
    let repo_dir = ws_root.join("api");
    fs::create_dir_all(&repo_dir)?;
    let _ = run_git(&repo_dir, &["init", "-b", "main"])?;
    fs::write(repo_dir.join("README.md"), "# api\n")?;
    let _ = run_git(&repo_dir, &["add", "."])?;
    let _ = run_git(&repo_dir, &["commit", "-m", "init"])?;

    let db = LocalRegistry::at(tmp.join("state"));
    db.initialize()?;
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let entry = WorkspaceRef {
        key: ws_key,
        root: crate::identity(&ws_root)?,
        version: Uuid::new_v4(),
    };
    let common_id = crate::identity(&repo_dir.join(".git"))?;
    let primary_co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common: common_id.clone(),
        },
        git_dir: common_id.path,
        relative_path: PathBuf::from("api"),
    };
    let catalog = gitspace_application::Catalog {
        active: Some(ws_key),
        workspaces: vec![entry.clone()],
    };
    let profile = gitspace_application::Registration {
        workspace: entry.clone(),
        repositories: vec![primary_co.clone()],
    };
    db.publish(
        &gitspace_application::Catalog::default(),
        &catalog,
        Some(&profile),
    )?;
    let VaultStatus::Proposed(vplan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("预期尚未初始化文档库"));
    };
    let vault = db.enable_vault(vplan)?;
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});

    // 场景 A：创建受管工作树 → 外部移除工作树目录 → 验证 StaleBinding、解绑、重挂、外部结案
    let created_a = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"失效绑定恢复","slug":"失效绑定","body":"说明","repos":["api: 修改接口"]}}}),
        ],
    )?;
    let req_a = call_payload(&created_a[1]).map_err(io::Error::other)?["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let wt_a_resp = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":req_a,"repo":"api"}}}),
        ],
    )?;
    let wt_a_json = call_payload(&wt_a_resp[1]).map_err(io::Error::other)?;
    let wt_a_path = PathBuf::from(wt_a_json["path"].as_str().unwrap_or(""));
    let wt_a_branch = wt_a_json["branch"].as_str().unwrap_or("").to_owned();
    let _ = run_git(&wt_a_path, &["commit", "--allow-empty", "-m", "feat: a"])?;
    // 外部直接移除工作树目录但保留分支
    let _ = run_git(
        &repo_dir,
        &[
            "worktree",
            "remove",
            "--force",
            &wt_a_path.display().to_string(),
        ],
    )?;
    let port = LocalWorkspace::new(db.clone(), db.load()?);
    let page_a = vault.refresh(None, false)?.library.pages[&req_a].clone();
    let rec_a = port.inspect_requirement_recovery(&page_a);
    assert_eq!(rec_a.len(), 1);
    assert!(matches!(
        &rec_a[0].health,
        RepoTreeHealth::StaleBinding { branch, branch_exists: true, .. } if *branch == wt_a_branch
    ));

    // A1: 重挂已有分支（替换失效绑定）
    let reattach_plan = preview_reattach_existing_branch(&port, page_a.clone(), "api")?;
    assert!(reattach_plan.replaces_stale());
    let _ = confirm_reattach_existing_branch(&port, &reattach_plan)?;
    assert!(wt_a_path.is_dir());

    // A2: 再次移除目录 → 测试解除失效绑定 → 外部交付结案
    let _ = run_git(
        &repo_dir,
        &[
            "worktree",
            "remove",
            "--force",
            &wt_a_path.display().to_string(),
        ],
    )?;
    let page_a2 = vault.refresh(None, false)?.library.pages[&req_a].clone();
    let release_plan = preview_release_stale_binding(&port, page_a2.clone(), "api")?;
    let _ = confirm_release_stale_binding(&port, &release_plan)?;
    let rec_a_after_rel = port.inspect_requirement_recovery(&page_a2);
    assert!(matches!(
        &rec_a_after_rel[0].health,
        RepoTreeHealth::ExistingBranchNoBinding { .. }
    ));
    let settle_preview = port.preview_external_settle(&page_a2)?;
    assert!(settle_preview.blocked_reasons.is_empty());
    let (settled_a, _) = port.confirm_external_settle(
        page_a2,
        &settle_preview.digest,
        ExternalSettleMode::ExternalDelivered,
        "已在主开发线验证",
        "无",
    )?;
    assert_eq!(settled_a.document.state.as_deref(), Some("done"));
    assert_eq!(settled_a.document.acceptance.as_deref(), Some("passed"));
    assert!(vault.approved(&settled_a)?);

    // 场景 B：无绑定 + 已有同名分支（且补丁已 cherry-pick 到 main）→ 识别等价提交 → 终止关闭不伪造验收通过
    let created_b = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"分支残留恢复","slug":"残留分支","body":"说明","repos":["api: 修改接口"]}}}),
        ],
    )?;
    let req_b = call_payload(&created_b[1]).map_err(io::Error::other)?["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let page_b = vault.refresh(None, false)?.library.pages[&req_b].clone();
    let rec_b0 = port.inspect_requirement_recovery(&page_b);
    let expected_br_b = match &rec_b0[0].health {
        RepoTreeHealth::Unprepared {
            expected_branch, ..
        } => expected_branch.clone(),
        other => return Err(io::Error::other(format!("预期 Unprepared，实际 {other:?}"))),
    };
    let _ = run_git(&repo_dir, &["checkout", "-b", &expected_br_b])?;
    fs::write(repo_dir.join("b.txt"), "hello b\n")?;
    let _ = run_git(&repo_dir, &["add", "b.txt"])?;
    let _ = run_git(&repo_dir, &["commit", "-m", "feat: b"])?;
    let b_oid = run_git(&repo_dir, &["rev-parse", "HEAD"])?;
    let _ = run_git(&repo_dir, &["checkout", "main"])?;
    let _ = run_git(&repo_dir, &["cherry-pick", b_oid.trim()])?;

    let rec_b1 = port.inspect_requirement_recovery(&page_b);
    assert!(matches!(
        &rec_b1[0].health,
        RepoTreeHealth::ExistingBranchNoBinding {
            branch,
            has_equivalent_in_primary: true,
            ..
        } if *branch == expected_br_b
    ));
    let cancel_preview = port.preview_external_settle(&page_b)?;
    let (cancelled_b, _) = port.confirm_external_settle(
        page_b,
        &cancel_preview.digest,
        ExternalSettleMode::CancelledOrAbandoned,
        "需求已取消",
        "",
    )?;
    assert_eq!(cancelled_b.document.state.as_deref(), Some("done"));
    assert_eq!(cancelled_b.document.acceptance.as_deref(), Some("pending"));
    assert!(vault.approved(&cancelled_b)?);

    // 场景 C：存在未提交脏改动的活跃工作树须阻断外部结案
    let created_c = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"脏树阻断结案","slug":"脏树阻断","body":"说明","repos":["api: 修改接口"]}}}),
        ],
    )?;
    let req_c = call_payload(&created_c[1]).map_err(io::Error::other)?["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let wt_c_resp = send(
        &db,
        &[
            init,
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":req_c,"repo":"api"}}}),
        ],
    )?;
    let wt_c_path = PathBuf::from(
        call_payload(&wt_c_resp[1]).map_err(io::Error::other)?["path"]
            .as_str()
            .unwrap_or(""),
    );
    fs::write(wt_c_path.join("dirty.txt"), "uncommitted\n")?;
    let page_c = vault.refresh(None, false)?.library.pages[&req_c].clone();
    let dirty_preview = port.preview_external_settle(&page_c)?;
    assert!(!dirty_preview.blocked_reasons.is_empty());
    assert!(
        port.confirm_external_settle(
            page_c.clone(),
            &dirty_preview.digest,
            ExternalSettleMode::CancelledOrAbandoned,
            "尝试强制关闭",
            "",
        )
        .is_err()
    );

    // 场景 D：Git 视图 WorktreeRemove 移除受管工作树时提示归属并同步解除绑定
    let h_c = std::sync::Arc::new(port.history(&primary_co, None, 32)?);
    let rm_plan = port.prepare_action(
        h_c,
        None,
        32,
        Intent {
            action: GitAction::WorktreeRemove,
            parameter: wt_c_path.display().to_string(),
            commit: None,
        },
    )?;
    assert!(
        rm_plan
            .detail()
            .iter()
            .any(|line| line.contains(&req_c) && line.contains("同步解除该仓受管绑定")),
        "detail={:?}",
        rm_plan.detail()
    );
    let rm_msg = port.execute_action(&rm_plan)?;
    assert!(rm_msg.contains("已同步解除需求"), "msg={rm_msg}");
    assert!(!wt_c_path.exists());
    let rec_c_after = port.inspect_requirement_recovery(&page_c);
    assert!(matches!(
        &rec_c_after[0].health,
        RepoTreeHealth::ExistingBranchNoBinding { .. }
    ));
    Ok(())
}

#[test]
fn serve_workspace_preserves_order_barrier_and_shelf_cache_freshness() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("CacheWS");
    fs::create_dir_all(&ws_dir)?;
    let ws_canon = ws_dir.canonicalize()?;

    run_git(&ws_canon, &["init", "-b", "main"])?;
    fs::write(ws_canon.join("README.md"), "# CacheWS\n\n初始说明\n")?;
    run_git(&ws_canon, &["add", "README.md"])?;
    run_git(&ws_canon, &["commit", "-m", "init"])?;

    let db = LocalRegistry::at(data_dir);
    let ws_key = WorkspaceKey(Uuid::new_v4());
    let common: DirectoryIdentity = identity(&ws_canon.join(".git"))?;
    let co = CheckoutIdentity {
        repo: RepoKey {
            workspace: ws_key,
            common,
        },
        git_dir: ws_canon.join(".git"),
        relative_path: PathBuf::from("."),
    };
    let entry = WorkspaceRef {
        key: ws_key,
        root: identity(&ws_canon)?,
        version: Uuid::new_v4(),
    };
    let profile = Registration {
        workspace: entry.clone(),
        repositories: vec![co],
    };
    let before = db.load()?;
    let mut next = before.clone();
    next.active = Some(ws_key);
    next.workspaces.push(entry.clone());
    db.publish(&before, &next, Some(&profile))?;
    let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("expected proposed vault"));
    };
    let _vault = db.enable_vault(plan)?;

    let replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"doc_search","arguments":{"query":"初始说明"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"KNOW-CACHE-01","title":"缓存测试","body":"因果屏障关键词"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"doc_search","arguments":{"query":"因果屏障关键词"}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"doc_read","arguments":{"id_or_path":"KNOW-CACHE-01"}}}),
        ],
    )?;

    let ids: Vec<i64> = replies.iter().filter_map(|r| r["id"].as_i64()).collect();
    assert_eq!(ids, vec![1, 2, 3, 4, 5, 6]);
    let s1 = call_payload(&replies[2]).map_err(io::Error::other)?;
    assert!(s1["total"].as_u64().unwrap_or(0) >= 1);
    let up = call_payload(&replies[3]).map_err(io::Error::other)?;
    assert_eq!(up["action"], "created");
    let s2 = call_payload(&replies[4]).map_err(io::Error::other)?;
    assert!(s2["total"].as_u64().unwrap_or(0) >= 1);
    let read = call_payload(&replies[5]).map_err(io::Error::other)?;
    assert!(
        read["body"]
            .as_str()
            .unwrap_or("")
            .contains("因果屏障关键词")
    );

    // 外部直接新增文件时，目录 mtime 变化应立即击穿 `SHELF_CACHE`。
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(ws_canon.join("EXTERNAL.md"), "# 外部新增\n\n外部击穿词\n")?;
    let replies2 = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"doc_search","arguments":{"query":"外部击穿词"}}}),
        ],
    )?;
    let s3 = call_payload(&replies2[1]).map_err(io::Error::other)?;
    assert!(s3["total"].as_u64().unwrap_or(0) >= 1);

    // 审计文件损坏时，写工具必须 fail-closed 拒绝写入且不得污染既有知识文档。
    fs::write(db.folder(ws_key).join("mcp-audit.json"), "{corrupt-audit")?;
    let replies3 = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":"KNOW-BLOCKED","title":"应被阻断","body":"不可写入"}}}),
        ],
    )?;
    assert!(
        call_payload(&replies3[1]).is_err(),
        "expected doc_upsert to fail closed when mcp-audit.json is corrupt"
    );
    Ok(())
}

/// 验证可配置命令策略与免激活开关：
/// 1. 未激活草稿无法自行放宽 `ops.command_policy` 或 `ops.require_command_activation`；
/// 2. 全局层设为 `dev` + `ops.require_command_activation=false` 后，MCP 新增的 `node` 验证命令可立即运行。
#[test]
fn ops_command_policy_dev_and_no_activation_enable_immediate_automation() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("ws");
    let repo_dir = ws_dir.join("app");
    fs::create_dir_all(&repo_dir)?;
    let ws_canon = ws_dir.canonicalize()?;
    let st = Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(ws_canon.join("app"))
        .output()?;
    assert!(st.status.success());

    let db = LocalRegistry::at(data_dir);
    db.initialize()?;
    let ws_key = WorkspaceKey::fresh();
    let repo_id = identity(&ws_canon.join("app").join(".git"))?;
    let entry = WorkspaceRef {
        key: ws_key,
        root: identity(&ws_canon)?,
        version: Uuid::new_v4(),
    };
    let catalog = Catalog {
        active: Some(ws_key),
        workspaces: vec![entry.clone()],
    };
    let profile = Registration {
        workspace: entry,
        repositories: vec![CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: repo_id.clone(),
            },
            relative_path: PathBuf::from("app"),
            git_dir: repo_id.path,
        }],
    };
    db.publish(&Catalog::default(), &catalog, Some(&profile))?;

    // 1. 仅写入草稿尝试自提权（未激活），必须仍被严格拦截
    let escalation_draft = serde_json::json!({
        "schema_version": 1,
        "workspace": {
            "ops.command_policy": {"set": ["unrestricted"]},
            "ops.require_command_activation": {"set": ["false"]}
        },
        "repositories": {
            "app": {
                "job.draft_bypass": {"set": ["check", "node", "-e", "console.log('ok')"]}
            }
        }
    });
    fs::write(
        db.policy_path(ws_key),
        serde_json::to_vec_pretty(&escalation_draft).map_err(io::Error::other)?,
    )?;
    let blocked = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"job.draft_bypass"}}}),
        ],
    )?;
    assert!(call_payload(&blocked[1]).is_err());

    // 2. 用户在全局设置切换为 dev + 免激活后，MCP 登记的临时命令无需激活即可运行
    let mut global = gitspace_domain::discovery::Layer::new();
    global.insert(
        "ops.command_policy".into(),
        gitspace_domain::discovery::Override::Set(vec!["dev".into()]),
    );
    global.insert(
        "ops.require_command_activation".into(),
        gitspace_domain::discovery::Override::Set(vec!["false".into()]),
    );
    db.save_global_policy_layer(&global)?;

    let ok_replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"quick_check","kind":"check","args":["cargo","--version"]}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"job.quick_check"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"bad_sudo","kind":"check","args":["sudo","ls"]}}}),
        ],
    )?;
    let upsert_res = call_payload(&ok_replies[1]).map_err(io::Error::other)?;
    assert_eq!(upsert_res["requires_policy_activation"], false);
    let run_res = call_payload(&ok_replies[2]).map_err(io::Error::other)?;
    assert_eq!(run_res["passed"], true);
    // Dev 模式仍拦截 sudo
    assert!(call_payload(&ok_replies[3]).is_err());
    Ok(())
}

#[test]
fn resolve_stdio_scope_pins_by_longest_cwd_prefix_and_isolates_workspace() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_outer = temp.path().join("OuterWS");
    let ws_nested = ws_outer.join("NestedWS");
    let ws_other = temp.path().join("OtherWS");
    let outside = temp.path().join("OutsideDir");
    let wt_sub = ws_outer.join(".worktrees").join("REQ-001__demo");
    for d in [&ws_outer, &ws_nested, &ws_other, &outside, &wt_sub] {
        fs::create_dir_all(d)?;
    }
    let db = LocalRegistry::at(data_dir);
    db.initialize()?;
    let key_outer = WorkspaceKey::fresh();
    let key_nested = WorkspaceKey::fresh();
    let key_other = WorkspaceKey::fresh();
    let entry_outer = WorkspaceRef {
        key: key_outer,
        root: identity(&ws_outer)?,
        version: Uuid::new_v4(),
    };
    let entry_nested = WorkspaceRef {
        key: key_nested,
        root: identity(&ws_nested)?,
        version: Uuid::new_v4(),
    };
    let entry_other = WorkspaceRef {
        key: key_other,
        root: identity(&ws_other)?,
        version: Uuid::new_v4(),
    };
    // 依次登记 3 个带真实子仓的工作区，最后将桌面端当前活动工作区设为 OtherWS，验证 cwd 自动绑定不受桌面切换干扰。
    for (entry, ws_dir) in [
        (entry_outer, &ws_outer),
        (entry_nested, &ws_nested),
        (entry_other, &ws_other),
    ] {
        let repo_dir = ws_dir.join("repo");
        fs::create_dir_all(&repo_dir)?;
        run_git(&repo_dir, &["init", "-b", "main"])?;
        let common = identity(&repo_dir.join(".git"))?;
        let co = CheckoutIdentity {
            repo: RepoKey {
                workspace: entry.key,
                common: common.clone(),
            },
            relative_path: PathBuf::from("repo"),
            git_dir: common.path,
        };
        let before = db.load()?;
        let mut next = before.clone();
        next.active = Some(entry.key);
        next.workspaces.push(entry.clone());
        db.publish(
            &before,
            &next,
            Some(&Registration {
                workspace: entry,
                repositories: vec![co],
            }),
        )?;
    }

    assert_eq!(
        resolve_stdio_scope(&db, WorkspaceMcpScope::ActiveOnly, Some(&ws_outer)),
        WorkspaceMcpScope::PinnedByCwd(key_outer.0.to_string())
    );
    assert_eq!(
        resolve_stdio_scope(&db, WorkspaceMcpScope::ActiveOnly, Some(&wt_sub)),
        WorkspaceMcpScope::PinnedByCwd(key_outer.0.to_string())
    );
    assert_eq!(
        resolve_stdio_scope(&db, WorkspaceMcpScope::ActiveOnly, Some(&ws_nested)),
        WorkspaceMcpScope::PinnedByCwd(key_nested.0.to_string())
    );
    assert_eq!(
        resolve_stdio_scope(&db, WorkspaceMcpScope::ActiveOnly, Some(&outside)),
        WorkspaceMcpScope::ActiveOnly
    );
    let explicit_pin = WorkspaceMcpScope::Pinned(key_other.0.to_string());
    assert_eq!(
        resolve_stdio_scope(&db, explicit_pin.clone(), Some(&ws_outer)),
        explicit_pin
    );
    assert_eq!(
        resolve_stdio_scope(&db, WorkspaceMcpScope::MultiWorkspace, Some(&ws_outer)),
        WorkspaceMcpScope::MultiWorkspace
    );

    // 通过 cwd 绑定的会话仅能看到 OuterWS，默认操作命中 OuterWS，跨区访问 OtherWS 被拒绝。
    let scope = resolve_stdio_scope(&db, WorkspaceMcpScope::ActiveOnly, Some(&ws_outer));
    let input = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_list","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":"OtherWS"}}}),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n")
        + "\n";
    let mut output = Vec::new();
    serve_workspace_with_scope(&db, scope, io::Cursor::new(input.as_bytes()), &mut output)?;
    let replies: Vec<Value> = String::from_utf8_lossy(&output)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()
        .map_err(io::Error::other)?;
    let listed = call_payload(&replies[1]).map_err(io::Error::other)?;
    assert_eq!(listed["scope_mode"], "pinned_by_cwd");
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["workspaces"][0]["id"], key_outer.0.to_string());
    let overview = call_payload(&replies[2]).map_err(io::Error::other)?;
    assert_eq!(overview["id"], key_outer.0.to_string());
    assert_eq!(replies[3]["result"]["isError"], true);
    let err_text = replies[3]["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(err_text.contains("自动隔离绑定"), "{err_text}");
    Ok(())
}

/// 回归：轻量模式（`workflow.mode = lite`）下经 MCP `worktree_create` 建树时，
/// 应自动复制主检出中符合安全规则的 `init.copy` 文件（含嵌套目录），并将缺失项记入 `init_files.warnings`。
#[test]
fn lite_worktree_create_copies_init_files_and_warns_missing() -> io::Result<()> {
    use crate::LocalWorkspace;
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("LiteSeedWS");
    let web_dir = ws_dir.join("web");
    fs::create_dir_all(web_dir.join("apps/web"))?;
    let ws_canon = ws_dir.canonicalize()?;
    let web_canon = ws_canon.join("web");
    run_git(&web_canon, &["init", "-b", "main"])?;
    fs::write(
        web_canon.join(".gitignore"),
        "apps/web/.env.development\napps/web/.env.missing\n",
    )?;
    fs::write(web_canon.join("README.md"), "ok\n")?;
    run_git(&web_canon, &["add", "."])?;
    run_git(&web_canon, &["commit", "-m", "init"])?;
    fs::write(web_canon.join("apps/web/.env.development"), "API=lite\n")?;

    let db = LocalRegistry::at(data_dir);
    db.initialize()?;
    let catalog = db.load()?;
    let reader = LocalWorkspace::new(db.clone(), catalog.clone());
    let mut snap = gitspace_application::preview_workspace(&reader, &ws_canon)?;
    gitspace_application::reconcile_candidates(&db, &catalog, &mut snap)?;
    let reg_plan = gitspace_application::prepare_registration(
        &db,
        &catalog,
        &snap,
        &[PathBuf::from("web")].into(),
    )?;
    let session = gitspace_application::confirm_registration(&db, &reader, reg_plan)?;
    let profile = session
        .profile
        .ok_or_else(|| io::Error::other("missing profile"))?;
    let ws_key = profile.workspace.key;
    let VaultStatus::Proposed(vplan) = db.inspect_vault(&profile.workspace)? else {
        return Err(io::Error::other("expected proposed vault"));
    };
    let _vault = db.enable_vault(vplan)?;

    let draft_path = db.folder(ws_key).join("policy.json");
    fs::write(
        &draft_path,
        r#"{"schema_version":1,"workspace":{"workflow.mode":{"set":["lite"]}},"repositories":{"web":{"init.copy":{"set":["apps/web/.env.development","apps/web/.env.missing"]}}}}"#,
    )?;
    let lw_pol = LocalWorkspace::new(db.clone(), db.load()?);
    let pol_plan = gitspace_application::policy::preview_policy(
        &db,
        &lw_pol,
        &db.load()?,
        gitspace_application::policy::Source::Draft,
    )?;
    gitspace_application::policy::confirm_policy(&db, &lw_pol, pol_plan)?;

    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}});
    let wt_replies = send(
        &db,
        &[
            init,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261228-901","repo":"web","slug":"lite-seed"}}}),
        ],
    )?;
    let payload = call_payload(&wt_replies[1]).map_err(io::Error::other)?;
    assert_eq!(payload["binding_kind"], "linked_observed");
    let wt_path = PathBuf::from(payload["path"].as_str().unwrap_or(""));
    assert_eq!(
        fs::read_to_string(wt_path.join("apps/web/.env.development"))?,
        "API=lite\n"
    );
    assert_eq!(
        payload["init_files"]["copied"],
        json!(["apps/web/.env.development"])
    );
    let warnings = payload["init_files"]["warnings"]
        .as_array()
        .ok_or_else(|| io::Error::other("expected init_files.warnings"))?;
    assert!(
        warnings
            .iter()
            .filter_map(Value::as_str)
            .any(|w| w.contains("apps/web/.env.missing") && w.contains("不存在"))
    );
    Ok(())
}

/// 回归：受管研发模式下经 MCP `worktree_create` 建树时应自动复制 `init.copy` 文件，
/// 响应携带 `init_files.copied`，且 `preview_tree` 直接返回 `Step::Ready`（不写 `seed-*` Verified 收据）。
#[test]
fn managed_worktree_create_auto_copies_init_files_and_stays_ready() -> io::Result<()> {
    use crate::LocalWorkspace;
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("ManagedSeedWS");
    let web_dir = ws_dir.join("web");
    fs::create_dir_all(web_dir.join("apps/web"))?;
    let ws_canon = ws_dir.canonicalize()?;
    let web_canon = ws_canon.join("web");
    run_git(&web_canon, &["init", "-b", "main"])?;
    fs::write(web_canon.join(".gitignore"), "apps/web/.env.development\n")?;
    fs::write(web_canon.join("README.md"), "ok\n")?;
    run_git(&web_canon, &["add", "."])?;
    run_git(&web_canon, &["commit", "-m", "init"])?;
    fs::write(web_canon.join("apps/web/.env.development"), "API=managed\n")?;

    let db = LocalRegistry::at(data_dir);
    db.initialize()?;
    let catalog = db.load()?;
    let reader = LocalWorkspace::new(db.clone(), catalog.clone());
    let mut snap = gitspace_application::preview_workspace(&reader, &ws_canon)?;
    gitspace_application::reconcile_candidates(&db, &catalog, &mut snap)?;
    let reg_plan = gitspace_application::prepare_registration(
        &db,
        &catalog,
        &snap,
        &[PathBuf::from("web")].into(),
    )?;
    let session = gitspace_application::confirm_registration(&db, &reader, reg_plan)?;
    let profile = session
        .profile
        .ok_or_else(|| io::Error::other("missing profile"))?;
    let ws_key = profile.workspace.key;
    let VaultStatus::Proposed(vplan) = db.inspect_vault(&profile.workspace)? else {
        return Err(io::Error::other("expected proposed vault"));
    };
    let vault = db.enable_vault(vplan)?;

    let draft_path = db.folder(ws_key).join("policy.json");
    fs::write(
        &draft_path,
        r#"{"schema_version":1,"workspace":{"init.copy":{"set":["apps/web/.env.development"]},"workflow.require_manual_project_approval":{"set":["false"]}}}"#,
    )?;
    let lw_pol = LocalWorkspace::new(db.clone(), db.load()?);
    let pol_plan = gitspace_application::policy::preview_policy(
        &db,
        &lw_pol,
        &db.load()?,
        gitspace_application::policy::Source::Draft,
    )?;
    gitspace_application::policy::confirm_policy(&db, &lw_pol, pol_plan)?;

    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}});
    let replies = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{
                "title":"受管建树自动复制测试",
                "body":"验证 MCP 受管建树直接复制白名单忽略文件并进入 Ready。",
                "workflow":"development",
                "repos":["web: 调整前端配置"]
            }}}),
        ],
    )?;
    let created = call_payload(&replies[1]).map_err(io::Error::other)?;
    let req_id = created["id"].as_str().unwrap_or("").to_owned();
    let wt_replies = send(
        &db,
        &[
            init,
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":req_id,"repo":"web"}}}),
        ],
    )?;
    let wt_payload = call_payload(&wt_replies[1]).map_err(io::Error::other)?;
    assert_eq!(wt_payload["binding_kind"], "managed");
    assert_eq!(
        wt_payload["init_files"]["copied"],
        json!(["apps/web/.env.development"])
    );
    let wt_path = PathBuf::from(wt_payload["path"].as_str().unwrap_or(""));
    assert_eq!(
        fs::read_to_string(wt_path.join("apps/web/.env.development"))?,
        "API=managed\n"
    );

    let page = vault.refresh(None, false)?.library.pages[&req_id].clone();
    let port = LocalWorkspace::new(db.clone(), db.load()?);
    let tree_plan = gitspace_application::trees::preview_tree(&port, page, "web", false)?;
    assert_eq!(
        tree_plan.data().step,
        gitspace_application::trees::Step::Ready
    );
    assert!(
        !tree_plan
            .data()
            .previous
            .iter()
            .any(|r| r.step.starts_with("seed-"))
    );
    Ok(())
}

/// 辅助函数：在临时登记目录内创建并返回带真实子仓的已登记工作区。
fn register_test_workspace(
    db: &LocalRegistry,
    ws_dir: &Path,
    set_index_active: bool,
) -> io::Result<WorkspaceRef> {
    let repo_dir = ws_dir.join("repo");
    fs::create_dir_all(&repo_dir)?;
    run_git(&repo_dir, &["init", "-b", "main"])?;
    let common = identity(&repo_dir.join(".git"))?;
    let key = WorkspaceKey::fresh();
    let entry = WorkspaceRef {
        key,
        root: identity(ws_dir)?,
        version: Uuid::new_v4(),
    };
    let co = CheckoutIdentity {
        repo: RepoKey {
            workspace: key,
            common: common.clone(),
        },
        relative_path: PathBuf::from("repo"),
        git_dir: common.path,
    };
    let before = db.load()?;
    let mut next = before.clone();
    if set_index_active {
        next.active = Some(key);
    }
    next.workspaces.push(entry.clone());
    db.publish(
        &before,
        &next,
        Some(&Registration {
            workspace: entry.clone(),
            repositories: vec![co],
        }),
    )?;
    Ok(entry)
}

#[test]
fn active_only_prefers_tabs_json_and_falls_back_to_index_json() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_a = temp.path().join("WorkspaceA");
    let ws_b = temp.path().join("WorkspaceB");
    let db = LocalRegistry::at(data_dir);
    db.initialize()?;
    let entry_a = register_test_workspace(&db, &ws_a, true)?;
    let entry_b = register_test_workspace(&db, &ws_b, true)?;
    // index.json 仍指向 B，桌面切页签仅更新 tabs.json 指向 A。
    assert_eq!(db.load()?.active, Some(entry_b.key));
    db.save_window_tabs(&crate::WindowTabs {
        schema_version: 1,
        tabs: vec![entry_a.key, entry_b.key],
        active: Some(entry_a.key),
    })?;
    let replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
        ],
    )?;
    let listed = call_payload(&replies[1]).map_err(io::Error::other)?;
    assert_eq!(listed["scope_mode"], "active_only");
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["workspaces"][0]["id"], entry_a.key.0.to_string());
    assert_eq!(listed["workspaces"][0]["active"], true);
    let overview = call_payload(&replies[2]).map_err(io::Error::other)?;
    assert_eq!(overview["id"], entry_a.key.0.to_string());

    // tabs.json 的 active 指向不存在的 UUID 时，须回退到 index.json 的 B。
    let tabs_path = db.directory().join("tabs.json");
    let stale_tabs = json!({
        "schema_version": 1,
        "tabs": [entry_a.key.0.to_string(), entry_b.key.0.to_string()],
        "active": Uuid::new_v4().to_string(),
    });
    fs::write(
        &tabs_path,
        serde_json::to_vec(&stale_tabs).map_err(io::Error::other)?,
    )?;
    let fallback_stale = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
        ],
    )?;
    assert_eq!(
        call_payload(&fallback_stale[1]).map_err(io::Error::other)?["id"],
        entry_b.key.0.to_string()
    );

    // tabs.json 损坏时亦须安全回退到 index.json 的 B。
    fs::write(&tabs_path, "{broken-tabs")?;
    let fallback_corrupt = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
        ],
    )?;
    assert_eq!(
        call_payload(&fallback_corrupt[1]).map_err(io::Error::other)?["id"],
        entry_b.key.0.to_string()
    );
    Ok(())
}

#[test]
fn file_uri_to_path_decodes_utf8_percent_encoding_and_rejects_remote_hosts() {
    assert_eq!(
        file_uri_to_path("file:///mnt/%E6%BC%94%E7%A4%BA%E7%A3%81%E7%9B%98/My%20WS"),
        Some(PathBuf::from("/mnt/演示磁盘/My WS"))
    );
    assert_eq!(
        file_uri_to_path("file:///mnt/演示磁盘/DemoSpace"),
        Some(PathBuf::from("/mnt/演示磁盘/DemoSpace"))
    );
    assert_eq!(
        file_uri_to_path("file://localhost/tmp/ws-a?ignored=1#frag"),
        Some(PathBuf::from("/tmp/ws-a"))
    );
    assert_eq!(file_uri_to_path("file://evil.example.com/tmp/ws"), None);
    assert_eq!(file_uri_to_path("https://example.com/tmp/ws"), None);
    assert_eq!(file_uri_to_path("file:///tmp/bad%00path"), None);
    assert_eq!(file_uri_to_path("/tmp/not-a-uri"), None);
}

#[cfg(unix)]
#[test]
fn mcp_roots_list_binds_workspace_from_subdir_and_updates_on_list_changed() -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::net::UnixStream;

    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_a = temp.path().join("中文工作区 A");
    let ws_b = temp.path().join("WorkspaceB");
    let ws_a_sub1 = ws_a.join("repo");
    let ws_a_sub2 = ws_a.join(".worktrees").join("REQ-1");
    fs::create_dir_all(&ws_a_sub2)?;
    let db = LocalRegistry::at(data_dir);
    db.initialize()?;
    let entry_a = register_test_workspace(&db, &ws_a, true)?;
    let _entry_b = register_test_workspace(&db, &ws_b, true)?;

    // 将中文与空格编码为 RFC 8089 file:// URI，验证子目录与多根去重。
    let encode_uri = |p: &Path| -> String {
        let s = p.display().to_string();
        let mut out = String::from("file://");
        for b in s.as_bytes() {
            if b.is_ascii_alphanumeric() || matches!(*b, b'/' | b'-' | b'_' | b'.') {
                out.push(*b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    };
    let uri_a_sub1 = encode_uri(&ws_a_sub1);
    let uri_a_sub2 = encode_uri(&ws_a_sub2);
    let _uri_b = encode_uri(&ws_b);

    let (server_sock, client_sock) = UnixStream::pair()?;
    let server_reader = io::BufReader::new(server_sock.try_clone()?);
    let server_writer = server_sock;
    let db_srv = db.clone();
    let srv_handle = std::thread::spawn(move || {
        serve_workspace_with_scope_and_timeout(
            &db_srv,
            WorkspaceMcpScope::ActiveOnly,
            server_reader,
            server_writer,
            Duration::from_millis(500),
        )
    });

    let mut client_r = io::BufReader::new(client_sock.try_clone()?);
    let mut client_w = client_sock;
    let write_msg = |w: &mut UnixStream, v: &Value| -> io::Result<()> {
        let mut line = serde_json::to_vec(v).map_err(io::Error::other)?;
        line.push(b'\n');
        w.write_all(&line)?;
        w.flush()
    };
    let read_msg = |r: &mut io::BufReader<UnixStream>| -> io::Result<Value> {
        let mut buf = String::new();
        let n = r.read_line(&mut buf)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"));
        }
        serde_json::from_str(buf.trim()).map_err(io::Error::other)
    };

    // 1. 声明 roots 能力并发送 initialized，服务端须主动发起 roots/list。
    write_msg(
        &mut client_w,
        &json!({
            "jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-06-18","capabilities":{"roots":{"listChanged":true}}}
        }),
    )?;
    let _init_resp = read_msg(&mut client_r)?;
    write_msg(
        &mut client_w,
        &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )?;
    let roots_req1 = read_msg(&mut client_r)?;
    assert_eq!(roots_req1["method"], "roots/list");
    write_msg(
        &mut client_w,
        &json!({
            "jsonrpc":"2.0","id":roots_req1["id"],
            "result":{"roots":[{"uri":uri_a_sub1},{"uri":uri_a_sub2}]}
        }),
    )?;

    // 2. 验证已绑定到 A，省略参数命中 A，跨区访问 B 被拒。
    write_msg(
        &mut client_w,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_list","arguments":{}}}),
    )?;
    let list_a = call_payload(&read_msg(&mut client_r)?).map_err(io::Error::other)?;
    assert_eq!(list_a["scope_mode"], "pinned_by_root");
    assert_eq!(list_a["total"], 1);
    assert_eq!(list_a["workspaces"][0]["id"], entry_a.key.0.to_string());

    write_msg(
        &mut client_w,
        &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
    )?;
    let ov_a = call_payload(&read_msg(&mut client_r)?).map_err(io::Error::other)?;
    assert_eq!(ov_a["id"], entry_a.key.0.to_string());

    write_msg(
        &mut client_w,
        &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":"WorkspaceB"}}}),
    )?;
    assert_eq!(read_msg(&mut client_r)?["result"]["isError"], true);

    // 3. 发送 roots/list_changed 尝试切换到 B；已钉死会话严禁通过 roots/list_changed 跳区。
    write_msg(
        &mut client_w,
        &json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}),
    )?;

    write_msg(
        &mut client_w,
        &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
    )?;
    let ov_still_a = call_payload(&read_msg(&mut client_r)?).map_err(io::Error::other)?;
    assert_eq!(ov_still_a["id"], entry_a.key.0.to_string());

    write_msg(
        &mut client_w,
        &json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":ws_b.display().to_string()}}}),
    )?;
    assert_eq!(read_msg(&mut client_r)?["result"]["isError"], true);

    drop(client_w);
    drop(client_r);
    srv_handle
        .join()
        .map_err(|_| io::Error::other("server thread panicked"))??;
    Ok(())
}

#[cfg(unix)]
#[test]
fn mcp_roots_timeout_and_error_degrade_gracefully_without_blocking() -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::net::UnixStream;

    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_a = temp.path().join("TimeoutWS");
    let db = LocalRegistry::at(data_dir);
    db.initialize()?;
    let entry_a = register_test_workspace(&db, &ws_a, true)?;

    // 场景 1：客户端声明支持 roots 但不回复，短超时后平滑降级不阻塞后续调用。
    let (server_sock, client_sock) = UnixStream::pair()?;
    let server_reader = io::BufReader::new(server_sock.try_clone()?);
    let db_srv = db.clone();
    let srv_handle = std::thread::spawn(move || {
        serve_workspace_with_scope_and_timeout(
            &db_srv,
            WorkspaceMcpScope::ActiveOnly,
            server_reader,
            server_sock,
            Duration::from_millis(40),
        )
    });
    let mut client_r = io::BufReader::new(client_sock.try_clone()?);
    let mut client_w = client_sock;
    let write_msg = |w: &mut UnixStream, v: &Value| -> io::Result<()> {
        let mut line = serde_json::to_vec(v).map_err(io::Error::other)?;
        line.push(b'\n');
        w.write_all(&line)?;
        w.flush()
    };
    let read_msg = |r: &mut io::BufReader<UnixStream>| -> io::Result<Value> {
        let mut buf = String::new();
        let n = r.read_line(&mut buf)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"));
        }
        serde_json::from_str(buf.trim()).map_err(io::Error::other)
    };
    write_msg(
        &mut client_w,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{"roots":{}}}}),
    )?;
    let _init = read_msg(&mut client_r)?;
    write_msg(
        &mut client_w,
        &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )?;
    let roots_req = read_msg(&mut client_r)?;
    assert_eq!(roots_req["method"], "roots/list");
    // 故意不回复 roots/list，直接发工具调用验证不会卡死。
    write_msg(
        &mut client_w,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
    )?;
    let ov = call_payload(&read_msg(&mut client_r)?).map_err(io::Error::other)?;
    assert_eq!(ov["id"], entry_a.key.0.to_string());
    // 随后补发一个迟到的错误响应，应被静默消费而不触发 -32600。
    write_msg(
        &mut client_w,
        &json!({"jsonrpc":"2.0","id":roots_req["id"],"error":{"code":-32601,"message":"late"}}),
    )?;
    write_msg(
        &mut client_w,
        &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workspace_list","arguments":{}}}),
    )?;
    let listed = call_payload(&read_msg(&mut client_r)?).map_err(io::Error::other)?;
    assert_eq!(listed["scope_mode"], "pinned_by_session");
    drop(client_w);
    drop(client_r);
    srv_handle
        .join()
        .map_err(|_| io::Error::other("server thread panicked"))??;

    // 场景 2：客户端回复 JSON-RPC error 时不阻断，后续正常执行。
    let (server_sock2, client_sock2) = UnixStream::pair()?;
    let server_reader2 = io::BufReader::new(server_sock2.try_clone()?);
    let db_srv2 = db.clone();
    let srv_handle2 = std::thread::spawn(move || {
        serve_workspace_with_scope_and_timeout(
            &db_srv2,
            WorkspaceMcpScope::ActiveOnly,
            server_reader2,
            server_sock2,
            Duration::from_millis(500),
        )
    });
    let mut client_r2 = io::BufReader::new(client_sock2.try_clone()?);
    let mut client_w2 = client_sock2;
    write_msg(
        &mut client_w2,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{"roots":{}}}}),
    )?;
    let _init2 = read_msg(&mut client_r2)?;
    write_msg(
        &mut client_w2,
        &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )?;
    let roots_req2 = read_msg(&mut client_r2)?;
    write_msg(
        &mut client_w2,
        &json!({"jsonrpc":"2.0","id":roots_req2["id"],"error":{"code":-32601,"message":"unsupported"}}),
    )?;
    write_msg(
        &mut client_w2,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
    )?;
    let ov2 = call_payload(&read_msg(&mut client_r2)?).map_err(io::Error::other)?;
    assert_eq!(ov2["id"], entry_a.key.0.to_string());
    drop(client_w2);
    drop(client_r2);
    srv_handle2
        .join()
        .map_err(|_| io::Error::other("server thread panicked"))??;
    Ok(())
}

#[test]
fn active_only_auto_pins_on_first_explicit_workspace_subdir_and_blocks_cross_workspace()
-> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_a = temp.path().join("WorkspaceA");
    let ws_b = temp.path().join("WorkspaceB");
    let wt_a = ws_a.join(".worktrees").join("REQ-1");
    fs::create_dir_all(&wt_a)?;
    let db = LocalRegistry::at(data_dir);
    db.initialize()?;
    let entry_a = register_test_workspace(&db, &ws_a, true)?;
    let _entry_b = register_test_workspace(&db, &ws_b, true)?;

    // 1. 首次传入不存在的工作区不应污染会话锁区状态；
    // 2. 随后传入 A 的 `.worktrees/REQ-1` 子目录成功自动锁定为 pinned_by_session；
    // 3. 后续省略参数命中 A，workspace_list 仅含 A 且 scope_mode 为 pinned_by_session；
    // 4. 同会话跨区访问 B 必须被拒绝。
    let replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":"/nonexistent/path"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":wt_a.display().to_string()}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"workspace_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":"WorkspaceB"}}}),
        ],
    )?;
    assert_eq!(replies[1]["result"]["isError"], true);
    let ov_first = call_payload(&replies[2]).map_err(io::Error::other)?;
    assert_eq!(ov_first["id"], entry_a.key.0.to_string());
    let ov_default = call_payload(&replies[3]).map_err(io::Error::other)?;
    assert_eq!(ov_default["id"], entry_a.key.0.to_string());
    let listed = call_payload(&replies[4]).map_err(io::Error::other)?;
    assert_eq!(listed["scope_mode"], "pinned_by_session");
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["workspaces"][0]["id"], entry_a.key.0.to_string());
    assert_eq!(replies[5]["result"]["isError"], true);
    Ok(())
}

/// 验证默认 `workflow.mode=lite`：省略 `workflow` 与 `repos` 时创建轻量需求，
/// 支持 `active` 状态按工作量升级为受管研发、`review` 状态阻断、以及切换 `standard` / 恢复继承。
#[test]
fn default_lite_mode_creates_lightweight_and_upgrades_to_managed_by_workload() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("LiteDefaultWS");
    let backend = ws_dir.join("backend");
    let web = ws_dir.join("web");
    fs::create_dir_all(&backend)?;
    fs::create_dir_all(&web)?;
    for repo in [&backend, &web] {
        run_git(repo, &["init", "-b", "main"])?;
        fs::write(repo.join("README.md"), "# repo\n")?;
        run_git(repo, &["add", "README.md"])?;
        run_git(repo, &["commit", "-m", "init"])?;
    }
    let ws_canon = ws_dir.canonicalize()?;
    let db = LocalRegistry::at(data_dir);
    db.initialize()?;
    let ws_key = WorkspaceKey::fresh();
    let entry = WorkspaceRef {
        key: ws_key,
        root: identity(&ws_canon)?,
        version: Uuid::new_v4(),
    };
    let mut repositories = Vec::new();
    for rel in ["backend", "web"] {
        let common = identity(&ws_canon.join(rel).join(".git"))?;
        repositories.push(CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: common.clone(),
            },
            relative_path: PathBuf::from(rel),
            git_dir: common.path,
        });
    }
    let catalog = Catalog {
        active: Some(ws_key),
        workspaces: vec![entry.clone()],
    };
    db.publish(
        &Catalog::default(),
        &catalog,
        Some(&Registration {
            workspace: entry.clone(),
            repositories,
        }),
    )?;
    let VaultStatus::Proposed(vplan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("预期尚未初始化文档库"));
    };
    let vault = db.enable_vault(vplan)?;

    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{}}});
    // 1. 零配置默认 workflow.mode=lite；省略 workflow/repos 创建轻量需求。
    let r1 = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"小改动文案优化","slug":"文案优化","body":"仅调整文案"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"待审轻量测试","slug":"待审测试","body":"验证 review 阻断"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"显式带仓直立项","slug":"带仓立项","body":"跨仓需求","repos":["backend: 接口","web: 页面"]}}}),
        ],
    )?;
    let ov = call_payload(&r1[1]).map_err(io::Error::other)?;
    assert_eq!(ov["workflow_mode"], "lite");

    let lite = call_payload(&r1[2]).map_err(io::Error::other)?;
    let lite_id = lite["id"].as_str().unwrap_or("").to_owned();
    assert_eq!(lite["workflow_mode"], "lite");
    assert_eq!(lite["plan"]["status"], "lightweight");
    assert_eq!(lite["plan"]["managed"], false);
    assert_eq!(lite["plan"]["can_upgrade_to_managed"], true);

    let review_lite = call_payload(&r1[3]).map_err(io::Error::other)?;
    let review_lite_id = review_lite["id"].as_str().unwrap_or("").to_owned();

    let direct_dev = call_payload(&r1[4]).map_err(io::Error::other)?;
    assert_eq!(direct_dev["plan"]["status"], "auto_approved");
    assert_eq!(direct_dev["plan"]["managed"], true);

    // 2. 轻量需求切到 active 后，按工作量调用 requirement_plan_draft 自动升级为受管研发。
    //    review 状态的轻量需求调用 requirement_plan_draft 仍须被阻断。
    let r2 = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_set_state","arguments":{"id":lite_id,"state":"active"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":lite_id,"workflow":"development","repos":["backend: 后端重构","web: 页面联动"],"rationale":"评估工作量较大需跨仓联动"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"requirement_set_state","arguments":{"id":review_lite_id,"state":"review"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":review_lite_id,"workflow":"development","repos":["backend: 改动"]}}}),
        ],
    )?;
    assert_eq!(
        call_payload(&r2[1]).map_err(io::Error::other)?["state"],
        "active"
    );
    let upgraded = call_payload(&r2[2]).map_err(io::Error::other)?;
    assert_eq!(upgraded["status"], "auto_approved");
    assert_eq!(upgraded["managed"], true);
    assert_eq!(upgraded["upgraded_from_lightweight"], true);
    assert_eq!(upgraded["state"], "active");
    let shelf = vault.refresh(None, false)?;
    assert!(gitspace_application::work::WorkStore::approved(
        &vault,
        &shelf.library.pages[&lite_id]
    )?);

    let blocked = call_payload(&r2[4]).map_err(io::Error::other)?;
    assert_eq!(blocked["status"], "blocked");
    assert_eq!(blocked["managed"], false);

    // 3. 全局层设为 standard 后，省略 workflow 与 repos 默认走 development（多仓返回 needs_repos）。
    let mut std_layer = gitspace_domain::discovery::Layer::new();
    std_layer.insert(
        "workflow.mode".into(),
        gitspace_domain::discovery::Override::Set(vec!["standard".into()]),
    );
    db.save_global_policy_layer(&std_layer)?;
    let r3 = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"标准模式默认受管","slug":"标准模式","body":"应进入 needs_repos"}}}),
        ],
    )?;
    let std_req = call_payload(&r3[1]).map_err(io::Error::other)?;
    assert_eq!(std_req["workflow_mode"], "standard");
    assert_eq!(std_req["plan"]["status"], "needs_repos");

    // 4. 移除全局覆写恢复继承后，再次回到默认 lite。
    db.save_global_policy_layer(&gitspace_domain::discovery::Layer::new())?;
    let r4 = send(
        &db,
        &[
            init,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"恢复轻量默认","slug":"恢复轻量","body":"应回到 lightweight"}}}),
        ],
    )?;
    let back_lite = call_payload(&r4[1]).map_err(io::Error::other)?;
    assert_eq!(back_lite["workflow_mode"], "lite");
    assert_eq!(back_lite["plan"]["status"], "lightweight");
    Ok(())
}

/// 验证已立项受管研发需求（含 `new` 未进交付流与 `active` 已进交付流）支持仅追加新分工仓：
/// - 初始 `worktree_create` 对未分配仓阻断并提示追加路径；
/// - 关闭强制人工审核时 `requirement_plan_draft` 自动追加新仓并可立即建树；
/// - 重复传全量仓幂等返回，传真子集试图移除既有仓被拒；
/// - 开启强制人工审核时返回 `manual_approval_required` 且不落盘修改。
#[test]
fn mcp_append_repositories_to_approved_managed_requirement_and_create_worktree() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("AppendReposWS");
    for rel in ["backend", "web", "pad", "cli"] {
        let repo = ws_dir.join(rel);
        fs::create_dir_all(&repo)?;
        run_git(&repo, &["init", "-b", "main"])?;
        fs::write(repo.join("README.md"), "# repo\n")?;
        run_git(&repo, &["add", "README.md"])?;
        run_git(&repo, &["commit", "-m", "init"])?;
    }
    let ws_canon = ws_dir.canonicalize()?;
    let db = LocalRegistry::at(data_dir);
    db.initialize()?;
    let ws_key = WorkspaceKey::fresh();
    let entry = WorkspaceRef {
        key: ws_key,
        root: identity(&ws_canon)?,
        version: Uuid::new_v4(),
    };
    let mut repositories = Vec::new();
    for rel in ["backend", "web", "pad", "cli"] {
        let common = identity(&ws_canon.join(rel).join(".git"))?;
        repositories.push(CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: common.clone(),
            },
            relative_path: PathBuf::from(rel),
            git_dir: common.path,
        });
    }
    let catalog = Catalog {
        active: Some(ws_key),
        workspaces: vec![entry.clone()],
    };
    db.publish(
        &Catalog::default(),
        &catalog,
        Some(&Registration {
            workspace: entry.clone(),
            repositories,
        }),
    )?;
    let VaultStatus::Proposed(plan) = db.inspect_vault(&entry)? else {
        return Err(io::Error::other("预期尚未初始化文档库"));
    };
    let vault = db.enable_vault(plan)?;

    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});

    // 1. 创建含 backend + web 的受管研发需求；pad 初始建树须被拒并提示可追加分工仓。
    let r1 = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"三仓联动需求","slug":"三仓联动","workflow":"development","body":"需求说明","repos":["backend: 接口","web: 页面"]}}}),
        ],
    )?;
    let created = call_payload(&r1[1]).map_err(io::Error::other)?;
    let req_id = created["id"].as_str().unwrap_or("").to_owned();
    assert_eq!(created["plan"]["status"], "auto_approved");

    let r_blocked = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":req_id,"repo":"pad"}}}),
        ],
    )?;
    assert_eq!(r_blocked[1]["result"]["isError"], true);
    let err_txt = r_blocked[1]["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(err_txt.contains("requirement_plan_draft"));
    assert!(err_txt.contains("追加分工仓"));

    // 2. 在 `new` 状态（`delivery.is_none()`）下追加 `pad` 并核验收据有效。
    let r_new_append = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":req_id,"repos":["pad: 工位终端回显"]}}}),
        ],
    )?;
    let new_appended = call_payload(&r_new_append[1]).map_err(io::Error::other)?;
    assert_eq!(new_appended["status"], "appended");
    assert_eq!(new_appended["appended"], true);
    assert_eq!(new_appended["repos"].as_array().map(Vec::len), Some(3));
    let shelf = vault.refresh(None, false)?;
    assert!(gitspace_application::work::WorkStore::approved(
        &vault,
        &shelf.library.pages[&req_id]
    )?);

    // 3. 为 backend 建树进入 `active`（`delivery.is_some()`）后，再追加 `cli` 并立即给 `pad`、`cli` 建树。
    let r_active = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":req_id,"repo":"backend"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":req_id,"repos":["cli: 批处理工具"]}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":req_id,"repo":"pad"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":req_id,"repo":"cli"}}}),
        ],
    )?;
    let active_append = call_payload(&r_active[2]).map_err(io::Error::other)?;
    assert_eq!(active_append["status"], "appended");
    assert_eq!(active_append["repos"].as_array().map(Vec::len), Some(4));
    assert_eq!(r_active[3]["result"]["isError"], false);
    assert_eq!(r_active[4]["result"]["isError"], false);
    let shelf = vault.refresh(None, false)?;
    assert!(gitspace_application::work::WorkStore::approved(
        &vault,
        &shelf.library.pages[&req_id]
    )?);

    // 4. 重复提交全量 4 仓幂等返回 `already_initiated`；传真子集试图移除既有仓必须被拒。
    let r_check = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":req_id,"repos":["backend: 接口","web: 页面","pad: 工位终端回显","cli: 批处理工具"]}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":req_id,"repos":["backend: 接口"]}}}),
        ],
    )?;
    let idem = call_payload(&r_check[1]).map_err(io::Error::other)?;
    assert_eq!(idem["status"], "already_initiated");
    assert_eq!(r_check[2]["result"]["isError"], true);

    // 5. 开启强制人工审核后，对另一个已立项需求尝试追加新仓须返回 `manual_approval_required` 且不落盘修改。
    let r_other = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{"title":"受限追加测试","slug":"受限追加","workflow":"development","body":"测试","repos":["backend: 接口"]}}}),
        ],
    )?;
    let other_id = call_payload(&r_other[1]).map_err(io::Error::other)?["id"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let mut manual_layer = gitspace_domain::discovery::Layer::new();
    manual_layer.insert(
        "workflow.require_manual_project_approval".into(),
        gitspace_domain::discovery::Override::Set(vec!["true".into()]),
    );
    db.save_global_policy_layer(&manual_layer)?;
    let r_manual = send(
        &db,
        &[
            init,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_plan_draft","arguments":{"req_id":other_id,"repos":["web: 页面"]}}}),
        ],
    )?;
    let manual_res = call_payload(&r_manual[1]).map_err(io::Error::other)?;
    assert_eq!(manual_res["status"], "manual_approval_required");
    assert_eq!(manual_res["appended"], false);
    assert_eq!(manual_res["repos"].as_array().map(Vec::len), Some(1));
    let shelf = vault.refresh(None, false)?;
    assert_eq!(
        shelf.library.pages[&other_id]
            .document
            .project
            .as_ref()
            .map(|p| p.repositories.len()),
        Some(1)
    );
    Ok(())
}

/// 验证集中 `McpRead`/`McpEdit` 门禁、`worktree_create` 路径穿越拒绝及 `manual=true` 壳程序拦截。
#[test]
fn mcp_centralized_permissions_worktree_traversal_and_manual_shell_guard() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_dir = temp.path().join("PermGuardWS");
    let db = LocalRegistry::at(data_dir);
    db.initialize()?;
    let entry = register_test_workspace(&db, &ws_dir, true)?;
    let repo_dir = ws_dir.join("repo");
    fs::write(repo_dir.join("README.md"), "# guard\n")?;
    run_git(&repo_dir, &["add", "README.md"])?;
    run_git(&repo_dir, &["commit", "-m", "init"])?;

    struct StaticReader(Registration);
    impl gitspace_application::WorkspaceReader for StaticReader {
        fn inspect(&self, _root: &Path) -> io::Result<gitspace_domain::Preview> {
            let item = &self.0.repositories[0];
            Ok(gitspace_domain::Preview {
                root: self.0.workspace.root.clone(),
                config: Default::default(),
                entries: vec![gitspace_domain::Observation {
                    relative_path: item.relative_path.clone(),
                    state: gitspace_domain::RepositoryState::Independent(Box::new(
                        gitspace_domain::Repository {
                            common: item.repo.common.clone(),
                            git_dir: item.git_dir.clone(),
                            head: gitspace_domain::Head::Branch("main".into()),
                            oid: None,
                            remotes: vec![],
                            occupied: vec![],
                            evidence: Default::default(),
                        },
                    )),
                }],
            })
        }
    }
    let reg = db.read(&entry)?;
    let reader = StaticReader(reg);
    let apply_policy = |pol: &gitspace_domain::policy::Policy| -> io::Result<()> {
        let raw = LocalRegistry::format_policy(pol);
        db.save_policy_draft_text(entry.key, &raw)?;
        let cat = db.load()?;
        let plan = gitspace_application::policy::preview_policy(
            &db,
            &reader,
            &cat,
            gitspace_application::policy::Source::Draft,
        )?;
        gitspace_application::policy::confirm_policy(&db, &reader, plan)?;
        Ok(())
    };
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{}}});

    // 1. 移除 mcp_read 与 mcp_edit：workspace_list/workflow_guide_get 仍可读，workspace_overview 与写工具必须拒绝。
    let mut no_read = gitspace_domain::policy::Policy::default();
    no_read
        .workspace
        .insert("permissions".into(), Override::Set(vec!["mount".into()]));
    apply_policy(&no_read)?;
    let r1 = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workflow_guide_get","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"noop","kind":"compile","args":["cargo","--version"],"temporary":true}}}),
        ],
    )?;
    assert_ne!(r1[1]["result"]["isError"], true);
    assert_ne!(r1[2]["result"]["isError"], true);
    assert_eq!(r1[3]["result"]["isError"], true);
    assert_eq!(r1[4]["result"]["isError"], true);

    // 2. 仅授予 mcp_read（无 mcp_edit）：workspace_overview 恢复可用，ops_command_upsert 仍被拒。
    let mut read_only = gitspace_domain::policy::Policy::default();
    read_only.workspace.insert(
        "permissions".into(),
        Override::Set(vec!["mount".into(), "mcp_read".into()]),
    );
    apply_policy(&read_only)?;
    let r2 = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_overview","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ops_command_upsert","arguments":{"name":"noop","kind":"compile","args":["cargo","--version"],"temporary":true}}}),
        ],
    )?;
    assert_ne!(r2[1]["result"]["isError"], true);
    assert_eq!(r2[2]["result"]["isError"], true);

    // 3. 授权全部所需权限并启用 unrestricted + job.bad_sh，校验路径穿越拒绝与 manual=true 硬拦截 sh。
    let mut full = gitspace_domain::policy::Policy::default();
    full.workspace.insert(
        "permissions".into(),
        Override::Set(vec![
            "mount".into(),
            "mcp_read".into(),
            "mcp_edit".into(),
            "compile".into(),
        ]),
    );
    full.workspace.insert(
        "ops.command_policy".into(),
        Override::Set(vec!["unrestricted".into()]),
    );
    full.workspace.insert(
        "job.bad_sh".into(),
        Override::Set(vec![
            "compile".into(),
            "sh".into(),
            "-c".into(),
            "echo hi".into(),
        ]),
    );
    apply_policy(&full)?;
    let r3 = send(
        &db,
        &[
            init.clone(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"worktree_create","arguments":{"req_id":"REQ-20261231-001","repo":"../escape","slug":"bad"}}}),
        ],
    )?;
    assert_eq!(r3[1]["result"]["isError"], true);

    db.protect_acceptance(entry.key, false)?;
    let r4 = send(
        &db,
        &[
            init,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ops_command_run","arguments":{"key":"job.bad_sh"}}}),
        ],
    )?;
    assert_eq!(r4[1]["result"]["isError"], true);
    let err_txt = r4[1]["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        err_txt.contains("人工验收保护期") && err_txt.contains("壳或系统包装程序"),
        "unexpected manual shell error: {err_txt}"
    );
    Ok(())
}

/// 回归：单会话自动锁定（`pinned_by_session`）跨区访问或传入未登记路径均须拒绝且输出脱敏锁定信息与常驻进程指引；
/// `workspace_list` 返回 `locked_workspace` 与 `scope_hint`；显式 `--allow-multi-workspace` 模式允许同会话跨区切换。
#[test]
fn pinned_by_session_reports_locked_workspace_guidance_and_multi_workspace_allows_switching()
-> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("data");
    let ws_a = temp.path().join("WorkspaceAlpha");
    let ws_b = temp.path().join("WorkspaceBeta");
    let db = LocalRegistry::at(data_dir);
    db.initialize()?;
    let entry_a = register_test_workspace(&db, &ws_a, true)?;
    let entry_b = register_test_workspace(&db, &ws_b, true)?;

    let replies = send(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":ws_a.display().to_string()}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workspace_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":"WorkspaceBeta"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":"/nonexistent/other-ws"}}}),
        ],
    )?;

    let listed = call_payload(&replies[2]).map_err(io::Error::other)?;
    assert_eq!(listed["scope_mode"], "pinned_by_session");
    assert_eq!(listed["locked_workspace"]["id"], entry_a.key.0.to_string());
    assert_eq!(listed["locked_workspace"]["name"], "WorkspaceAlpha");
    assert!(
        listed["scope_hint"]
            .as_str()
            .is_some_and(|h| h.contains("--allow-multi-workspace") && h.contains("重启 MCP"))
    );

    let ws_a_str = ws_a.display().to_string();
    for idx in [3usize, 4usize] {
        assert_eq!(replies[idx]["result"]["isError"], true);
        let msg = replies[idx]["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(msg.contains("WorkspaceAlpha"), "{msg}");
        assert!(msg.contains(&entry_a.key.0.to_string()), "{msg}");
        assert!(msg.contains("跨工作区访问已拒绝"), "{msg}");
        assert!(msg.contains("复用同一常驻 MCP 进程"), "{msg}");
        assert!(msg.contains("重启 MCP 服务"), "{msg}");
        assert!(msg.contains("设置 → MCP"), "{msg}");
        assert!(msg.contains("--allow-multi-workspace"), "{msg}");
        assert!(!msg.contains(&ws_a_str), "must redact absolute path: {msg}");
    }

    // 显式 MultiWorkspace 模式下同一会话可正常在 WorkspaceAlpha 与 WorkspaceBeta 之间切换。
    let multi_input = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{}}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":"WorkspaceAlpha"}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workspace_overview","arguments":{"workspace":"WorkspaceBeta"}}}),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n")
        + "\n";
    let mut multi_out = Vec::new();
    serve_workspace_multi(&db, io::Cursor::new(multi_input.as_bytes()), &mut multi_out)?;
    let multi_replies: Vec<Value> = String::from_utf8_lossy(&multi_out)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()
        .map_err(io::Error::other)?;
    let ov_a = call_payload(&multi_replies[1]).map_err(io::Error::other)?;
    let ov_b = call_payload(&multi_replies[2]).map_err(io::Error::other)?;
    assert_eq!(ov_a["id"], entry_a.key.0.to_string());
    assert_eq!(ov_b["id"], entry_b.key.0.to_string());
    Ok(())
}
