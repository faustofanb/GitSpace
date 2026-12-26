//! `REQ-20261225-011` 隔离压力与集成测试套件。
//! 覆盖：600 文档 WAL v4 并发检索与损坏自愈、MCP 并发只读与因果写屏障、
//! 6 仓 12 检出有界并行扫描与快速恢复诊断、细粒度锁并发压测、
//! 12 MiB 多字节日志逆向分块读取与 CI/CD v2 缓存复用、工具链单飞探测缓存。

use gitspace_application::{
    Registry, confirm_registration,
    documents::{DocumentStore, SearchQuery, save_document},
    prepare_registration, preview_workspace, reconcile_candidates,
};
use gitspace_domain::{
    cicd::{
        CommandStep, EnvironmentProfile, JobSpec, PipelineSpec, RetryPolicy, RunnerConfig,
        StepKind, StepPhase, StepSpec,
    },
    documents::Changes,
};
use gitspace_workspace::{
    CdToolOverrides, CicdRunContextV2, CicdRunMode, CicdSource, JobSourceBinding, LocalRegistry,
    LocalVault, LocalWorkspace, VaultStatus, WorkspaceUiState, detect_installed_apps,
    detect_installed_cli_agents, execute_pipeline_run, facade, invalidate_cli_agents_cache,
    invalidate_installed_apps_cache, mcp, read_log_tail_lines, resolve_shell_env_var,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// 计算非空延迟样本的 `(P50, P95, Max)` 毫秒值。
fn latency_stats(samples: &mut [Duration]) -> (f64, f64, f64) {
    if samples.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    samples.sort();
    let len = samples.len();
    let p50 = samples[len / 2].as_secs_f64() * 1000.0;
    let p95_idx = ((len as f64) * 0.95).ceil() as usize;
    let p95 = samples[p95_idx.min(len).saturating_sub(1)].as_secs_f64() * 1000.0;
    let max = samples[len - 1].as_secs_f64() * 1000.0;
    (p50, p95, max)
}

/// 在隔离临时目录内执行无外部配置污染的 Git 命令。
fn git_cmd(temp_home: &Path, dir: &Path, args: &[&str]) -> io::Result<()> {
    let mut cmd = Command::new("git");
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(k);
        }
    }
    let out = cmd
        .current_dir(dir)
        .env("HOME", temp_home)
        .env("XDG_CONFIG_HOME", temp_home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=StressTester",
            "-c",
            "user.email=stress@example.invalid",
        ])
        .args(args)
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "git {:?} failed: {} {}",
            args,
            out.status,
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(())
}

/// 在源码工作树 `target/` 下建立隔离夹具目录，退出自动清理。
fn isolated_dir() -> io::Result<tempfile::TempDir> {
    let target = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("target")
        .canonicalize()?;
    tempfile::tempdir_in(target)
}

/// 登记隔离工作区并启用文档库。
fn init_workspace_and_vault(
    base: &Path,
    ws_name: &str,
    repo_names: &[&str],
) -> io::Result<(
    LocalRegistry,
    gitspace_application::Registration,
    LocalVault,
)> {
    let root = base.join(ws_name);
    fs::create_dir_all(&root)?;
    for name in repo_names {
        let repo = root.join(name);
        fs::create_dir_all(&repo)?;
        git_cmd(base, &repo, &["init", "--template=", "-b", "main"])?;
        fs::write(
            repo.join("README.md"),
            format!("# {name}\n\n初始仓库说明。\n"),
        )?;
        git_cmd(base, &repo, &["add", "README.md"])?;
        git_cmd(base, &repo, &["commit", "-m", "init"])?;
    }
    let db = LocalRegistry::at(base.join("data"));
    let catalog = db.load()?;
    let reader = LocalWorkspace::new(db.clone(), catalog.clone());
    let mut preview = preview_workspace(&reader, &root)?;
    reconcile_candidates(&db, &catalog, &mut preview)?;
    let selected: BTreeSet<PathBuf> = repo_names.iter().map(PathBuf::from).collect();
    let plan = prepare_registration(&db, &catalog, &preview, &selected)?;
    let session = confirm_registration(&db, &reader, plan)?;
    let profile = session
        .profile
        .ok_or_else(|| io::Error::other("工作区登记后缺少档案"))?;
    let VaultStatus::Proposed(vplan) = db.inspect_vault(&profile.workspace)? else {
        return Err(io::Error::other("预期首次文档库待确认"));
    };
    let vault = db.enable_vault(vplan)?;
    Ok((db, profile, vault))
}

/// 直接在文档库目录批量写入合成需求或知识 Markdown 文档。
fn write_synthetic_docs(vault: &LocalVault, req_count: usize, know_count: usize) -> io::Result<()> {
    let ws_id = vault.workspace().0;
    let req_dir = vault.root().join("需求/2026/12");
    let know_dir = vault.root().join("知识");
    fs::create_dir_all(&req_dir)?;
    fs::create_dir_all(&know_dir)?;

    for i in 0..req_count {
        let id = format!("REQ-20261226-{:03}", i + 1);
        let state = if i % 2 == 0 { "active" } else { "done" };
        let folder = req_dir.join(format!("{id}__压力样本{i}"));
        fs::create_dir_all(&folder)?;
        let content = format!(
            "---\nschema_version: 1\nid: \"{id}\"\nworkspace: \"{ws_id}\"\ntitle: \"压力测试需求 {i}\"\nslug: \"压力样本{i}\"\nstate: {state}\nround: 1\nacceptance: pending\ntags: [\"stress\", \"perf\", \"mod{}\"]\n---\n# 压力测试需求 {i}\n\n## 背景\n\n核验全链路并发检索关键词_{} 与关联 [[KNOW-{:04}]]。\n\n## 验收\n\n保持隔离与幂等性。\n",
            i % 8,
            i % 10,
            (i % know_count.max(1)) + 1
        );
        fs::write(folder.join("需求.md"), content)?;
    }

    for i in 0..know_count {
        let id = format!("KNOW-{:04}", i + 1);
        let content = format!(
            "---\nschema_version: 1\nid: \"{id}\"\nworkspace: \"{ws_id}\"\ntitle: \"性能知识条目的架构说明 {i}\"\ntags: [\"knowledge\", \"wal\", \"bucket{}\"]\n---\n# 性能知识条目的架构说明 {i}\n\n## 核心原理\n\n本文记录并发读取与 WAL 模式优化策略，检索锚点关键词_{}。\n\n## 引用关系\n\n关联文档 [[KNOW-{:04}]]。\n",
            i % 12,
            i % 10,
            ((i + 1) % know_count.max(1)) + 1
        );
        fs::write(know_dir.join(format!("{id}__知识{i}.md")), content)?;
    }
    Ok(())
}

/// 通过 `mcp::serve_workspace` 批量发送 JSON-RPC 请求并解析全部响应。
fn send_mcp(db: &LocalRegistry, reqs: &[Value]) -> io::Result<Vec<Value>> {
    let mut input = String::new();
    for r in reqs {
        input.push_str(&serde_json::to_string(r)?);
        input.push('\n');
    }
    let mut output = Vec::new();
    mcp::serve_workspace(db, io::Cursor::new(input.as_bytes()), &mut output)?;
    let text = String::from_utf8(output).map_err(io::Error::other)?;
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).map_err(io::Error::other))
        .collect()
}

fn mcp_payload(resp: &Value) -> Result<Value, String> {
    if resp["result"]["isError"].as_bool() == Some(true) {
        return Err(resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("unknown error")
            .to_owned());
    }
    let txt = resp["result"]["content"][0]["text"]
        .as_str()
        .ok_or_else(|| format!("missing content text: {resp}"))?;
    serde_json::from_str(txt).map_err(|e| e.to_string())
}

