//! 可复核的行选择与批注定位。领域层不对 Git 或文件系统做写入。

use crate::history::{Change, Side};
use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};
use std::{collections::BTreeSet, path::Path, time::Duration};

/// 原始行保留换行符。编号从一开始，缺失侧为 None。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Line {
    /// 旧文件行号。
    pub old: Option<usize>,
    /// 新文件行号。
    pub new: Option<usize>,
    /// 所属的连续变更段。
    pub hunk: Option<usize>,
    /// 包括原始 LF 或 CRLF。
    pub text: String,
}

impl Line {
    /// 左右行号决定当前行是否参与选区。
    pub fn sign(&self) -> char {
        match (self.old, self.new) {
            (None, Some(_)) => '+',
            (Some(_), None) => '-',
            _ => ' ',
        }
    }
}

/// 每个原始输入都在服务端重算，行索引仅相对这个不可变序列有效。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Comparison(pub Vec<Line>);

/// 整文件与纯文本局部修改分开授权。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Selection {
    /// 包括新增、删除和模式变更。
    File,
    /// 仅连续变更段。
    Hunk(usize),
    /// 当前比较中的选定增删行。
    Lines(BTreeSet<usize>),
}

impl Comparison {
    /// 超大文件、含 NUL 或非 UTF-8 时不提供部分暂存。
    pub fn text(old: &[u8], new: &[u8]) -> Option<Self> {
        if old.len() + new.len() > 2 * 1024 * 1024 || old.contains(&0) || new.contains(&0) {
            return None;
        }
        let (a, b) = (
            std::str::from_utf8(old).ok()?,
            std::str::from_utf8(new).ok()?,
        );
        let diff = TextDiff::configure()
            .timeout(Duration::from_millis(180))
            .diff_lines(a, b);
        let mut group = 0;
        let mut after = 4;
        let mut lines = vec![];
        for change in diff.iter_all_changes() {
            if lines.len() >= 100_000 {
                return None;
            }
            let hunk = if change.tag() == ChangeTag::Equal {
                after += 1;
                None
            } else {
                if after > 3 {
                    group += 1
                }
                after = 0;
                Some(group)
            };
            lines.push(Line {
                old: change.old_index().map(|i| i + 1),
                new: change.new_index().map(|i| i + 1),
                hunk,
                text: change.value().into(),
            })
        }
        Some(Self(lines))
    }

    /// 由旧索引逐行构造候选 blob。未选的删除保持原状，未选的增加不进入结果。
    pub fn stage(&self, choice: &Selection) -> Result<Vec<u8>, String> {
        if let Selection::Lines(rows) = choice
            && rows
                .iter()
                .any(|i| self.0.get(*i).is_none_or(|l| l.hunk.is_none()))
        {
            return Err("选区不属于当前增删行".into());
        }
        let mut accepted = false;
        let mut bytes = Vec::new();
        for (i, line) in self.0.iter().enumerate() {
            let selected = match choice {
                Selection::File => line.hunk.is_some(),
                Selection::Hunk(id) => line.hunk == Some(*id),
                Selection::Lines(rows) => rows.contains(&i),
            };
            accepted |= selected;
            if if selected {
                line.new.is_some()
            } else {
                line.old.is_some()
            } {
                if !bytes.is_empty() && !bytes.ends_with(b"\n") {
                    return Err("选区会把无换行的文件尾拼进下一行，请扩大选区".into());
                }
                bytes.extend_from_slice(line.text.as_bytes());
            }
        }
        if !accepted {
            return Err("未选择可暂存的变化".into());
        }
        Ok(bytes)
    }

    /// 保留实际两侧行号，折叠无变更区间。批注可定位到未改动的上下文。
    pub fn visible(&self, full: bool) -> Vec<usize> {
        if full {
            return (0..self.0.len()).collect();
        }
        let mut rows = vec![];
        for (i, _) in self.0.iter().enumerate().filter(|(_, l)| l.hunk.is_some()) {
            let start = rows.last().map_or(0, |i| i + 1).max(i.saturating_sub(3));
            rows.extend(start..(i + 4).min(self.0.len()));
        }
        rows
    }
}

