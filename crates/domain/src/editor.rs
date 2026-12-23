//! 可审阅的文本合并与路径树。只生成合并建议，不写入磁盘。
use crate::review::Comparison;
use std::{
    collections::BTreeSet,
    ops::Range,
    path::{Path, PathBuf},
};

/// 一段相对于共同原文的修改，插入时范围为空。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Edit {
    range: Range<usize>,
    lines: String,
}

/// 复用逐行比较，坐标始终相对于共同打开版。
fn edits(before: &str, after: &str) -> Option<Vec<Edit>> {
    let diff = Comparison::text(before.as_bytes(), after.as_bytes())?;
    let mut out = vec![];
    let mut base = 0;
    let mut active = None::<Edit>;
    for line in diff.0 {
        if line.hunk.is_none() {
            if let Some(e) = active.take() {
                out.push(e)
            }
            base += 1;
            continue;
        }
        let e = active.get_or_insert_with(|| Edit {
            range: base..base,
            lines: String::new(),
        });
        if line.old.is_some() {
            base += 1;
            e.range.end += 1;
        }
        if line.new.is_some() {
            e.lines.push_str(&line.text)
        }
    }
    out.extend(active);
    Some(out)
}

/// 块级三方合并中无法自动合并的单个重叠冲突区。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictHunk {
    /// 相对于共同打开版的起始行（1-based）。
    pub base_start_line: usize,
    /// 相对于共同打开版的结束行（1-based，包含）。
    pub base_end_line: usize,
    /// 共同打开版片段。
    pub base: String,
    /// 本地编辑版片段。
    pub local: String,
    /// 当前磁盘版片段。
    pub disk: String,
}

/// 块级三方合并结果：包含合并后文本及全部局部冲突块。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeOutcome {
    /// 合并后文本；非冲突块已自动合并，仅重叠处包含冲突标记。
    pub text: String,
    /// 需要人工裁决的冲突块清单（为空表示完全干净合并）。
    pub conflicts: Vec<ConflictHunk>,
}

