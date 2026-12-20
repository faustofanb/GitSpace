//! 需求内单仓审阅。选择与人工作用域在应用端核对，持锁后必须从磁盘重新生成内容。

use crate::{
    documents::Page,
    invalid,
    policy::Fingerprint,
    trees::{Step, TreePort, preview_tree},
};
use gitspace_domain::{
    history::{Change, Oid, Side},
    review::{
        Comparison, NoteState, Position, Selection, relocate, snapshot_allowed, stage_allowed,
    },
    trees::{Binding, Task},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};
pub use uuid::Uuid;

/// 提交、语义索引、工作文件和来源配置共同确定一轮审阅。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    /// 当前提交。
    pub head: Oid,
    /// 零阶段和冲突条目的语义摘要。
    pub index: Fingerprint,
    /// Git 可见变更的内容摘要。
    pub work: Fingerprint,
    /// 本仓有效规则版本。
    pub policy: Fingerprint,
}

/// 审阅锁跨入口有效。工作树版本漂移时，旧审批不再用于放行。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Book {
    /// 上次核对的输入。
    pub version: Option<Stamp>,
    /// 已逐项复核的差异。
    pub accepted: Vec<Change>,
    /// 保留暂存的路径。
    pub protected: BTreeSet<PathBuf>,
    /// 最近人工操作标识。
    pub revision: Option<Uuid>,
}

impl Book {
    /// 接受额外的已暂存路径只能扩大保护，不得自动解锁原暂存。
    pub fn bind(&mut self, version: &Stamp, changes: &[Change]) {
        if self.version.as_ref() != Some(version) {
            self.accepted.clear();
            self.version = Some(version.clone())
        }
        for c in changes.iter().filter(|c| c.side == Side::Index) {
            self.protected.insert(c.path.clone());
            self.protected.extend(c.previous.clone());
        }
    }
}

/// 只在批注文档内保存锚点和讨论，不把代码原文写入 Markdown。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    /// 唯一标识。
    pub id: Uuid,
    /// 工作区及任务身份。
    pub task: Fingerprint,
    /// 原绑定操作。
    pub binding: Uuid,
    /// 需求轮次。
    pub round: u64,
    /// 包含新旧路径和侧别。
    pub change: Change,
    /// 删除行定位在左侧。
    pub left: bool,
    /// 初始行号。
    pub start: usize,
    /// 终止行号。
    pub end: usize,
    /// 所选侧完整内容摘要。
    pub blob: Fingerprint,
    /// 定位文本摘要。
    pub context: Fingerprint,
    /// 允许保存时的私有前像标识。
    pub snapshot: Option<Uuid>,
    /// 核销状态。
    pub state: NoteState,
    /// 打回和回应记录。
    pub messages: Vec<String>,
}

/// 工作树查询还包括与其他同仓需求的路径碰撞，不跨工作区收集。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Facts {
    /// 输入版本。
    pub stamp: Stamp,
    /// 基线、索引和工作区全量变更。
    pub changes: Vec<Change>,
    /// 尚未结束的 Git 操作。
    pub operation: Option<String>,
    /// 同仓不同树的重叠提示。
    pub overlap: Vec<String>,
}

/// 实际两侧字节和版本，与展示用的文字严格分开。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sides {
    /// 修改前字节。
    pub left: Vec<u8>,
    /// 修改后字节。
    pub right: Vec<u8>,
    /// 是否可以安全选行。
    pub ordinary: bool,
    /// 无可拆分文本时的说明。
    pub fallback: String,
}

impl Sides {
    /// 捕获用户看到的原始两侧，文件名相同而内容变化也会失效。
    pub fn identity(&self, comparison: Option<&Comparison>) -> io::Result<Fingerprint> {
        Fingerprint::of(&(
            Fingerprint::bytes(&self.left),
            Fingerprint::bytes(&self.right),
            self.ordinary,
            // 比较器有时间上限，同一原件也必须保证行位置与块划分未改变。
            comparison.map(|c| {
                c.0.iter()
                    .map(|l| (l.old, l.new, l.hunk))
                    .collect::<Vec<_>>()
            }),
        ))
    }
}

