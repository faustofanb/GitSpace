//! 可复核的行选择与批注定位。领域层不对 Git 或文件系统做写入。

use crate::history::{Change, Side};
use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};
use std::{collections::BTreeSet, ops::Range, path::Path, time::Duration};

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

/// 解析统一差异补丁头 `@@ -old[,count] +new[,count] @@...` 的起始行号。
pub fn parse_hunk_header_starts(line: &str) -> Option<(usize, usize)> {
    let rest = line.trim_end_matches('\r').strip_prefix("@@ -")?;
    let (old_tok, after_old) = rest.split_once(' ')?;
    let new_tok = after_old.strip_prefix('+')?.split(' ').next()?;
    if !after_old.contains(" @@") {
        return None;
    }
    let old_start = old_tok.split(',').next()?.parse::<usize>().ok()?;
    let new_start = new_tok.split(',').next()?.parse::<usize>().ok()?;
    Some((old_start, new_start))
}

/// 有界解析 Git 统一差异文本（≤4 MiB、≤50,000 行），返回 `Comparison` 与 hunk 行索引头表。
pub fn parse_unified_diff(
    raw: &str,
) -> Option<(Comparison, std::collections::BTreeMap<usize, String>)> {
    if raw.is_empty() || raw.len() > 4 * 1024 * 1024 {
        return None;
    }
    let mut lines: Vec<Line> = Vec::new();
    let mut hunk_headers: std::collections::BTreeMap<usize, String> =
        std::collections::BTreeMap::new();
    let mut in_hunk = false;
    let mut old_no = 0usize;
    let mut new_no = 0usize;
    let mut group = 0usize;
    let mut in_changed = false;

    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with("@@ -") {
            let Some((o, n)) = parse_hunk_header_starts(line) else {
                continue;
            };
            hunk_headers.insert(lines.len(), line.to_owned());
            old_no = o;
            new_no = n;
            in_hunk = true;
            in_changed = false;
            continue;
        }
        if line.starts_with("diff --git ") {
            in_hunk = false;
            in_changed = false;
            continue;
        }
        if !in_hunk {
            continue;
        }
        if line.starts_with('\\') {
            if let Some(last) = lines.last_mut()
                && last.text.ends_with('\n')
            {
                last.text.pop();
            }
            continue;
        }
        if lines.len() >= 50_000 {
            return None;
        }
        let mut chars = line.chars();
        let Some(prefix) = chars.next() else {
            lines.push(Line {
                old: Some(old_no),
                new: Some(new_no),
                hunk: None,
                text: "\n".to_owned(),
            });
            old_no += 1;
            new_no += 1;
            in_changed = false;
            continue;
        };
        let body = &line[prefix.len_utf8()..];
        match prefix {
            ' ' => {
                lines.push(Line {
                    old: Some(old_no),
                    new: Some(new_no),
                    hunk: None,
                    text: format!("{body}\n"),
                });
                old_no += 1;
                new_no += 1;
                in_changed = false;
            }
            '-' => {
                if !in_changed {
                    group += 1;
                    in_changed = true;
                }
                lines.push(Line {
                    old: Some(old_no),
                    new: None,
                    hunk: Some(group),
                    text: format!("{body}\n"),
                });
                old_no += 1;
            }
            '+' => {
                if !in_changed {
                    group += 1;
                    in_changed = true;
                }
                lines.push(Line {
                    old: None,
                    new: Some(new_no),
                    hunk: Some(group),
                    text: format!("{body}\n"),
                });
                new_no += 1;
            }
            _ => {
                in_hunk = false;
                in_changed = false;
            }
        }
    }
    if lines.is_empty() || hunk_headers.is_empty() {
        return None;
    }
    Some((Comparison(lines), hunk_headers))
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

    /// 忽略纯空白差异的文本比较（等价 `git diff -w`），仅用于只读展示。
    pub fn text_ignore_whitespace(old: &[u8], new: &[u8]) -> Option<Self> {
        if old.len() + new.len() > 2 * 1024 * 1024 || old.contains(&0) || new.contains(&0) {
            return None;
        }
        let (a, b) = (
            std::str::from_utf8(old).ok()?,
            std::str::from_utf8(new).ok()?,
        );
        let old_lines: Vec<&str> = a.split_inclusive('\n').collect();
        let new_lines: Vec<&str> = b.split_inclusive('\n').collect();
        let old_keys: Vec<String> = old_lines
            .iter()
            .map(|l| l.chars().filter(|c| !c.is_whitespace()).collect())
            .collect();
        let new_keys: Vec<String> = new_lines
            .iter()
            .map(|l| l.chars().filter(|c| !c.is_whitespace()).collect())
            .collect();
        let old_key_refs: Vec<&str> = old_keys.iter().map(String::as_str).collect();
        let new_key_refs: Vec<&str> = new_keys.iter().map(String::as_str).collect();
        let diff = TextDiff::configure()
            .timeout(Duration::from_millis(180))
            .diff_slices(&old_key_refs, &new_key_refs);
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
            let text = match change.tag() {
                ChangeTag::Delete => old_lines.get(change.old_index()?).copied()?,
                ChangeTag::Insert | ChangeTag::Equal => {
                    new_lines.get(change.new_index()?).copied()?
                }
            };
            lines.push(Line {
                old: change.old_index().map(|i| i + 1),
                new: change.new_index().map(|i| i + 1),
                hunk,
                text: text.into(),
            });
        }
        Some(Self(lines))
    }

    /// 反向还原选定的变更块或行：选中行保留 `old` 侧，未选中行保持 `new` 侧。
    fn revert_selection(&self, choice: &Selection, empty_msg: &str) -> Result<Vec<u8>, String> {
        if let Selection::Lines(rows) = choice
            && (rows.is_empty()
                || rows
                    .iter()
                    .any(|i| self.0.get(*i).is_none_or(|l| l.hunk.is_none())))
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
            let keep = if selected {
                line.old.is_some()
            } else {
                line.new.is_some()
            };
            if keep {
                if !bytes.is_empty() && !bytes.ends_with(b"\n") {
                    return Err("选区会把无换行的文件尾拼进下一行，请扩大选区".into());
                }
                bytes.extend_from_slice(line.text.as_bytes());
            }
        }
        if !accepted {
            return Err(empty_msg.into());
        }
        Ok(bytes)
    }

    /// 由暂存区与 HEAD 比较构造取消暂存后的候选索引内容。
    pub fn unstage(&self, choice: &Selection) -> Result<Vec<u8>, String> {
        self.revert_selection(choice, "未选择可取消暂存的变化")
    }

    /// 由工作区与暂存区比较构造丢弃选中变更后的工作文件内容。
    pub fn discard(&self, choice: &Selection) -> Result<Vec<u8>, String> {
        self.revert_selection(choice, "未选择可丢弃的变化")
    }

    /// 保留实际两侧行号，折叠无变更区间。批注可定位到未改动的上下文。
    pub fn visible(&self, full: bool) -> Vec<usize> {
        self.visible_with_context(full, 3)
    }

    /// 按指定上下文行数（限 `1..=20`）返回可见差异行下标。
    pub fn visible_with_context(&self, full: bool, context: usize) -> Vec<usize> {
        if full {
            return (0..self.0.len()).collect();
        }
        let ctx = context.clamp(1, 20);
        let mut rows = vec![];
        for (i, _) in self.0.iter().enumerate().filter(|(_, l)| l.hunk.is_some()) {
            let start = rows.last().map_or(0, |i| i + 1).max(i.saturating_sub(ctx));
            rows.extend(start..(i + ctx + 1).min(self.0.len()));
        }
        rows
    }
}