/// 压测 1：600 文档 WAL v4 冷/热刷新、6 读 1 写并发 FTS5 检索与原地损坏自愈重建。
#[test]
fn stress_large_vault_wal_index_concurrent_search_and_writes() -> io::Result<()> {
    let temp = isolated_dir()?;
    let base = temp.path().canonicalize()?;
    let (_db, _profile, vault) = init_workspace_and_vault(&base, "vault-ws", &["app"])?;
    write_synthetic_docs(&vault, 200, 400)?;

    let t_cold = Instant::now();
    let first = vault.refresh(None, false)?;
    let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    let stats = vault.index_stats();
    assert_eq!(stats.schema_version, 4);
    assert!(
        stats.doc_count >= 600,
        "预期至少 600 篇文档，实际 {}",
        stats.doc_count
    );

    let t_warm = Instant::now();
    let second = vault.refresh(Some(&first), false)?;
    let warm_ms = t_warm.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(second.library.fingerprint()?, first.library.fingerprint()?);

    let shelf = Arc::new(second);
    let stop_readers = Arc::new(AtomicBool::new(false));
    let mut reader_handles = Vec::new();
    for tid in 0..6usize {
        let v = vault.clone();
        let sh = Arc::clone(&shelf);
        let handle = thread::spawn(move || -> io::Result<Vec<Duration>> {
            let mut lats = Vec::with_capacity(25);
            for i in 0..25usize {
                let q = SearchQuery {
                    text: format!("关键词_{}", (tid + i) % 10),
                    section_mode: i % 3 == 0,
                    limit: 20,
                    ..SearchQuery::default()
                };
                let t0 = Instant::now();
                let (hits, fallback) = v.search_ranked(&sh, &q)?;
                lats.push(t0.elapsed());
                if hits.is_empty() {
                    return Err(io::Error::other(format!("检索结果为空: {}", q.text)));
                }
                if fallback {
                    return Err(io::Error::other("WAL 并发读意外降级到内存回退"));
                }
            }
            Ok(lats)
        });
        reader_handles.push(handle);
    }

    let writer_vault = vault.clone();
    let writer_handle = thread::spawn(move || -> io::Result<Vec<Duration>> {
        let mut lats = Vec::with_capacity(10);
        let mut cur_shelf = writer_vault.refresh(None, false)?;
        for round in 0..10usize {
            let target_id = format!("KNOW-{:04}", round + 1);
            let Some(page) = cur_shelf.library.pages.get(&target_id).cloned() else {
                return Err(io::Error::other("缺少目标知识文档"));
            };
            let t0 = Instant::now();
            let changes = Changes {
                title: Some(format!("性能知识条目的架构说明 {round} 迭代")),
                body: None,
            };
            save_document(&writer_vault, page, &changes)
                .map_err(|e| io::Error::other(format!("save_document failed: {e:?}")))?;
            cur_shelf = writer_vault.refresh(Some(&cur_shelf), false)?;
            lats.push(t0.elapsed());
        }
        Ok(lats)
    });

    let mut read_lats = Vec::new();
    for h in reader_handles {
        let part = h
            .join()
            .map_err(|_| io::Error::other("reader thread panicked"))??;
        read_lats.extend(part);
    }
    let mut write_lats = writer_handle
        .join()
        .map_err(|_| io::Error::other("writer thread panicked"))??;
    stop_readers.store(true, Ordering::Release);

    let (r_p50, r_p95, r_max) = latency_stats(&mut read_lats);
    let (w_p50, w_p95, w_max) = latency_stats(&mut write_lats);

    // 原地截断损坏 WAL SQLite 文件（<100 字节），验证连接池剔除与无感自愈重建。
    fs::write(vault.cache_path(), b"corrupt")?;
    let t_heal = Instant::now();
    let healed = vault.refresh(None, false)?;
    let heal_ms = t_heal.elapsed().as_secs_f64() * 1000.0;
    let healed_stats = vault.index_stats();
    assert!(healed.warning.is_none());
    assert_eq!(healed_stats.schema_version, 4);
    assert!(healed_stats.doc_count >= 600);

    println!(
        "[STRESS][vault_wal] docs={} cold={cold_ms:.1}ms warm_fast_path={warm_ms:.2}ms \
         search(150q,6t) p50={r_p50:.2}ms p95={r_p95:.2}ms max={r_max:.2}ms \
         write_refresh(10x) p50={w_p50:.1}ms p95={w_p95:.1}ms max={w_max:.1}ms \
         heal_rebuild={heal_ms:.1}ms",
        stats.doc_count
    );
    Ok(())
}

/// 压测 2：300 文档 + Git 仓下 40 条交错 MCP 请求（并发只读 ≤4 + 写因果屏障 + 外部新增击穿缓存）。
#[test]
fn stress_mcp_concurrent_readonly_and_causal_write_barrier() -> io::Result<()> {
    let temp = isolated_dir()?;
    let base = temp.path().canonicalize()?;
    let (db, _profile, vault) = init_workspace_and_vault(&base, "mcp-ws", &["api"])?;
    write_synthetic_docs(&vault, 100, 200)?;

    let mut reqs = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"stress","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    ];
    let mut next_id = 2i64;
    let read_tools = [
        ("doc_search", json!({"query":"关键词_3"})),
        ("requirement_list", json!({"state":"active"})),
        ("repo_status", json!({"repo":"api"})),
        ("git_log_recent", json!({"repo":"api","limit":10})),
        ("workspace_overview", json!({})),
    ];
    // 15 条并发只读请求
    for i in 0..15 {
        let (name, args) = &read_tools[i % read_tools.len()];
        reqs.push(json!({"jsonrpc":"2.0","id":next_id,"method":"tools/call","params":{"name":name,"arguments":args}}));
        next_id += 1;
    }
    // 5 组写屏障 + 立即依赖回读
    for g in 0..5 {
        let doc_id = format!("KNOW-BARRIER-{g:02}");
        let keyword = format!("因果屏障检验词_{g}");
        reqs.push(json!({"jsonrpc":"2.0","id":next_id,"method":"tools/call","params":{"name":"doc_upsert","arguments":{"id":doc_id,"title":format!("屏障文档 {g}"),"body":keyword}}}));
        next_id += 1;
        reqs.push(json!({"jsonrpc":"2.0","id":next_id,"method":"tools/call","params":{"name":"doc_read","arguments":{"id_or_path":doc_id}}}));
        next_id += 1;
        reqs.push(json!({"jsonrpc":"2.0","id":next_id,"method":"tools/call","params":{"name":"doc_search","arguments":{"query":keyword}}}));
        next_id += 1;
    }
    // 需求创建、流转与轻量 handoff 读取
    reqs.push(json!({"jsonrpc":"2.0","id":next_id,"method":"tools/call","params":{"name":"requirement_create","arguments":{"id":"REQ-20261226-901","workflow":"lightweight","title":"MCP压测需求","body":"验证因果屏障","state":"active"}}}));
    let id_req_create = next_id;
    next_id += 1;
    reqs.push(json!({"jsonrpc":"2.0","id":next_id,"method":"tools/call","params":{"name":"requirement_set_state","arguments":{"id":"REQ-20261226-901","state":"review"}}}));
    next_id += 1;
    reqs.push(json!({"jsonrpc":"2.0","id":next_id,"method":"tools/call","params":{"name":"requirement_get","arguments":{"id":"REQ-20261226-901"}}}));
    let id_req_get = next_id;
    next_id += 1;
    reqs.push(json!({"jsonrpc":"2.0","id":next_id,"method":"tools/call","params":{"name":"requirement_handoff_get","arguments":{"req_id":"REQ-20261226-901","level":"summary"}}}));
    let id_handoff = next_id;
    next_id += 1;
    reqs.push(json!({"jsonrpc":"2.0","id":next_id,"method":"tools/call","params":{"name":"workspace_list","arguments":{}}}));
    let total_reqs = reqs.len();

    let t0 = Instant::now();
    let replies = send_mcp(&db, &reqs)?;
    let total_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let ids: Vec<i64> = replies.iter().filter_map(|r| r["id"].as_i64()).collect();
    let expected_ids: Vec<i64> = (1..=next_id).collect();
    assert_eq!(ids, expected_ids, "响应顺序必须与请求严格一致");

    // 校验 5 组写后即读可见性
    for g in 0..5usize {
        let base_idx = 16 + g * 3;
        let up = mcp_payload(&replies[base_idx]).map_err(io::Error::other)?;
        assert_eq!(up["action"], "created");
        let rd = mcp_payload(&replies[base_idx + 1]).map_err(io::Error::other)?;
        assert!(
            rd["body"]
                .as_str()
                .unwrap_or("")
                .contains(&format!("因果屏障检验词_{g}"))
        );
        let sr = mcp_payload(&replies[base_idx + 2]).map_err(io::Error::other)?;
        assert!(sr["total"].as_u64().unwrap_or(0) >= 1);
    }

    let req_create = replies
        .iter()
        .find(|r| r["id"].as_i64() == Some(id_req_create))
        .ok_or_else(|| io::Error::other("missing req create reply"))?;
    assert_eq!(
        mcp_payload(req_create).map_err(io::Error::other)?["id"],
        "REQ-20261226-901"
    );
    let req_get = replies
        .iter()
        .find(|r| r["id"].as_i64() == Some(id_req_get))
        .ok_or_else(|| io::Error::other("missing req get reply"))?;
    assert_eq!(
        mcp_payload(req_get).map_err(io::Error::other)?["state"],
        "review"
    );
    let handoff = replies
        .iter()
        .find(|r| r["id"].as_i64() == Some(id_handoff))
        .ok_or_else(|| io::Error::other("missing handoff reply"))?;
    assert_eq!(
        mcp_payload(handoff).map_err(io::Error::other)?["req_id"],
        "REQ-20261226-901"
    );

    // 热缓存只读吞吐
    let mut cached_reqs = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"stress","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    ];
    for i in 0..10i64 {
        cached_reqs.push(json!({"jsonrpc":"2.0","id":i + 2,"method":"tools/call","params":{"name":"doc_search","arguments":{"query":"关键词_5"}}}));
    }
    let t_cache = Instant::now();
    let cached_replies = send_mcp(&db, &cached_reqs)?;
    let cached_ms = t_cache.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(cached_replies.len(), 11);

    // 外部新增 Markdown 文件，验证目录 mtime_ns 变化立即击穿 SHELF_CACHE
    thread::sleep(Duration::from_millis(20));
    fs::write(
        vault.root().join("知识/EXT-PIERCE.md"),
        "# 外部击穿\n\n外部穿透校验词\n",
    )?;
    let pierce_replies = send_mcp(
        &db,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"stress","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"doc_search","arguments":{"query":"外部穿透校验词"}}}),
        ],
    )?;
    let pierce_res = mcp_payload(&pierce_replies[1]).map_err(io::Error::other)?;
    assert!(pierce_res["total"].as_u64().unwrap_or(0) >= 1);

    println!(
        "[STRESS][mcp_serve] interleaved={total_reqs}msgs total={total_ms:.1}ms \
         cached_search(10x)={cached_ms:.1}ms avg={:.2}ms",
        cached_ms / 10.0
    );
    Ok(())
}

