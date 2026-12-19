//! 整个审批单留在授权实例内。审计只保留作用域摘要、操作号、客户端和状态。
use super::{Duration, Fingerprint, Instant, Scope, Uuid};
use crate::{
    editor::{self, EditorPort},
    invalid,
    review::{Note, Review},
};
use gitspace_domain::review::{NoteState, snapshot_allowed};
use serde::Serialize;
use std::{io, path::PathBuf};

/// 单次有效期从申请时计算，用户打开弹窗不会续期。
const TTL: Duration = Duration::from_secs(300);

/// 当前批准动作的结果，已消费和未知写入不得重新交给队列。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// 等待人工。
    Pending,
    /// 已拒绝。
    Denied,
    /// 已超时。
    Expired,
    /// 客户端撤回。
    Cancelled,
    /// 已消费，写入结果尚待核对。
    Started,
    /// 内容或批准失效。
    Stale,
    /// 结果未知，应查看真实文件。
    Unknown,
    /// 条件保存并回读成功。
    Applied,
}
/// 操作参数和前态全部纳入摘要，外部只能通过本连接自己的幂等键查询。
#[derive(Clone)]
pub struct Ticket {
    /// 服务端操作号。
    pub id: Uuid,
    /// 发起连接。
    pub client: Uuid,
    /// 申请人的幂等键。
    pub key: Uuid,
    /// 原批注。
    pub note: Uuid,
    /// 树内路径，不能由客户端传入。
    pub path: PathBuf,
    /// 原行号。
    pub line: usize,
    /// 审批前展示的原行。
    pub before: String,
    /// 审批前展示的目标行。
    pub after: String,
    /// 完整目标和版本摘要。
    pub digest: Fingerprint,
    /// 当前审批状态。
    pub state: State,
    created: Instant,
    version: String,
    input: Fingerprint,
}

/// 编辑与审阅共用同一版本。批注、规则、暂存、文档或 Git 实况变化都过期。
pub fn revision(r: &Review, page: &Fingerprint) -> io::Result<String> {
    Ok(Fingerprint::of(&(&r.facts, &r.book, &r.notes, page))?.0)
}

