//! 桌面是权限所有者。独立 stdio 进程只能转发本用户私有套接字的单次会话。
use super::*;
use gitspace_application::mcp::Session;
use gitspace_application::mcp::approval::Queue;
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const INPUT: u64 = 64 * 1024;
const OUTPUT: u64 = 2 * 1024 * 1024;
const TOKEN: &str = "GITSPACE_MCP_TOKEN";

/// 短期授权只在桌面进程保留。调用序列化，避免同时扫描同一任务树。
pub(super) struct Grant {
    pub(super) db: LocalRegistry,
    pub(super) entry: WorkspaceRef,
    pub(super) scope: Scope,
    pub(super) replies: bool,
    pub(super) edits: bool,
    pub(super) days: u64,
    pub(super) timeout_secs: u64,
    pub(super) allowed_tools: Option<std::collections::BTreeSet<String>>,
    pub(super) requests: Mutex<Queue>,
    pub(super) debug: Mutex<Session>,
    token: Uuid,
    created: Instant,
    enabled: AtomicBool,
    pub(super) replied: AtomicBool,
    clients: AtomicUsize,
    auth_failures: AtomicUsize,
    sockets: Mutex<BTreeMap<Uuid, UnixStream>>,
    pub(super) gate: Mutex<()>,
}

/// 无 `unsafe` 的常量时间字节数组比较，防止令牌校验时序侧信道。
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
impl Grant {
    /// 唤醒阻塞读取并撤销批准，关闭后不保留等待一小时的转发线程。
    fn shutdown(&self) {
        self.enabled.store(false, Ordering::SeqCst);
        if let Ok(sockets) = self.sockets.lock() {
            for s in sockets.values() {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
        if let Ok(mut queue) = self.requests.lock() {
            *queue = Queue::default();
        }
    }
    /// 到期或用户关闭后，已建立连接也不再获得调用结果。
    pub(super) fn live(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
            && self.created.elapsed() < Duration::from_secs(self.timeout_secs)
    }
    /// 在同一连接内依次解析请求和通知。任何失败均不记录入参。
    fn serve(&self, mut socket: UnixStream) -> io::Result<()> {
        // macOS/BSD 上从非阻塞监听套接字 accept 出的连接会继承 O_NONBLOCK，须显式切回阻塞模式。
        socket.set_nonblocking(false)?;
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        socket.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut r = BufReader::new(socket.try_clone()?);
        let mut secret = [0u8; 16];
        r.read_exact(&mut secret)?;
        if !ct_eq(&secret, self.token.as_bytes()) || !self.live() {
            let fails = self.auth_failures.fetch_add(1, Ordering::AcqRel) + 1;
            if fails >= 5 {
                self.shutdown();
            }
            return Err(denied());
        }
        self.auth_failures.store(0, Ordering::Release);
        let mut session = Session::new(self.scope.clone(), self.replies).with_edits(self.edits);
        let connection = Connection(self, session.client());
        self.sockets
            .lock()
            .map_err(|_| denied())?
            .insert(connection.1, socket.try_clone()?);
        if !self.live() {
            return Err(denied());
        }
        socket.write_all(b"1")?;
        socket.set_read_timeout(Some(Duration::from_secs(self.timeout_secs.max(60))))?;
        while self.live() {
            let Some(line) = frame(&mut r, INPUT)? else {
                break;
            };
            let _gate = self.gate.lock().map_err(|_| denied())?;
            if !self.live() {
                break;
            }
            let response = match serde_json::from_slice::<Value>(&line) {
                Ok(value) => self.dispatch(&mut session, &value, "stdio")?,
                Err(_) => Some(
                    json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
                ),
            };
            if !self.live() {
                break;
            }
            let mut bytes = match response {
                Some(v) => serde_json::to_vec(&v)?,
                None => vec![],
            };
            if bytes.len() as u64 >= OUTPUT {
                return Err(denied());
            }
            // 内部空帧表示通知已处理。外部 stdout 对通知不写任何字节。
            bytes.push(b'\n');
            socket.write_all(&bytes)?;
        }
        Ok(())
    }
}
/// 连接正常退出与协议错误都要撤销本连接未决审批。
struct Connection<'a>(&'a Grant, Uuid);
impl Drop for Connection<'_> {
    fn drop(&mut self) {
        if let Ok(mut s) = self.0.sockets.lock() {
            s.remove(&self.1);
        }
        if let Ok(mut q) = self.0.requests.lock() {
            q.revoke(self.1)
        }
    }
}
/// 身份或帧错误均不暴露令牌、套接字和原始消息。
fn denied() -> io::Error {
    io::Error::other("本机授权已失效或消息越界")
}