/// 局部暂存只对未改名且没有内容转换的普通工作文件开放。
pub fn can_stage_parts(change: &Change, normal: bool) -> bool {
    normal && change.side == Side::Working && change.code == 'M' && change.previous.is_none()
}

/// 已暂存与未暂存混合时不能用整文件覆盖原索引。二进制或改名不能当作普通文本切分。
pub fn stage_allowed(
    change: &Change,
    mixed: bool,
    normal: bool,
    selection: &Selection,
) -> Result<(), String> {
    if !matches!(change.side, Side::Working | Side::New) {
        return Err("只能暂存当前工作区或未跟踪的变化".into());
    }
    if selection == &Selection::File {
        if mixed {
            return Err("同文件已有暂存内容，请逐块或逐行核对".into());
        }
    } else if !can_stage_parts(change, normal) {
        return Err("此变化只允许整项处理".into());
    }
    Ok(())
}

/// 快照的收紧上限。内置敏感文件和明显凭据不允许被下层配置放宽。
pub fn snapshot_allowed(path: &Path, bytes: &[u8], limit: usize) -> bool {
    if limit == 0 || bytes.len() > limit.min(1024 * 1024) || bytes.contains(&0) {
        return false;
    }
    let Ok(raw) = std::str::from_utf8(bytes) else {
        return false;
    };
    let name = path.to_string_lossy().to_lowercase();
    let secret = [
        ".env",
        "password",
        "passwd",
        "private",
        "credential",
        "secret",
        ".pem",
        ".key",
        ".p12",
        ".pfx",
        ".netrc",
        ".npmrc",
        "id_rsa",
        "id_ed25519",
        "token",
        "kubeconfig",
    ];
    let body = raw.to_ascii_lowercase();
    !secret.iter().any(|key| name.contains(key))
        && ![
            "password",
            "passwd",
            "secret",
            "authorization",
            "access_token",
            "api_key",
            "apikey",
            "private key",
            "bearer ",
            "github_pat_",
            "ghp_",
            "ssh-rsa",
            "akia",
        ]
        .iter()
        .any(|v| body.contains(v))
}

/// 定位结果带有显式歧义，不能按旧行号猜测。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Position {
    /// 原路径已无内容或已移除，须人工确认整项或手动改选文件。
    Empty,
    /// 唯一的位置，从一开始。
    At(usize),
    /// 目标不存在、重复或上下文不足，需人工重选。
    Ambiguous,
}

/// 返工前后的落点。先比对整段文本，再以两侧上下文定位被完全改写的一行。
pub fn relocate(old: &str, start: usize, end: usize, new: &str) -> Position {
    let (a, b) = (
        old.lines().collect::<Vec<_>>(),
        new.lines().collect::<Vec<_>>(),
    );
    if start == 0 || end < start || end > a.len() {
        return Position::Ambiguous;
    }
    if old == new {
        return Position::At(start);
    }
    let selected = &a[start - 1..end];
    let mut matches = b
        .windows(selected.len())
        .enumerate()
        .filter(|(_, w)| *w == selected)
        .map(|(i, _)| i + 1);
    if let Some(first) = matches.next() {
        return if matches.next().is_some() {
            Position::Ambiguous
        } else {
            Position::At(first)
        };
    }
    if start <= 1 || end >= a.len() {
        return Position::Ambiguous;
    }
    let span = selected.len() + 2;
    let mut candidates = b
        .windows(span)
        .enumerate()
        .filter(|(_, w)| w[0] == a[start - 2] && w[span - 1] == a[end]);
    match (candidates.next(), candidates.next()) {
        (Some((i, _)), None) => Position::At(i + 2),
        _ => Position::Ambiguous,
    }
}

