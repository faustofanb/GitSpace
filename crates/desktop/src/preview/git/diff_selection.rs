//! 差异与纯文本预览共用的选区模型、UTF-8 边界工具、双击选词与 Tab 保真映射。
use gitspace_domain::review::Line;
use std::ops::Range;

/// 测试使用的默认制表宽度。
#[cfg(test)]
const TAB_SPACES: usize = 4;

/// 差异选区所属面板侧（统一模式与双栏模式严格隔离，防止跨侧混拼）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DiffSelSide {
    /// 统一差异视图（单栏）。
    Unified,
    /// 双栏视图左侧（旧版本）。
    SplitLeft,
    /// 双栏视图右侧（新版本）。
    SplitRight,
}

/// 文本选区中的精确坐标（以行索引与显示文本 UTF-8 字节偏移表示）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct DiffPoint {
    /// 行索引（`Comparison.0` 或行数组下标）。
    pub(super) line_idx: usize,
    /// 行内显示文本的 UTF-8 字节偏移。
    pub(super) byte_offset: usize,
}

/// 当前差异面板中的文本选区。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DiffSelection {
    /// 选区所属视图侧。
    pub(super) side: DiffSelSide,
    /// 按下鼠标或 `Shift+Click` 的锚点。
    pub(super) anchor: DiffPoint,
    /// 当前拖拽/扩选焦点。
    pub(super) focus: DiffPoint,
}

impl DiffSelection {
    /// 返回按源码顺序规范化后的 `(起, 止)` 坐标。
    pub(super) fn normalized(&self) -> (DiffPoint, DiffPoint) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    /// 选区起止重合时视为空选区。
    pub(super) fn is_empty(&self) -> bool {
        self.anchor == self.focus
    }
}