/// 拒绝超长或未结束的消息，不将余下字节解释成独立命令。
fn frame(r: &mut impl BufRead, max: u64) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = vec![];
    if r.take(max).read_until(b'\n', &mut bytes)? == 0 {
        return Ok(None);
    }
    if bytes.pop() != Some(b'\n') {
        return Err(denied());
    }
    Ok(Some(bytes))
}

/// 套接字位于本用户已经完成登记的私有目录。若路径超过 macOS Unix socket `SUN_LEN` 限制，
/// 安全回退至用户专属 `0o700` 临时运行目录并用登记目录 SHA-256 前缀隔离。
fn endpoint(db: &LocalRegistry, id: Uuid) -> io::Result<PathBuf> {
    let m = db.directory().symlink_metadata()?;
    let home = dirs::home_dir().ok_or_else(denied)?.metadata()?;
    if !m.is_dir() || m.uid() != home.uid() || m.permissions().mode() & 0o077 != 0 {
        return Err(denied());
    }
    let name = format!("s-{}", &id.simple().to_string()[..16]);
    let direct = db.directory().join(&name);
    if direct.as_os_str().len() < 100 {
        return Ok(direct);
    }
    let uid = home.uid();
    let dir_hash = gitspace_application::sha256_hex(db.directory().as_os_str().as_encoded_bytes());
    // 固定短目录避免 GUI 与外部 AI 客户端因 TMPDIR 不同导致套接字路径失配或超过 SUN_LEN。
    let run_dir = PathBuf::from(format!("/tmp/gs-mcp-{uid}"));
    {
        use std::os::unix::fs::DirBuilderExt;
        match std::fs::DirBuilder::new().mode(0o700).create(&run_dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(denied()),
        }
    }
    let rm = run_dir.symlink_metadata().map_err(|_| denied())?;
    if !rm.is_dir() || rm.uid() != uid || rm.permissions().mode() & 0o077 != 0 {
        return Err(denied());
    }
    Ok(run_dir.join(format!(
        "s-{}-{}",
        &dir_hash[..8],
        &id.simple().to_string()[..16]
    )))
}