/// 精确块级三方合并：非重叠与相同改动自动合并，仅在真正重叠冲突的局部块产出冲突标记。
pub fn merge_detailed(before: &str, local: &str, disk: &str) -> MergeOutcome {
    if local == disk || before == disk {
        return MergeOutcome {
            text: local.into(),
            conflicts: Vec::new(),
        };
    }
    if before == local {
        return MergeOutcome {
            text: disk.into(),
            conflicts: Vec::new(),
        };
    }
    let fallback = || MergeOutcome {
        text: format!(
            "<<<<<<< GitSpace Local\n{local}\n======= GitSpace\n{disk}\n>>>>>>> GitSpace Disk\n"
        ),
        conflicts: vec![ConflictHunk {
            base_start_line: 1,
            base_end_line: before.lines().count().max(1),
            base: before.into(),
            local: local.into(),
            disk: disk.into(),
        }],
    };
    // 含裸 `\r`（非 `\r\n`）时 `similar::TextDiff` 切行边界与 `split_inclusive('\n')` 不一致，退回保守冲突避免丢行。
    let has_bare_cr = {
        let b = before.as_bytes();
        b.iter()
            .enumerate()
            .any(|(i, &c)| c == b'\r' && b.get(i + 1) != Some(&b'\n'))
    };
    if has_bare_cr {
        return fallback();
    }
    let (Some(a_edits), Some(b_edits)) = (edits(before, local), edits(before, disk)) else {
        return fallback();
    };
    let lines = before.split_inclusive('\n').collect::<Vec<_>>();
    let ends_with_nl = |s: &str| s.is_empty() || s.ends_with('\n');
    let ensure_nl = |s: &str| {
        if ends_with_nl(s) {
            s.to_owned()
        } else {
            format!("{s}\n")
        }
    };
    let mut merged = String::new();
    let mut conflicts = Vec::new();
    let mut cursor = 0usize;
    let mut ia = 0usize;
    let mut ib = 0usize;
    while ia < a_edits.len() || ib < b_edits.len() {
        let next_a = a_edits.get(ia);
        let next_b = b_edits.get(ib);
        match (next_a, next_b) {
            (Some(ea), None) => {
                if ea.range.end > lines.len() || ea.range.start < cursor {
                    return fallback();
                }
                merged.push_str(&lines[cursor..ea.range.start].concat());
                merged.push_str(&ea.lines);
                cursor = ea.range.end;
                ia += 1;
            }
            (None, Some(eb)) => {
                if eb.range.end > lines.len() || eb.range.start < cursor {
                    return fallback();
                }
                merged.push_str(&lines[cursor..eb.range.start].concat());
                merged.push_str(&eb.lines);
                cursor = eb.range.end;
                ib += 1;
            }
            (Some(ea), Some(eb)) => {
                // 两段完全相同：幂等采纳一次。
                if ea == eb {
                    if ea.range.end > lines.len() || ea.range.start < cursor {
                        return fallback();
                    }
                    merged.push_str(&lines[cursor..ea.range.start].concat());
                    merged.push_str(&ea.lines);
                    cursor = ea.range.end;
                    ia += 1;
                    ib += 1;
                    continue;
                }
                // 判断两段编辑是否严格分离（空插入点相同，或相邻前段去掉尾换行导致粘连，均视为冲突）。
                let a_before_b = ea.range.end < eb.range.start
                    || (ea.range.end == eb.range.start
                        && ea.range.start < eb.range.start
                        && ends_with_nl(&ea.lines));
                let b_before_a = eb.range.end < ea.range.start
                    || (eb.range.end == ea.range.start
                        && eb.range.start < ea.range.start
                        && ends_with_nl(&eb.lines));
                if a_before_b {
                    if ea.range.end > lines.len() || ea.range.start < cursor {
                        return fallback();
                    }
                    merged.push_str(&lines[cursor..ea.range.start].concat());
                    merged.push_str(&ea.lines);
                    cursor = ea.range.end;
                    ia += 1;
                } else if b_before_a {
                    if eb.range.end > lines.len() || eb.range.start < cursor {
                        return fallback();
                    }
                    merged.push_str(&lines[cursor..eb.range.start].concat());
                    merged.push_str(&eb.lines);
                    cursor = eb.range.end;
                    ib += 1;
                } else {
                    // 聚合成最小重叠簇，局部输出冲突标记而不影响其余行。
                    let cluster_start = ea.range.start.min(eb.range.start);
                    let mut cluster_end = ea.range.end.max(eb.range.end);
                    let a_start_idx = ia;
                    let b_start_idx = ib;
                    ia += 1;
                    ib += 1;
                    loop {
                        let mut grew = false;
                        if let Some(next) = a_edits.get(ia)
                            && next.range.start <= cluster_end
                        {
                            cluster_end = cluster_end.max(next.range.end);
                            ia += 1;
                            grew = true;
                        }
                        if let Some(next) = b_edits.get(ib)
                            && next.range.start <= cluster_end
                        {
                            cluster_end = cluster_end.max(next.range.end);
                            ib += 1;
                            grew = true;
                        }
                        if !grew {
                            break;
                        }
                    }
                    if cluster_end > lines.len() || cluster_start < cursor {
                        return fallback();
                    }
                    let apply_cluster = |slice: &[Edit]| -> String {
                        let mut out = String::new();
                        let mut pos = cluster_start;
                        for ed in slice {
                            if ed.range.start >= pos && ed.range.end <= cluster_end {
                                out.push_str(&lines[pos..ed.range.start].concat());
                                out.push_str(&ed.lines);
                                pos = ed.range.end;
                            }
                        }
                        out.push_str(&lines[pos..cluster_end].concat());
                        out
                    };
                    let base_chunk = lines[cluster_start..cluster_end].concat();
                    let local_chunk = apply_cluster(&a_edits[a_start_idx..ia]);
                    let disk_chunk = apply_cluster(&b_edits[b_start_idx..ib]);
                    merged.push_str(&lines[cursor..cluster_start].concat());
                    if local_chunk == disk_chunk {
                        merged.push_str(&local_chunk);
                    } else {
                        merged.push_str("<<<<<<< GitSpace Local\n");
                        merged.push_str(&ensure_nl(&local_chunk));
                        merged.push_str("======= GitSpace\n");
                        merged.push_str(&ensure_nl(&disk_chunk));
                        merged.push_str(">>>>>>> GitSpace Disk\n");
                        conflicts.push(ConflictHunk {
                            base_start_line: cluster_start + 1,
                            base_end_line: cluster_end.max(cluster_start + 1),
                            base: base_chunk,
                            local: local_chunk,
                            disk: disk_chunk,
                        });
                    }
                    cursor = cluster_end;
                }
            }
            (None, None) => break,
        }
    }
    merged.push_str(&lines[cursor..].concat());
    MergeOutcome {
        text: merged,
        conflicts,
    }
}

/// 只有不相交或完全相同的修改可以无歧义组合。其余保留局部冲突块供人工编辑。
pub fn merge(before: &str, local: &str, disk: &str) -> String {
    merge_detailed(before, local, disk).text
}

/// 人工必须消除本应用产生的完整冲突标记才可提交。
pub fn unresolved(text: &str) -> bool {
    text.lines().any(|s| {
        matches!(
            s,
            "<<<<<<< GitSpace Local" | "======= GitSpace" | ">>>>>>> GitSpace Disk"
        )
    })
}

/// 编辑器以 LF 存放，保存时还原原有统一换行和文件头。混合换行不自动改写。
pub fn preserve(before: &str, editor: &str) -> Result<String, String> {
    let normalized = editor.replace("\r\n", "\n");
    let raw = before.replace("\r\n", "\n");
    if normalized == raw {
        return Ok(before.into());
    }
    if unresolved(&normalized) || normalized.contains('\0') {
        return Err("仍有合并标记或二进制内容".into());
    }
    if before.contains("\r\n") && before.replace("\r\n", "").contains('\n') {
        return Err("原文件混合换行，保留磁盘版，请在外部编辑".into());
    }
    let prefix = if before.starts_with('\u{feff}') && !normalized.starts_with('\u{feff}') {
        "\u{feff}"
    } else {
        ""
    };
    let out = format!("{prefix}{normalized}");
    Ok(if before.contains("\r\n") {
        out.replace('\n', "\r\n")
    } else {
        out
    })
}