/// 将任意字节索引向下钳制到合法的 UTF-8 字符边界。
pub(super) fn clamp_char_boundary(text: &str, idx: usize) -> usize {
    let mut i = idx.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// 计算指定字节位置所在的双击选词范围（支持 ASCII 标识符、空白段、中文/符号段）。
pub(super) fn word_range_at(text: &str, byte_offset: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let mut pos = clamp_char_boundary(text, byte_offset);
    if pos == text.len()
        && let Some(last) = text.chars().next_back()
    {
        pos = pos.saturating_sub(last.len_utf8());
    }
    let Some(ch) = text[pos..].chars().next() else {
        return 0..0;
    };
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Class {
        Word,
        Space,
        Punct,
    }
    let classify = |c: char| -> Class {
        if c.is_whitespace() {
            Class::Space
        } else if c.is_alphanumeric() || c == '_' {
            Class::Word
        } else {
            Class::Punct
        }
    };
    let cls = classify(ch);
    let start = text[..pos]
        .chars()
        .rev()
        .take_while(|c| classify(*c) == cls)
        .fold(pos, |acc, c| acc - c.len_utf8());
    let after = pos + ch.len_utf8();
    let end = text[after..]
        .chars()
        .take_while(|c| classify(*c) == cls)
        .fold(after, |acc, c| acc + c.len_utf8());
    start..end
}

/// 判断源码行在指定侧上是否实际存在（双栏模式严格隔离左右侧）。
pub(super) fn line_visible_on_side(line: &Line, side: DiffSelSide) -> bool {
    match side {
        DiffSelSide::Unified => true,
        DiffSelSide::SplitLeft => line.old.is_some(),
        DiffSelSide::SplitRight => line.new.is_some(),
    }
}

/// 按指定制表宽度（2..=8）将行内 `\t` 展开为空格，无 Tab 时零额外遍历替换。
pub(super) fn expand_tabs(raw: &str, tab_width: usize) -> String {
    let tw = tab_width.clamp(2, 8);
    if !raw.contains('\t') {
        return raw.to_owned();
    }
    let spaces = " ".repeat(tw);
    raw.replace('\t', &spaces)
}

/// 将指定制表宽度展开后的显示字节区间映射回保留真实 `\t` 的原始文本。
/// - 完整覆盖某个 Tab 展开的空格段时还原为 `\t`；
/// - 仅部分覆盖时输出重叠的空格数，避免凭空多出字符。
pub(super) fn display_slice_to_raw(
    raw: &str,
    display_start: usize,
    display_end: usize,
    tab_width: usize,
) -> String {
    let tw = tab_width.max(1);
    if display_start >= display_end {
        return String::new();
    }
    let mut out = String::with_capacity(display_end - display_start);
    let mut disp_pos = 0usize;
    for ch in raw.chars() {
        if ch == '\t' {
            let seg_end = disp_pos + tw;
            if disp_pos >= display_start && seg_end <= display_end {
                out.push('\t');
            } else {
                let ov_s = disp_pos.max(display_start);
                let ov_e = seg_end.min(display_end);
                for _ in ov_s..ov_e {
                    out.push(' ');
                }
            }
            disp_pos = seg_end;
        } else {
            let len = ch.len_utf8();
            let seg_end = disp_pos + len;
            if disp_pos >= display_start && seg_end <= display_end {
                out.push(ch);
            }
            disp_pos = seg_end;
        }
        if disp_pos >= display_end {
            break;
        }
    }
    out
}

/// 纯文本视图（「仓库文件」预览与回退纯文本差异）共用的轻量选区状态。
#[derive(Clone, Debug, Default)]
pub(in crate::preview) struct PlainSelectionState {
    /// 当前选区 `(锚点, 焦点)`。
    pub(super) selection: Option<(DiffPoint, DiffPoint)>,
    /// 是否正在进行左键拖选。
    pub(super) dragging: bool,
    /// 当前拖选是否从行号列发起。
    pub(super) line_drag: bool,
    /// 当前点击聚焦的行索引（无选区时 `⌘C` 可回退复制该行）。
    pub(super) selected_line: Option<usize>,
}

impl PlainSelectionState {
    /// 返回规范化后的 `(起, 止)` 坐标。
    pub(super) fn normalized(&self) -> Option<(DiffPoint, DiffPoint)> {
        let (a, b) = self.selection?;
        if a == b {
            return None;
        }
        if a <= b { Some((a, b)) } else { Some((b, a)) }
    }

    /// 是否存在非空选区。
    pub(super) fn has_selection(&self) -> bool {
        self.normalized().is_some()
    }

    /// 当前选区覆盖的行数。
    pub(super) fn selected_line_count(&self, total_lines: usize) -> usize {
        let Some((start, end)) = self.normalized() else {
            return 0;
        };
        if total_lines == 0 || start.line_idx >= total_lines {
            return 0;
        }
        let hi = end.line_idx.min(total_lines - 1);
        let mut count = hi - start.line_idx + 1;
        if end.line_idx > start.line_idx && end.line_idx == hi && end.byte_offset == 0 {
            count = count.saturating_sub(1);
        }
        count
    }

    /// 计算某行在显示字符串上的高亮字节范围，及空行是否处于跨行选区中。
    pub(super) fn selection_range_for_line(
        &self,
        line_idx: usize,
        display_text: &str,
    ) -> (Option<Range<usize>>, bool) {
        let Some((start, end)) = self.normalized() else {
            return (None, false);
        };
        if line_idx < start.line_idx || line_idx > end.line_idx {
            return (None, false);
        }
        let len = display_text.len();
        let s = if line_idx == start.line_idx {
            clamp_char_boundary(display_text, start.byte_offset)
        } else {
            0
        };
        let e = if line_idx == end.line_idx {
            clamp_char_boundary(display_text, end.byte_offset)
        } else {
            len
        };
        if len == 0 {
            let empty_in_multi =
                start.line_idx < end.line_idx && (line_idx < end.line_idx || end.byte_offset > 0);
            return (None, empty_in_multi);
        }
        if s < e {
            (Some(s..e), false)
        } else {
            (None, false)
        }
    }

    /// 按原始行列表提取选区文本（含动态 Tab 宽度保真映射）。
    pub(super) fn selected_text(&self, raw_lines: &[String], tab_width: usize) -> Option<String> {
        let tw = tab_width.max(1);
        let (start, end) = self.normalized()?;
        if raw_lines.is_empty() || start.line_idx >= raw_lines.len() {
            return None;
        }
        let hi = end.line_idx.min(raw_lines.len() - 1);
        let mut out = Vec::new();
        for (idx, raw) in raw_lines
            .iter()
            .enumerate()
            .skip(start.line_idx)
            .take(hi - start.line_idx + 1)
        {
            if idx == end.line_idx && idx > start.line_idx && end.byte_offset == 0 {
                continue;
            }
            let display_len = if raw.contains('\t') {
                raw.bytes().map(|b| if b == b'\t' { tw } else { 1 }).sum()
            } else {
                raw.len()
            };
            let s = if idx == start.line_idx {
                start.byte_offset.min(display_len)
            } else {
                0
            };
            let e = if idx == end.line_idx {
                end.byte_offset.min(display_len)
            } else {
                display_len
            };
            if s > e {
                continue;
            }
            if raw.contains('\t') {
                out.push(display_slice_to_raw(raw, s, e, tw));
            } else {
                let cs = clamp_char_boundary(raw, s);
                let ce = clamp_char_boundary(raw, e);
                out.push(raw[cs..ce].to_owned());
            }
        }
        if out.is_empty() {
            None
        } else {
            Some(out.join("\n"))
        }
    }

    /// 全选所有行。
    pub(super) fn select_all(&mut self, raw_lines: &[String], tab_width: usize) -> bool {
        let tw = tab_width.max(1);
        let Some(last) = raw_lines.last() else {
            return false;
        };
        let end_len = if last.contains('\t') {
            last.bytes().map(|b| if b == b'\t' { tw } else { 1 }).sum()
        } else {
            last.len()
        };
        self.selection = Some((
            DiffPoint {
                line_idx: 0,
                byte_offset: 0,
            },
            DiffPoint {
                line_idx: raw_lines.len() - 1,
                byte_offset: end_len,
            },
        ));
        self.dragging = false;
        self.line_drag = false;
        true
    }

    /// 清空选区与拖拽状态，返回此前是否存在非空选区。
    pub(super) fn clear(&mut self) -> bool {
        let had = self.has_selection();
        self.selection = None;
        self.dragging = false;
        self.line_drag = false;
        had
    }

    /// 结束拖拽但保留选区。
    pub(super) fn end_drag(&mut self) -> bool {
        let changed = self.dragging || self.line_drag;
        self.dragging = false;
        self.line_drag = false;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tab 保真映射：整段覆盖还原 `\t`，半截覆盖输出对应空格，中文边界不 panic。
    #[::core::prelude::v1::test]
    fn display_slice_to_raw_preserves_tabs_and_unicode() {
        let raw = "\t你好\tval";
        // 显示文本为 "    你好    val"（4 空格）
        assert_eq!(
            display_slice_to_raw(raw, 0, 4 + "你好".len() + 4 + 3, 4),
            raw
        );
        assert_eq!(display_slice_to_raw(raw, 0, 4, 4), "\t");
        assert_eq!(display_slice_to_raw(raw, 2, 4, 4), "  ");
        assert_eq!(display_slice_to_raw(raw, 2, 4 + "你好".len(), 4), "  你好");
        assert_eq!(display_slice_to_raw(raw, 4, 4 + "你好".len(), 4), "你好");
        // 动态制表宽度 2 与 8 均保持无损还原。
        assert_eq!(
            display_slice_to_raw(raw, 0, 2 + "你好".len() + 2 + 3, 2),
            raw
        );
        assert_eq!(display_slice_to_raw(raw, 0, 2, 2), "\t");
        assert_eq!(display_slice_to_raw(raw, 0, 8, 8), "\t");
        assert_eq!(display_slice_to_raw(raw, 4, 8, 8), "    ");
        assert_eq!(expand_tabs("\ta", 2), "  a");
        assert_eq!(expand_tabs("\ta", 8), "        a");
    }

    /// 纯文本选区支持反向拖选、全选与 Tab 保真提取。
    #[::core::prelude::v1::test]
    fn plain_selection_handles_reverse_drag_and_tabs() {
        let lines = vec![
            "\tline1".to_owned(),
            "line2中文".to_owned(),
            "end".to_owned(),
        ];
        let mut st = PlainSelectionState {
            selection: Some((
                DiffPoint {
                    line_idx: 1,
                    byte_offset: 5,
                },
                DiffPoint {
                    line_idx: 0,
                    byte_offset: 0,
                },
            )),
            ..Default::default()
        };
        assert_eq!(st.selected_line_count(lines.len()), 2);
        assert_eq!(
            st.selected_text(&lines, TAB_SPACES).as_deref(),
            Some("\tline1\nline2")
        );
        assert!(st.select_all(&lines, TAB_SPACES));
        assert_eq!(
            st.selected_text(&lines, TAB_SPACES).as_deref(),
            Some("\tline1\nline2中文\nend")
        );
        assert!(st.clear());
        assert!(!st.has_selection());
    }
}