/// 只由原工作区的视图持有，离开页面不自动结束会话。
pub struct Server {
    pub(super) grant: Arc<Grant>,
    id: Uuid,
}
impl Server {
    /// 每次开启都签发新的客户端配置。先验明桌面选择和当前有效权限。
    pub fn start(
        mut db: LocalRegistry,
        entry: WorkspaceRef,
        target: Target,
        replies: bool,
    ) -> io::Result<Self> {
        if db.load()?.active != Some(entry.key) {
            return Err(denied());
        }
        db.pinned = Some(entry.clone());
        let current = Current::read(&db, &entry, &target.id, &target.repo)?;
        if current.page.version != target.version
            || target
                .checkout
                .is_some_and(|id| id != current.scope.checkout)
            || current.scope.round != target.round
            || replies && !current.policy.allowed.contains(&Operation::McpReply)
        {
            return Err(io::Error::other("目标已变或禁止回应，请重新核对"));
        }
        let id = Uuid::new_v4();
        let path = endpoint(&db, id)?;
        let edits = replies && current.policy.allowed.contains(&Operation::McpEdit);
        let days = current
            .policy
            .fields
            .get("mcp.audit_days")
            .filter(|v| !v.disabled)
            .and_then(|v| v.values.first())
            .and_then(|s| s.parse().ok())
            .filter(|n| (1..=365).contains(n))
            .ok_or_else(|| io::Error::other("审计留存未启用，拒绝开放"))?;
        let timeout_mins: u64 = current
            .policy
            .fields
            .get("mcp.timeout_minutes")
            .filter(|v| !v.disabled && v.conflict.is_none())
            .and_then(|v| v.values.first())
            .and_then(|s| s.parse().ok())
            .filter(|n| (5..=480).contains(n))
            .unwrap_or(60);
        let allowed_tools = resolve_allowed_tools(&current.policy.fields);
        let debug = Mutex::new(
            Session::new(current.scope.clone(), replies)
                .with_edits(edits)
                .with_timeout_secs(timeout_mins * 60),
        );
        let grant = Arc::new(Grant {
            edits,
            days,
            timeout_secs: timeout_mins * 60,
            allowed_tools,
            debug,
            requests: Mutex::default(),
            db,
            entry,
            scope: current.scope,
            replies,
            token: Uuid::new_v4(),
            created: Instant::now(),
            enabled: AtomicBool::new(true),
            replied: AtomicBool::new(false),
            clients: AtomicUsize::new(0),
            auth_failures: AtomicUsize::new(0),
            sockets: Mutex::default(),
            gate: Mutex::new(()),
        });
        grant.event("desktop", "enable", id, id, "requested", 0)?;
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let state = grant.clone();
        let inode = path.symlink_metadata()?.ino();
        thread::Builder::new()
            .name("mcp-local".into())
            .spawn(move || {
                while state.live() {
                    match listener.accept() {
                        Ok((socket, _)) => {
                            if state.clients.load(Ordering::Relaxed) >= 4 {
                                continue;
                            }
                            state.clients.fetch_add(1, Ordering::Relaxed);
                            let c = state.clone();
                            if thread::Builder::new()
                                .spawn(move || {
                                    let _ = c.serve(socket);
                                    c.clients.fetch_sub(1, Ordering::Relaxed);
                                })
                                .is_err()
                            {
                                state.clients.fetch_sub(1, Ordering::Relaxed);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(100))
                        }
                        Err(_) => break,
                    }
                }
                state.shutdown();
                let _ = state.event("desktop", "close", id, id, "revoked", 0);
                if path.symlink_metadata().is_ok_and(|m| m.ino() == inode) {
                    let _ = std::fs::remove_file(path);
                }
            })?;
        Ok(Self { grant, id })
    }
    /// 仅用于展示当前授权对象。
    pub fn scope(&self) -> &Scope {
        &self.grant.scope
    }
    /// 收到回应后仅通知原需求重新读取，不替换用户当前选区。
    pub fn take_reply(&self) -> bool {
        self.grant.replied.swap(false, Ordering::AcqRel)
    }
    /// 连接与有效期从真实监听状态读取。
    pub fn status(&self) -> String {
        if !self.grant.live() {
            return "已失效，请关闭后重开".into();
        }
        format!(
            "{} · {} 个连接 · 剩余 {} 分钟",
            if self.grant.replies {
                if self.grant.edits {
                    "可回应 · 改行须审批"
                } else {
                    "可回应批注"
                }
            } else {
                "只读"
            },
            self.grant.sockets.lock().map_or(0, |v| v.len()),
            (self.grant.timeout_secs / 60)
                .saturating_sub(self.grant.created.elapsed().as_secs() / 60)
        )
    }
    /// 只响应明确的本机复制动作，禁止在调试输出或审计中显示配置内容。
    pub fn config(&self) -> io::Result<String> {
        if !self.grant.live() {
            return Err(denied());
        }
        Ok(json!({"mcpServers":{"gitspace":{"command":std::env::current_exe()?.to_str().ok_or_else(denied)?,"args":["--mcp-stdio",self.id],"env":{(TOKEN):self.grant.token, "GITSPACE_PROJECT_ROOT":self.grant.db.directory().parent().ok_or_else(denied)?}}}}).to_string())
    }