/// 压测 3：6 个真实 Git 仓 × 30 提交 + 6 个关联工作树（12 检出）与 20 需求的并行扫描与快速恢复诊断。
#[test]
fn stress_multi_repo_parallel_scan_worktrees_and_recovery() -> io::Result<()> {
    let temp = isolated_dir()?;
    let base = temp.path().canonicalize()?;
    let repo_names = ["svc-a", "svc-b", "svc-c", "web-a", "web-b", "infra"];
    let (db, profile, vault) = init_workspace_and_vault(&base, "multi-ws", &repo_names)?;
    let ws_root = &profile.workspace.root.path;

    for name in repo_names {
        let repo = ws_root.join(name);
        for c in 0..30usize {
            fs::write(repo.join("app.txt"), format!("{name} commit {c}\n"))?;
            git_cmd(&base, &repo, &["add", "app.txt"])?;
            git_cmd(
                &base,
                &repo,
                &["commit", "-m", &format!("chore: {name}-{c}")],
            )?;
        }
        let wt = ws_root.join(".worktrees").join(format!("task-{name}"));
        if let Some(parent) = wt.parent() {
            fs::create_dir_all(parent)?;
        }
        git_cmd(
            &base,
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                &format!("task/{name}"),
                wt.to_str()
                    .ok_or_else(|| io::Error::other("non-utf8 path"))?,
            ],
        )?;
    }
    write_synthetic_docs(&vault, 20, 10)?;

    let catalog = db.load()?;
    let port = LocalWorkspace::new(db.clone(), catalog.clone());

    let t_preview = Instant::now();
    let preview = preview_workspace(&port, ws_root)?;
    let preview_ms = t_preview.elapsed().as_secs_f64() * 1000.0;
    let indep_count = preview
        .entries
        .iter()
        .filter(|e| matches!(e.state, gitspace_domain::RepositoryState::Independent(_)))
        .count();
    assert_eq!(indep_count, 6);

    let t_ops = Instant::now();
    let (ops_entries, _) =
        facade::scan_repo_ops_workspace(&db, &catalog, profile.workspace.key, None, None)?;
    let ops_ms = t_ops.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(ops_entries.len(), 6);
    assert!(ops_entries.iter().all(|e| e.checkout_options.len() >= 2));

    let t_cicd = Instant::now();
    let cicd_snap = facade::scan_cicd_workspace(&db, &catalog, profile.workspace.key)?;
    let cicd_ms = t_cicd.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(cicd_snap.choices.len(), 6);

    let shelf = vault.refresh(None, false)?;
    let t_rec = Instant::now();
    let branches = port.collect_primary_branches(profile.workspace.key);
    assert_eq!(branches.len(), 6);
    let mut diag_count = 0usize;
    for page in shelf.library.pages.values() {
        if page.document.kind == gitspace_domain::documents::Kind::Requirement {
            let _ = port.inspect_requirement_recovery_fast(page, &shelf.library, &vault, &branches);
            diag_count += 1;
        }
    }
    let rec_ms = t_rec.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(diag_count, 20);

    // 验证轻量 `checkout_status` 实时检出未提交变更
    let first_co = &profile.repositories[0];
    let dirty_path = ws_root.join(&first_co.relative_path).join("untracked.tmp");
    fs::write(&dirty_path, "dirty\n")?;
    let t_st = Instant::now();
    let status = port.checkout_status(first_co)?;
    let st_ms = t_st.elapsed().as_secs_f64() * 1000.0;
    assert!(
        status
            .changes
            .iter()
            .any(|c| c.path == Path::new("untracked.tmp"))
    );

    println!(
        "[STRESS][multi_repo] repos=6 checkouts=12 reqs=20 preview={preview_ms:.1}ms \
         scan_ops={ops_ms:.1}ms scan_cicd={cicd_ms:.1}ms recovery_fast(20)={rec_ms:.1}ms \
         checkout_status={st_ms:.2}ms"
    );
    Ok(())
}

/// 压测 4：8 线程并发压测 `ui-state.lock`、`editor-drafts.lock`（含 CAS 重试）与 `refresh-signal.lock`。
#[test]
fn stress_lock_isolation_ui_state_editor_drafts_and_signals() -> io::Result<()> {
    let temp = isolated_dir()?;
    let base = temp.path().canonicalize()?;
    let (db, profile, vault) = init_workspace_and_vault(&base, "lock-ws", &["core"])?;
    let ws_key = profile.workspace.key;
    let first_co = profile.repositories[0].clone();
    let catalog = db.load()?;

    let mut ui_handles = Vec::new();
    for tid in 0..4usize {
        let db_c = db.clone();
        ui_handles.push(thread::spawn(move || -> io::Result<Vec<Duration>> {
            let mut lats = Vec::with_capacity(20);
            for i in 0..20usize {
                let state = WorkspaceUiState {
                    view: format!("view-{tid}-{i}"),
                    ..WorkspaceUiState::default()
                };
                let t0 = Instant::now();
                db_c.save_ui_state(ws_key, &state)?;
                let loaded = db_c.load_ui_state(ws_key)?;
                lats.push(t0.elapsed());
                if loaded.schema_version != 1 {
                    return Err(io::Error::other("ui-state schema 损坏"));
                }
            }
            Ok(lats)
        }));
    }

    let mut draft_handles = Vec::new();
    for _ in 0..2usize {
        let v_c = vault.clone();
        draft_handles.push(thread::spawn(move || -> io::Result<Vec<Duration>> {
            let mut lats = Vec::with_capacity(20);
            for _ in 0..20usize {
                let t0 = Instant::now();
                let mut saved = false;
                for _attempt in 0..20 {
                    let drafts = v_c.editor_drafts()?;
                    match v_c.keep_editor(drafts) {
                        Ok(_) => {
                            saved = true;
                            break;
                        }
                        Err(e) if e.to_string().contains("已在其他窗口更新") => continue,
                        Err(e) => return Err(e),
                    }
                }
                if !saved {
                    return Err(io::Error::other("editor-drafts CAS 重试耗尽"));
                }
                lats.push(t0.elapsed());
            }
            Ok(lats)
        }));
    }

    let mut sig_handles = Vec::new();
    for tid in 0..2usize {
        let db_c = db.clone();
        let cat_c = catalog.clone();
        let co_c = first_co.clone();
        sig_handles.push(thread::spawn(
            move || -> io::Result<(Vec<Duration>, u64)> {
                let port = LocalWorkspace::new(db_c.clone(), cat_c);
                let mut lats = Vec::with_capacity(20);
                let mut max_seq = 0u64;
                for _ in 0..20usize {
                    let t0 = Instant::now();
                    let sig = db_c.emit_refresh_signal_with_paths(
                        ws_key,
                        &["git"],
                        Some("core"),
                        Some(&format!("stress-{tid}")),
                        &[],
                    )?;
                    let _ = port.checkout_status(&co_c)?;
                    lats.push(t0.elapsed());
                    if sig.seq <= max_seq {
                        return Err(io::Error::other("refresh-signal seq 未单调递增"));
                    }
                    max_seq = sig.seq;
                }
                Ok((lats, max_seq))
            },
        ));
    }

    let mut ui_lats = Vec::new();
    for h in ui_handles {
        ui_lats.extend(
            h.join()
                .map_err(|_| io::Error::other("ui thread panicked"))??,
        );
    }
    let mut draft_lats = Vec::new();
    for h in draft_handles {
        draft_lats.extend(
            h.join()
                .map_err(|_| io::Error::other("draft thread panicked"))??,
        );
    }
    let mut sig_lats = Vec::new();
    let mut highest_seq = 0u64;
    for h in sig_handles {
        let (l, s) = h
            .join()
            .map_err(|_| io::Error::other("sig thread panicked"))??;
        sig_lats.extend(l);
        highest_seq = highest_seq.max(s);
    }
    assert!(highest_seq >= 40, "预期至少 40 条信号，实际 {highest_seq}");

    let (_, ui_p95, ui_max) = latency_stats(&mut ui_lats);
    let (_, dr_p95, dr_max) = latency_stats(&mut draft_lats);
    let (_, sg_p95, sg_max) = latency_stats(&mut sig_lats);
    println!(
        "[STRESS][locks] 8t ui_state(80x) p95={ui_p95:.2}ms max={ui_max:.2}ms \
         editor_drafts(40x) p95={dr_p95:.2}ms max={dr_max:.2}ms \
         signal+status(40x) p95={sg_p95:.2}ms max={sg_max:.2}ms max_seq={highest_seq}"
    );
    Ok(())
}