/// 只在用户显式选择批注时读取一份允许的返工前像。
#[derive(Clone, Debug)]
pub struct Rework {
    /// 所选批注。
    pub note: Uuid,
    /// 返工后的定位。
    pub position: Position,
    /// 与前像相比的变化。
    pub delta: Option<Comparison>,
}

/// 当前提交批准结果不能由界面修改。文件没有安全的文本表示时保留 Git 的差异证据。
#[derive(Clone, Debug)]
pub struct Review {
    /// 主记录范围。
    pub task: Task,
    /// 实际任务检出。
    pub tree: Binding,
    /// Git 实况。
    pub facts: Facts,
    /// 审阅凭据。
    pub book: Book,
    /// 本需求批注文档。
    pub notes: Vec<Note>,
    /// 精确选中的差异。
    pub current: Option<Change>,
    /// 逐行比较结果。
    pub lines: Option<Comparison>,
    /// 返工增量与定位。
    pub rework: Option<Rework>,
    /// 二进制和超限提示。
    pub fallback: String,
    /// 主记录。
    page: Arc<Page>,
    /// 重验摘要。
    versions: Fingerprint,
    /// 当前两侧。
    selected: Option<Sides>,
    /// 前像限制。
    snapshot_limit: usize,
    /// 审批起算时间。
    opened: SystemTime,
}

impl Review {
    /// 任何输入改变都会使前次批准过期。
    pub fn stale(&self) -> bool {
        self.book
            .version
            .as_ref()
            .is_some_and(|s| s != &self.facts.stamp)
    }
    /// 仅返回本仓本轮批注。
    pub fn comments(&self) -> impl Iterator<Item = &Note> {
        self.notes
            .iter()
            .filter(|n| n.binding == self.tree.receipt && n.round == self.task.round)
    }
    /// 送验和提交前共用，尚未核销或存在运行时额外修改均不能跳过。
    pub fn blockers(&self) -> Vec<String> {
        let mut out = vec![];
        if self.stale() {
            out.push("审阅版本已过期".into())
        }
        if self.comments().any(|n| n.state != NoteState::Resolved) {
            out.push("仍有未核销批注".into())
        }
        if self.facts.operation.is_some() {
            out.push("存在未完成的 Git 操作".into())
        }
        if self
            .facts
            .changes
            .iter()
            .any(|c| matches!(c.side, Side::Working | Side::Conflict | Side::New))
        {
            out.push("存在未暂存、未跟踪或冲突文件".into())
        }
        if self
            .facts
            .changes
            .iter()
            .any(|c| !self.book.accepted.contains(c))
        {
            out.push("有未逐项审阅的内容".into())
        }
        out
    }

    /// 同路径两侧并存时拒绝整文件覆盖。
    pub fn partial_required(&self) -> bool {
        self.current.as_ref().is_some_and(|c| {
            self.facts
                .changes
                .iter()
                .any(|other| other.side == Side::Index && other.path == c.path)
        })
    }

    /// 以原索引字节和选中行建立精确的新内容。整文件走 Git 自身的规范化。
    pub fn staging(&self, selection: &Selection) -> io::Result<Option<Vec<u8>>> {
        let change = self.current.as_ref().ok_or_else(|| invalid("请先选文件"))?;
        if !self.facts.changes.contains(change) {
            return Err(invalid("批注所指的原路径已没有待暂存的差异"));
        }
        let sides = self
            .selected
            .as_ref()
            .ok_or_else(|| invalid("文件不可读"))?;
        stage_allowed(change, self.partial_required(), sides.ordinary, selection)
            .map_err(invalid)?;
        if selection == &Selection::File {
            return Ok(None);
        }
        let lines = self
            .lines
            .as_ref()
            .ok_or_else(|| invalid("不能安全地拆分文件"))?;
        let bytes = lines.stage(selection).map_err(invalid)?;
        if bytes == sides.left {
            return Err(invalid("选区未形成有效变化"));
        }
        Ok(Some(bytes))
    }
}