/// AI 回复不具备核销效力。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoteState {
    /// 人工打回。
    Open,
    /// 已回应，仍需人工复核。
    Answered,
    /// 人工确认解决。
    Resolved,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 多块精确重构，以真实索引为左侧，不能从 HEAD 丢掉用户原有内容。
    #[test]
    fn partial_selection_preserves_index_crlf_and_missing_newline() -> Result<(), String> {
        let old = b"staged\r\nold\r\n1\r\n2\r\n3\r\n4\r\nend";
        let new = b"staged\r\nnew\r\n1\r\n2\r\n3\r\n4\r\nlast";
        let cmp = Comparison::text(old, new).ok_or("缺少差异")?;
        assert_eq!(
            cmp.stage(&Selection::Hunk(1))?,
            b"staged\r\nnew\r\n1\r\n2\r\n3\r\n4\r\nend"
        );
        assert_eq!(
            cmp.stage(&Selection::Lines([1, 2].into()))?,
            cmp.stage(&Selection::Hunk(1))?
        );
        assert_eq!(
            cmp.stage(&Selection::Lines([2].into()))?,
            b"staged\r\nold\r\nnew\r\n1\r\n2\r\n3\r\n4\r\nend"
        );
        assert_eq!(
            cmp.stage(&Selection::Hunk(2))?,
            b"staged\r\nold\r\n1\r\n2\r\n3\r\n4\r\nlast"
        );
        assert_eq!(cmp.stage(&Selection::File)?, new);
        for rows in [BTreeSet::new(), [0].into(), [8].into(), [9].into()] {
            assert!(cmp.stage(&Selection::Lines(rows)).is_err())
        }
        assert!(cmp.stage(&Selection::Hunk(0)).is_err());
        Ok(())
    }

    /// 零字节文件和二进制不能混为一谈，折叠只影响行号映射。
    #[test]
    fn text_fallback_and_visible_context_do_not_modify_input() -> Result<(), String> {
        assert!(Comparison::text(b"abc", b"a\0b").is_none());
        assert!(Comparison::text(b"\xff", b"").is_none());
        assert!(Comparison::text(&vec![b'x'; 2 * 1024 * 1024], b"a").is_none());
        let empty = Comparison::text(b"", b"add").ok_or("空文件")?;
        assert_eq!(empty.stage(&Selection::Lines([0].into()))?, b"add");
        let cmp = Comparison::text(
            b"0\n1\n2\n3\n4\n5\n6\n7\n8\n",
            b"0\n1\n2\n3\n4\n5\n6\n7\n8\n9",
        )
        .ok_or("追加")?;
        assert_eq!(cmp.visible(false), vec![6, 7, 8, 9]);
        assert_eq!(cmp.visible(true).len(), 10);
        Ok(())
    }

    /// 混合区、改名、转换过滤和索引侧均不能误放行。
    #[test]
    fn mixed_files_require_explicit_safe_selection() {
        let mut c = Change {
            side: Side::Working,
            code: 'M',
            path: "work".into(),
            previous: None,
        };
        let part = Selection::Hunk(1);
        assert!(stage_allowed(&c, true, true, &Selection::File).is_err());
        assert!(stage_allowed(&c, true, true, &part).is_ok());
        assert!(stage_allowed(&c, false, false, &part).is_err());
        c.previous = Some("old".into());
        assert!(stage_allowed(&c, false, true, &part).is_err());
        c.side = Side::Index;
        assert!(stage_allowed(&c, false, true, &Selection::File).is_err());
    }

    /// 重复行和相同两侧上下文均不得按距离猜测。
    #[test]
    fn anchor_does_not_guess_among_duplicates() {
        let original = "left\ntarget\nright";
        for (edit, expected) in [
            ("other\ntarget\nx", Position::At(2)),
            ("other\nleft\nfixed\nright", Position::At(3)),
            ("target\ntarget", Position::Ambiguous),
            ("left\nnew\nright\nleft\nfixed\nright", Position::Ambiguous),
            ("", Position::Ambiguous),
        ] {
            assert_eq!(relocate(original, 2, 2, edit), expected)
        }
        assert_eq!(relocate(original, 0, 1, original), Position::Ambiguous);
    }

    /// 私密路径和内容的拒绝优先于下层放宽的大小上限。
    #[test]
    fn snapshot_honors_limits_and_sensitive_content() {
        let path = Path::new("src/item");
        assert!(snapshot_allowed(path, b"ok", 2));
        assert!(!snapshot_allowed(path, b"ok", 0));
        assert!(!snapshot_allowed(path, b"ok", 1));
        assert!(!snapshot_allowed(path, b"Authorization: fixture", 1024));
        assert!(!snapshot_allowed(Path::new("src/.env.dev"), b"data", 1024));
        assert!(!snapshot_allowed(path, b"non\0text", 1024));
    }
}