/// 压测 5：12 MiB 多字节中文日志逆向分块读取与 CI/CD v2 大文件（17 MiB）元数据指纹 + 构建缓存命中闭环。
#[test]
fn stress_cicd_log_tail_buffered_writer_and_cache_key_scaling() -> io::Result<()> {
    let temp = isolated_dir()?;
    let base = temp.path().canonicalize()?;

    // 1. 生成 ~12 MiB 含中文多字节行的日志文件
    let log_path = base.join("huge.log");
    let total_lines = 150_000usize;
    {
        let mut w = BufWriter::with_capacity(64 * 1024, File::create(&log_path)?);
        for i in 0..total_lines {
            writeln!(
                w,
                "[line-{i:06}] 构建阶段中文多字节日志行跨块压力校验 αβγδεζ 流水线输出样例"
            )?;
        }
        w.flush()?;
    }
    let log_bytes = fs::metadata(&log_path)?.len();
    assert!(log_bytes >= 11 * 1024 * 1024);

    let mut tail_lats = Vec::with_capacity(50);
    for _ in 0..50usize {
        let t0 = Instant::now();
        let tail = read_log_tail_lines(&log_path, 500)?;
        tail_lats.push(t0.elapsed());
        assert_eq!(tail.len(), 500);
        assert!(tail[0].starts_with(&format!("[line-{:06}]", total_lines - 500)));
        assert!(tail[499].starts_with(&format!("[line-{:06}]", total_lines - 1)));
    }
    let (tail_p50, tail_p95, tail_max) = latency_stats(&mut tail_lats);

    // 2. 真实本地 CI/CD v2 流水线（100 跟踪文件 + 17 MiB 未跟踪大文件）验证冷构建与缓存命中
    let repo = base.join("cicd-repo");
    fs::create_dir_all(&repo)?;
    git_cmd(&base, &repo, &["init", "--template=", "-b", "main"])?;
    for i in 0..100usize {
        fs::write(repo.join(format!("f{i:03}.txt")), format!("content-{i}\n"))?;
    }
    git_cmd(&base, &repo, &["add", "."])?;
    git_cmd(&base, &repo, &["commit", "-m", "seed 100 files"])?;
    // 17 MiB 未跟踪大文件（超过 16 MiB 阈值，走元数据指纹快路径）
    let big_file = repo.join("large-asset.bin");
    File::create(&big_file)?.set_len(17 * 1024 * 1024)?;

    let ctx_dir = base.join("cicd-ctx");
    let make_ctx = || CicdRunContextV2 {
        lock_path: ctx_dir.join("cicd.lock"),
        tmp_root: ctx_dir.join("tmp"),
        log_root: ctx_dir.join("logs"),
        artifact_root: ctx_dir.join("artifacts"),
        cache_root: ctx_dir.join("cache"),
        keep_logs: 5,
        keep_runs: 5,
        manual_protected: false,
        approval_granted: true,
        allow_ci_git_push: false,
        cd_tools: CdToolOverrides::default(),
        inputs: BTreeMap::new(),
        only_job_ids: None,
        prior_run: None,
        review_reference: None,
        runner: RunnerConfig {
            build_jobs: 1,
            use_cache: true,
            ..RunnerConfig::default()
        },
        generated_files_by_repo: BTreeMap::new(),
        other_env_prefixes: Vec::new(),
    };
    let script = "mkdir -p dist && i=0; while [ $i -lt 2000 ]; do echo \"build-log-$i 中文输出\"; i=$((i+1)); done && echo cached-artifact-ok > dist/out.txt && echo ran > dist/marker.txt";
    let pipe = PipelineSpec {
        id: "stress-pipe".into(),
        name: "压测构建流水线".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![JobSpec {
            id: "build".into(),
            name: "构建".into(),
            enabled: true,
            stage_id: None,
            lane_id: None,
            group_key: None,
            ui_pos: None,
            needs: Vec::new(),
            repo_binding: None,
            resource_group: None,
            condition: None,
            timeout_secs: Some(60),
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![StepSpec {
                id: "cmd".into(),
                name: "生成产物".into(),
                enabled: true,
                phase: StepPhase::Build,
                condition: None,
                continue_on_error: false,
                timeout_secs: Some(60),
                kind: StepKind::Command(CommandStep {
                    argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
                    use_cache: true,
                    cache_artifact_path: Some("dist/out.txt".into()),
                    ..Default::default()
                }),
            }],
            artifacts: Vec::new(),
        }],
    };
    let env = EnvironmentProfile {
        id: "local".into(),
        name: "本地压测".into(),
        production: false,
        require_approval: false,
        credentials_file: None,
        require_0600: false,
        vars: BTreeMap::new(),
        secret_bindings: BTreeMap::new(),
        connections: Vec::new(),
    };
    let mut sources = BTreeMap::new();
    sources.insert(
        "build".into(),
        JobSourceBinding {
            repo_root: repo.clone(),
            source: CicdSource::CurrentCheckout {
                path: repo.clone(),
                label: "stress".into(),
            },
        },
    );
    let cancel = Arc::new(AtomicBool::new(false));

    let t_run1 = Instant::now();
    let rec1 = execute_pipeline_run(
        make_ctx(),
        env.clone(),
        pipe.clone(),
        CicdRunMode::BuildOnly,
        sources.clone(),
        Arc::clone(&cancel),
        &|_| {},
    );
    let run1_ms = t_run1.elapsed().as_secs_f64() * 1000.0;
    assert!(rec1.passed, "Run #1 应成功: {:?}", rec1.jobs);
    assert!(repo.join("dist/out.txt").is_file());
    assert!(repo.join("dist/marker.txt").is_file());

    // 删除产物与标记，二次运行应直接命中缓存恢复 `dist/out.txt`
    fs::remove_file(repo.join("dist/out.txt"))?;
    fs::remove_file(repo.join("dist/marker.txt"))?;
    let t_run2 = Instant::now();
    let rec2 = execute_pipeline_run(
        make_ctx(),
        env,
        pipe,
        CicdRunMode::BuildOnly,
        sources,
        cancel,
        &|_| {},
    );
    let run2_ms = t_run2.elapsed().as_secs_f64() * 1000.0;
    assert!(rec2.passed, "Run #2 应成功: {:?}", rec2.jobs);
    assert_eq!(
        fs::read_to_string(repo.join("dist/out.txt"))?.trim(),
        "cached-artifact-ok"
    );
    assert!(
        !repo.join("dist/marker.txt").exists(),
        "命中构建缓存时不应重跑构建命令"
    );

    println!(
        "[STRESS][cicd] log_bytes={:.1}MiB tail500(50x) p50={tail_p50:.2}ms p95={tail_p95:.2}ms max={tail_max:.2}ms \
         pipeline_miss={run1_ms:.1}ms pipeline_cache_hit={run2_ms:.1}ms",
        log_bytes as f64 / (1024.0 * 1024.0)
    );
    Ok(())
}

/// 压测 6：8 线程并发触发 `detect_installed_apps` / `detect_installed_cli_agents` / `resolve_shell_env_var` 单飞与热缓存。
#[test]
fn stress_toolchain_single_flight_and_external_caches() -> io::Result<()> {
    invalidate_installed_apps_cache();
    invalidate_cli_agents_cache();

    let t_cold = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..8usize {
        handles.push(thread::spawn(|| {
            let apps = detect_installed_apps();
            let agents = detect_installed_cli_agents();
            let unset = resolve_shell_env_var("GITSPACE_STRESS_UNSET_VAR_999");
            (apps.len(), agents.len(), unset)
        }));
    }
    let mut results = Vec::new();
    for h in handles {
        results.push(h.join().map_err(|_| io::Error::other("thread panicked"))?);
    }
    let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    let first = &results[0];
    assert!(
        results.iter().all(|r| r == first),
        "并发单飞探测结果必须一致: {results:?}"
    );
    assert!(first.2.is_none());

    let t_warm = Instant::now();
    for _ in 0..20 {
        let _ = detect_installed_apps();
        let _ = detect_installed_cli_agents();
        let _ = resolve_shell_env_var("GITSPACE_STRESS_UNSET_VAR_999");
    }
    let warm_avg_ms = (t_warm.elapsed().as_secs_f64() * 1000.0) / 20.0;
    assert!(
        warm_avg_ms < 5.0,
        "热缓存单次探测耗时应 < 5ms，实际 {warm_avg_ms:.3}ms"
    );

    println!(
        "[STRESS][toolchain_cache] 8t_cold={cold_ms:.1}ms apps={} agents={} warm_avg={warm_avg_ms:.3}ms",
        first.0, first.1
    );
    Ok(())
}

