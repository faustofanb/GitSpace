//! 每个桌面授权只关联一仓一轮。原文、策略、审阅和写锁全部使用本机既有入口。
mod approval;
mod audit;
pub use approval::Operator;
pub use audit::Event;
use gitspace_application::mcp::approval::revision;
mod transport;
mod workspace;
use super::LocalRegistry;
use crate::{LocalWorkspace, VaultStatus};
use gitspace_application::{
    Registry, WorkspaceRef,
    documents::{Library, Page},
    mcp::{Handler, Response, Scope, argument},
    policy::Fingerprint,
    review::{self, ReviewPort},
    trees::{self, Step},
};
use gitspace_domain::{
    documents::DocKey,
    policy::{Effective, Operation},
    review::{NoteState, snapshot_allowed},
};
use serde_json::{Value, json};
use std::{io, path::Path, sync::Arc};
pub use transport::{
    Server, relay, stdio, sync_workspace_client_configs, sync_workspace_client_configs_for,
    sync_workspace_client_configs_with_mode, workspace_mcp_config, workspace_mcp_config_for,
    workspace_mcp_config_with_mode,
};
use uuid::Uuid;
pub use workspace::{
    WorkspaceMcpScope, serve_workspace, serve_workspace_multi, serve_workspace_with_scope,
    workspace_stdio, workspace_stdio_with_scope,
};

/// 必须来自本区已批准立项。用户单独选择一条分工，不从客户端读取任意路径。
#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    /// 需求号，轮次与主记录版本。
    pub id: String,
    /// 本轮分工。
    pub round: u64,
    /// 逻辑仓。
    pub repo: String,
    version: Fingerprint,
    checkout: Option<Uuid>,
}

impl Target {
    /// 需求审阅页已选定实际任务树，确认期间若换树须重新打开原批注。
    pub fn reviewed(page: &Page, repo: &str, receipt: Uuid) -> Option<Self> {
        Some(Self {
            id: page.document.key.id.clone(),
            round: page.document.round?,
            repo: repo.into(),
            version: page.version.clone(),
            checkout: Some(receipt),
        })
    }
}

impl LocalRegistry {
    /// 避免只读工具发布 SQLite 缓存或更新文档。
    fn originals(&self, entry: &WorkspaceRef) -> io::Result<Library> {
        let VaultStatus::Ready(v) = self.inspect_vault(entry)? else {
            return Err(io::Error::other("请先确认文档根"));
        };
        Ok(Library::assemble(entry.key, &v.collect(None, None)?))
    }
    /// 桌面端只显示当前区未结案的分工，开启时再检查批准、任务树和策略。
    pub fn targets(&self, entry: &WorkspaceRef) -> io::Result<Vec<Target>> {
        let mut rows = vec![];
        for page in self.originals(entry)?.pages.values() {
            let d = &page.document;
            if let (Some(round), Some(p)) = (d.round, &d.project)
                && d.state.as_deref() != Some("done")
                && p.closure.is_none()
            {
                rows.extend(p.repositories.iter().map(|r| Target {
                    id: d.key.id.clone(),
                    round,
                    repo: r.repo.clone(),
                    version: page.version.clone(),
                    checkout: None,
                }))
            }
        }
        Ok(rows)
    }
}

/// 当前调用的真实输入。仅在本次命令内使用。
struct Current {
    port: LocalWorkspace,
    page: Arc<Page>,
    policy: Effective,
    limit: usize,
    scope: Scope,
}
impl Current {
    /// 任务分工、建树审批及实际检出三者必须仍一致。
    fn read(db: &LocalRegistry, entry: &WorkspaceRef, id: &str, repo: &str) -> io::Result<Self> {
        let stale = || io::Error::other("请核对本轮分工、任务树和外部读取权限");
        let page = db
            .originals(entry)?
            .find(&DocKey {
                workspace: entry.key,
                id: id.into(),
            })
            .cloned()
            .ok_or_else(stale)?;
        let port = LocalWorkspace::new(db.clone(), db.load()?);
        let (_, plan) = trees::task_for(&port, &page, repo)?;
        let row = plan.repositories().first().ok_or_else(stale)?;
        if !row.proposed.allowed.contains(&Operation::McpRead) || row.proposed.conflicted() {
            return Err(stale());
        }
        let p = trees::preview_tree(&port, page.clone(), repo, false)?;
        let d = p.data();
        let tree = d
            .tree
            .as_ref()
            .filter(|_| d.step == Step::Ready && row.config == d.config)
            .ok_or_else(stale)?;
        let scope = Scope {
            workspace: entry.key,
            request: id.to_owned(),
            round: d.task.round,
            repo: repo.to_owned(),
            checkout: tree.receipt,
            binding: Fingerprint::of(tree)?,
            policy: Fingerprint::of(&(entry.version, plan.version(), &d.config))?,
        };
        Ok(Self {
            port,
            page,
            policy: row.proposed.clone(),
            scope,
            limit: d.snapshot_limit,
        })
    }