/// UI 与受限客户端共享命令。响应是唯一可由外部协作者提出的批注动作。
#[derive(Clone, Debug, Serialize)]
pub enum Edit {
    /// 确认部分或整个文件。
    Stage(Selection),
    /// 人工审阅通过。
    Accept,
    /// 确认重新审阅。
    Recheck,
    /// 人工打回。
    Reject(usize, String),
    /// 协作者回应。
    Respond(Uuid, String),
    /// 人工复核完成。
    Resolve(Uuid),
    /// 再次打回。
    Again(Uuid, String),
    /// 改名或歧义时手动重选。
    Move(Uuid, usize),
}

impl Edit {
    /// 明确当前批准的操作。
    pub fn label(&self) -> &'static str {
        match self {
            Self::Stage(Selection::File) => "暂存文件",
            Self::Stage(Selection::Hunk(_)) => "暂存变更块",
            Self::Stage(Selection::Lines(_)) => "暂存选中行",
            Self::Accept => "通过此项",
            Self::Recheck => "清除失效批准并复审",
            Self::Reject(..) => "批注并打回",
            Self::Respond(..) => "回应批注",
            Self::Resolve(_) => "人工核销",
            Self::Again(..) => "再次打回",
            Self::Move(..) => "重定位批注",
        }
    }
}

