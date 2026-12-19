//! 客户端只可提出、查询和撤销。决定及写入由持有原授权的桌面完成。
use super::{transport::Grant, *};
use gitspace_application::{
    editor::{self, EditorPort},
    mcp::{
        Session,
        approval::{Queue, Request, State, Ticket},
    },
};
use std::{sync::MutexGuard, time::Instant};

/// 单个申请的外部状态，永不返回审批人或其他申请的内容。
fn status(t: Ticket) -> Value {
    json!({"operation":t.id,"key":t.key,"digest":t.digest,"status":t.state,"expires_in":t.remaining()})
}
impl Grant {
    /// 锁中仅修改队列，不等待人工选择。
    fn queue(&self) -> io::Result<MutexGuard<'_, Queue>> {
        self.requests
            .lock()
            .map_err(|_| io::Error::other("审批队列不可用"))
    }
    /// 幂等键按连接隔离。不接受任意文件名或批注外的行号。
    pub(super) fn proposal(&self, c: &Current, client: Uuid, name: &str, args: &Value) -> Response {
        if !self.edits || !c.policy.allowed.contains(&Operation::McpEdit) {
            return Err("POLICY_DENIED");
        }
        let arg = |k| argument(args, k).map_err(|_| "INVALID_PARAMS");
        let uuid = |k| Uuid::parse_str(arg(k)?).map_err(|_| "INVALID_PARAMS");
        let key = uuid("key")?;
        let input = Fingerprint::of(args).map_err(|_| "INVALID_PARAMS")?;
        let previous = self.queue().map_err(|_| "BUSY")?.find(
            client,
            key,
            (name == "propose").then_some(&input),
            name == "cancel",
        )?;
        if let Some(t) = previous {
            return Ok(status(t));
        }
        if name != "propose" {
            return Err("UNKNOWN_REQUEST");
        }
        let id = uuid("note")?;
        let r = review::open(&c.port, c.page.clone(), &c.scope.repo, None, None)
            .map_err(|_| "STALE_CONTEXT")?;
        let version = revision(&r, &c.page.version).map_err(|_| "STALE_PLAN")?;
        if arg("version")? != version
            || Fingerprint::of(&r.tree).map_err(|_| "TREE_CHANGED")? != c.scope.binding
        {
            return Err("STALE_PLAN");
        }
        let n = r.comments().find(|n| n.id == id).ok_or("NOTE_CLOSED")?;
        let scope =
            editor::scope(&c.port, c.page.clone(), &c.scope.repo).map_err(|_| "STALE_CONTEXT")?;
        let f = c
            .port
            .file(&scope, &n.change.path)
            .map_err(|_| "CONTENT_RESTRICTED")?;
        if f.raw.len() > c.limit || scope.tree != r.tree {
            return Err("CONTENT_RESTRICTED");
        }
        let t = Ticket::plan(
            &c.scope,
            &r,
            client,
            key,
            Request {
                id,
                version,
                input,
                text: arg("text")?.into(),
            },
            &f,
        )
        .map_err(|_| "PROTECTED_OR_CHANGED")?;
        self.event("approval", "propose", client, t.id, "pending", 0)
            .map_err(|_| "AUDIT_UNAVAILABLE")?;
        Ok(status(self.queue().map_err(|_| "BUSY")?.push(t)?))
    }
    /// 在批准后、实际写入前核对本次授权及原任务。只允许原树原批注。
    fn execute(&self, t: &Ticket) -> Result<(), State> {
        let s = &self.scope;
        let c =
            Current::read(&self.db, &self.entry, &s.request, &s.repo).map_err(|_| State::Stale)?;
        if !self.edits || c.scope != *s || !c.policy.allowed.contains(&Operation::McpEdit) {
            return Err(State::Stale);
        }
        let scope = editor::scope(&c.port, c.page.clone(), &s.repo).map_err(|_| State::Stale)?;
        if Fingerprint::of(&scope.tree).map_err(|_| State::Stale)? != s.binding {
            return Err(State::Stale);
        }
        t.apply(&c.port, &scope, &|| self.live())
    }
}
/// 仅桌面进程持有，关闭原服务后此句柄同步失效。
#[derive(Clone)]
pub struct Operator(Arc<Grant>);
impl Server {
    /// 不把决定接口暴露至工具表。
    pub fn operator(&self) -> Operator {
        Operator(self.grant.clone())
    }
    /// UI 只取本区服务的待审项。
    pub fn pending(&self) -> Vec<Ticket> {
        if !self.grant.live() {
            return vec![];
        }
        self.grant
            .queue()
            .map(|mut q| q.pending())
            .unwrap_or_default()
    }
}
impl Operator {
    /// 按原摘要消费后才进入保存，未回读成功不得宣称完成。
    pub fn decide(&self, id: Uuid, digest: &Fingerprint, approve: bool) -> io::Result<String> {
        let g = &self.0;
        let _gate = g.gate.lock().map_err(|_| io::Error::other("服务不可用"))?;
        if !g.live() {
            return Err(io::Error::other("本次授权已关闭"));
        }
        let start = Instant::now();
        let ticket = g.queue()?.decide(id, digest, approve)?;
        let command = if approve { "approve" } else { "deny" };
        g.event(
            "desktop",
            command,
            ticket.client,
            id,
            if approve { "started" } else { "denied" },
            0,
        )?;
        if !approve {
            return Ok("已拒绝，未写入源码".into());
        }
        let result = g.execute(&ticket);
        g.queue()?.finish(id, result);
        let state = match result {
            Ok(()) => "applied",
            Err(State::Stale) => "stale",
            Err(_) => "unknown",
        };
        g.event(
            "desktop",
            command,
            ticket.client,
            id,
            state,
            start.elapsed().as_millis(),
        )?;
        result.map_err(|_| io::Error::other("批准已消费，文件或版本需重新核对，不会自动重试"))?;
        Ok("已保存并回读该行，仍须人工复审".into())
    }
    /// 在线调试使用独立连接。自动填入当前上下文，不接受外部协议身份字段。
    pub fn debug(&self, raw: &str) -> io::Result<String> {
        let g = &self.0;
        let error = || io::Error::other("请输入含 name 和 arguments 的工具请求 JSON");
        if raw.len() > 65536 {
            return Err(error());
        }
        let mut params: Value = serde_json::from_str(raw).map_err(|_| error())?;
        if !params["name"].is_string()
            || params.as_object().is_none_or(|p| {
                p.keys()
                    .any(|k| !matches!(k.as_str(), "name" | "arguments"))
            })
        {
            return Err(error());
        }
        let _gate = g.gate.lock().map_err(|_| error())?;
        let mut session = g.debug.lock().map_err(|_| error())?;
        let ctx = session.debug_context()?;
        if !matches!(params["name"].as_str(), Some("scope" | "bind")) {
            if params.get("arguments").is_none() {
                params["arguments"] = json!({})
            }
            let args = params["arguments"].as_object_mut().ok_or_else(error)?;
            if args.insert("context_id".into(), json!(ctx)).is_some() {
                return Err(error());
            }
        }
        let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params});
        let v = g
            .dispatch(&mut session, &call, "debug")?
            .ok_or_else(error)?;
        let fields: Value = v["result"]["content"][0]["text"]
            .as_str()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        let mut out = json!({"tool":Session::command(&call),"result":super::audit::summary(&v),"client":session.client()});
        for key in ["version", "digest", "status", "operation", "uncommitted"] {
            if let Some(value) = fields.get(key) {
                out[key] = value.clone()
            }
        }
        Ok(serde_json::to_string_pretty(&out)?)
    }
}
