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
const OUTPUT: u64 = 512 * 1024;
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
    sockets: Mutex<BTreeMap<Uuid, UnixStream>>,
    pub(super) gate: Mutex<()>,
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
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        socket.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut r = BufReader::new(socket.try_clone()?);
        let mut secret = [0u8; 16];
        r.read_exact(&mut secret)?;
        if &secret != self.token.as_bytes() || !self.live() {
            return Err(denied());
        }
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
        socket.set_read_timeout(Some(Duration::from_secs(3600)))?;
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

/// 套接字位于本用户已经完成登记的私有目录。随机文件名避免清理他人或旧实例的路径。
fn endpoint(db: &LocalRegistry, id: Uuid) -> io::Result<PathBuf> {
    let m = db.directory().symlink_metadata()?;
    let home = dirs::home_dir().ok_or_else(denied)?.metadata()?;
    if !m.is_dir() || m.uid() != home.uid() || m.permissions().mode() & 0o077 != 0 {
        return Err(denied());
    }
    Ok(db
        .directory()
        .join(format!("s-{}", &id.simple().to_string()[..16])))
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
        let allowed_tools = current
            .policy
            .fields
            .get("mcp.tools")
            .filter(|v| v.conflict.is_none())
            .and_then(|v| {
                if v.disabled {
                    Some(std::collections::BTreeSet::new())
                } else if v.values.is_empty() {
                    None
                } else {
                    Some(v.values.iter().cloned().collect())
                }
            });
        let debug = Mutex::new(Session::new(current.scope.clone(), replies).with_edits(edits));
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
            sockets: Mutex::default(),
            gate: Mutex::new(()),
        });
        grant.event("desktop", "enable", id, id, "requested", 0)?;
        let listener = UnixListener::bind(&path)?;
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
        Ok(json!({"mcpServers":{"gitspace":{"command":std::env::current_exe()?.to_str().ok_or_else(denied)?,"args":["--mcp-stdio",self.id],"env":{(TOKEN):self.grant.token}}}}).to_string())
    }

    /// 将当前有效的临时 MCP 会话一键同步写入本机已存在的 Antigravity / Claude Code / Codex 配置。
    /// 仅更新 `gitspace` 项，保留其余所有 MCP 服务与设置，强制原子替换并保持 Unix `0600` 权限。
    pub fn sync_client_configs(&self) -> io::Result<Vec<String>> {
        if !self.grant.live() {
            return Err(denied());
        }
        let exe = std::env::current_exe()?
            .to_str()
            .ok_or_else(denied)?
            .to_owned();
        let session_id = self.id.to_string();
        let token = self.grant.token.to_string();
        let home = dirs::home_dir()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "无法定位用户主目录"))?;
        let mut updated = Vec::new();

        // 1. Antigravity (~/.gemini/config/mcp_config.json)
        let agy_path = home.join(".gemini/config/mcp_config.json");
        if agy_path.is_file() {
            let entry = json!({
                "command": exe,
                "args": ["--mcp-stdio", session_id],
                "env": { (TOKEN): token }
            });
            update_json_mcp_server(&agy_path, entry)?;
            updated.push("Antigravity".to_owned());
        }

        // 2. Claude Code (~/.claude.json)
        let claude_path = home.join(".claude.json");
        if claude_path.is_file() {
            let entry = json!({
                "type": "stdio",
                "command": exe,
                "args": ["--mcp-stdio", session_id],
                "env": { (TOKEN): token }
            });
            update_json_mcp_server(&claude_path, entry)?;
            updated.push("Claude Code".to_owned());
        }

        // 3. Codex (~/.codex/config.toml)
        let codex_path = home.join(".codex/config.toml");
        if codex_path.is_file() {
            update_codex_toml_mcp(&codex_path, &exe, &session_id, &token)?;
            updated.push("Codex".to_owned());
        }

        if updated.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "未发现 Antigravity / Claude Code / Codex 配置文件，请使用「复制含凭据配置」",
            ));
        }
        Ok(updated)
    }
}

/// 原子更新 JSON 文件中的 `mcpServers.gitspace` 条目并保持 `0600` 权限，错误消息绝不包含凭据。
fn update_json_mcp_server(path: &std::path::Path, entry: Value) -> io::Result<()> {
    let raw = std::fs::read_to_string(path)?;
    let mut root: Value = serde_json::from_str(&raw)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "客户端 JSON 配置解析失败"))?;
    let obj = root
        .as_object_mut()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "客户端配置顶层不是对象"))?;
    let servers = obj
        .entry("mcpServers".to_owned())
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    let servers_obj = servers
        .as_object_mut()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "mcpServers 不是对象"))?;
    servers_obj.insert("gitspace".to_owned(), entry);
    let bytes = serde_json::to_vec_pretty(&root)
        .map_err(|_| io::Error::other("客户端 JSON 序列化失败"))?;
    write_private_atomic(path, &bytes)
}

/// TOML 基本字符串转义。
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