/// 持久化和索引发布所需的最小端口。
pub trait ReviewPort: TreePort {
    /// 索引内容不含文件系统缓存信息，供送验和命令重检共用。
    fn semantic_index(&self, tree: &Binding) -> io::Result<Fingerprint>;
    /// 每次都从实际任务树和基线重读。
    fn facts(&self, tree: &Binding, policy: &Fingerprint) -> io::Result<Facts>;
    /// 读取两侧，不把行号当字节偏移。
    fn sides(&self, tree: &Binding, change: &Change) -> io::Result<Sides>;
    /// 读取非缓存的审阅锁。
    fn book(&self, task: &Task) -> io::Result<Book>;
    /// 读取同需求批注文档全部轮次，保存时保留其他仓和其他轮次。
    fn notes(&self, page: &Page) -> io::Result<Vec<Note>>;
    /// 仅读取由当前区生成的指定快照。
    fn snapshot(&self, task: &Task, id: Uuid) -> io::Result<Option<Vec<u8>>>;
    /// 执行前必须持锁重读。
    fn apply_review(&self, approved: Approval<'_>) -> io::Result<()>;
}

/// 打开一仓全量变更，按路径和侧别保持选择，不把旧下标套到新结果上。
pub fn open(
    port: &impl ReviewPort,
    page: Arc<Page>,
    repo: &str,
    wanted: Option<&Change>,
    note: Option<Uuid>,
) -> io::Result<Review> {
    let p = preview_tree(port, page.clone(), repo, false)?;
    let data = p.data();
    if data.step != Step::Ready {
        return Err(invalid("请先在工作树面板完成本仓初始化"));
    }
    let tree = data.tree.clone().ok_or_else(|| invalid("缺少受管任务树"))?;
    let task = data.task.clone();
    let facts = port.facts(&tree, &data.config)?;
    let book = port.book(&task)?;
    let notes = port.notes(&page)?;
    let requested = note.and_then(|id| {
        notes
            .iter()
            .find(|n| n.id == id && n.binding == tree.receipt && n.round == task.round)
    });
    let matches = |c: &Change, r: &Change| c.path == r.path || c.previous.as_ref() == Some(&r.path);
    let current = wanted
        .and_then(|r| facts.changes.iter().find(|c| *c == r))
        .or_else(|| wanted.and_then(|r| facts.changes.iter().find(|c| matches(c, r))))
        .or_else(|| requested.and_then(|n| facts.changes.iter().find(|c| matches(c, &n.change))))
        .cloned()
        // 完全还原后 Git 不再列出该文件。只读核对原路径，禁止据此新增暂存条目。
        .or_else(|| {
            requested.map(|n| Change {
                path: n.change.path.clone(),
                code: '=',
                previous: None,
                side: Side::Working,
            })
        })
        .or_else(|| facts.changes.first().cloned());
    let selected = current.as_ref().map(|c| port.sides(&tree, c)).transpose()?;
    let lines = selected
        .as_ref()
        .and_then(|s| Comparison::text(&s.left, &s.right));
    let fallback = selected
        .as_ref()
        .map(|s| s.fallback.clone())
        .unwrap_or_default();
    let rework = if let (Some(n), Some(s), Some(c)) = (requested, selected.as_ref(), &current) {
        let old = n
            .snapshot
            .map(|id| port.snapshot(&task, id))
            .transpose()?
            .flatten()
            .filter(|bytes| {
                Fingerprint::bytes(bytes) == n.blob
                    && snapshot_allowed(&n.change.path, bytes, data.snapshot_limit)
            });
        let right = if n.left && n.change == *c {
            &s.left
        } else {
            &s.right
        };
        let same = Fingerprint::bytes(right) == n.blob;
        let position = if !matches(c, &n.change) {
            Position::Ambiguous
        } else if c.code == '=' && s.right.is_empty() && s.left.is_empty() {
            Position::Empty
        } else if same {
            Position::At(n.start)
        } else if let Some(raw) = &old
            && let (Ok(a), Ok(b)) = (std::str::from_utf8(raw), std::str::from_utf8(right))
        {
            relocate(a, n.start, n.end, b)
        } else {
            Position::Ambiguous
        };
        Some(Rework {
            note: n.id,
            position,
            delta: old.and_then(|a| Comparison::text(&a, right)),
        })
    } else {
        None
    };
    let selected_hash = selected.as_ref().map(|s| {
        (
            Fingerprint::bytes(&s.left),
            Fingerprint::bytes(&s.right),
            s.ordinary,
        )
    });
    let versions = Fingerprint::of(&(
        &facts,
        &book,
        &notes,
        &tree,
        &page.version,
        &current,
        &lines,
        rework.as_ref().map(|v| (v.note, v.position, &v.delta)),
        selected_hash,
    ))?;
    Ok(Review {
        task,
        tree,
        facts,
        book,
        notes,
        current,
        lines,
        rework,
        fallback,
        page,
        versions,
        selected,
        snapshot_limit: data.snapshot_limit,
        opened: SystemTime::now(),
    })
}

/// 经人工确认的计划，不接受页面传入的索引名、任意补丁或新状态。
pub struct Approval<'a> {
    review: &'a Review,
    edit: Edit,
    id: Uuid,
}

/// 单次已验证更新。局部内容仅供临时索引，快照只进本区私有存储。
pub struct Update {
    /// 需发布的审阅凭据。
    pub book: Book,
    /// 外层标识是否暂存，内层为空表示整文件。
    pub stage: Option<Option<Vec<u8>>>,
    /// 条件更新的批注集合。
    pub notes: Option<Vec<Note>>,
    /// 可选的受保护前像。
    pub snapshot: Option<(Uuid, Vec<u8>)>,
}

