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

/// 只有不相交或完全相同的修改可以无歧义组合。其余保留两侧内容供人工编辑。
pub fn merge(before: &str, local: &str, disk: &str) -> String {
    if local == disk || before == disk {
        return local.into();
    }
    if before == local {
        return disk.into();
    }
    let fallback = || {
        format!(
            "<<<<<<< GitSpace Local\n{local}\n======= GitSpace\n{disk}\n>>>>>>> GitSpace Disk\n"
        )
    };
    let (Some(mut a), Some(b)) = (edits(before, local), edits(before, disk)) else {
        return fallback();
    };
    a.extend(b);
    a.sort_by_key(|v| (v.range.start, v.range.end));
    a.dedup();
    let lines = before.split_inclusive('\n').collect::<Vec<_>>();
    let mut next = 0;
    let mut merged = String::new();
    let mut last = None;
    for edit in a {
        if edit.range.start < next || last == Some(edit.range.start) || edit.range.end > lines.len()
        {
            return fallback();
        }
        last = Some(edit.range.start);
        merged.push_str(&lines[next..edit.range.start].concat());
        merged.push_str(&edit.lines);
        next = edit.range.end;
    }
    merged.push_str(&lines[next..].concat());
    merged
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

    /// 重叠修改、同处两种插入都不可默认选边。
    #[test]
    fn overlap_needs_manual_resolution() {
        for (base, a, b) in [("a\n", "x\n", "y\n"), ("a\n", "a\nx\n", "a\ny\n")] {
            let merged = merge(base, a, b);
            assert!(unresolved(&merged) && merged.contains(a) && merged.contains(b));
            assert!(preserve(base, &merged).is_err());
        }
        assert_eq!(merge("old", "new", "new"), "new");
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
}