/// 局部暂存只对未改名且没有内容转换的普通工作文件开放。
pub fn can_stage_parts(change: &Change, normal: bool) -> bool {
    normal && change.side == Side::Working && change.code == 'M' && change.previous.is_none()
}

/// 局部取消暂存只对未改名的普通已暂存修改文件开放。
pub fn can_unstage_parts(change: &Change, normal: bool) -> bool {
    normal && change.side == Side::Index && change.code == 'M' && change.previous.is_none()
}

/// 局部丢弃与局部暂存保持相同的安全边界。
pub fn can_discard_parts(change: &Change, normal: bool) -> bool {
    can_stage_parts(change, normal)
}

/// 对成对删除/新增区间按字符级修剪公共前后缀，返回相对于原串的 `(old_range, new_range)`。
fn trim_common_chars(
    old_text: &str,
    old_range: Range<usize>,
    new_text: &str,
    new_range: Range<usize>,
) -> (Option<Range<usize>>, Option<Range<usize>>) {
    let a = &old_text[old_range.clone()];
    let b = &new_text[new_range.clone()];
    let prefix: usize = a
        .chars()
        .zip(b.chars())
        .take_while(|(l, r)| l == r)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let suffix: usize = a[prefix..]
        .chars()
        .rev()
        .zip(b[prefix..].chars().rev())
        .take_while(|(l, r)| l == r)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let old_s = old_range.start + prefix;
    let old_e = old_range.end - suffix;
    let new_s = new_range.start + prefix;
    let new_e = new_range.end - suffix;
    let o = (old_s < old_e).then_some(old_s..old_e);
    let n = (new_s < new_e).then_some(new_s..new_e);
    (o, n)
}