impl Approval<'_> {
    /// 仅以原视图的本区仓身份申请锁。
    pub fn review(&self) -> &Review {
        self.review
    }
    /// 核对主记录，防止切区或移树后写回旧对象。
    pub fn page(&self) -> &Page {
        &self.review.page
    }
    /// 锁内重新生成同一份审阅证据，过期或任何外部漂移都必须回到人工复审。
    pub fn recheck(&self, port: &impl ReviewPort) -> io::Result<Update> {
        let old = self.review;
        let repo = old
            .task
            .primary
            .relative_path
            .to_str()
            .ok_or_else(|| invalid("仓名编码"))?;
        let fresh = open(
            port,
            old.page.clone(),
            repo,
            old.current.as_ref(),
            old.rework.as_ref().map(|r| r.note),
        )?;
        if old.opened.elapsed().map_err(io::Error::other)? > Duration::from_secs(300)
            || fresh.versions != old.versions
        {
            return Err(invalid(
                "审批过期或暂存区、工作文件、批注有变化，请刷新复审",
            ));
        }
        let r = &fresh;
        if r.stale() && !matches!(self.edit, Edit::Recheck | Edit::Respond(..)) {
            return Err(invalid("原批准已失效，请开始复审"));
        }
        if r.facts.operation.is_some() && matches!(self.edit, Edit::Stage(_) | Edit::Accept) {
            return Err(invalid("存在未完成的 Git 操作，请先核对冲突"));
        }
        let mut book = r.book.clone();
        // 返工会改变工作文件。协作者可以追加回应，但不得替人接受漂移后的版本。
        if !matches!(self.edit, Edit::Respond(..)) {
            book.bind(&r.facts.stamp, &r.facts.changes);
        }
        book.revision = Some(self.id);
        let mut update = Update {
            book,
            stage: None,
            notes: None,
            snapshot: None,
        };
        let file = || r.current.as_ref().ok_or_else(|| invalid("未选文件"));
        let mut notes = r.notes.clone();
        match &self.edit {
            Edit::Stage(selection) => update.stage = Some(r.staging(selection)?),
            Edit::Recheck => update.book.accepted.clear(),
            Edit::Accept => {
                let c = file()?;
                if !matches!(c.side, Side::Index | Side::Commit { .. })
                    || r.comments()
                        .any(|n| n.state != NoteState::Resolved && n.change.path == c.path)
                {
                    return Err(invalid("请先暂存修改并核销未完成批注"));
                }
                if !update.book.accepted.contains(c) {
                    update.book.accepted.push(c.clone())
                }
            }
            other => {
                let message = |s: &str| -> io::Result<String> {
                    if s.trim().is_empty() || s.len() > 8192 {
                        return Err(invalid("批注或回应须有内容且不超过 8 KiB"));
                    }
                    Ok(s.trim().to_owned())
                };
                let note_for = |id: &Uuid| {
                    r.comments()
                        .find(|n| n.id == *id && n.state != NoteState::Resolved)
                        .ok_or_else(|| invalid("批注不在当前仓或已核销"))
                };
                let (mut n, row) = match other {
                    Edit::Reject(i, text) => {
                        let note = Note {
                            id: self.id,
                            task: Fingerprint::of(&r.task)?,
                            binding: r.tree.receipt,
                            round: r.task.round,
                            change: file()?.clone(),
                            left: false,
                            start: 0,
                            end: 0,
                            blob: Fingerprint::bytes(&[]),
                            context: Fingerprint::bytes(&[]),
                            snapshot: None,
                            state: NoteState::Open,
                            messages: vec![message(text)?],
                        };
                        (note, Some(*i))
                    }
                    Edit::Respond(id, text) => {
                        let mut n = note_for(id)?.clone();
                        if n.state != NoteState::Open {
                            return Err(invalid("该批注已有回应，等待人工复审"));
                        }
                        n.messages.push(format!("回应 · {}", message(text)?));
                        n.state = NoteState::Answered;
                        (n, None)
                    }
                    Edit::Resolve(id) => {
                        let mut n = note_for(id)?.clone();
                        if !r.rework.as_ref().is_some_and(|re| {
                            re.note == *id
                                && matches!(re.position, Position::At(_) | Position::Empty)
                        }) {
                            return Err(invalid("批注需人工定位后复审"));
                        }
                        n.state = NoteState::Resolved;
                        (n, None)
                    }
                    Edit::Again(id, text) => {
                        let mut n = note_for(id)?.clone();
                        n.messages.push(format!("再次打回 · {}", message(text)?));
                        n.state = NoteState::Open;
                        let at = r
                            .rework
                            .as_ref()
                            .filter(|re| re.note == *id)
                            .and_then(|re| match re.position {
                                Position::At(i) => Some(i),
                                _ => None,
                            })
                            .ok_or_else(|| invalid("请先重定位批注"))?;
                        let i = r
                            .lines
                            .as_ref()
                            .and_then(|c| {
                                c.0.iter().position(|line| {
                                    if n.left && r.current.as_ref() == Some(&n.change) {
                                        line.old == Some(at)
                                    } else {
                                        line.new == Some(at)
                                    }
                                })
                            })
                            .ok_or_else(|| invalid("目标行已失效"))?;
                        (n, Some(i))
                    }
                    Edit::Move(id, i) => (note_for(id)?.clone(), Some(*i)),
                    _ => return Err(invalid("不支持的批注操作")),
                };
                if let Some(i) = row {
                    let c = file()?;
                    let line = r
                        .lines
                        .as_ref()
                        .and_then(|l| l.0.get(i))
                        .ok_or_else(|| invalid("请在完整差异选择目标行"))?;
                    let sides = r.selected.as_ref().ok_or_else(|| invalid("没有文本内容"))?;
                    n.change = c.clone();
                    n.left = line.new.is_none();
                    n.start = line.new.or(line.old).ok_or_else(|| invalid("没有行号"))?;
                    n.end = n.start;
                    n.context = Fingerprint::bytes(line.text.as_bytes());
                    let raw = if n.left { &sides.left } else { &sides.right };
                    n.blob = Fingerprint::bytes(raw);
                    n.snapshot = None;
                    if snapshot_allowed(&c.path, raw, r.snapshot_limit)
                        && c.previous
                            .as_ref()
                            .is_none_or(|old| snapshot_allowed(old, raw, r.snapshot_limit))
                    {
                        n.snapshot = Some(self.id);
                        update.snapshot = Some((self.id, raw.clone()));
                    }
                }
                update.book.accepted.retain(|c| c.path != n.change.path);
                if let Some(item) = notes.iter_mut().find(|old| old.id == n.id) {
                    *item = n
                } else {
                    notes.push(n)
                }
                update.notes = Some(notes)
            }
        }
        Ok(update)
    }
}

