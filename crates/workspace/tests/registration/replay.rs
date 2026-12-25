//! M4.4 人工授权后方可运行。使用实际登记、受管 Git、原生 MCP 传输与条件发布。
use super::*;
use gitspace_application::{
    Registration, WorkspaceRef,
    delivery::{self, DeliveryPort, Event},
    documents::Page,
    history::HistoryReader,
    review::{self, Edit},
    trees::{self, Step},
    work::{Proposal, TaskInput, confirm_work, prepare_work},
};
use gitspace_domain::{
    delivery::{ResultKind, Status, Track},
    documents::Workflow,
    history::{GitAction, Intent, Side},
    review::{NoteState, Selection},
};
use gitspace_workspace::{
    LocalVault,
    mcp::{Server, relay},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    sync::Arc,
    thread,
    time::Duration,
};
use uuid::Uuid;

const REPOS: [&str; 3] = ["alpha", "beta", "gamma"];
const FILE: &str = "module.txt";

/// 失败时不展示令牌和原始请求。
fn missing() -> io::Error {
    io::Error::other("隔离复演缺少预期对象或响应")
}

/// 本机协议客户。使用真实转发器和 Unix 套接字对，避免读取用户的默认登记目录。
struct Client {
    input: UnixStream,
    output: BufReader<UnixStream>,
    task: thread::JoinHandle<io::Result<()>>,
    context: Value,
}
impl Client {
    /// 从桌面发放的配置建立实际授权，转发器不接受硬编码上下文。
    fn connect(db: &LocalRegistry, s: &Server) -> io::Result<Self> {
        let config: Value = serde_json::from_str(&s.config()?)?;
        let item = &config["mcpServers"]["gitspace"];
        let grant = serde_json::from_value(item["args"][1].clone())?;
        let token = serde_json::from_value(item["env"]["GITSPACE_MCP_TOKEN"].clone())?;
        let (input, peer) = UnixStream::pair()?;
        input.set_read_timeout(Some(Duration::from_secs(60)))?;
        let output = BufReader::new(input.try_clone()?);
        let db = db.clone();
        let task = thread::spawn(move || {
            relay(&db, grant, token, BufReader::new(peer.try_clone()?), peer)
        });
        let mut c = Self {
            input,
            output,
            task,
            context: Value::Null,
        };
        let init=c.rpc("initialize",json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}))?;
        assert_eq!(init["protocolVersion"], "2025-06-18");
        writeln!(
            c.input,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )?;
        let scope = c.tool("scope", json!({}))?;
        assert_eq!(scope["scope"]["checkout"], s.scope().checkout.to_string());
        c.context = c.tool("bind", json!({"digest":scope["digest"]}))?["context_id"].clone();
        Ok(c)
    }
    /// 每次只保留一条在途命令。
    fn rpc(&mut self, method: &str, p: Value) -> io::Result<Value> {
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc":"2.0","id":Uuid::new_v4(),"method":method,"params":p})
        )?;
        let mut line = String::new();
        self.output.read_line(&mut line)?;
        let v: Value = serde_json::from_str(&line)?;
        v.get("result").cloned().ok_or_else(missing)
    }
    /// 拒绝类型与业务成功响应分开核对。
    fn tool(&mut self, name: &str, mut args: Value) -> io::Result<Value> {
        if !self.context.is_null() {
            args["context_id"] = self.context.clone()
        }
        let v = self.rpc("tools/call", json!({"name":name,"arguments":args}))?;
        let body = v["content"][0]["text"].as_str().ok_or_else(missing)?;
        if v["isError"] == true {
            return Ok(json!({"denied":body}));
        }
        Ok(serde_json::from_str(body)?)
    }
    /// 主动回收测试本身的转发线程。
    fn end(self) -> io::Result<()> {
        self.input.shutdown(std::net::Shutdown::Write)?;
        self.task.join().map_err(|_| missing())?
    }
}