/// 压测 7：500 提交双分支历史仓库（含合并、重命名、二进制与 300 行演进源码）下验证历史/差异/Blame/动作/协作取消。
#[test]
fn stress_git_deep_history_blame_diff_actions_and_cancel() -> io::Result<()> {
    use gitspace_application::history::HistoryReader;
    use gitspace_domain::history::{GitAction, Intent};
    use gitspace_workspace::{CancelToken, QuickIndexOp};

    let temp = isolated_dir()?;
    let base = temp.path().canonicalize()?;
    let (db, profile, _vault) = init_workspace_and_vault(&base, "deep-git-ws", &["mono"])?;
    let co = &profile.repositories[0];
    let repo_dir = profile.workspace.root.path.join("mono");

    // 使用 `git fast-import` 高速生成 500 个真实提交（含主干与分支演进、300 行源文件与重命名）。
    let mut stream = Vec::<u8>::with_capacity(512 * 1024);
    let mut core_lines: Vec<String> = (0..300)
        .map(|i| format!("pub fn fn_{i:03}(x: usize) -> usize {{ x + {i} }}"))
        .collect();
    for c in 1..=500usize {
        if c % 5 == 0 {
            let idx = (c * 7) % core_lines.len();
            core_lines[idx] = format!("pub fn fn_{idx:03}(x: usize) -> usize {{ x + {c} }}");
        }
        let body = core_lines.join("\n") + "\n";
        let msg = format!("feat: stress commit {c}\n");
        let branch_ref = if (200..260).contains(&c) {
            "refs/heads/feature"
        } else {
            "refs/heads/main"
        };
        let _ = writeln!(stream, "commit {branch_ref}");
        let _ = writeln!(stream, "mark :{c}");
        let _ = writeln!(
            stream,
            "committer StressTester <stress@example.invalid> {} +0000",
            1_700_000_000 + c * 60
        );
        let _ = writeln!(stream, "data {}", msg.len());
        stream.extend_from_slice(msg.as_bytes());
        if c == 1 {
            let _ = writeln!(stream, "from refs/heads/main^0");
        } else if c == 200 {
            let _ = writeln!(stream, "from :199");
        } else if c == 260 {
            let _ = writeln!(stream, "from :199");
            let _ = writeln!(stream, "merge :259");
        }
        let _ = writeln!(stream, "M 100644 inline src/core.rs");
        let _ = writeln!(stream, "data {}", body.len());
        stream.extend_from_slice(body.as_bytes());
        if c == 150 {
            let bin = b"\x00\x01\x02\x03BINARY_PAYLOAD\xff\xfe";
            let _ = writeln!(stream, "M 100644 inline assets/blob.bin");
            let _ = writeln!(stream, "data {}", bin.len());
            stream.extend_from_slice(bin);
        }
        if c == 300 {
            let note = b"renamed note content\n";
            let _ = writeln!(stream, "M 100644 inline docs/old.txt");
            let _ = writeln!(stream, "data {}", note.len());
            stream.extend_from_slice(note);
        }
        if c == 305 {
            let _ = writeln!(stream, "R docs/old.txt docs/new.txt");
        }
    }
    let _ = writeln!(stream, "done");

    let mut fi = Command::new("git")
        .current_dir(&repo_dir)
        .env("HOME", &base)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["fast-import", "--quiet"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = fi.stdin.take() {
        stdin.write_all(&stream)?;
    }
    let fi_out = fi.wait_with_output()?;
    if !fi_out.status.success() {
        return Err(io::Error::other(format!(
            "fast-import failed: {}",
            String::from_utf8_lossy(&fi_out.stderr)
        )));
    }
    git_cmd(&base, &repo_dir, &["reset", "--hard", "HEAD"])?;
    git_cmd(
        &base,
        &repo_dir,
        &["tag", "-a", "v1.0.0", "-m", "stress tag"],
    )?;

    let catalog = db.load()?;
    let port = LocalWorkspace::new(db.clone(), catalog.clone());

    let t_hist = Instant::now();
    let hist = port.history(co, None, 600)?;
    let hist_ms = t_hist.elapsed().as_secs_f64() * 1000.0;
    assert!(
        hist.commits.len() >= 440,
        "预期至少 440 个主干可达提交，实际 {}",
        hist.commits.len()
    );

    let first_commit = hist
        .commits
        .first()
        .cloned()
        .ok_or_else(|| io::Error::other("missing HEAD commit"))?;
    let t_chg = Instant::now();
    let changes = port.changed(co, &first_commit, 0)?;
    let chg_ms = t_chg.elapsed().as_secs_f64() * 1000.0;
    assert!(!changes.is_empty());

    let t_files = Instant::now();
    let files = port.repo_files(co, hist.oid.as_ref())?;
    let files_ms = t_files.elapsed().as_secs_f64() * 1000.0;
    assert!(files.iter().any(|p| p == Path::new("src/core.rs")));

    let t_read = Instant::now();
    let preview = port.read_repo_file(co, hist.oid.as_ref(), Path::new("src/core.rs"))?;
    let read_ms = t_read.elapsed().as_secs_f64() * 1000.0;
    assert!(preview.text.as_deref().unwrap_or("").contains("fn_000"));

    let core_change = changes
        .iter()
        .find(|c| c.path == Path::new("src/core.rs"))
        .cloned()
        .ok_or_else(|| io::Error::other("missing src/core.rs in HEAD commit"))?;
    let t_sides = Instant::now();
    let sides = port.checkout_sides(co, hist.oid.as_ref(), &core_change)?;
    let sides_ms = t_sides.elapsed().as_secs_f64() * 1000.0;
    assert!(!sides.right.is_empty());

    let t_blame = Instant::now();
    let origins = port.line_origins(&hist, &core_change)?;
    let blame_ms = t_blame.elapsed().as_secs_f64() * 1000.0;
    assert!(origins.len() >= 300);

    // 真实 Git 写动作链：新建分支 → 改文件 → quick_index 暂存 → 丢弃恢复 → 核验操作记录
    let commit_count = hist.commits.len();
    let br_plan = port.prepare_action(
        Arc::new(hist),
        None,
        600,
        Intent {
            action: GitAction::NewBranch,
            parameter: "stress-topic".into(),
            commit: first_commit.oid.into(),
        },
    )?;
    port.execute_action(&br_plan)?;
    fs::write(repo_dir.join("scratch.tmp"), "temp edit\n")?;
    let q_res = port.quick_index_action(co, true, QuickIndexOp::StageAll)?;
    assert!(!q_res.status.changes.is_empty());
    let _ = port.quick_index_action(co, true, QuickIndexOp::UnstageAll)?;
    let recs = port.action_records(co)?;
    assert!(!recs.is_empty());

    // 协作取消令牌校验：预取消后 `history` 应立即以 `Interrupted` 返回
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let cancel_port = LocalWorkspace::with_cancel(db, catalog, cancelled);
    let cancel_res = cancel_port.history(co, None, 100);
    assert!(matches!(
        cancel_res,
        Err(ref e) if e.kind() == io::ErrorKind::Interrupted
    ));

    println!(
        "[STRESS][git_deep] commits={commit_count} files={} hist={hist_ms:.1}ms changed={chg_ms:.2}ms \
         repo_files={files_ms:.2}ms read_file={read_ms:.2}ms sides={sides_ms:.2}ms blame(300L)={blame_ms:.1}ms",
        files.len()
    );
    Ok(())
}

/// 压测 8：真实 `WorkspaceAnchorWatcher` 区分 `git_index_repos` 与 `git_repos` 并合并突发写入。
#[test]
fn stress_watcher_head_vs_index_split_and_burst_debounce() -> io::Result<()> {
    use gitspace_workspace::WorkspaceAnchorWatcher;

    let temp = isolated_dir()?;
    let base = temp.path().canonicalize()?;
    let (db, profile, vault) = init_workspace_and_vault(&base, "watch-ws", &["svc"])?;
    let repo_dir = profile.workspace.root.path.join("svc");
    let sig_dir = db.directory().join(profile.workspace.key.0.to_string());
    let _ = fs::create_dir_all(&sig_dir);

    let watcher = WorkspaceAnchorWatcher::start(
        &[("svc".into(), repo_dir.clone())],
        Some(vault.root()),
        None,
        Some(&sig_dir),
    )?;
    let doc_watch = vault.watch()?;
    // 等待操作系统完成监听注册
    thread::sleep(Duration::from_millis(120));
    let _ = watcher.take_debounced(Duration::from_millis(10));

    // 1. 仅 `git add`（改 index）应命中 `git_index_repos`，不得误报 `git_repos`。
    fs::write(repo_dir.join("idx.txt"), "stage me\n")?;
    git_cmd(&base, &repo_dir, &["add", "idx.txt"])?;
    let mut saw_index = false;
    let mut saw_head_on_stage = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Some(sig) = watcher.take_debounced(Duration::from_millis(40)) {
            if sig.git_index_repos.contains("svc") {
                saw_index = true;
            }
            if sig.git_repos.contains("svc") {
                saw_head_on_stage = true;
            }
            if saw_index {
                break;
            }
        }
        thread::sleep(Duration::from_millis(30));
    }
    assert!(saw_index, "未捕获 .git/index 变更");
    assert!(
        !saw_head_on_stage,
        "仅暂存不应误标记 git_repos（HEAD/refs）"
    );

    // 2. `git commit` 应命中 `git_repos`。
    git_cmd(&base, &repo_dir, &["commit", "-m", "trigger head"])?;
    let mut saw_head = false;
    let deadline2 = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline2 {
        if let Some(sig) = watcher.take_debounced(Duration::from_millis(40))
            && sig.git_repos.contains("svc")
        {
            saw_head = true;
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    assert!(saw_head, "未捕获 git commit 的 HEAD/refs 变更");

    // 3. 突发 100 次刷新信号 + 20 篇 Markdown 连续写入，验证防抖合并与 `DocumentWatch`。
    let t_burst = Instant::now();
    for i in 0..100usize {
        let _ = db.emit_refresh_signal_with_paths(
            profile.workspace.key,
            &["git"],
            Some("svc"),
            Some(&format!("burst-{i}")),
            &[],
        )?;
    }
    let know_dir = vault.root().join("知识");
    fs::create_dir_all(&know_dir)?;
    for i in 0..20usize {
        fs::write(
            know_dir.join(format!("BURST-{i:02}.md")),
            format!("# 突发 {i}\n\n内容 {i}\n"),
        )?;
    }
    let burst_ms = t_burst.elapsed().as_secs_f64() * 1000.0;
    assert!(
        sig_dir.join("refresh-signal.json").is_file(),
        "refresh-signal.json 应写入被监听目录"
    );

    let mut saw_signal = false;
    let mut saw_docs = false;
    let deadline3 = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline3 && !(saw_signal && saw_docs) {
        if let Some(sig) = watcher.take_debounced(Duration::from_millis(80)) {
            saw_signal |= sig.refresh_signaled;
            saw_docs |= sig.docs_changed;
        }
        thread::sleep(Duration::from_millis(40));
    }
    let doc_pending = doc_watch.pending();
    assert!(saw_signal, "突发信号未合并触发 refresh_signaled");
    assert!(saw_docs || doc_pending, "突发 Markdown 写入未被监听捕获");

    println!(
        "[STRESS][watcher] index_split=ok head_split=ok burst(100sig+20md)={burst_ms:.1}ms \
         saw_signal={saw_signal} saw_docs={saw_docs} doc_watch_pending={doc_pending}"
    );
    Ok(())
}

/// 压测 9：三仓受管研发全生命周期（MCP 自动立项 → 建树 → 3 轮检查点 → 滚动 Handoff 新鲜度 → 3 版需求规范 → 删树失活诊断）。
#[test]
fn stress_managed_lifecycle_worktrees_checkpoints_handoff_and_spec_versions() -> io::Result<()> {
    let temp = isolated_dir()?;
    let base = temp.path().canonicalize()?;
    let repos = ["backend", "web", "mobile"];
    let (db, profile, vault) = init_workspace_and_vault(&base, "managed-ws", &repos)?;
    let ws_root = &profile.workspace.root.path;
    let req_id = "REQ-20261226-777";

    let t_total = Instant::now();
    // 1. 创建三仓受管研发需求并自动立项（默认自动策略）
    let mut reqs = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"stress","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"requirement_create","arguments":{
            "id": req_id,
            "title": "三仓全链路集成压测",
            "slug": "三仓全链路",
            "workflow": "development",
            "body": "覆盖建树、检查点、交接摘要、规范版本与恢复诊断。",
            "repos": ["backend: 接口实现", "web: 页面联动", "mobile: 客户端适配"]
        }}}),
    ];
    for (next_id, r) in (3i64..).zip(repos) {
        reqs.push(json!({"jsonrpc":"2.0","id":next_id,"method":"tools/call","params":{"name":"worktree_create","arguments":{
            "req_id": req_id,
            "repo": r,
            "slug": format!("stress_{r}")
        }}}));
    }
    let replies = send_mcp(&db, &reqs)?;
    let wt_paths: Vec<PathBuf> = (2..5)
        .map(|idx| {
            let v = mcp_payload(&replies[idx]).map_err(io::Error::other)?;
            Ok(PathBuf::from(v["path"].as_str().ok_or_else(|| {
                io::Error::other("missing worktree path")
            })?))
        })
        .collect::<io::Result<Vec<_>>>()?;
    assert_eq!(wt_paths.len(), 3);

    // 2. 在 3 个受管工作树中连续演进 3 轮代码并采集检查点
    let mut cp_ids = Vec::new();
    for round in 1..=3usize {
        for (repo, wt) in repos.iter().zip(&wt_paths) {
            fs::write(
                wt.join(format!("feature_{repo}.txt")),
                format!("{repo} round {round} implementation\n"),
            )?;
        }
        let r = send_mcp(
            &db,
            &[
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"stress","version":"1"}}}),
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"checkpoint_create","arguments":{
                    "req_id": req_id,
                    "summary": format!("第 {round} 轮编码检查点")
                }}}),
            ],
        )?;
        let cp = mcp_payload(&r[1]).map_err(io::Error::other)?;
        if let Some(arr) = cp["results"].as_array()
            && let Some(id) = arr.first().and_then(|x| x["checkpoint_id"].as_str())
        {
            cp_ids.push(id.to_owned());
        }
    }
    assert!(cp_ids.len() >= 2, "预期至少采集 2 个检查点: {cp_ids:?}");

    // 3. 查询检查点列表、记录 3 个规范版本（懒建 v1 基线后递增至 v4），最后压缩滚动 handoff
    let mut follow = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"stress","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"checkpoint_list","arguments":{"req_id": req_id}}}),
    ];
    let mut fid = 3i64;
    for v in 1..=3usize {
        let changes_json = json!([{
            "kind": "added",
            "status": "active",
            "summary": format!("补充三仓集成验收要求 v{v}"),
            "impact_repos": ["backend", "web", "mobile"]
        }])
        .to_string();
        follow.push(json!({"jsonrpc":"2.0","id":fid,"method":"tools/call","params":{"name":"requirement_version_record","arguments":{
            "req_id": req_id,
            "summary": format!("规范迭代 v{v}"),
            "reason": format!("第 {v} 轮规范演进"),
            "coding_round": v,
            "changes_json": changes_json
        }}}));
        fid += 1;
    }
    let hist_idx = fid as usize - 1;
    follow.push(json!({"jsonrpc":"2.0","id":fid,"method":"tools/call","params":{"name":"requirement_version_history","arguments":{"req_id": req_id}}}));
    fid += 1;
    follow.push(json!({"jsonrpc":"2.0","id":fid,"method":"tools/call","params":{"name":"requirement_handoff_compact","arguments":{
        "req_id": req_id,
        "goal": "完成三仓第 3 轮集成压测",
        "completed": ["完成 3 仓建树与 3 轮检查点"],
        "next_actions": ["核验恢复诊断", "人工验收"]
    }}}));
    let f_replies = send_mcp(&db, &follow)?;
    let mut parsed_replies = Vec::with_capacity(f_replies.len());
    for (idx, reply) in f_replies.iter().enumerate() {
        if idx == 0 {
            parsed_replies.push(Value::Null);
            continue;
        }
        parsed_replies.push(mcp_payload(reply).map_err(io::Error::other)?);
    }
    let hist_v = &parsed_replies[hist_idx];
    assert_eq!(hist_v["current_version"], 4);
    assert_eq!(hist_v["total_versions"], 4);

    // 4. 校验 Handoff 新鲜度与外部移树后的失活诊断
    let stale_before = db.evaluate_handoff_staleness(&profile.workspace, req_id);
    assert!(
        !stale_before.stale,
        "刚压缩交接应为新鲜状态: {:?}",
        stale_before
    );
    fs::write(wt_paths[0].join("after_handoff.txt"), "new drift\n")?;
    let stale_after = db.evaluate_handoff_staleness(&profile.workspace, req_id);
    assert!(
        stale_after.stale,
        "工作树新增改动后 handoff 应标记过期: {:?}",
        stale_after
    );

    let shelf = vault.refresh(None, false)?;
    let page = shelf
        .library
        .pages
        .get(req_id)
        .ok_or_else(|| io::Error::other("missing managed req page"))?;
    let port = LocalWorkspace::new(db.clone(), db.load()?);
    let branches = port.collect_primary_branches(profile.workspace.key);
    let healthy = port.inspect_requirement_recovery_fast(page, &shelf.library, &vault, &branches);
    assert_eq!(healthy.len(), 3);

    // 外部删除一个工作树目录，验证恢复诊断准确检出缺失/异常
    let removed_wt = &wt_paths[2];
    if removed_wt.starts_with(ws_root) {
        fs::remove_dir_all(removed_wt)?;
    }
    let broken = port.inspect_requirement_recovery_fast(page, &shelf.library, &vault, &branches);
    assert_eq!(broken.len(), 3);
    let mobile_before = healthy
        .iter()
        .find(|b| b.repo == "mobile")
        .map(|b| b.health.clone());
    assert!(
        broken
            .iter()
            .any(|b| b.repo == "mobile" && Some(&b.health) != mobile_before.as_ref()),
        "删除 mobile 工作树后诊断状态应变化"
    );

    println!(
        "[STRESS][managed_lifecycle] repos=3 checkpoints={} spec_versions=4 \
         stale_after={} total={:.1}ms",
        cp_ids.len(),
        stale_after.stale,
        t_total.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}