/// 虚拟行只含当前展开的目录和直接文件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// 树内完整相对路径。
    pub path: PathBuf,
    /// 目录本身不可写入。
    pub folder: bool,
}

/// 任意深度均按路径段折叠，名字前缀相同的仓内文件保持分离。
pub fn visible(paths: &BTreeSet<PathBuf>, open: &BTreeSet<PathBuf>, filter: &str) -> Vec<Node> {
    let mut rows = vec![];
    let mut shown = BTreeSet::new();
    let needle = filter.trim().to_lowercase();
    for path in paths {
        if !needle.is_empty() && !path.to_string_lossy().to_lowercase().contains(&needle) {
            continue;
        }
        let mut current = PathBuf::new();
        for part in path.components() {
            current.push(part);
            let folder = Path::new(path) != current;
            if shown.insert(current.clone()) {
                rows.push(Node {
                    path: current.clone(),
                    folder,
                })
            }
            if folder && needle.is_empty() && !open.contains(&current) {
                break;
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 分离修改按打开版坐标合并，包含末尾无换行的文件。
    #[test]
    fn disjoint_edits_keep_both_sides() {
        assert_eq!(merge("a\nb\nc", "A\nb\nc", "a\nb\nC"), "A\nb\nC");
        assert_eq!(merge("a\nb\nc\n", "x\na\nb\nc\n", "a\nb\n"), "x\na\nb\n");
    }

    /// 重叠修改、同处两种插入都不可默认选边，且块级合并将未冲突前导行留在冲突标记外。
    #[test]
    fn overlap_needs_manual_resolution() {
        let merged = merge("a\n", "x\n", "y\n");
        assert!(unresolved(&merged) && merged.contains("x\n") && merged.contains("y\n"));
        assert!(preserve("a\n", &merged).is_err());

        let outcome = merge_detailed("a\n", "a\nx\n", "a\ny\n");
        assert!(outcome.text.starts_with("a\n"));
        assert!(
            unresolved(&outcome.text)
                && outcome.text.contains("x\n")
                && outcome.text.contains("y\n")
        );
        assert_eq!(outcome.conflicts.len(), 1);
        assert!(preserve("a\n", &outcome.text).is_err());

        assert_eq!(merge("old", "new", "new"), "new");
    }

    /// 局部重叠冲突只包裹冲突块，其余非重叠改动自动合并。
    #[test]
    fn partial_hunk_merge_keeps_non_overlapping_changes() {
        let base = "L1\nL2\nL3\nL4\nL5\n";
        let local = "L1-local\nL2\nL3-local\nL4\nL5\n";
        let disk = "L1\nL2\nL3-disk\nL4\nL5-disk\n";
        let outcome = merge_detailed(base, local, disk);
        assert_eq!(outcome.conflicts.len(), 1);
        assert_eq!(outcome.conflicts[0].base_start_line, 3);
        assert!(outcome.text.starts_with("L1-local\nL2\n"));
        assert!(outcome.text.ends_with("L4\nL5-disk\n"));
        assert!(unresolved(&outcome.text));
    }

    /// 编辑器标准化不得丢失文件头或引入混合行尾。
    #[test]
    fn source_encoding_round_trip() {
        let input = "\u{feff}甲\r\n";
        assert_eq!(preserve(input, "乙\n").as_deref(), Ok("\u{feff}乙\r\n"));
        assert!(preserve("a\r\nb\n", "a\nc\n").is_err());
        assert!(preserve("abc", "a\0c").is_err());
    }

    /// 目录按段折叠，筛选结果保留祖先。
    #[test]
    fn sibling_folders_have_independent_expansion() {
        let paths = ["a/x", "a/b/y", "aa/z"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let open = BTreeSet::from([PathBuf::from("a")]);
        let shown = visible(&paths, &open, "");
        assert_eq!(shown.len(), 4);
        assert!(
            shown
                .iter()
                .any(|n| !n.folder && n.path == Path::new("a/x"))
        );
        assert!(!shown.iter().any(|n| n.path == Path::new("aa/z")));
        let filtered = visible(&paths, &open, "Y");
        assert_eq!(filtered.len(), 3);
        assert_eq!(filtered[2].path, Path::new("a/b/y"));
    }

    /// 回归：一侧去掉尾换行同时另一侧在 EOF 追加行时必须触发冲突，禁止静默粘连；含裸 `\r` 保守走冲突。
    #[test]
    fn merge_detailed_flags_eof_newline_glue_and_bare_cr() {
        let res = merge_detailed("a\n", "a", "a\nb\n");
        assert!(!res.conflicts.is_empty());
        assert!(unresolved(&res.text));

        let cr = merge_detailed("a\rb\nc\nd\n", "a\rb\nx\nd\n", "a\rb\nc\ny\n");
        assert!(!cr.conflicts.is_empty());
        assert!(unresolved(&cr.text));
    }
}