    /// 传给客户端的文本受敏感内容、类型与策略 `review.snapshot_bytes` 限制，日志中不记录这些片段。
    fn share(&self, path: &Path, bytes: &[u8]) -> Result<String, &'static str> {
        if !snapshot_allowed(path, bytes, self.limit) {
            return Err("CONTENT_RESTRICTED");
        }
        String::from_utf8(bytes.to_owned()).map_err(|_| "BINARY")
    }

    /// 所有序号只在给定版本内解释，写入由原审阅入口持锁重验。
    fn run(&self, name: &str, args: &Value, replies: bool) -> Response {
        let page = &self.page;
        let arg = |k| argument(args, k).map_err(|_| "INVALID_PARAMS");
        match name {
            "request" => {
                return Ok(
                    json!({"version":page.version,"body":self.share(&page.path,page.body().as_bytes())?}),
                );
            }
            "policy" => {
                return Ok(
                    json!({"revision":self.scope.policy,"fields":self.policy.fields.iter().map(|(k,v)|json!({"field":k,"provider":v.provider,"disabled":v.disabled,"conflict":v.conflict.is_some(),"sources":v.trace.iter().filter_map(|s|s.split_once(" · ").map(|(src,_)|src)).collect::<Vec<_>>()})).collect::<Vec<_>>()}),
                );
            }
            _ => {}
        }
        let r = review::open(&self.port, page.clone(), &self.scope.repo, None, None)
            .map_err(|_| "STALE_CONTEXT")?;
        if Fingerprint::of(&r.tree).map_err(|_| "TREE_CHANGED")? != self.scope.binding {
            return Err("TREE_CHANGED");
        }
        let version = revision(&r, &page.version).map_err(|_| "STALE_PLAN")?;
        if name == "review" {
            let notes=r.comments().filter(|n|n.state!=NoteState::Resolved).map(|n|{
                let messages=n.messages.iter().map(|s|self.share(&n.change.path,s.as_bytes()).unwrap_or_else(|_|"[受限]".into())).collect::<Vec<_>>();
                json!({"note":n.id,"change":n.change,"left":n.left,"start":n.start,"end":n.end,"state":n.state,"messages":messages})
            }).collect::<Vec<_>>();
            return Ok(
                json!({"version":version,"head":r.facts.stamp.head,"branch":r.tree.branch,"changes":r.facts.changes,"protected":r.book.protected,"notes":notes}),
            );
        }
        if arg("version")? != version {
            return Err("STALE_PLAN");
        }
        match name {
            "diff" => {
                let index = arg("index")?
                    .parse::<usize>()
                    .map_err(|_| "INVALID_PARAMS")?;
                let c = r.facts.changes.get(index).ok_or("INVALID_PARAMS")?;
                let sides = self
                    .port
                    .sides(&r.tree, c)
                    .map_err(|_| "CONTENT_RESTRICTED")?;
                if !sides.ordinary
                    || self
                        .port
                        .facts(&r.tree, &r.facts.stamp.policy)
                        .ok()
                        .as_ref()
                        != Some(&r.facts)
                {
                    return Err("CONTENT_RESTRICTED");
                }
                Ok(
                    json!({"change":c,"before":self.share(c.previous.as_ref().unwrap_or(&c.path),&sides.left)?,"after":self.share(&c.path,&sides.right)?}),
                )
            }
            "reply" if replies && self.policy.allowed.contains(&Operation::McpReply) => {
                let id = Uuid::parse_str(arg("note")?).map_err(|_| "INVALID_PARAMS")?;
                let n = r
                    .comments()
                    .find(|n| n.id == id && n.state == NoteState::Open)
                    .ok_or("NOTE_CLOSED")?;
                let text = self.share(&n.change.path, arg("text")?.as_bytes())?;
                review::respond(&self.port, &r, id, format!("外部协作者 · {text}"))
                    .map_err(|_| "VERIFY_NOTE_BEFORE_RETRY")?;
                Ok(json!({"note":id,"state":"answered","next":"human_review"}))
            }
            _ => Err("POLICY_DENIED"),
        }
    }
}

/// 限本连接的一次请求。所有门禁失败只回传固定码。
struct Call<'a> {
    grant: &'a transport::Grant,
    current: std::cell::OnceCell<Current>,
}
impl Handler for Call<'_> {
    fn validate(&self, s: &Scope) -> io::Result<()> {
        let current = Current::read(&self.grant.db, &self.grant.entry, &s.request, &s.repo)?;
        if &current.scope != s || s != &self.grant.scope || !self.grant.live() {
            return Err(io::Error::other("绑定失效"));
        }
        self.current
            .set(current)
            .map_err(|_| io::Error::other("重复校验"))
    }
    fn invoke(&self, client: Uuid, s: &Scope, name: &str, args: &Value) -> Response {
        let c = self
            .current
            .get()
            .filter(|v| v.scope == *s && self.grant.live())
            .ok_or("STALE_CONTEXT")?;
        if self
            .grant
            .allowed_tools
            .as_ref()
            .is_some_and(|set| !set.contains(name))
        {
            return Err("POLICY_DENIED");
        }
        if matches!(name, "propose" | "proposal_status" | "cancel") {
            return self.grant.proposal(c, client, name, args);
        }
        let result = c.run(name, args, self.grant.replies);
        if name == "reply" && result.is_ok() {
            self.grant
                .replied
                .store(true, std::sync::atomic::Ordering::Release)
        }
        result
    }
}