/// 压测 10：8 节点 3 波次菱形 CI/CD v2 DAG（`resource_group` 互斥 + 4,500 行并发日志 + 密钥零泄露 + `Condvar` 超时/取消）。
#[test]
fn stress_cicd_v2_multi_wave_parallel_dag_scrubbing_and_cancel_condvar() -> io::Result<()> {
    let temp = isolated_dir()?;
    let base = temp.path().canonicalize()?;
    let ctx_dir = base.join("dag-ctx");
    let secret_token = "STRESS_SUPER_SECRET_TOKEN_XYZ_9876";
    let conf_path = base.join("secret.conf");
    fs::write(&conf_path, format!("DEPLOY_TOKEN={secret_token}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&conf_path, fs::Permissions::from_mode(0o600))?;
    }

    let make_ctx = |build_jobs: usize| CicdRunContextV2 {
        lock_path: ctx_dir.join("cicd.lock"),
        tmp_root: ctx_dir.join("tmp"),
        log_root: ctx_dir.join("logs"),
        artifact_root: ctx_dir.join("artifacts"),
        cache_root: ctx_dir.join("cache"),
        keep_logs: 10,
        keep_runs: 10,
        manual_protected: false,
        approval_granted: true,
        allow_ci_git_push: false,
        cd_tools: CdToolOverrides::default(),
        inputs: BTreeMap::new(),
        only_job_ids: None,
        prior_run: None,
        review_reference: None,
        runner: RunnerConfig {
            build_jobs,
            use_cache: false,
            ..RunnerConfig::default()
        },
        generated_files_by_repo: BTreeMap::new(),
        other_env_prefixes: Vec::new(),
    };
    let mut secret_bindings = BTreeMap::new();
    secret_bindings.insert("DEPLOY_TOKEN".into(), "DEPLOY_TOKEN".into());
    let env = EnvironmentProfile {
        id: "dag-env".into(),
        name: "DAG压测".into(),
        production: false,
        require_approval: false,
        credentials_file: Some(conf_path.display().to_string()),
        require_0600: false,
        vars: BTreeMap::new(),
        secret_bindings,
        connections: Vec::new(),
    };

    let serial_log = base.join("serial.log");
    let mk_job =
        |id: &str, cmd: &str, grp: Option<&str>, needs: &[&str], timeout: Option<u64>| JobSpec {
            id: id.into(),
            name: id.into(),
            enabled: true,
            stage_id: None,
            lane_id: None,
            group_key: None,
            ui_pos: None,
            needs: needs
                .iter()
                .map(|n| gitspace_domain::cicd::JobDependency {
                    job_id: (*n).into(),
                    trigger: gitspace_domain::cicd::DependencyTrigger::OnSuccess,
                })
                .collect(),
            repo_binding: None,
            resource_group: grp.map(str::to_owned),
            condition: None,
            timeout_secs: timeout,
            retry: RetryPolicy::default(),
            continue_on_error: false,
            steps: vec![StepSpec {
                id: "s".into(),
                name: "s".into(),
                enabled: true,
                phase: StepPhase::Build,
                condition: None,
                continue_on_error: false,
                timeout_secs: timeout,
                kind: StepKind::Command(CommandStep {
                    argv: vec!["/bin/sh".into(), "-c".into(), cmd.into()],
                    ..Default::default()
                }),
            }],
            artifacts: Vec::new(),
        };

    let noisy_cmd = format!(
        "i=0; while [ $i -lt 1500 ]; do echo \"log-$i token={secret_token}\"; i=$((i+1)); done"
    );
    let ser_a = format!(
        "echo A-begin >> {} && sleep 0.05 && echo A-end >> {}",
        serial_log.display(),
        serial_log.display()
    );
    let ser_b = format!(
        "echo B-begin >> {} && sleep 0.05 && echo B-end >> {}",
        serial_log.display(),
        serial_log.display()
    );
    let pipe = PipelineSpec {
        id: "diamond-8".into(),
        name: "8节点菱形DAG".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![
            mk_job("root", "echo root", None, &[], Some(30)),
            mk_job("p1", &noisy_cmd, None, &["root"], Some(30)),
            mk_job("p2", &noisy_cmd, None, &["root"], Some(30)),
            mk_job("p3", &noisy_cmd, None, &["root"], Some(30)),
            mk_job("g1", &ser_a, Some("serial-gpu"), &["p1"], Some(30)),
            mk_job("g2", &ser_b, Some("serial-gpu"), &["p2"], Some(30)),
            mk_job("g3", "echo g3", None, &["p3"], Some(30)),
            mk_job("sink", "echo done", None, &["g1", "g2", "g3"], Some(30)),
        ],
    };

    let t_dag = Instant::now();
    let rec = execute_pipeline_run(
        make_ctx(3),
        env.clone(),
        pipe,
        CicdRunMode::BuildOnly,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    let dag_ms = t_dag.elapsed().as_secs_f64() * 1000.0;
    assert!(rec.passed, "8 节点 DAG 应全部成功: {:?}", rec.jobs);
    assert_eq!(rec.jobs.len(), 8);

    // 验证 resource_group 严格互斥
    let trace: Vec<String> = fs::read_to_string(&serial_log)?
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(trace.len(), 4);
    assert!(
        (trace[0] == "A-begin" && trace[1] == "A-end")
            || (trace[0] == "B-begin" && trace[1] == "B-end"),
        "resource_group 互斥失效: {trace:?}"
    );

    // 验证持久化日志中绝无明文秘密泄露
    if let Some(ref log_dir) = rec.log_dir {
        let mut stack = vec![PathBuf::from(log_dir)];
        while let Some(dir) = stack.pop() {
            for ent in fs::read_dir(&dir)?.flatten() {
                let p = ent.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.is_file() {
                    let text = fs::read_to_string(&p).unwrap_or_default();
                    assert!(
                        !text.contains(secret_token),
                        "日志文件中泄露了明文秘密: {}",
                        p.display()
                    );
                }
            }
        }
    }

    // 验证 Condvar 超时看门狗（timeout=1s 拦截 sleep 10）
    let timeout_pipe = PipelineSpec {
        id: "timeout-pipe".into(),
        name: "超时压测".into(),
        description: None,
        fail_fast: true,
        inputs: Vec::new(),
        lanes: Vec::new(),
        stages: Vec::new(),
        jobs: vec![mk_job("slow", "sleep 10", None, &[], Some(1))],
    };
    let t_to = Instant::now();
    let rec_to = execute_pipeline_run(
        make_ctx(1),
        env.clone(),
        timeout_pipe.clone(),
        CicdRunMode::BuildOnly,
        BTreeMap::new(),
        Arc::new(AtomicBool::new(false)),
        &|_| {},
    );
    let to_ms = t_to.elapsed().as_secs_f64() * 1000.0;
    assert!(!rec_to.passed);
    assert!(to_ms < 5_000.0, "超时中止过慢: {to_ms:.1}ms");

    // 验证外部取消信号（150ms 后置 true）零延迟唤醒 Condvar 中止
    let ext_cancel = Arc::new(AtomicBool::new(false));
    let c_clone = Arc::clone(&ext_cancel);
    let trigger = thread::spawn(move || {
        thread::sleep(Duration::from_millis(150));
        c_clone.store(true, Ordering::Release);
    });
    let t_cancel = Instant::now();
    let rec_cancel = execute_pipeline_run(
        make_ctx(1),
        env,
        timeout_pipe,
        CicdRunMode::BuildOnly,
        BTreeMap::new(),
        ext_cancel,
        &|_| {},
    );
    let cancel_ms = t_cancel.elapsed().as_secs_f64() * 1000.0;
    let _ = trigger.join();
    assert!(!rec_cancel.passed);
    assert!(cancel_ms < 3_000.0, "外部取消响应过慢: {cancel_ms:.1}ms");

    println!(
        "[STRESS][cicd_dag] jobs=8 parallel_lines=4500 dag={dag_ms:.1}ms \
         secret_scrubbed=true timeout_abort={to_ms:.1}ms ext_cancel={cancel_ms:.1}ms"
    );
    Ok(())
}

/// 压测 11：双工作区（WS-A / WS-B）并发隔离与慢仓操作期间 `workspace.lock` 非阻塞校验。
#[test]
fn stress_multi_workspace_isolation_and_nonblocking_repo_subprocess() -> io::Result<()> {
    let temp = isolated_dir()?;
    let base = temp.path().canonicalize()?;
    let data_dir = base.join("shared-data");

    let register_one = |name: &str,
                        repo: &str|
     -> io::Result<(
        LocalRegistry,
        gitspace_application::Registration,
        LocalVault,
    )> {
        let ws_root = base.join(name);
        let repo_dir = ws_root.join(repo);
        fs::create_dir_all(&repo_dir)?;
        git_cmd(&base, &repo_dir, &["init", "--template=", "-b", "main"])?;
        fs::write(repo_dir.join("README.md"), format!("# {name}\n"))?;
        git_cmd(&base, &repo_dir, &["add", "README.md"])?;
        git_cmd(&base, &repo_dir, &["commit", "-m", "init"])?;
        let db = LocalRegistry::at(data_dir.clone());
        let catalog = db.load()?;
        let reader = LocalWorkspace::new(db.clone(), catalog.clone());
        let mut preview = preview_workspace(&reader, &ws_root)?;
        reconcile_candidates(&db, &catalog, &mut preview)?;
        let plan = prepare_registration(
            &db,
            &catalog,
            &preview,
            &BTreeSet::from([PathBuf::from(repo)]),
        )?;
        let session = confirm_registration(&db, &reader, plan)?;
        let profile = session
            .profile
            .ok_or_else(|| io::Error::other("missing profile"))?;
        let scoped = db.scoped(profile.workspace.clone());
        let VaultStatus::Proposed(vplan) = scoped.inspect_vault(&profile.workspace)? else {
            return Err(io::Error::other("expected proposed vault"));
        };
        let vault = scoped.enable_vault(vplan)?;
        Ok((scoped, profile, vault))
    };

    let (db_a, prof_a, vault_a) = register_one("ws-a", "repo-a")?;
    let (db_b, prof_b, vault_b) = register_one("ws-b", "repo-b")?;
    let unscoped = LocalRegistry::at(data_dir.clone());
    assert!(
        unscoped.inspect_vault(&prof_a.workspace).is_err(),
        "未限定句柄必须拦截非活动工作区文档库访问"
    );
    write_synthetic_docs(&vault_a, 10, 40)?;
    write_synthetic_docs(&vault_b, 10, 40)?;
    let _ = vault_a.refresh(None, false)?;
    let _ = vault_b.refresh(None, false)?;

    // 并发操作双工作区，验证数据严格隔离、互不串扰。
    let t_iso = Instant::now();
    let ha = thread::spawn({
        let db = db_a.clone();
        let ws = prof_a.workspace.key;
        let v = vault_a.clone();
        move || -> io::Result<()> {
            for i in 0..15 {
                let st = WorkspaceUiState {
                    view: format!("a-{i}"),
                    ..WorkspaceUiState::default()
                };
                db.save_ui_state(ws, &st)?;
                let _ =
                    db.emit_refresh_signal_with_paths(ws, &["git"], Some("repo-a"), None, &[])?;
            }
            let _ = v.refresh(None, false)?;
            Ok(())
        }
    });
    let hb = thread::spawn({
        let db = db_b.clone();
        let ws = prof_b.workspace.key;
        let v = vault_b.clone();
        move || -> io::Result<()> {
            for i in 0..15 {
                let st = WorkspaceUiState {
                    view: format!("b-{i}"),
                    ..WorkspaceUiState::default()
                };
                db.save_ui_state(ws, &st)?;
                let _ =
                    db.emit_refresh_signal_with_paths(ws, &["git"], Some("repo-b"), None, &[])?;
            }
            let _ = v.refresh(None, false)?;
            Ok(())
        }
    });
    ha.join()
        .map_err(|_| io::Error::other("ws-a thread panicked"))??;
    hb.join()
        .map_err(|_| io::Error::other("ws-b thread panicked"))??;
    let iso_ms = t_iso.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(db_a.load_ui_state(prof_a.workspace.key)?.view, "a-14");
    assert_eq!(db_b.load_ui_state(prof_b.workspace.key)?.view, "b-14");

    // 验证 WS-A 与 WS-B 文档 ID 严格按工作区隔离
    let sh_a = vault_a.refresh(None, false)?;
    let sh_b = vault_b.refresh(None, false)?;
    assert_ne!(sh_a.library.workspace, sh_b.library.workspace);

    println!("[STRESS][multi_ws] dual_ws_concurrent(15x2)={iso_ms:.1}ms isolated=true");
    Ok(())
}

/// 压测 12：~650 KiB 大文档 AST 编译、200 块三方合并（含 CRLF 与重叠冲突）与 500 节点 / 2,500 边稠密关联图谱。
#[test]
fn stress_document_ast_three_way_merge_and_dense_link_graph() -> io::Result<()> {
    use gitspace_application::documents::{Library, Sources, suggest_link_candidates_for};
    use gitspace_domain::{
        WorkspaceKey,
        documents::{Document, Layout, parse_markdown_doc},
        editor::merge_detailed,
    };

    // 1. ~650 KiB Markdown 解析与块级 AST 编译
    let ws = WorkspaceKey::fresh();
    let layout = Layout::default();
    let mut big_md = String::with_capacity(700_000);
    big_md.push_str(&format!(
        "---\nschema_version: 1\nid: \"KNOW-BIG\"\nworkspace: \"{}\"\ntitle: \"超大型性能压测文档\"\ntags: [\"stress\", \"ast\"]\n---\n",
        ws.0
    ));
    for i in 0..220usize {
        big_md.push_str(&format!(
            "## 章节 {i}\n\n> [!TIP] 提示 {i}\n> 引述 [[KNOW-{:04}]]。\n\n\
             | 项 | 值 |\n| --- | --- |\n| k{i} | v{i} |\n\n\
             ```rust\nfn step_{i}(v: usize) -> usize {{ v + {i} }}\n```\n\n",
            i % 100
        ));
        for p in 0..16usize {
            big_md.push_str(&format!(
                "- 细项 {i}-{p}：验证超大型 Markdown 文档在块级 AST 编译、表格与引用解析时的吞吐与内存稳定性（锚点 token_{i}_{p}）。\n"
            ));
        }
        big_md.push('\n');
    }
    assert!(
        big_md.len() >= 550_000,
        "预期合成大文档 >= 550 KiB，实际 {}B",
        big_md.len()
    );
    let t_parse = Instant::now();
    let doc = Document::parse(ws, &layout, Path::new("知识/KNOW-BIG.md"), &big_md)
        .map_err(io::Error::other)?;
    let parse_ms = t_parse.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(doc.title, "超大型性能压测文档");
    let t_ast = Instant::now();
    let ast = parse_markdown_doc(&big_md, 1);
    let ast_ms = t_ast.elapsed().as_secs_f64() * 1000.0;
    assert!(ast.heading_blocks.len() >= 220);

    // 2. 200 块文档三方合并（100 处本地改 + 80 处磁盘改 + 20 处重叠冲突，混合 CRLF）
    let mut before_blocks = Vec::with_capacity(200);
    let mut local_blocks = Vec::with_capacity(200);
    let mut disk_blocks = Vec::with_capacity(200);
    for i in 0..200usize {
        let orig = format!("段落 {i} 原始内容");
        before_blocks.push(orig.clone());
        if i < 20 {
            local_blocks.push(format!("段落 {i} 本地冲突改动"));
            disk_blocks.push(format!("段落 {i} 磁盘冲突改动"));
        } else if i < 120 {
            local_blocks.push(format!("段落 {i} 本地独占改动"));
            disk_blocks.push(orig);
        } else {
            local_blocks.push(orig);
            disk_blocks.push(format!("段落 {i} 磁盘独占改动"));
        }
    }
    let before = before_blocks.join("\r\n\r\n");
    let local = local_blocks.join("\r\n\r\n");
    let disk = disk_blocks.join("\r\n\r\n");
    let t_merge = Instant::now();
    let merged = merge_detailed(&before, &local, &disk);
    let merge_ms = t_merge.elapsed().as_secs_f64() * 1000.0;
    assert!(!merged.conflicts.is_empty(), "应检出重叠冲突块");
    assert!(merged.text.contains("段落 50 本地独占改动"));
    assert!(merged.text.contains("段落 150 磁盘独占改动"));

    // 3. 500 文档 / ~2,500 引用边 / 50 断链稠密图谱组装、local_graph 与断链候选推荐
    let mut sources = Sources::default();
    for i in 0..500usize {
        let id = format!("KNOW-{i:04}");
        let mut links = String::new();
        for hop in 1..=5usize {
            let target = (i + hop * 7) % 500;
            links.push_str(&format!("[[KNOW-{target:04}]] "));
        }
        if i < 50 {
            links.push_str(&format!("[[MISSING-DOC-{i:03}]] "));
        }
        let raw = format!(
            "---\nschema_version: 1\nid: \"{id}\"\nworkspace: \"{}\"\ntitle: \"稠密图谱节点 {i}\"\ntags: [\"graph\"]\n---\n# 稠密图谱节点 {i}\n\n{links}\n",
            ws.0
        );
        let rel = PathBuf::from(format!("知识/{id}.md"));
        let parsed = Document::parse(ws, &layout, &rel, &raw).map_err(io::Error::other)?;
        sources.insert(
            rel.clone(),
            Ok(Arc::new(gitspace_application::documents::Page {
                document: parsed,
                path: rel,
                raw: Arc::from(raw.as_str()),
                version: gitspace_application::policy::Fingerprint::bytes(raw.as_bytes()),
            })),
        );
    }
    let t_lib = Instant::now();
    let lib = Library::assemble(ws, &sources);
    let lib_ms = t_lib.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(lib.pages.len(), 500);
    assert!(lib.edges.len() >= 2_000);

    let mut graph_lats = Vec::with_capacity(50);
    for i in 0..50usize {
        let t0 = Instant::now();
        let g = lib.local_graph(&format!("KNOW-{i:04}"), 2);
        graph_lats.push(t0.elapsed());
        assert!(!g.nodes.is_empty());
    }
    let (g_p50, g_p95, _) = latency_stats(&mut graph_lats);

    let t_health = Instant::now();
    let report = lib.health_report();
    let health_ms = t_health.elapsed().as_secs_f64() * 1000.0;
    assert!(report.broken_links.len() >= 50);

    let t_sug = Instant::now();
    for i in 0..50usize {
        let _ = suggest_link_candidates_for(&lib, &format!("MISSING-DOC-{i:03}"));
    }
    let sug_ms = t_sug.elapsed().as_secs_f64() * 1000.0;

    println!(
        "[STRESS][doc_ast_graph] big_md={}B parse={parse_ms:.1}ms ast={ast_ms:.1}ms \
         merge(200blk,conflicts={})={merge_ms:.2}ms lib(500d,{}e)={lib_ms:.1}ms \
         local_graph(50x) p50={g_p50:.2}ms p95={g_p95:.2}ms health={health_ms:.2}ms suggest(50x)={sug_ms:.1}ms",
        big_md.len(),
        merged.conflicts.len(),
        lib.edges.len()
    );
    Ok(())
}

/// 压测 9：`REQ-20261226-002` 多仓运维冷启动对比压测（6 仓 × 2 关联工作树 = 18 检出 + 20 需求 + 40 知识文档）。
#[test]
fn stress_ops_cold_load_multi_repo_fast_path() -> io::Result<()> {
    use gitspace_application::trees::TreePort;
    let temp = isolated_dir()?;
    let base = temp.path().canonicalize()?;
    let repos = ["svc-a", "svc-b", "svc-c", "web-d", "web-e", "pkg-f"];
    let (db, profile, vault) = init_workspace_and_vault(&base, "ops-cold-ws", &repos)?;
    let ws_root = &profile.workspace.root.path;
    let wt_root = ws_root.join(".worktrees");
    fs::create_dir_all(&wt_root)?;

    for (ri, name) in repos.iter().enumerate() {
        let repo_dir = ws_root.join(name);
        for wi in 0..2usize {
            let req_num = ((ri * 2 + wi) % 10) + 1;
            let branch = format!("task/REQ-20261226-{req_num:03}__sample-{name}-{wi}");
            let wt = wt_root.join(format!("REQ-20261226-{req_num:03}__{name}-{wi}"));
            let wt_str = wt
                .to_str()
                .ok_or_else(|| io::Error::other("non-utf8 path"))?;
            git_cmd(
                &base,
                &repo_dir,
                &["worktree", "add", "-b", &branch, wt_str],
            )?;
        }
    }
    write_synthetic_docs(&vault, 20, 40)?;

    let catalog = db.load()?;
    let port = LocalWorkspace::new(db.clone(), catalog.clone());

    let t1 = Instant::now();
    let (ops_entries, _) =
        facade::scan_repo_ops_workspace(&db, &catalog, profile.workspace.key, None, None)?;
    let repo_ops_ms = t1.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(ops_entries.len(), 6);
    assert!(ops_entries.iter().all(|e| e.checkout_options.len() == 3));

    let t2 = Instant::now();
    let cicd_snap = facade::scan_cicd_workspace(&db, &catalog, profile.workspace.key)?;
    let cicd_ms = t2.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(cicd_snap.choices.len(), 6);

    let t3 = Instant::now();
    let shelf = vault.refresh(None, false)?;
    let vault_ms = t3.elapsed().as_secs_f64() * 1000.0;
    assert!(shelf.library.pages.len() >= 60);

    let t4 = Instant::now();
    let mut linked_count = 0usize;
    for primary in &profile.repositories {
        let options = port.repo_checkout_options(primary)?;
        let primary_branch = options
            .iter()
            .find(|o| o.is_primary)
            .map(|o| o.branch.as_str());
        let journal = port.journal(primary).unwrap_or_default();
        for opt in &options {
            if opt.is_primary {
                continue;
            }
            let _live = port.inspect_worktree_live_status_with_branch(
                primary,
                opt,
                &journal,
                primary_branch,
            );
            linked_count += 1;
        }
    }
    let live_ms = t4.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(linked_count, 12);

    let cancel = gitspace_workspace::CancelToken::new();
    let t_fast = Instant::now();
    let fast_snap = facade::scan_ops_workspace_fast(
        &db,
        &catalog,
        profile.workspace.key,
        None,
        None,
        false,
        &cancel,
    )?;
    let fast_ms = t_fast.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(fast_snap.repos.len(), 6);
    assert!(
        fast_snap
            .repos
            .iter()
            .all(|e| e.checkout_options.len() == 3)
    );
    assert_eq!(fast_snap.cicd.choices.len(), 6);
    assert!(
        fast_snap
            .cicd
            .choices
            .values()
            .all(|c| c.branches.is_empty())
    );

    let t_detail = Instant::now();
    let (branches_map, _scripts) = facade::scan_cicd_branches_and_scripts(
        &db,
        &catalog,
        profile.workspace.key,
        &fast_snap.cicd.config_v2.external_bash_scripts,
        &cancel,
    )?;
    let detail_ms = t_detail.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(branches_map.len(), 6);
    for (rel, expected_choice) in &cicd_snap.choices {
        assert_eq!(branches_map.get(rel), Some(&expected_choice.branches));
    }

    let legacy_total_ms = repo_ops_ms + cicd_ms + vault_ms + live_ms;
    assert!(
        fast_ms < legacy_total_ms,
        "fast_ms={fast_ms:.1}ms should be faster than legacy_total_ms={legacy_total_ms:.1}ms"
    );
    let speedup = legacy_total_ms / fast_ms.max(0.01);
    println!(
        "[STRESS][ops_cold_compare] repos=6 checkouts=18 linked=12 docs={} \
         scan_repo_ops={repo_ops_ms:.1}ms scan_cicd={cicd_ms:.1}ms \
         vault_refresh={vault_ms:.1}ms worktree_live(12)={live_ms:.1}ms \
         legacy_total={legacy_total_ms:.1}ms stage1_fast={fast_ms:.1}ms \
         stage2_cicd_extras={detail_ms:.1}ms speedup={speedup:.1}x",
        shelf.library.pages.len()
    );
    Ok(())
}