/// 安全替换或追加 Codex `config.toml` 中的 `[mcp_servers.gitspace]` 段落。
fn update_codex_toml_mcp(
    path: &std::path::Path,
    exe: &str,
    session_id: &str,
    token: &str,
) -> io::Result<()> {
    let raw = std::fs::read_to_string(path)?;
    let block = format!(
        "[mcp_servers.gitspace]\ncommand = {}\nargs = [\"--mcp-stdio\", {}]\n\n[mcp_servers.gitspace.env]\n{TOKEN} = {}\n",
        toml_quote(exe),
        toml_quote(session_id),
        toml_quote(token),
    );
    let mut kept = Vec::new();
    let mut skipping = false;
    let mut replaced = false;
    for line in raw.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let header = trimmed.trim_matches(|c| c == '[' || c == ']').trim();
            if header == "mcp_servers.gitspace" || header == "mcp_servers.gitspace.env" {
                if !replaced {
                    kept.push(block.clone());
                    kept.push("\n".to_owned());
                    replaced = true;
                }
                skipping = true;
                continue;
            }
            skipping = false;
        }
        if !skipping {
            kept.push(line.to_owned());
        }
    }
    let mut out = kept.concat();
    if !replaced {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str(&block);
    }
    write_private_atomic(path, out.as_bytes())
}

/// 生成工作区级常驻 MCP 客户端配置 JSON（无需临时令牌）。
pub fn workspace_mcp_config() -> io::Result<String> {
    let exe = std::env::current_exe()?
        .to_str()
        .ok_or_else(denied)?
        .to_owned();
    Ok(json!({
        "mcpServers": {
            "gitspace": {
                "command": exe,
                "args": ["--mcp-workspace"]
            }
        }
    })
    .to_string())
}

/// 将常驻工作区级 MCP 配置一键写入本机已存在的 Antigravity / Claude Code / Codex 配置。
/// 仅替换 `gitspace` 条目，保留其他所有 MCP 服务与设置，原子写入并保持 Unix `0600` 权限。
pub fn sync_workspace_client_configs() -> io::Result<Vec<String>> {
    let exe = std::env::current_exe()?
        .to_str()
        .ok_or_else(denied)?
        .to_owned();
    let home = dirs::home_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "无法定位用户主目录"))?;
    let mut updated = Vec::new();

    // 1. Antigravity (~/.gemini/config/mcp_config.json)
    let agy_path = home.join(".gemini/config/mcp_config.json");
    if agy_path.is_file() {
        let entry = json!({
            "command": exe,
            "args": ["--mcp-workspace"]
        });
        update_json_mcp_server(&agy_path, entry)?;
        updated.push("Antigravity".to_owned());
    }

    // 2. Claude Code (~/.claude.json)
    let claude_path = home.join(".claude.json");
    if claude_path.is_file() {
        let entry = json!({
            "type": "stdio",
            "command": exe,
            "args": ["--mcp-workspace"]
        });
        update_json_mcp_server(&claude_path, entry)?;
        updated.push("Claude Code".to_owned());
    }

    // 3. Codex (~/.codex/config.toml)
    let codex_path = home.join(".codex/config.toml");
    if codex_path.is_file() {
        update_codex_toml_workspace_mcp(&codex_path, &exe)?;
        updated.push("Codex".to_owned());
    }

    if updated.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "未发现 Antigravity / Claude Code / Codex 配置文件，请使用「复制常驻配置」",
        ));
    }
    Ok(updated)
}

/// 安全替换或追加 Codex `config.toml` 中的 `[mcp_servers.gitspace]` 为常驻工作区模式（移除旧 env 令牌段）。
fn update_codex_toml_workspace_mcp(path: &std::path::Path, exe: &str) -> io::Result<()> {
    let raw = std::fs::read_to_string(path)?;
    let block = format!(
        "[mcp_servers.gitspace]\ncommand = {}\nargs = [\"--mcp-workspace\"]\n",
        toml_quote(exe),
    );
    let mut kept = Vec::new();
    let mut skipping = false;
    let mut replaced = false;
    for line in raw.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let header = trimmed.trim_matches(|c| c == '[' || c == ']').trim();
            if header == "mcp_servers.gitspace" || header == "mcp_servers.gitspace.env" {
                if !replaced {
                    kept.push(block.clone());
                    kept.push("\n".to_owned());
                    replaced = true;
                }
                skipping = true;
                continue;
            }
            skipping = false;
        }
        if !skipping {
            kept.push(line.to_owned());
        }
    }
    let mut out = kept.concat();
    if !replaced {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str(&block);
    }
    write_private_atomic(path, out.as_bytes())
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

#[cfg(test)]
mod tests {
    use super::*;
    /// 不以换行后的片段挽救一条越界指令。
    #[test]
    fn bounded_lines() -> io::Result<()> {
        assert_eq!(frame(&mut &b"a\nb\n"[..], 2)?, Some(vec![b'a']));
        assert!(frame(&mut &b"aa\n"[..], 2).is_err());
        assert!(frame(&mut &b"a"[..], 10).is_err());
        Ok(())
    }
}