/// 建立全新的临时客户区，所有仓使用本地身份，不读取真实客户配置。
fn register(
    db: &LocalRegistry,
    base: &Path,
    zone: &str,
    names: &[&str],
) -> io::Result<Registration> {
    let root = base.join(zone);
    for name in names {
        let path = root.join(name);
        fs::create_dir_all(&path)?;
        setup(base, &path, &["init", "--template=", "-b", "source"])?;
        setup(base, &path, &["config", "user.name", "Fixture"])?;
        setup(base, &path, &["config", "user.email", "fixture@localhost"])?;
        fs::write(path.join(FILE), "left\ninitial\nright\n")?;
        setup(base, &path, &["add", "--", FILE])?;
        setup(base, &path, &["commit", "-m", "base"])?;
    }
    let catalog = db.load()?;
    let reader = LocalWorkspace::new(db.clone(), catalog.clone());
    let mut preview = preview_workspace(&reader, &root)?;
    reconcile_candidates(db, &catalog, &mut preview)?;
    let plan = prepare_registration(
        db,
        &catalog,
        &preview,
        &names.iter().map(PathBuf::from).collect(),
    )?;
    confirm_registration(db, &reader, plan)?
        .profile
        .ok_or_else(missing)
}

/// 新建真实立项并单步审批，不允许初始化器、安装器或同步意外进入夹具。
fn request(
    db: &LocalRegistry,
    vault: &LocalVault,
    p: &Registration,
    title: &str,
    names: &[&str],
) -> io::Result<Arc<Page>> {
    let catalog = db.load()?;
    let port = LocalWorkspace::new(db.clone(), catalog.clone());
    let shelf = vault.refresh(None, false)?;
    let mut draft = Proposal::new(p.workspace.key);
    draft.workflow = Workflow::Development;
    draft.title = title.into();
    draft.body = "隔离复演".into();
    for name in names {
        let co = p
            .repositories
            .iter()
            .find(|r| r.relative_path == Path::new(name))
            .ok_or_else(missing)?;
        let mut task = TaskInput::for_checkout(co)?;
        task.item = title.into();
        draft.tasks.insert(name.to_string(), task);
    }
    let proposal = prepare_work(db, &port, vault, &catalog, &shelf.library, draft)?;
    let page = confirm_work(db, &port, vault, &catalog, &shelf.library, proposal)
        .map_err(|e| io::Error::other(format!("{e:?}")))?;
    let req_key = page.document.key.clone();
    let mut page = page;
    for repo in names {
        let plan = trees::preview_tree(&port, page.clone(), repo, false)?;
        assert_eq!(plan.data().step, Step::Create);
        let receipt = trees::confirm_tree(&port, &plan)?;
        let restarted = LocalWorkspace::new(db.clone(), restore(db)?.catalog);
        assert_eq!(receipt, trees::confirm_tree(&restarted, &plan)?);
        // `confirm_tree` 在首个受管工作树就绪后会自动推进至 `active`，回读最新主记录后再校验与继续建树。
        page = vault
            .refresh(None, false)?
            .library
            .find(&req_key)
            .cloned()
            .ok_or_else(missing)?;
        assert_eq!(
            trees::preview_tree(&restarted, page.clone(), repo, false)?
                .data()
                .step,
            Step::Ready
        );
    }
    assert_eq!(page.document.state.as_deref(), Some("active"));
    Ok(page)
}

/// 各仓交付均从真实计划复核原始输入。
fn apply(
    port: &LocalWorkspace,
    page: Arc<Page>,
    repo: &str,
    event: Event,
) -> io::Result<Arc<Page>> {
    let board = delivery::inspect(port, page.clone())?;
    let plan = delivery::prepare(port, page, &board, repo, event)?;
    port.deliver(&plan)
}

/// 只按本区需求、任务和轮次建立连接。
fn grant(db: &LocalRegistry, entry: &WorkspaceRef, page: &Page) -> io::Result<Server> {
    let target = db
        .targets(entry)?
        .into_iter()
        .find(|t| {
            t.id == page.document.key.id
                && t.repo == "alpha"
                && Some(t.round) == page.document.round
        })
        .ok_or_else(missing)?;
    Server::start(db.clone(), entry.clone(), target, true)
}

/// 从受管任务的实际登记位置打开，禁止按仓名猜测路径。
fn folder(port: &LocalWorkspace, page: &Arc<Page>, repo: &str) -> io::Result<PathBuf> {
    Ok(trees::preview_tree(port, page.clone(), repo, false)?
        .data()
        .tree
        .as_ref()
        .ok_or_else(missing)?
        .location
        .path
        .clone())
}

