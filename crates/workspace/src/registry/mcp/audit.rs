//! 所有工具和调试共用脱敏审计，记录不可用时不进入业务处理。
use super::super::{read_json, require_directory, write_json};
use super::{transport::Grant, *};
use gitspace_application::mcp::Session;
use gitspace_domain::WorkspaceKey;
use serde::{Deserialize, Serialize};
use std::time::{Instant, SystemTime};

/// 审计仅保存服务端分配的身份、摘要与状态，不接收自由文本字段。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    /// 关联同一次前后记录。
    pub operation: Uuid,
    /// 原连接身份。
    pub client: Uuid,
    /// 被授权对象的摘要。
    pub scope: Fingerprint,
    /// 入口。
    pub source: String,
    /// 固定工具名或拒绝类别。
    pub command: String,
    /// 结果码。
    pub state: String,
    /// 实际执行时长。
    pub millis: u128,
    /// 本机时间。
    pub at: SystemTime,
    days: u64,
}
impl Event {
    /// 过期及不可信时间不进入列表。
    fn retain(&self) -> bool {
        (1..=365).contains(&self.days)
            && self
                .at
                .elapsed()
                .is_ok_and(|d| d.as_secs() < self.days * 86400)
    }
    /// 只将结构化事件交给详情面板。
    pub fn details(&self) -> io::Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }
}
impl LocalRegistry {
    /// 无需开启监听即可在原工作区查看已发生的调用。
    pub fn mcp_history(&self, key: WorkspaceKey) -> io::Result<Vec<Event>> {
        let active = self.load()?.active;
        if active != Some(key) {
            return Err(io::Error::other("审计不可跨区读取"));
        }
        let dir = self.folder(key);
        require_directory(&dir)?;
        let mut events: Vec<Event> = match read_json(&dir.join("mcp-audit.json")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
            r => r?,
        };
        events.retain(Event::retain);
        Ok(events)
    }
}
impl Grant {
    /// 写入前获取本区专用锁。清除超期记录并对总量限幅。
    pub(super) fn event(
        &self,
        source: &str,
        command: &str,
        client: Uuid,
        operation: Uuid,
        state: &str,
        millis: u128,
    ) -> io::Result<()> {
        let key = self.entry.key;
        let dir = self.db.folder(key);
        require_directory(&dir)?;
        let _lock = LocalRegistry::exclusive(&dir.join("mcp-audit.lock"))?;
        let mut events = self.db.mcp_history(key)?;
        events.insert(
            0,
            Event {
                at: SystemTime::now(),
                days: self.days,
                scope: Fingerprint::of(&self.scope)?,
                operation,
                client,
                source: source.into(),
                command: command.into(),
                state: state.into(),
                millis,
            },
        );
        events.truncate(512);
        write_json(&dir.join("mcp-audit.json"), &events, true)
    }
    /// 开始记录缺少对应结果时只证明曾收到请求。工具正文、凭据与客户端自报信息一律不落盘。
    pub(super) fn dispatch(
        &self,
        session: &mut Session,
        v: &Value,
        source: &str,
    ) -> io::Result<Option<Value>> {
        if !self.live() {
            return Err(io::Error::other("已关闭"));
        }
        let command = Session::command(v);
        let client = session.client();
        let id = Uuid::new_v4();
        let started = Instant::now();
        if v["method"] == "tools/call" && v.get("id").is_some() {
            self.event(source, command, client, id, "started", 0)?;
        }
        let response = session.handle(
            v,
            &Call {
                grant: self,
                current: Default::default(),
            },
        );
        if let Some(v) = &response {
            if command == "bind" && summary(v) == "ok" {
                self.requests
                    .lock()
                    .map_err(|_| io::Error::other("审批队列不可用"))?
                    .revoke(client);
            }
            self.event(
                source,
                command,
                client,
                id,
                summary(v),
                started.elapsed().as_millis(),
            )?
        }
        Ok(response)
    }
}

/// 只允许协议层返回的固定错误标识。成功载荷绝不作为错误透传。
pub(super) fn summary(response: &Value) -> &str {
    if response.get("error").is_some() {
        return "protocol_error";
    }
    if response["result"]["isError"] != true {
        return "ok";
    }
    response["result"]["content"][0]["text"]
        .as_str()
        .filter(|s| s.len() <= 48 && s.bytes().all(|c| c.is_ascii_uppercase() || c == b'_'))
        .unwrap_or("denied")
}

/// 写操作前 Fail-Closed 校验本区审计文件可锁且未损坏。
pub(super) fn check_workspace_audit_writable(
    db: &LocalRegistry,
    key: WorkspaceKey,
) -> io::Result<()> {
    let dir = db.folder(key);
    require_directory(&dir)?;
    let _lock = LocalRegistry::exclusive(&dir.join("mcp-audit.lock"))?;
    match read_json::<Vec<Event>>(&dir.join("mcp-audit.json")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Ok(()),
        Err(e) => Err(io::Error::other(format!("审计日志不可用，已中止写入：{e}"))),
    }
}

/// 记录工作区级常驻 MCP 调用审计（不要求目标工作区是桌面当前活动区，绝不落盘正文或密钥）。
pub(super) fn record_workspace_event(
    db: &LocalRegistry,
    key: WorkspaceKey,
    client: Uuid,
    command: &str,
    state: &str,
    millis: u128,
) -> io::Result<()> {
    let dir = db.folder(key);
    require_directory(&dir)?;
    let _lock = LocalRegistry::exclusive(&dir.join("mcp-audit.lock"))?;
    let mut events: Vec<Event> = match read_json(&dir.join("mcp-audit.json")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
        r => r?,
    };
    events.retain(Event::retain);
    let days = gitspace_application::policy::PolicyStore::inputs(
        db,
        key,
        gitspace_application::policy::Source::Active,
    )
    .ok()
    .and_then(|inputs| {
        inputs
            .active
            .resolve_with_global(
                Some(&inputs.global),
                ".",
                None,
                &gitspace_domain::discovery::Evidence::default(),
                gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
            )
            .ok()
    })
    .and_then(|eff| {
        eff.value("mcp.audit_days")
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| (1..=365).contains(n))
    })
    .unwrap_or(30);
    events.insert(
        0,
        Event {
            at: SystemTime::now(),
            days,
            scope: Fingerprint::of(&key)?,
            operation: Uuid::new_v4(),
            client,
            source: "mcp-workspace".into(),
            command: command.to_owned(),
            state: state.to_owned(),
            millis,
        },
    );
    events.truncate(512);
    write_json(&dir.join("mcp-audit.json"), &events, true)
}
#[cfg(test)]
mod tests {
    use super::*;
    /// 命令名称与载荷不能成为日志注入通道。
    #[test]
    fn messages_are_not_logged() {
        assert_eq!(
            Session::command(&json!({"method":"tools/call","params":{"name":"do something"}})),
            "denied"
        );
        assert_eq!(
            summary(&json!({"result":{"isError":false,"content":[{"text":"hidden"}]}})),
            "ok"
        );
        assert_eq!(
            summary(&json!({"result":{"isError":true,"content":[{"text":"untrusted input"}]}})),
            "denied"
        );
    }
}