/// 合并相邻或重叠的字节区间，确保严格递增且非空。
fn merge_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.retain(|r| r.start < r.end);
    if ranges.len() <= 1 {
        return ranges;
    }
    ranges.sort_by_key(|r| (r.start, r.end));
    let mut out: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = out.last_mut()
            && r.start <= last.end
        {
            last.end = last.end.max(r.end);
        } else {
            out.push(r);
        }
    }
    out
}

/// 计算一对配对行内的多区间词/字符级差异高亮范围（严格落在 UTF-8 字符边界上）。
pub fn inline_diff_spans(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    if old.len() > 4096 || new.len() > 4096 || old == new {
        return (Vec::new(), Vec::new());
    }
    let diff = TextDiff::configure()
        .timeout(Duration::from_millis(25))
        .diff_words(old, new);
    let mut old_spans: Vec<Range<usize>> = Vec::new();
    let mut new_spans: Vec<Range<usize>> = Vec::new();
    let mut old_pos = 0usize;
    let mut new_pos = 0usize;
    let mut pending_del: Option<Range<usize>> = None;
    let mut pending_ins: Option<Range<usize>> = None;
    let flush = |del: &mut Option<Range<usize>>,
                 ins: &mut Option<Range<usize>>,
                 os: &mut Vec<Range<usize>>,
                 ns: &mut Vec<Range<usize>>| {
        match (del.take(), ins.take()) {
            (Some(dr), Some(ir)) => {
                let (o, n) = trim_common_chars(old, dr, new, ir);
                if let Some(r) = o {
                    os.push(r);
                }
                if let Some(r) = n {
                    ns.push(r);
                }
            }
            (Some(dr), None) => os.push(dr),
            (None, Some(ir)) => ns.push(ir),
            (None, None) => {}
        }
    };
    for change in diff.iter_all_changes() {
        let len = change.value().len();
        match change.tag() {
            ChangeTag::Equal => {
                flush(
                    &mut pending_del,
                    &mut pending_ins,
                    &mut old_spans,
                    &mut new_spans,
                );
                old_pos += len;
                new_pos += len;
            }
            ChangeTag::Delete => {
                let r = old_pos..old_pos + len;
                old_pos += len;
                if let Some(cur) = &mut pending_del {
                    cur.end = r.end;
                } else {
                    pending_del = Some(r);
                }
            }
            ChangeTag::Insert => {
                let r = new_pos..new_pos + len;
                new_pos += len;
                if let Some(cur) = &mut pending_ins {
                    cur.end = r.end;
                } else {
                    pending_ins = Some(r);
                }
            }
        }
    }
    flush(
        &mut pending_del,
        &mut pending_ins,
        &mut old_spans,
        &mut new_spans,
    );
    old_spans.retain(|r| old.is_char_boundary(r.start) && old.is_char_boundary(r.end));
    new_spans.retain(|r| new.is_char_boundary(r.start) && new.is_char_boundary(r.end));
    (merge_ranges(old_spans), merge_ranges(new_spans))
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

/// 代码批注在当前文件中的漂移定位状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnchorStatus {
    /// 原行号与文本完全匹配。
    Exact(usize),
    /// 通过精确行文本或上下行上下文无歧义重定位到新行号（1-based）。
    Shifted(usize),
    /// 当前文件中无法无歧义定位（已删除、改写或出现重复歧义）。
    Orphaned,
}