/// 仅供原生用户动作使用，协议端只能使用 respond。
pub fn confirm(port: &impl ReviewPort, review: &Review, edit: Edit) -> io::Result<()> {
    port.apply_review(Approval {
        review,
        edit,
        id: Uuid::new_v4(),
    })
}

/// 受限协作者不能生成核销、暂存或复审的批准。
pub fn respond(
    port: &impl ReviewPort,
    review: &Review,
    note: Uuid,
    text: String,
) -> io::Result<()> {
    confirm(port, review, Edit::Respond(note, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 任一版本漂移清除批准，不能顺带丢弃上次人工暂存保护的路径。
    #[test]
    fn approval_expires_without_unlocking_staged_paths() -> io::Result<()> {
        let stamp = Stamp {
            head: Oid::parse(&"a".repeat(40)).ok_or_else(|| invalid("测试对象"))?,
            index: Fingerprint::bytes(b"index"),
            work: Fingerprint::bytes(b"work"),
            policy: Fingerprint::bytes(b"policy"),
        };
        let file = Change {
            side: Side::Index,
            code: 'R',
            previous: Some("before".into()),
            path: "after".into(),
        };
        let mut book = Book::default();
        book.bind(&stamp, std::slice::from_ref(&file));
        book.accepted.push(file);
        book.bind(&stamp, &[]);
        assert_eq!(book.accepted.len(), 1);
        for now in [
            Stamp {
                index: Fingerprint::bytes(b"other"),
                ..stamp.clone()
            },
            Stamp {
                policy: Fingerprint::bytes(b"edited"),
                ..stamp.clone()
            },
            Stamp {
                work: Fingerprint::bytes(b"changed"),
                ..stamp.clone()
            },
        ] {
            let mut next = book.clone();
            next.bind(&now, &[]);
            assert!(next.accepted.is_empty());
            assert_eq!(
                next.protected,
                [PathBuf::from("before"), PathBuf::from("after")].into()
            );
        }
        Ok(())
    }
}