/// 拒绝、漂移与隔离。一次成功改行后仍需原需求的人工核销。
fn feedback(
    db: &LocalRegistry,
    entry: &WorkspaceRef,
    other: &WorkspaceRef,
    port: &LocalWorkspace,
    a: &Arc<Page>,
    b: &Arc<Page>,
) -> io::Result<()> {
    let first = folder(port, a, "alpha")?.join(FILE);
    let second = folder(port, b, "alpha")?.join(FILE);
    assert_ne!(first, second);
    fs::write(&first, "left\nwrong\nright\n")?;
    fs::write(&second, "left\nunrelated\nright\n")?;
    let read = |note| review::open(port, a.clone(), "alpha", None, note);
    let r = read(None)?;
    let line = r
        .lines
        .as_ref()
        .and_then(|d| d.0.iter().position(|l| l.new == Some(2)))
        .ok_or_else(missing)?;
    review::confirm(port, &r, Edit::Reject(line, "请核对该行".into()))?;
    let id = read(None)?.comments().next().ok_or_else(missing)?.id;
    let s = grant(db, entry, a)?;
    let operator = s.operator();
    let mut client = Client::connect(db, &s)?;
    let mut sibling = Client::connect(db, &s)?;
    assert_eq!(client.tool("commit", json!({}))?["denied"], "POLICY_DENIED");
    let debug: Value = serde_json::from_str(&operator.debug(r#"{"name":"commit"}"#)?)?;
    assert_eq!(debug["result"], "POLICY_DENIED");
    let initial = client.tool("review", json!({}))?;
    let version = &initial["version"];
    assert!(version.is_string());
    let proposal = |key| json!({"key":key,"version":version,"note":id,"text":"corrected"});
    let key = Uuid::new_v4();
    assert_eq!(client.tool("propose", proposal(key))?["status"], "pending");
    assert_eq!(
        sibling.tool("cancel", json!({"key":key}))?["denied"],
        "UNKNOWN_REQUEST"
    );
    assert_eq!(
        client.tool("cancel", json!({"key":key}))?["status"],
        "cancelled"
    );
    assert!(s.pending().is_empty());
    let stale = Uuid::new_v4();
    client.tool("propose", proposal(stale))?;
    let ticket = s.pending().pop().ok_or_else(missing)?;
    fs::write(&first, "left\nexternal\nright\n")?;
    assert!(operator.decide(ticket.id, &ticket.digest, true).is_err());
    assert_eq!(fs::read_to_string(&first)?, "left\nexternal\nright\n");
    fs::write(&first, "left\nwrong\nright\n")?;
    let latest = client.tool("review", json!({}))?;
    let key = Uuid::new_v4();
    let mut current = proposal(key);
    current["version"] = latest["version"].clone();
    let pending = client.tool("propose", current.clone())?;
    assert_eq!(
        client.tool("propose", current)?["operation"],
        pending["operation"]
    );
    let ticket = s.pending().pop().ok_or_else(missing)?;
    operator.decide(ticket.id, &ticket.digest, true)?;
    assert!(operator.decide(ticket.id, &ticket.digest, true).is_err());
    assert_eq!(
        client.tool("proposal_status", json!({"key":key}))?["status"],
        "applied"
    );
    assert_eq!(fs::read_to_string(&first)?, "left\ncorrected\nright\n");
    // 切到另一客户后才到达的反馈只能写原区。不允许界面读取前区审计。
    let switched = switch_workspace(db, &db.load()?, other.key)?;
    assert!(db.mcp_history(entry.key).is_err());
    let version = client.tool("review", json!({}))?;
    let answer = client.tool(
        "reply",
        json!({"version":version["version"],"note":id,"text":"已按该行调整"}),
    )?;
    assert_eq!(answer["state"], "answered");
    assert_eq!(restore(db)?.catalog.active, Some(other.key));
    assert!(db.mcp_history(other.key)?.is_empty());
    switch_workspace(db, &switched.catalog, entry.key)?;
    assert_eq!(fs::read_to_string(&second)?, "left\nunrelated\nright\n");
    assert_eq!(
        review::open(port, b.clone(), "alpha", None, None)?
            .comments()
            .count(),
        0
    );
    let view = read(Some(id))?;
    assert_eq!(
        view.comments().next().ok_or_else(missing)?.state,
        NoteState::Answered
    );
    if view.stale() {
        review::confirm(port, &view, Edit::Recheck)?
    }
    review::confirm(port, &read(Some(id))?, Edit::Resolve(id))?;
    let events = db.mcp_history(entry.key)?;
    assert!(
        events
            .iter()
            .any(|e| e.source == "stdio" && e.command == "reply" && e.state == "ok")
    );
    let raw = serde_json::to_string(&events)?;
    assert!(!raw.contains("corrected") && !raw.contains("已按该行调整"));
    sibling.end()?;
    client.end()?;
    drop(s);
    assert!(operator.debug(r#"{"name":"review"}"#).is_err());
    Ok(())
}

/// 逐文件复审并暂存，批准后不通过外部写入补做接受。
fn stage(port: &LocalWorkspace, page: &Arc<Page>, repo: &str) -> io::Result<()> {
    let open = |change| review::open(port, page.clone(), repo, change, None);
    let view = open(None)?;
    if view.stale() {
        review::confirm(port, &view, Edit::Recheck)?
    }
    for c in &view.facts.changes {
        assert!(matches!(c.side, Side::Working | Side::New));
        review::confirm(port, &open(Some(c))?, Edit::Stage(Selection::File))?;
    }
    let staged = open(None)?;
    for c in &staged.facts.changes {
        assert_eq!(c.side, Side::Index);
        review::confirm(port, &open(Some(c))?, Edit::Accept)?;
    }
    assert!(open(None)?.blockers().is_empty());
    Ok(())
}

/// 三仓双目标。重建应用端口后核实第一格不重放，测试提交只保留在任务树。
fn deliver(
    db: &LocalRegistry,
    base: &Path,
    profile: &Registration,
    mut page: Arc<Page>,
) -> io::Result<Arc<Page>> {
    let port = LocalWorkspace::new(db.clone(), restore(db)?.catalog);
    for repo in REPOS {
        let root = folder(&port, &page, repo)?;
        if repo != "alpha" {
            fs::write(root.join(FILE), format!("left\n{repo}\nright\n"))?
        }
        fs::create_dir(root.join("tests"))?;
        fs::write(root.join("tests/case.txt"), format!("{repo}\n"))?;
        stage(&port, &page, repo)?;
    }
    page = apply(&port, page, "alpha", Event::Submit)?;
    for repo in REPOS {
        let step = |p, event| apply(&port, p, repo, event);
        page = step(
            page,
            Event::Record(ResultKind::Tests(2), "isolated fixture".into()),
        )?;
        page = step(
            page,
            Event::Record(ResultKind::Human, "isolated fixture".into()),
        )?;
        page = step(
            page,
            Event::Commit(Track::Business, "entry".into(), "fixture".into()),
        )?;
        page = step(
            page,
            Event::Commit(Track::Tests, "tests".into(), "测试代码".into()),
        )?;
        let view = delivery::inspect(&port, page.clone())?;
        let row = &view.rows[repo];
        let [first, test] = row.actual.sources.as_slice() else {
            return Err(missing());
        };
        page = step(page, Event::Target("source".into(), None))?;
        page = step(
            page,
            Event::Target("second".into(), Some(row.tree.base.clone())),
        )?;
        let pick = Event::Pick("source".into(), first.oid.clone());
        page = step(page, pick.clone())?;
        let restarted = LocalWorkspace::new(db.clone(), restore(db)?.catalog);
        let VaultStatus::Ready(vault) = db.inspect_vault(&profile.workspace)? else {
            return Err(missing());
        };
        let from_disk = vault
            .refresh(None, false)?
            .library
            .find(&page.document.key)
            .cloned()
            .ok_or_else(missing)?;
        assert_eq!(from_disk.version, page.version);
        let after = delivery::inspect(&restarted, from_disk.clone())?;
        let r = &after.rows[repo];
        assert_eq!(r.status("source", &first.oid), Status::Applied);
        assert_eq!(r.status("second", &first.oid), Status::Pending);
        assert_eq!(r.status("second", &test.oid), Status::Excluded);
        assert!(delivery::prepare(&restarted, from_disk, &after, repo, pick).is_err());
        let primary = profile.workspace.root.path.join(repo);
        assert!(!primary.join("tests/case.txt").exists());
        setup(base, &primary, &["switch", "second"])?;
        page = apply(
            &restarted,
            page,
            repo,
            Event::Pick("second".into(), first.oid.clone()),
        )?;
        assert!(!primary.join("tests/case.txt").exists());
        page = apply(
            &restarted,
            page,
            repo,
            Event::Finish(false, "保留复演材料".into()),
        )?;
        if repo != "gamma" {
            assert_ne!(page.document.state.as_deref(), Some("done"))
        }
    }
    Ok(page)
}

/// A18、A21、A23、A24 和 A25 的本地链路。只使用项目内的隔离仓和专用数据目录。
#[test]
fn three_repos_two_requests_two_targets() -> io::Result<()> {
    let temp = isolated_directory()?;
    let base = temp.path().canonicalize()?;
    let db = LocalRegistry::at(base.join("d"));
    let other = register(&db, &base, "other", &["alpha"])?;
    let profile = register(&db, &base, "current", &REPOS)?;
    let VaultStatus::Proposed(plan) = db.inspect_vault(&profile.workspace)? else {
        return Err(missing());
    };
    let vault = db.enable_vault(plan)?;
    let a = request(&db, &vault, &profile, "第一轮", &REPOS)?;
    let b = request(&db, &vault, &profile, "同路径并行需求", &["alpha"])?;
    let port = LocalWorkspace::new(db.clone(), db.load()?);
    feedback(&db, &profile.workspace, &other.workspace, &port, &a, &b)?;
    let page = deliver(&db, &base, &profile, a)?;
    assert_eq!(page.document.state.as_deref(), Some("done"));
    assert_eq!(
        review::open(&port, b.clone(), "alpha", None, None)?
            .comments()
            .count(),
        0
    );
    for name in REPOS {
        let create = trees::preview_reopen(&port, page.clone(), name, false)?;
        assert_eq!(create.data().task.round, 2);
        trees::confirm_tree(&port, &create)?;
    }
    let plan = gitspace_application::rounds::prepare(&port, page)?;
    let next = port.reopen(&plan)?;
    assert_eq!(next.document.round, Some(2));
    let check = delivery::inspect(&port, next)?;
    for row in check.rows.values() {
        assert!(!row.validation.history.is_empty());
        assert!(!row.passed())
    }
    Ok(())
}

/// A20 本地动作与内容漂移。绝不联系远端或操作外部仓库。
#[test]
fn single_repository_receipts_and_replay() -> io::Result<()> {
    let temp = isolated_directory()?;
    let base = temp.path().canonicalize()?;
    let db = LocalRegistry::at(base.join("d"));
    let profile = register(&db, &base, "one", &["alpha"])?;
    let co = &profile.repositories[0];
    let root = profile.workspace.root.path.join("alpha");
    let path = root.join(FILE);
    let port = LocalWorkspace::new(db.clone(), db.load()?);
    let plan = |action: GitAction, param: &str| {
        let h = port.history(co, None, 128)?;
        let intent = Intent {
            action,
            parameter: param.to_owned(),
            commit: h.oid.clone(),
        };
        port.prepare_action(Arc::new(h), None, 128, intent)
    };
    let run = |action, param: &str| port.execute_action(&plan(action, param)?);
    let branch = plan(GitAction::NewBranch, "local-copy")?;
    port.execute_action(&branch)?;
    assert!(port.execute_action(&branch).is_err());
    // 无关构建缓存不能挡住切换。使用仓内排除规则，不依赖开发者的全局配置。
    fs::create_dir_all(root.join(".git/info"))?;
    fs::write(root.join(".git/info/exclude"), "/local.cache\n")?;
    let ignored = root.join("local.cache");
    fs::write(&ignored, "private\n")?;
    run(GitAction::Switch, "local-copy")?;
    assert_eq!(fs::read_to_string(&ignored)?, "private\n");
    fs::remove_file(&ignored)?;
    run(GitAction::CreateTag, "snapshot")?;
    fs::write(&path, "before\n")?;
    let stale = plan(GitAction::SaveStash, "")?;
    fs::write(&path, "changed after approval\n")?;
    assert!(port.execute_action(&stale).is_err());
    assert_eq!(fs::read_to_string(&path)?, "changed after approval\n");
    run(GitAction::SaveStash, "")?;
    let saved = port.history(co, None, 128)?;
    let stash = &saved.stashes.first().ok_or_else(missing)?.selector;
    run(GitAction::PopStash, stash)?;
    assert_eq!(fs::read_to_string(&path)?, "changed after approval\n");
    run(GitAction::SaveStash, "")?;
    run(GitAction::DropStash, stash)?;
    run(GitAction::DeleteTag, "snapshot")?;
    run(GitAction::Switch, "source")?;
    run(GitAction::DeleteBranch, "local-copy")?;
    let reopened = LocalWorkspace::new(db.clone(), restore(&db)?.catalog);
    let records = reopened.action_records(co)?;
    assert_eq!(records.len(), 10);
    assert!(records.iter().all(|r| !r.pending));
    assert!(!reopened.history(co, None, 128)?.reflog.is_empty());
    // 目标分支跟踪同名路径，在核对后才落地的忽略文件也不得被覆盖。
    setup(&base, &root, &["switch", "-c", "with-cache"])?;
    fs::write(&ignored, "tracked\n")?;
    setup(&base, &root, &["add", "-f", "--", "local.cache"])?;
    setup(&base, &root, &["commit", "-m", "record cache path"])?;
    setup(&base, &root, &["switch", "source"])?;
    let collision = plan(GitAction::Switch, "with-cache")?;
    assert!(collision.preview().reasons.is_empty());
    fs::write(&ignored, "local only\n")?;
    assert!(port.execute_action(&collision).is_err());
    assert_eq!(fs::read_to_string(&ignored)?, "local only\n");
    assert!(matches!(
        reopened.history(co, None, 128)?.head,
        gitspace_domain::Head::Branch(name) if name == "source"
    ));
    assert!(reopened.action_records(co)?.iter().any(|r| r.pending));
    Ok(())
}

/// 快速暂存与取消暂存路径覆盖单文件、全量及人工验收保护拒绝。
#[test]
fn quick_index_stages_unstages_and_respects_manual_protection() -> io::Result<()> {
    use gitspace_workspace::QuickIndexOp;
    let temp = isolated_directory()?;
    let base = temp.path().canonicalize()?;
    let db = LocalRegistry::at(base.join("d"));
    let profile = register(&db, &base, "one", &["alpha"])?;
    let co = &profile.repositories[0];
    let root = profile.workspace.root.path.join("alpha");
    let port = LocalWorkspace::new(db.clone(), db.load()?);

    // 创建一个修改和一个未跟踪文件
    fs::write(root.join(FILE), "edited\n")?;
    fs::write(root.join("extra.txt"), "new\n")?;
    let h = port.history(co, None, 16)?;
    let has_head = h.oid.is_some();
    let edited = h
        .status
        .changes
        .iter()
        .find(|c| c.path == Path::new(FILE) && c.side == Side::Working)
        .cloned()
        .ok_or_else(missing)?;

    // 单文件暂存
    let res = port.quick_index_action(co, has_head, QuickIndexOp::StageFile(edited))?;
    assert!(
        res.status
            .changes
            .iter()
            .any(|c| c.path == Path::new(FILE) && c.side == Side::Index)
    );
    assert!(
        res.status
            .changes
            .iter()
            .any(|c| c.path == Path::new("extra.txt") && c.side == Side::New)
    );

    // 单文件取消暂存
    let staged = res
        .status
        .changes
        .iter()
        .find(|c| c.path == Path::new(FILE) && c.side == Side::Index)
        .cloned()
        .ok_or_else(missing)?;
    let res = port.quick_index_action(co, has_head, QuickIndexOp::UnstageFile(staged))?;
    assert!(!res.status.changes.iter().any(|c| c.side == Side::Index));

    // 全部暂存
    let res = port.quick_index_action(co, has_head, QuickIndexOp::StageAll)?;
    assert!(res.status.changes.iter().all(|c| c.side == Side::Index));
    assert_eq!(res.status.changes.len(), 2);

    // 全部取消暂存
    let res = port.quick_index_action(co, has_head, QuickIndexOp::UnstageAll)?;
    assert!(!res.status.changes.iter().any(|c| c.side == Side::Index));
    assert_eq!(res.status.changes.len(), 2);

    // 人工验收保护中必须拒绝快速暂存
    db.protect_acceptance(co.repo.workspace, false)?;
    assert!(
        port.quick_index_action(co, has_head, QuickIndexOp::StageAll)
            .is_err()
    );
    Ok(())
}