/// 根据原行号、原行文本与上下行上下文在当前文件行切片中执行防漂移定位。
pub fn relocate_anchor(
    line_no: usize,
    line_text: &str,
    context_before: Option<&str>,
    context_after: Option<&str>,
    current_lines: &[&str],
) -> AnchorStatus {
    fn norm(s: &str) -> &str {
        s.trim_end_matches(['\r', '\n'])
    }
    let target = norm(line_text);
    let cb = context_before.map(norm).filter(|s| !s.trim().is_empty());
    let ca = context_after.map(norm).filter(|s| !s.trim().is_empty());
    if line_no >= 1
        && line_no <= current_lines.len()
        && !target.is_empty()
        && norm(current_lines[line_no - 1]) == target
    {
        return AnchorStatus::Exact(line_no);
    }
    let classify = |at: usize| {
        if at == line_no {
            AnchorStatus::Exact(at)
        } else {
            AnchorStatus::Shifted(at)
        }
    };
    if !target.is_empty() {
        let mut hits: Vec<usize> = current_lines
            .iter()
            .enumerate()
            .filter_map(|(idx, line)| (norm(line) == target).then_some(idx + 1))
            .collect();
        if hits.len() == 1 {
            return classify(hits[0]);
        }
        if hits.len() > 1 && (cb.is_some() || ca.is_some()) {
            hits.retain(|&at| {
                let ok_before = cb.is_none_or(|b| at > 1 && norm(current_lines[at - 2]) == b);
                let ok_after =
                    ca.is_none_or(|a| at < current_lines.len() && norm(current_lines[at]) == a);
                ok_before && ok_after
            });
            if hits.len() == 1 {
                return classify(hits[0]);
            }
        }
    }
    if let (Some(b), Some(a)) = (cb, ca)
        && current_lines.len() >= 3
    {
        let mut ctx_hits = (2..current_lines.len())
            .filter(|&at| norm(current_lines[at - 2]) == b && norm(current_lines[at]) == a);
        if let (Some(first), None) = (ctx_hits.next(), ctx_hits.next()) {
            return classify(first);
        }
    }
    AnchorStatus::Orphaned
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

/// 单个冲突块或全文件批量消解时的采纳策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    /// 采纳当前侧（HEAD / 阶段 2）。
    Ours,
    /// 采纳对方侧（合并或变基目标 / 阶段 3）。
    Theirs,
    /// 按先当前侧后对方侧顺序保留双方内容。
    Both,
    /// 采纳共同基线（仅 diff3 冲突块自带 `|||||||` 基线内容时可用）。
    Base,
}

/// 文本中解析出的一个完整 Git 冲突块（兼容二路与 diff3 三路标记）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictHunk {
    /// 冲突块在当前文本中的 0-based 序号。
    pub index: usize,
    /// 起始标记行（`<<<<<<<`）的 1-based 行号。
    pub start_line: usize,
    /// 结束标记行（`>>>>>>>`）的 1-based 行号（含该行）。
    pub end_line: usize,
    /// 当前侧标签（`<<<<<<< ` 之后去首尾空白）。
    pub ours_label: String,
    /// 对方侧标签（`>>>>>>> ` 之后去首尾空白）。
    pub theirs_label: String,
    /// 当前侧正文（保留原始换行）。
    pub ours: String,
    /// diff3 共同基线正文（二路标记无 `|||||||` 时为 `None`）。
    pub base: Option<String>,
    /// 对方侧正文（保留原始换行）。
    pub theirs: String,
}