/// 提案必须指向确定的一条右侧源码行，不能添加额外行或隐藏控制字符。
fn replace(raw: &str, line: usize, text: &str) -> io::Result<(String, String)> {
    let bad = || invalid("仅支持一条可核对的行内返工");
    let mut rows = raw.split_inclusive('\n').collect::<Vec<_>>();
    let target = rows
        .get_mut(line.checked_sub(1).ok_or_else(bad)?)
        .ok_or_else(bad)?;
    let before = target.trim_end_matches(['\r', '\n']).to_owned();
    if before == text
        || before.len() > 4096
        || text.trim().is_empty()
        || text.len() > 4096
        || text.chars().any(|c| {
            (c.is_control() && c != '\t')
                || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{2028}'|'\u{2029}')
        })
    {
        return Err(bad());
    }
    let updated = format!("{text}{}", &target[before.len()..]);
    *target = &updated;
    Ok((before, rows.concat()))
}
/// 只取当前开放批注，左侧删除行、重命名和已改版文件需本人处理。
fn note(r: &Review, id: Uuid) -> io::Result<&Note> {
    r.comments()
        .find(|n| {
            n.id == id
                && n.state == NoteState::Open
                && !n.left
                && n.start == n.end
                && n.change.previous.is_none()
        })
        .ok_or_else(|| invalid("批注不可定向返工"))
}
/// 已完成协议检查的批注替换。
pub struct Request {
    /// 批注标识。
    pub id: Uuid,
    /// 拟替换的一行。
    pub text: String,
    /// 本请求参数摘要。
    pub input: Fingerprint,
    /// 审阅前态。
    pub version: String,
}
impl Ticket {
    /// 生成供人核对的精确替换，不提前持有仓锁。
    pub fn plan(
        scope: &Scope,
        r: &Review,
        client: Uuid,
        key: Uuid,
        request: Request,
        file: &editor::File,
    ) -> io::Result<Self> {
        let Request {
            id,
            text,
            input,
            version,
        } = request;
        let n = note(r, id)?;
        if file.blocked.is_some()
            || file.path != n.change.path
            || Fingerprint::bytes(file.raw.as_bytes()) != n.blob
            || !snapshot_allowed(&file.path, file.raw.as_bytes(), 1024 * 1024)
        {
            return Err(invalid("文件已变、受限或受暂存保护"));
        }
        let (before, out) = replace(&file.raw, n.start, &text)?;
        if !snapshot_allowed(&file.path, out.as_bytes(), 1024 * 1024) {
            return Err(invalid("受限内容"));
        }
        let digest = Fingerprint::of(&(
            scope, client, key, id, &file.path, n.start, &version, &before, &text,
        ))?;
        Ok(Self {
            id: Uuid::new_v4(),
            client,
            key,
            note: id,
            path: file.path.clone(),
            line: n.start,
            before,
            after: text,
            digest,
            state: State::Pending,
            created: Instant::now(),
            version,
            input,
        })
    }
    /// 原审批单保持不可变，决策按服务端操作号和原摘要消费。
    pub fn current(&self) -> bool {
        self.created.elapsed() < TTL
    }
    /// 显示剩余秒数，不修改原始起点。
    pub fn remaining(&self) -> u64 {
        TTL.saturating_sub(self.created.elapsed()).as_secs()
    }
    /// 仅消费后的内部副本可执行，提交文件前再次核对版本和外部授权。
    pub fn apply(
        &self,
        port: &impl EditorPort,
        scope: &editor::Scope,
        live: &dyn Fn() -> bool,
    ) -> Result<(), State> {
        let guard = || {
            let r = crate::review::open(port, scope.page.clone(), &scope.repo, None, None)?;
            if !live()
                || !self.current()
                || r.tree != scope.tree
                || revision(&r, &scope.page.version)? != self.version
                || note(&r, self.note)?.change.path != self.path
            {
                return Err(invalid("批准已失效"));
            }
            Ok(())
        };
        if self.state != State::Started || guard().is_err() {
            return Err(State::Stale);
        }
        let file = port.file(scope, &self.path).map_err(|_| State::Stale)?;
        let (before, out) = replace(&file.raw, self.line, &self.after).map_err(|_| State::Stale)?;
        if before != self.before || file.blocked.is_some() {
            return Err(State::Stale);
        }
        editor::save_checked(port, scope, &file, &out, Some(&guard)).map_err(|_| State::Unknown)?;
        Ok(())
    }
}