    /// 仅由用户显式导出，凭据留在本项目私有目录，不改动任何用户级客户端配置。
    pub fn sync_client_configs(&self) -> io::Result<Vec<String>> {
        export_clients(&self.grant.db, &self.config()?, true)
    }
}

/// 转义导出的 TOML 字符串，不把路径、凭据拼成未加引号的配置项。
fn toml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 生成工作区级常驻 MCP 客户端配置 JSON（无需临时令牌，默认兼容当前活动区）。
pub fn workspace_mcp_config() -> io::Result<String> {
    workspace_mcp_config_for(None)
}

/// 生成工作区级常驻 MCP 客户端配置 JSON；传入 `Some(key)` 时钉死到指定工作区。
pub fn workspace_mcp_config_for(
    workspace: Option<gitspace_domain::WorkspaceKey>,
) -> io::Result<String> {
    workspace_mcp_config_with_mode(workspace, "pinned")
}

/// 按指定导出作用域模式（`pinned` | `auto_cwd` | `multi_workspace`）生成常驻 MCP 配置 JSON。
pub fn workspace_mcp_config_with_mode(
    workspace: Option<gitspace_domain::WorkspaceKey>,
    mode: &str,
) -> io::Result<String> {
    let exe = std::env::current_exe()?
        .to_str()
        .ok_or_else(denied)?
        .to_owned();
    let mut args = vec!["--mcp-workspace".to_owned()];
    match mode.trim() {
        "auto_cwd" => {}
        "multi_workspace" => {
            args.push("--allow-multi-workspace".to_owned());
        }
        _ => {
            if let Some(key) = workspace {
                args.push("--workspace-key".to_owned());
                args.push(key.0.to_string());
            }
        }
    }
    Ok(json!({
        "mcpServers": {
            "gitspace": {
                "command": exe,
                "args": args,
                "env": {"GITSPACE_PROJECT_ROOT":LocalRegistry::for_user()?.directory().parent().ok_or_else(denied)?}
            }
        }
    })
    .to_string())
}

/// 常驻和临时配置分开导出，项目外启动的客户端也能定位相同的登记目录。
pub fn sync_workspace_client_configs() -> io::Result<Vec<String>> {
    sync_workspace_client_configs_for(None)
}

/// 导出工作区级常驻 MCP 配置（JSON 与 TOML），传入 `Some(key)` 时默认钉死到该工作区。
pub fn sync_workspace_client_configs_for(
    workspace: Option<gitspace_domain::WorkspaceKey>,
) -> io::Result<Vec<String>> {
    sync_workspace_client_configs_with_mode(workspace, "pinned")
}

/// 按指定作用域模式导出工作区级常驻 MCP 配置（JSON 与 TOML）。
pub fn sync_workspace_client_configs_with_mode(
    workspace: Option<gitspace_domain::WorkspaceKey>,
    mode: &str,
) -> io::Result<Vec<String>> {
    export_clients(
        &LocalRegistry::for_user()?,
        &workspace_mcp_config_with_mode(workspace, mode)?,
        false,
    )
}