/// 精确匹配 Git 冲突起始标记（`<<<<<<<` 后为空或空白，避免误判普通源码）。
fn conflict_start_label(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("<<<<<<<")?;
    (rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')).then_some(rest.trim())
}

/// 精确匹配 diff3 共同基线标记（`|||||||` 后为空或空白）。
fn is_conflict_base_marker(line: &str) -> bool {
    line.strip_prefix("|||||||")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t'))
}

/// 精确匹配 Git 冲突分隔符（整行恰好 7 个 `=`，避免误判 Markdown/RST 标题下划线）。
fn is_conflict_sep_marker(line: &str) -> bool {
    line == "======="
}

/// 精确匹配 Git 冲突结束标记（`>>>>>>>` 后为空或空白）。
fn conflict_end_label(line: &str) -> Option<&str> {
    let rest = line.strip_prefix(">>>>>>>")?;
    (rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')).then_some(rest.trim())
}

/// 判断文本中是否仍包含任意行首 Git 冲突标记（含 diff3 的 `|||||||`）。
pub fn has_any_conflict_marker(text: &str) -> bool {
    text.lines().any(|l| {
        conflict_start_label(l).is_some()
            || is_conflict_base_marker(l)
            || is_conflict_sep_marker(l)
            || conflict_end_label(l).is_some()
    })
}

/// 返回 `after_line_1based` 之后下一个冲突起点（1-based 行号）；到达末尾时环绕回第一处。
pub fn next_conflict_marker_line(text: &str, after_line_1based: usize) -> Option<usize> {
    let mut first = None;
    for (idx, line) in text.lines().enumerate() {
        if conflict_start_label(line).is_some() {
            let line_no = idx + 1;
            if first.is_none() {
                first = Some(line_no);
            }
            if line_no > after_line_1based {
                return Some(line_no);
            }
        }
    }
    first
}

/// 扫描文本并提取全部完整成对的冲突块（未闭合的异常块忽略以免误判）。
pub fn parse_conflict_hunks(text: &str) -> Vec<ConflictHunk> {
    let mut hunks = Vec::new();
    // 0: normal, 1: ours, 2: base (diff3), 3: theirs
    let mut state = 0u8;
    let mut start_line = 0usize;
    let mut ours_label = String::new();
    let mut ours = String::new();
    let mut base: Option<String> = None;
    let mut theirs = String::new();
    for (idx, seg) in text.split_inclusive('\n').enumerate() {
        let line_no = idx + 1;
        let bare = seg.trim_end_matches(['\r', '\n']);
        match state {
            0 => {
                if let Some(label) = conflict_start_label(bare) {
                    start_line = line_no;
                    ours_label = label.to_owned();
                    ours.clear();
                    base = None;
                    theirs.clear();
                    state = 1;
                }
            }
            1 => {
                if let Some(label) = conflict_start_label(bare) {
                    start_line = line_no;
                    ours_label = label.to_owned();
                    ours.clear();
                    base = None;
                    theirs.clear();
                } else if is_conflict_base_marker(bare) {
                    base = Some(String::new());
                    state = 2;
                } else if is_conflict_sep_marker(bare) {
                    state = 3;
                } else {
                    ours.push_str(seg);
                }
            }
            2 => {
                if let Some(label) = conflict_start_label(bare) {
                    start_line = line_no;
                    ours_label = label.to_owned();
                    ours.clear();
                    base = None;
                    theirs.clear();
                    state = 1;
                } else if is_conflict_sep_marker(bare) {
                    state = 3;
                } else if let Some(b) = &mut base {
                    b.push_str(seg);
                }
            }
            _ => {
                if let Some(label) = conflict_start_label(bare) {
                    start_line = line_no;
                    ours_label = label.to_owned();
                    ours.clear();
                    base = None;
                    theirs.clear();
                    state = 1;
                } else if let Some(theirs_label) = conflict_end_label(bare) {
                    let index = hunks.len();
                    hunks.push(ConflictHunk {
                        index,
                        start_line,
                        end_line: line_no,
                        ours_label: std::mem::take(&mut ours_label),
                        theirs_label: theirs_label.to_owned(),
                        ours: std::mem::take(&mut ours),
                        base: base.take(),
                        theirs: std::mem::take(&mut theirs),
                    });
                    state = 0;
                } else {
                    theirs.push_str(seg);
                }
            }
        }
    }
    hunks
}

/// 内部冲突块重写器：`target` 为 `Some(i)` 时仅消解第 `i` 块，为 `None` 时批量消解全部完整块。
fn rewrite_conflict_hunks(
    text: &str,
    target: Option<usize>,
    choice: ConflictChoice,
) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut raw_block = Vec::<&str>::new();
    let mut ours = Vec::<&str>::new();
    let mut base: Option<Vec<&str>> = None;
    let mut theirs = Vec::<&str>::new();
    let mut block_idx = 0usize;
    let mut matched = false;
    // 0: normal, 1: ours, 2: base (diff3), 3: theirs
    let mut state = 0u8;
    let flush_raw = |out: &mut String, raw: &mut Vec<&str>| {
        for s in raw.drain(..) {
            out.push_str(s);
        }
    };
    for seg in text.split_inclusive('\n') {
        let bare = seg.trim_end_matches(['\r', '\n']);
        match state {
            0 => {
                if conflict_start_label(bare).is_some() {
                    raw_block.clear();
                    ours.clear();
                    base = None;
                    theirs.clear();
                    raw_block.push(seg);
                    state = 1;
                } else {
                    out.push_str(seg);
                }
            }
            1 => {
                if conflict_start_label(bare).is_some() {
                    flush_raw(&mut out, &mut raw_block);
                    ours.clear();
                    base = None;
                    theirs.clear();
                    raw_block.push(seg);
                } else if is_conflict_base_marker(bare) {
                    raw_block.push(seg);
                    base = Some(Vec::new());
                    state = 2;
                } else if is_conflict_sep_marker(bare) {
                    raw_block.push(seg);
                    state = 3;
                } else {
                    raw_block.push(seg);
                    ours.push(seg);
                }
            }
            2 => {
                if conflict_start_label(bare).is_some() {
                    flush_raw(&mut out, &mut raw_block);
                    ours.clear();
                    base = None;
                    theirs.clear();
                    raw_block.push(seg);
                    state = 1;
                } else if is_conflict_sep_marker(bare) {
                    raw_block.push(seg);
                    state = 3;
                } else {
                    raw_block.push(seg);
                    if let Some(b) = &mut base {
                        b.push(seg);
                    }
                }
            }
            _ => {
                if conflict_start_label(bare).is_some() {
                    flush_raw(&mut out, &mut raw_block);
                    ours.clear();
                    base = None;
                    theirs.clear();
                    raw_block.push(seg);
                    state = 1;
                } else if conflict_end_label(bare).is_some() {
                    raw_block.push(seg);
                    let apply = target.is_none_or(|t| t == block_idx);
                    if apply {
                        match choice {
                            ConflictChoice::Ours => {
                                for s in &ours {
                                    out.push_str(s);
                                }
                                matched = true;
                            }
                            ConflictChoice::Theirs => {
                                for s in &theirs {
                                    out.push_str(s);
                                }
                                matched = true;
                            }
                            ConflictChoice::Both => {
                                for s in &ours {
                                    out.push_str(s);
                                }
                                for s in &theirs {
                                    out.push_str(s);
                                }
                                matched = true;
                            }
                            ConflictChoice::Base => {
                                if let Some(b) = &base {
                                    for s in b {
                                        out.push_str(s);
                                    }
                                    matched = true;
                                } else {
                                    if target.is_some() {
                                        return None;
                                    }
                                    flush_raw(&mut out, &mut raw_block);
                                }
                            }
                        }
                    } else {
                        flush_raw(&mut out, &mut raw_block);
                    }
                    raw_block.clear();
                    ours.clear();
                    base = None;
                    theirs.clear();
                    block_idx += 1;
                    state = 0;
                } else {
                    raw_block.push(seg);
                    theirs.push(seg);
                }
            }
        }
    }
    if state != 0 {
        flush_raw(&mut out, &mut raw_block);
    }
    if target.is_some() && !matched {
        return None;
    }
    Some(out)
}

/// 精确消解第 `hunk_index` 个完整冲突块（无匹配块或选 `Base` 但无 diff3 基线时返回 `None`）。
pub fn resolve_conflict_hunk(
    text: &str,
    hunk_index: usize,
    choice: ConflictChoice,
) -> Option<String> {
    rewrite_conflict_hunks(text, Some(hunk_index), choice)
}

/// 批量按指定策略消解全部完整冲突块；未闭合块与缺少基线的 `Base` 选择原样保留。
pub fn resolve_all_conflict_hunks(text: &str, choice: ConflictChoice) -> String {
    rewrite_conflict_hunks(text, None, choice).unwrap_or_else(|| text.to_owned())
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

    #[test]
    fn unstage_and_discard_partial_hunks_and_lines_preserve_crlf_and_unselected()
    -> Result<(), String> {
        let old = b"head\r\nold1\r\n1\r\n2\r\n3\r\n4\r\nend";
        let new = b"head\r\nnew1\r\n1\r\n2\r\n3\r\n4\r\nlast";
        let cmp = Comparison::text(old, new).ok_or("缺少差异")?;
        assert_eq!(
            cmp.unstage(&Selection::Hunk(1))?,
            b"head\r\nold1\r\n1\r\n2\r\n3\r\n4\r\nlast"
        );
        assert_eq!(
            cmp.discard(&Selection::Hunk(2))?,
            b"head\r\nnew1\r\n1\r\n2\r\n3\r\n4\r\nend"
        );
        assert_eq!(
            cmp.discard(&Selection::Lines([2].into()))?,
            b"head\r\n1\r\n2\r\n3\r\n4\r\nlast"
        );
        assert_eq!(cmp.unstage(&Selection::File)?, old);
        assert!(cmp.unstage(&Selection::Lines(BTreeSet::new())).is_err());
        assert!(cmp.discard(&Selection::Lines([0].into())).is_err());
        assert!(cmp.unstage(&Selection::Hunk(0)).is_err());
        Ok(())
    }

    #[test]
    fn text_ignore_whitespace_ignores_indent_changes_and_keeps_code_changes() -> Result<(), String>
    {
        let old = b"fn main() {\n    let a = 1;\n    let b = 2;\n}\n";
        let new = b"fn main() {\n        let a  =  1;\n    let b = 3;\n}\n";
        let cmp = Comparison::text_ignore_whitespace(old, new).ok_or("缺少比较结果")?;
        let changed: Vec<(char, &str)> = cmp
            .0
            .iter()
            .filter(|l| l.hunk.is_some())
            .map(|l| (l.sign(), l.text.trim_end()))
            .collect();
        assert_eq!(
            changed,
            vec![('-', "    let b = 2;"), ('+', "    let b = 3;")]
        );
        assert!(
            cmp.0
                .iter()
                .any(|l| l.hunk.is_none() && l.text.contains("let a  =  1"))
        );
        Ok(())
    }

    #[test]
    fn inline_diff_spans_handles_multiple_changes_and_unicode() {
        let old = "let foo_bar = \"中文旧\"; // alpha";
        let new = "let foo_baz = \"中文新\"; // beta";
        let (os, ns) = inline_diff_spans(old, new);
        assert_eq!(os.len(), 3);
        assert_eq!(ns.len(), 3);
        assert_eq!(
            os.iter().map(|r| &old[r.clone()]).collect::<Vec<_>>(),
            vec!["r", "旧", "alph"]
        );
        assert_eq!(
            ns.iter().map(|r| &new[r.clone()]).collect::<Vec<_>>(),
            vec!["z", "新", "bet"]
        );
        let (eo, en) = inline_diff_spans("same", "same");
        assert!(eo.is_empty() && en.is_empty());
    }

    #[test]
    fn relocate_anchor_handles_exact_shift_context_and_ambiguity() {
        let lines = ["head", "dup", "mid", "dup", "after"];
        assert_eq!(
            relocate_anchor(2, "dup", Some("head"), Some("mid"), &lines),
            AnchorStatus::Exact(2)
        );
        assert_eq!(
            relocate_anchor(1, "mid", None, None, &lines),
            AnchorStatus::Shifted(3)
        );
        assert_eq!(
            relocate_anchor(1, "dup", Some("mid"), Some("after"), &lines),
            AnchorStatus::Shifted(4)
        );
        assert_eq!(
            relocate_anchor(1, "dup", None, None, &lines),
            AnchorStatus::Orphaned
        );
        assert_eq!(
            relocate_anchor(2, "rewritten", Some("head"), Some("mid"), &lines),
            AnchorStatus::Exact(2)
        );
        assert_eq!(
            relocate_anchor(5, "rewritten", Some("mid"), Some("after"), &lines),
            AnchorStatus::Shifted(4)
        );
        assert_eq!(
            relocate_anchor(2, "missing", None, None, &lines),
            AnchorStatus::Orphaned
        );
    }

    #[test]
    fn conflict_hunks_parse_and_resolve_two_way_and_diff3() -> Result<(), String> {
        let sample = "head\n<<<<<<< HEAD\nours1\n||||||| base\norig1\n=======\ntheirs1\n>>>>>>> feat\nmid\n<<<<<<< HEAD\nours2\n=======\ntheirs2\n>>>>>>> feat\nend\n";
        assert!(has_any_conflict_marker(sample));
        assert!(has_any_conflict_marker("line\n||||||| base\n"));
        assert_eq!(next_conflict_marker_line(sample, 0), Some(2));
        assert_eq!(next_conflict_marker_line(sample, 2), Some(10));
        assert_eq!(next_conflict_marker_line(sample, 10), Some(2));

        let hunks = parse_conflict_hunks(sample);
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].start_line, 2);
        assert_eq!(hunks[0].end_line, 8);
        assert_eq!(hunks[0].ours_label, "HEAD");
        assert_eq!(hunks[0].theirs_label, "feat");
        assert_eq!(hunks[0].ours, "ours1\n");
        assert_eq!(hunks[0].base.as_deref(), Some("orig1\n"));
        assert_eq!(hunks[0].theirs, "theirs1\n");
        assert_eq!(hunks[1].base, None);

        // 单块消解（Base 在有基线块成功、无基线块返回 None）
        let only_base0 = resolve_conflict_hunk(sample, 0, ConflictChoice::Base).ok_or("base0")?;
        assert!(only_base0.starts_with("head\norig1\nmid\n<<<<<<< HEAD\n"));
        assert!(resolve_conflict_hunk(sample, 1, ConflictChoice::Base).is_none());
        assert!(resolve_conflict_hunk(sample, 5, ConflictChoice::Ours).is_none());

        let only_ours0 = resolve_conflict_hunk(sample, 0, ConflictChoice::Ours).ok_or("ours0")?;
        assert!(only_ours0.contains("head\nours1\nmid\n<<<<<<< HEAD\n"));
        assert_eq!(parse_conflict_hunks(&only_ours0).len(), 1);

        let all_ours = resolve_all_conflict_hunks(sample, ConflictChoice::Ours);
        assert_eq!(all_ours, "head\nours1\nmid\nours2\nend\n");
        assert!(!has_any_conflict_marker(&all_ours));

        let all_theirs = resolve_all_conflict_hunks(sample, ConflictChoice::Theirs);
        assert_eq!(all_theirs, "head\ntheirs1\nmid\ntheirs2\nend\n");

        let all_both = resolve_all_conflict_hunks(sample, ConflictChoice::Both);
        assert_eq!(all_both, "head\nours1\ntheirs1\nmid\nours2\ntheirs2\nend\n");

        // 批量采纳 Base 时，无基线块应原样保留不丢内容。
        let all_base = resolve_all_conflict_hunks(sample, ConflictChoice::Base);
        assert!(all_base.starts_with("head\norig1\nmid\n<<<<<<< HEAD\n"));
        assert_eq!(parse_conflict_hunks(&all_base).len(), 1);

        // 未闭合标记不得被吞掉。
        let unclosed = "top\n<<<<<<< HEAD\na\n=======\nb\n";
        assert!(parse_conflict_hunks(unclosed).is_empty());
        assert_eq!(
            resolve_all_conflict_hunks(unclosed, ConflictChoice::Ours),
            unclosed
        );

        // Markdown/RST 长等号或带文本等号不得误判为 Git 冲突分隔符。
        let md = "Title\n=========\n======= not a marker\n<<<<<<<note\n|||||||note\n>>>>>>>note\n";
        assert!(!has_any_conflict_marker(md));
        let hunk_with_rst =
            "<<<<<<< HEAD\nTitle\n=========\n======= extra\n=======\ntheirs\n>>>>>>> feat\n";
        let parsed = parse_conflict_hunks(hunk_with_rst);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].ours, "Title\n=========\n======= extra\n");
        assert_eq!(parsed[0].theirs, "theirs\n");
        Ok(())
    }

    #[test]
    fn parse_hunk_header_starts_and_unified_diff_cover_edges() -> Result<(), String> {
        assert_eq!(
            parse_hunk_header_starts("@@ -12,4 +20,5 @@ fn demo()"),
            Some((12, 20))
        );
        assert_eq!(parse_hunk_header_starts("@@ -1 +1 @@"), Some((1, 1)));
        assert_eq!(parse_hunk_header_starts("@@ -1 +1"), None);
        assert_eq!(parse_hunk_header_starts("@@ -bad +1 @@"), None);

        assert!(parse_unified_diff("").is_none());
        let big = "a".repeat(4 * 1024 * 1024 + 1);
        assert!(parse_unified_diff(&big).is_none());

        let patch = concat!(
            "diff --git a/demo.txt b/demo.txt\n",
            "--- a/demo.txt\n",
            "+++ b/demo.txt\n",
            "@@ -1,3 +1,3 @@\n",
            " line1\n",
            "-old2\n",
            "+new2\n",
            " line3\n",
            "@@ -10,1 +10,1 @@\n",
            "-tail_old\n",
            "\\ No newline at end of file\n",
            "+tail_new\n",
            "\\ No newline at end of file\n",
        );
        let (cmp, headers) = parse_unified_diff(patch).ok_or("expected parsed diff")?;
        assert_eq!(headers.len(), 2);
        assert!(cmp.0.iter().any(|l| l.text == "old2\n" && l.hunk.is_some()));
        assert!(cmp.0.iter().any(|l| l.text == "new2\n" && l.hunk.is_some()));
        assert!(cmp.0.iter().any(|l| l.text == "tail_old"));
        assert!(cmp.0.iter().any(|l| l.text == "tail_new"));
        Ok(())
    }
}