/// 同一授权内只存有界待审集合，完整载荷不写入磁盘。
#[derive(Default)]
pub struct Queue(Vec<Ticket>);
impl Queue {
    /// 连接断开或重新绑定后，旧的未决请求不能继续审批。
    pub fn revoke(&mut self, client: Uuid) {
        self.expire();
        for t in self
            .0
            .iter_mut()
            .filter(|t| t.client == client && t.state == State::Pending)
        {
            t.state = State::Cancelled
        }
    }
    /// 每次查询或决策均使超时项失效。
    fn expire(&mut self) {
        for t in &mut self.0 {
            if t.state == State::Pending && !t.current() {
                t.state = State::Expired
            }
        }
    }
    /// 只展示未决项。
    pub fn pending(&mut self) -> Vec<Ticket> {
        self.expire();
        self.0
            .iter()
            .filter(|t| t.state == State::Pending)
            .cloned()
            .collect()
    }
    /// 只允许发起连接按幂等键查询和撤销，不可通过上下文重放变参。
    pub fn find(
        &mut self,
        client: Uuid,
        key: Uuid,
        input: Option<&Fingerprint>,
        cancel: bool,
    ) -> Result<Option<Ticket>, &'static str> {
        self.expire();
        let Some(t) = self
            .0
            .iter_mut()
            .find(|t| t.client == client && t.key == key)
        else {
            return Ok(None);
        };
        if input.is_some_and(|d| d != &t.input) {
            return Err("KEY_CONFLICT");
        }
        if cancel && t.state == State::Pending {
            t.state = State::Cancelled
        }
        Ok(Some(t.clone()))
    }
    /// 保存批准前态，超出容量由本人关闭后重新授权，绝不遗忘已消费键。
    pub fn push(&mut self, t: Ticket) -> Result<Ticket, &'static str> {
        if let Some(prev) = self.find(t.client, t.key, Some(&t.input), false)? {
            return Ok(prev);
        }
        if self.0.len() >= 128 || self.pending().len() >= 12 {
            return Err("QUEUE_FULL");
        }
        self.0.push(t.clone());
        Ok(t)
    }
    /// 先标记消费，后尝试写入。拒绝或写入失败也不能重复批准。
    pub fn decide(&mut self, id: Uuid, digest: &Fingerprint, approve: bool) -> io::Result<Ticket> {
        self.expire();
        let t = self
            .0
            .iter_mut()
            .find(|t| t.id == id && t.digest == *digest && t.state == State::Pending)
            .ok_or_else(|| invalid("批准已过期、已处理或摘要变化"))?;
        t.state = if approve {
            State::Started
        } else {
            State::Denied
        };
        Ok(t.clone())
    }
    /// 只回填自己已消费的一条，永不恢复 Pending。
    pub fn finish(&mut self, id: Uuid, result: Result<(), State>) {
        if let Some(t) = self
            .0
            .iter_mut()
            .find(|t| t.id == id && t.state == State::Started)
        {
            t.state = match result {
                Ok(()) => State::Applied,
                Err(State::Stale) => State::Stale,
                Err(_) => State::Unknown,
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    /// 纯内存申请，不依赖真实工作树。
    fn ticket() -> Ticket {
        Ticket {
            id: Uuid::new_v4(),
            client: Uuid::new_v4(),
            key: Uuid::new_v4(),
            note: Uuid::new_v4(),
            path: "a.rs".into(),
            line: 1,
            before: "old".into(),
            after: "new".into(),
            digest: Fingerprint::bytes(b"original"),
            state: State::Pending,
            created: Instant::now(),
            version: "v1".into(),
            input: Fingerprint::bytes(b"input"),
        }
    }
    /// 同键冲突和重复批准均不可执行。
    #[test]
    fn once() -> Result<(), &'static str> {
        let mut q = Queue::default();
        let t = q.push(ticket())?;
        assert!(q.find(Uuid::new_v4(), t.key, None, true)?.is_none());
        assert!(q.find(t.client, t.key, Some(&t.digest), false).is_err());
        assert!(q.decide(t.id, &t.input, true).is_err());
        assert!(q.decide(t.id, &t.digest, true).is_ok());
        q.finish(t.id, Ok(()));
        assert_eq!(q.push(t.clone())?.state, State::Applied);
        assert!(q.decide(t.id, &t.digest, true).is_err());
        Ok(())
    }
    /// 撤销、拒绝和过期都不能再批准。
    #[test]
    fn decline() -> Result<(), &'static str> {
        let mut q = Queue::default();
        let t = q.push(ticket())?;
        q.find(t.client, t.key, None, true)?;
        assert!(q.decide(t.id, &t.digest, true).is_err());
        let t = q.push(ticket())?;
        assert!(q.decide(t.id, &t.digest, false).is_ok());
        assert!(q.decide(t.id, &t.digest, true).is_err());
        let mut t = ticket();
        t.created -= TTL;
        q.push(t.clone())?;
        assert!(q.decide(t.id, &t.digest, true).is_err());
        Ok(())
    }
    /// 定向替换不能扩到第二行。
    #[test]
    fn one_line() -> io::Result<()> {
        assert_eq!(replace("a\r\nb\r\n", 2, "c")?.1, "a\r\nc\r\n");
        assert!(replace("a", 2, "c").is_err());
        assert!(replace("a", 1, "b\nc").is_err());
        Ok(())
    }
    /// 只撤销离线连接的请求，不影响同目标的其他人。
    #[test]
    fn revoke_connection() -> Result<(), &'static str> {
        let mut q = Queue::default();
        let a = q.push(ticket())?;
        let b = q.push(ticket())?;
        q.revoke(a.client);
        assert!(q.decide(a.id, &a.digest, true).is_err());
        assert!(q.decide(b.id, &b.digest, true).is_ok());
        Ok(())
    }
}