/// 同源生成 JSON 与 TOML，避免覆盖用户现有的第三方客户端偏好。
fn export_clients(db: &LocalRegistry, config: &str, session: bool) -> io::Result<Vec<String>> {
    let root = db.directory();
    let meta = root.symlink_metadata()?;
    if !meta.is_dir()
        || meta.permissions().mode() & 0o077 != 0
        || meta.uid() != dirs::home_dir().ok_or_else(denied)?.metadata()?.uid()
    {
        return Err(denied());
    }
    let cfg: Value = serde_json::from_str(config).map_err(|_| denied())?;
    let server = &cfg["mcpServers"]["gitspace"];
    let exe = server["command"].as_str().ok_or_else(denied)?;
    let args = server["args"]
        .as_array()
        .ok_or_else(denied)?
        .iter()
        .map(|v| v.as_str().map(toml_quote).ok_or_else(denied))
        .collect::<io::Result<Vec<_>>>()?;
    let mut toml = format!(
        "[mcp_servers.gitspace]\ncommand = {}\nargs = [{}]\n\n[mcp_servers.gitspace.env]\n",
        toml_quote(exe),
        args.join(", ")
    );
    for (key, value) in server["env"].as_object().ok_or_else(denied)? {
        toml.push_str(&format!(
            "{key} = {}\n",
            toml_quote(value.as_str().ok_or_else(denied)?)
        ));
    }
    let stem = if session {
        "mcp-session"
    } else {
        "mcp-workspace"
    };
    let json = root.join(format!("{stem}.json"));
    let codex = root.join(format!("{stem}.toml"));
    write_private_atomic(&json, config.as_bytes())?;
    write_private_atomic(&codex, toml.as_bytes())?;
    Ok(vec![
        json.display().to_string(),
        codex.display().to_string(),
    ])
}

/// 同目录临时文件原子写入并设置 Unix `0600` 权限。
fn write_private_atomic(path: &std::path::Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("配置文件缺少父目录"))?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o600))?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    Ok(())
}
impl Drop for Server {
    fn drop(&mut self) {
        self.grant.shutdown()
    }
}

/// 无窗口转发。未认证时立即退出，不启动后备服务器或写入登记表。
pub fn stdio(id: &str) -> io::Result<()> {
    let id = Uuid::parse_str(id).map_err(|_| denied())?;
    let secret =
        Uuid::parse_str(&std::env::var(TOKEN).map_err(|_| denied())?).map_err(|_| denied())?;
    relay(
        &LocalRegistry::for_user()?,
        id,
        secret,
        io::stdin().lock(),
        io::stdout().lock(),
    )
}

/// 使用已提供的输入输出转发，实际客户端和隔离验收共用相同的认证与消息边界。
pub fn relay(
    db: &LocalRegistry,
    id: Uuid,
    secret: Uuid,
    mut input: impl BufRead,
    mut out: impl Write,
) -> io::Result<()> {
    let mut socket = UnixStream::connect(endpoint(db, id)?)?;
    socket.set_read_timeout(Some(Duration::from_secs(60)))?;
    socket.write_all(secret.as_bytes())?;
    let mut auth = [0];
    socket.read_exact(&mut auth)?;
    if auth != *b"1" {
        return Err(denied());
    }
    let mut r = BufReader::new(socket.try_clone()?);
    while let Some(mut line) = frame(&mut input, INPUT)? {
        line.push(b'\n');
        socket.write_all(&line)?;
        let Some(mut reply) = frame(&mut r, OUTPUT)? else {
            break;
        };
        if !reply.is_empty() {
            reply.push(b'\n');
            out.write_all(&reply)?;
            out.flush()?;
        }
    }
    Ok(())
}

/// 按 `mcp.tools` 解析字段计算单树 MCP 工具白名单（缺省不限制；冲突、禁用或显式空集按 fail-closed 拒绝全部）。
fn resolve_allowed_tools(
    fields: &BTreeMap<String, gitspace_domain::discovery::Resolution>,
) -> Option<std::collections::BTreeSet<String>> {
    fields.get("mcp.tools").map(|v| {
        if v.conflict.is_some() || v.disabled || v.values.is_empty() {
            std::collections::BTreeSet::new()
        } else {
            v.values.iter().cloned().collect()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 配置导出只能落在私有项目目录，临时凭据不能泄漏到常驻配置。
    #[test]
    fn project_storage_exports_separate_client_configs() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = LocalRegistry::at(tmp.path().join(".gitspace-local"));
        std::fs::create_dir(db.directory())?;
        std::fs::set_permissions(db.directory(), std::fs::Permissions::from_mode(0o700))?;
        let mut cfg = json!({"mcpServers":{"gitspace":{"command":"/tmp/app test","args":["--mcp-workspace"],"env":{"GITSPACE_PROJECT_ROOT":tmp.path()}}}});
        let paths = export_clients(&db, &cfg.to_string(), false)?;
        cfg["mcpServers"]["gitspace"]["env"][TOKEN] = json!("test-only");
        let session = export_clients(&db, &cfg.to_string(), true)?;
        for path in paths.iter().chain(&session) {
            assert_eq!(std::path::Path::new(path).parent(), Some(db.directory()));
            assert_eq!(std::fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
            let content = std::fs::read_to_string(path)?;
            assert!(content.contains("GITSPACE_PROJECT_ROOT"));
            assert_eq!(content.contains("test-only"), session.contains(path));
        }
        Ok(())
    }

    /// 构造用于工具白名单 fail-closed 校验的最小解析字段。
    fn make_tool_res(
        values: &[&str],
        disabled: bool,
        conflict: Option<&str>,
    ) -> gitspace_domain::discovery::Resolution {
        gitspace_domain::discovery::Resolution {
            provider: None,
            values: values.iter().map(|s| (*s).to_owned()).collect(),
            trace: vec![],
            conflict: conflict.map(str::to_owned),
            disabled,
        }
    }

    /// 校验 `mcp.tools` 缺省不限制，冲突、禁用或显式空集按 fail-closed 拒绝全部。
    #[test]
    fn resolve_allowed_tools_fails_closed_on_conflict_disabled_or_empty() {
        let absent = BTreeMap::new();
        assert_eq!(resolve_allowed_tools(&absent), None);

        let mut conflict = BTreeMap::new();
        conflict.insert(
            "mcp.tools".into(),
            make_tool_res(&["request"], false, Some("escalation")),
        );
        assert_eq!(
            resolve_allowed_tools(&conflict),
            Some(std::collections::BTreeSet::new())
        );

        let mut disabled = BTreeMap::new();
        disabled.insert("mcp.tools".into(), make_tool_res(&["request"], true, None));
        assert_eq!(
            resolve_allowed_tools(&disabled),
            Some(std::collections::BTreeSet::new())
        );

        let mut empty = BTreeMap::new();
        empty.insert("mcp.tools".into(), make_tool_res(&[], false, None));
        assert_eq!(
            resolve_allowed_tools(&empty),
            Some(std::collections::BTreeSet::new())
        );

        let mut valid = BTreeMap::new();
        valid.insert(
            "mcp.tools".into(),
            make_tool_res(&["request", "diff"], false, None),
        );
        let expected: std::collections::BTreeSet<String> =
            ["request", "diff"].into_iter().map(str::to_owned).collect();
        assert_eq!(resolve_allowed_tools(&valid), Some(expected));
    }

    /// 不以换行后的片段挽救一条越界指令。
    #[test]
    fn bounded_lines() -> io::Result<()> {
        assert_eq!(frame(&mut &b"a\nb\n"[..], 2)?, Some(vec![b'a']));
        assert!(frame(&mut &b"aa\n"[..], 2).is_err());
        assert!(frame(&mut &b"a"[..], 10).is_err());
        Ok(())
    }

    /// 三种导出模式生成的 `--mcp-workspace` 参数须与策略语义一致。
    #[test]
    fn workspace_mcp_config_modes_match_scope() -> io::Result<()> {
        let key = gitspace_domain::WorkspaceKey(Uuid::new_v4());
        let parse_args = |mode: &str| -> io::Result<Vec<String>> {
            let raw = workspace_mcp_config_with_mode(Some(key), mode)?;
            let val: Value = serde_json::from_str(&raw).map_err(io::Error::other)?;
            Ok(val["mcpServers"]["gitspace"]["args"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default())
        };
        assert_eq!(
            parse_args("pinned")?,
            vec!["--mcp-workspace", "--workspace-key", &key.0.to_string()]
        );
        assert_eq!(parse_args("auto_cwd")?, vec!["--mcp-workspace"]);
        assert_eq!(
            parse_args("multi_workspace")?,
            vec!["--mcp-workspace", "--allow-multi-workspace"]
        );
        Ok(())
    }
}
