//! 差异视图与批注渲染单元测试。

use super::*;

/// 单双栏和折叠转换都必须保留变更块身份。左右行数不同时补空侧。
#[::core::prelude::v1::test]
fn projection_preserves_hunks_and_order() {
    let mut patch = Patch {
        diff: Comparison::text(
            b"a\nb\nc\n1\n2\n3\n4\n5\n6\n7\ne\n",
            b"d\n1\n2\n3\n4\n5\n6\n7\nf\n",
        )
        .map(Arc::new),
        can_hunk: true,
        ..Default::default()
    };
    patch.project(true, false, 0);
    assert_eq!(patch.hunks.len(), 2);
    assert!(patch.rows.iter().any(|r| matches!(r, Row::Fold(..))));
    assert!(
        patch
            .rows
            .iter()
            .any(|r| matches!(r, Row::Code(Some(_), None)))
    );
    patch.cursor = 1;
    patch.project(false, true, 0);
    assert_eq!(patch.current_hunk(), Some(2));
    let ids = patch
        .rows
        .iter()
        .filter_map(|r| match r {
            Row::Code(a, b) => a.as_ref().or(b.as_ref()).map(|c| c.index),
            Row::Fold(..) | Row::HunkHeader { .. } => None,
        })
        .collect::<Vec<_>>();
    assert!(ids.windows(2).all(|p| p[0] < p[1]));
}

/// 增量展开与收起、动态 Tab 宽度重排与多区间词级高亮正确传递。
#[::core::prelude::v1::test]
fn reveal_range_and_dynamic_tab_width_and_anchor_context() {
    let mut old = String::new();
    let mut new = String::new();
    for i in 0..40 {
        old.push_str(&format!("\tline {i}\n"));
        if i == 0 {
            new.push_str("\tLINE alpha beta\n");
        } else if i == 39 {
            new.push_str("\tlast_new\n");
        } else {
            new.push_str(&format!("\tline {i}\n"));
        }
    }
    let mut patch = Patch {
        diff: Comparison::text(old.as_bytes(), new.as_bytes()).map(Arc::new),
        can_hunk: true,
        tab_width: 4,
        ..Default::default()
    };
    let mut tabs = BTreeMap::new();
    if let Some(diff) = patch.diff.as_mut().and_then(Arc::get_mut) {
        for (idx, line) in diff.0.iter_mut().enumerate() {
            let raw = line.text.trim_end_matches('\n');
            tabs.insert(idx, raw.to_owned());
            line.text = expand_tabs(raw, 4);
        }
    }
    patch.tab_lines = Arc::new(tabs);
    patch.project(true, false, 0);
    assert!(patch.rows.iter().any(|r| matches!(r, Row::Fold(..))));
    assert!(patch.rows.iter().any(|r| matches!(
        r,
        Row::HunkHeader {
            hunk_id: Some(1),
            ..
        }
    )));
    let row_mid = patch.reveal_and_row_for_side_line(false, 20);
    assert!(row_mid.is_some());
    assert!(patch.has_revealed());
    let ctx = patch.anchor_context_for_line(false, 20);
    assert_eq!(
        ctx,
        Some((
            "\tline 19".to_owned(),
            Some("\tline 18".to_owned()),
            Some("\tline 20".to_owned()),
        ))
    );
    patch.clear_revealed();
    assert!(!patch.has_revealed());

    patch.apply_tab_width(2);
    assert_eq!(patch.tab_width, 2);
    assert!(
        patch
            .diff
            .as_ref()
            .is_some_and(|d| d.0[0].text.starts_with("  line"))
    );
}

/// 差异标记样式配置键解析与显示开关保持一致，未知值回退到 Both。
#[::core::prelude::v1::test]
fn diff_marker_style_round_trip() {
    for (key, style, bg, sign) in [
        ("both", DiffMarkerStyle::Both, true, true),
        ("color", DiffMarkerStyle::ColorOnly, true, false),
        ("sign", DiffMarkerStyle::SignOnly, false, true),
    ] {
        let parsed = DiffMarkerStyle::from_key(key);
        assert_eq!(parsed, style);
        assert_eq!(parsed.as_key(), key);
        assert_eq!(parsed.show_row_bg(), bg);
        assert_eq!(parsed.show_sign(), sign);
    }
    assert_eq!(DiffMarkerStyle::from_key("unknown"), DiffMarkerStyle::Both);
}

/// 单行部分选区、多行选区、中文 UTF-8 边界与软换行合并还原单行。
#[::core::prelude::v1::test]
fn selection_copy_single_line_multiline_wrapped_and_unicode() {
    let old = "你好世界\nabcdefghij\n第三行\n".as_bytes();
    let new = "你好中文\nabcdefghij\n第三行\n".as_bytes();
    let mut patch = Patch {
        diff: Comparison::text(old, new).map(Arc::new),
        can_hunk: true,
        ..Default::default()
    };
    if let Some(diff) = patch.diff.as_mut().and_then(Arc::get_mut) {
        for line in &mut diff.0 {
            line.text = line.text.trim_end_matches('\n').to_owned();
        }
    }
    // 在统一视图中以极窄列宽投影（产生软换行），验证复制仍还原为完整单行
    patch.project(false, true, 4);
    let idx_new = patch
        .diff
        .as_ref()
        .and_then(|d| d.0.iter().position(|l| l.sign() == '+'));
    assert!(idx_new.is_some());
    if let Some(i) = idx_new {
        // "你好中文" 中截取 "好中"
        let start = "你".len();
        let end = "你好中".len();
        patch.selection = Some(DiffSelection {
            side: DiffSelSide::Unified,
            anchor: DiffPoint {
                line_idx: i,
                byte_offset: start,
            },
            focus: DiffPoint {
                line_idx: i,
                byte_offset: end,
            },
        });
        assert_eq!(patch.selected_text(false).as_deref(), Some("好中"));
        assert_eq!(patch.selected_line_count(), 1);
        // 跨多行选中（含反向拖拽 anchor > focus）
        patch.selection = Some(DiffSelection {
            side: DiffSelSide::Unified,
            anchor: DiffPoint {
                line_idx: i + 1,
                byte_offset: 3,
            },
            focus: DiffPoint {
                line_idx: i,
                byte_offset: start,
            },
        });
        assert_eq!(patch.selected_text(false).as_deref(), Some("好中文\nabc"));
        let anchor = patch.selected_annotation_target();
        assert_eq!(anchor.as_ref().map(|a| a.index), Some(i));
        assert_eq!(
            anchor.as_ref().map(|a| a.snippet.as_str()),
            Some("好中文\nabc")
        );
        assert_eq!(patch.selected_line_count(), 2);
        // 全行跨软换行复制
        patch.selection = Some(DiffSelection {
            side: DiffSelSide::Unified,
            anchor: DiffPoint {
                line_idx: i + 1,
                byte_offset: 0,
            },
            focus: DiffPoint {
                line_idx: i + 1,
                byte_offset: 10,
            },
        });
        assert_eq!(patch.selected_text(false).as_deref(), Some("abcdefghij"));
    }
}

/// 双栏模式下左栏选区仅复制旧侧行，右栏选区仅复制新侧行，绝不串行。
#[::core::prelude::v1::test]
fn selection_copy_split_sides_isolated() {
    let mut patch = Patch {
        diff: Comparison::text(b"old1\nkeep\nold2\n", b"new1\nkeep\nnew2\n").map(Arc::new),
        can_hunk: true,
        ..Default::default()
    };
    if let Some(diff) = patch.diff.as_mut().and_then(Arc::get_mut) {
        for line in &mut diff.0 {
            line.text = line.text.trim_end_matches('\n').to_owned();
        }
    }
    assert!(patch.select_all(true));
    // select_all 双栏默认选右栏（新版本）
    assert_eq!(
        patch.selected_text(false).as_deref(),
        Some("new1\nkeep\nnew2")
    );
    assert!(
        patch
            .selected_annotation_target()
            .is_some_and(|n| !n.left && n.line_no == 1 && n.snippet == "new1\nkeep\nnew2")
    );
    // 显式切到左栏全选（旧版本）
    patch.selection = Some(DiffSelection {
        side: DiffSelSide::SplitLeft,
        anchor: DiffPoint {
            line_idx: 0,
            byte_offset: 0,
        },
        focus: DiffPoint {
            line_idx: 0,
            byte_offset: 0,
        },
    });
    assert!(patch.select_all(true));
    assert_eq!(
        patch.selected_text(false).as_deref(),
        Some("old1\nkeep\nold2")
    );
    assert!(
        patch
            .selected_annotation_target()
            .is_some_and(|n| n.left && n.line_no == 1 && n.snippet == "old1\nkeep\nold2")
    );
}

/// 全部复制优先新版本纯净代码（不含 `+` 与无换行提示）；全删文件回退旧版本；diff 文本保留 `+/-`。
#[::core::prelude::v1::test]
fn full_copy_prefers_new_side_and_falls_back_to_old_on_delete() {
    let mut patch = Patch {
        diff: Comparison::text(b"a\nb\n", b"a\nc").map(Arc::new),
        can_hunk: true,
        ..Default::default()
    };
    let mut no_eof = BTreeSet::new();
    if let Some(diff) = patch.diff.as_mut().and_then(Arc::get_mut) {
        for (idx, line) in diff.0.iter_mut().enumerate() {
            if !line.text.ends_with('\n') {
                no_eof.insert(idx);
            }
            line.text = line.text.trim_end_matches('\n').to_owned();
        }
    }
    patch.no_eof_newline = Arc::new(no_eof);
    let full = patch.full_copy_text();
    assert_eq!(
        full.as_ref().map(|(s, l)| (s.as_str(), *l)),
        Some(("a\nc", "新版本全文"))
    );
    assert!(
        full.as_ref()
            .is_some_and(|(s, _)| !s.contains("行尾无换行"))
    );
    assert_eq!(patch.full_diff_text().as_deref(), Some(" a\n-b\n+c"));

    // 全删文件：无 new 行，回退旧版本全文
    let mut deleted = Patch {
        diff: Comparison::text(b"gone1\ngone2\n", b"").map(Arc::new),
        can_hunk: true,
        ..Default::default()
    };
    if let Some(diff) = deleted.diff.as_mut().and_then(Arc::get_mut) {
        for line in &mut diff.0 {
            line.text = line.text.trim_end_matches('\n').to_owned();
        }
    }
    assert_eq!(
        deleted
            .full_copy_text()
            .as_ref()
            .map(|(s, l)| (s.as_str(), *l)),
        Some(("gone1\ngone2", "旧版本全文"))
    );
}

/// 双击选词边界支持 ASCII 标识符、空白与中文连续段。
#[::core::prelude::v1::test]
fn word_range_at_handles_ascii_and_unicode() {
    let s = "let foo_bar = 123;";
    assert_eq!(&s[word_range_at(s, 5)], "foo_bar");
    assert_eq!(&s[word_range_at(s, 14)], "123");
    assert_eq!(&s[word_range_at(s, 3)], " ");
    let zh = "前缀 中文 测试";
    assert_eq!(&zh[word_range_at(zh, "前缀 ".len())], "中文");
}

/// 含 Tab 的行在 `selected_text`、`full_copy_text`、`full_diff_text` 与 `hunk_text` 中均保留真实 `\t`。
#[::core::prelude::v1::test]
fn diff_copy_preserves_original_tabs() {
    let mut patch = Patch {
        diff: Comparison::text(b"\told\n", b"\tnew\n").map(Arc::new),
        can_hunk: true,
        ..Default::default()
    };
    let mut tabs = BTreeMap::new();
    if let Some(diff) = patch.diff.as_mut().and_then(Arc::get_mut) {
        for (idx, line) in diff.0.iter_mut().enumerate() {
            let raw = line.text.trim_end_matches('\n');
            if raw.contains('\t') {
                tabs.insert(idx, raw.to_owned());
                line.text = raw.replace('\t', "    ");
            }
        }
    }
    patch.tab_lines = Arc::new(tabs);
    assert!(patch.select_all(true));
    assert_eq!(patch.selected_text(false).as_deref(), Some("\tnew"));
    assert_eq!(
        patch.full_copy_text().as_ref().map(|(s, _)| s.as_str()),
        Some("\tnew")
    );
    assert_eq!(patch.full_diff_text().as_deref(), Some("-\told\n+\tnew"));
    assert_eq!(patch.hunk_text(1, true).as_deref(), Some("-\told\n+\tnew"));
}

/// 差异页内搜索支持大小写不敏感匹配并定位正确显示字节区间。
#[::core::prelude::v1::test]
fn diff_find_matches_case_insensitive() {
    let mut patch = Patch {
        diff: Comparison::text(b"Alpha\nhello WORLD\n", b"Alpha\nhello world\n").map(Arc::new),
        ..Default::default()
    };
    if let Some(diff) = patch.diff.as_mut().and_then(Arc::get_mut) {
        for line in &mut diff.0 {
            line.text = line.text.trim_end_matches('\n').to_owned();
        }
    }
    let hits = patch.find_matches("WoRlD");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].1, 6..11);
    assert_eq!(hits[1].1, 6..11);
}

/// 大文件补丁解析保留 `@@` 块头、两侧行号、无换行标记及双栏/统一模式投影。
#[::core::prelude::v1::test]
fn parse_unified_diff_preserves_hunks_headers_and_no_eof() {
    let raw = concat!(
        "diff --git a/big.d.ts b/big.d.ts\n",
        "index 1111111..2222222 100644\n",
        "--- a/big.d.ts\n",
        "+++ b/big.d.ts\n",
        "@@ -10,3 +10,4 @@ export interface Foo {\n",
        "   a: string;\n",
        "-  b: number;\n",
        "+  b: bigint;\n",
        "+  c?: boolean;\n",
        "@@ -200,1 +201,1 @@ export interface Bar {\n",
        "-  old: true\n",
        "+  new: false\n",
        "\\ No newline at end of file\n",
    );
    let parsed_opt = parse_unified_diff(raw);
    assert!(parsed_opt.is_some());
    let Some((parsed, headers)) = parsed_opt else {
        return;
    };
    assert_eq!(headers.len(), 2);
    assert_eq!(parsed.0.len(), 6);
    assert_eq!(parsed.0[0].old, Some(10));
    assert_eq!(parsed.0[0].new, Some(10));
    assert_eq!(parsed.0[1].sign(), '-');
    assert_eq!(parsed.0[2].sign(), '+');
    assert!(!parsed.0[5].text.ends_with('\n'));

    let mut patch = Patch {
        diff: Some(Arc::new(parsed)),
        raw: Some(Arc::from(raw)),
        hunk_only: true,
        can_hunk: false,
        hunk_headers: Arc::new(headers),
        ..Default::default()
    };
    patch.project(false, false, 0);
    assert_eq!(patch.hunks.len(), 2);
    assert_eq!(
        patch
            .rows
            .iter()
            .filter(|r| matches!(r, Row::HunkHeader { .. }))
            .count(),
        2
    );
    assert!(!patch.rows.iter().any(|r| matches!(r, Row::Fold(..))));
    assert_eq!(
        patch.full_copy_text().map(|(_, label)| label),
        Some("差异补丁")
    );

    patch.project(true, false, 0);
    assert_eq!(
        patch
            .rows
            .iter()
            .filter(|r| matches!(r, Row::HunkHeader { .. }))
            .count(),
        2
    );
    assert_eq!(patch.current_hunk(), None);
}

/// 无 hunk 头的二进制或空补丁返回 `None`，交给回退视图安全呈现。
#[::core::prelude::v1::test]
fn parse_unified_diff_rejects_empty_and_binary() {
    assert!(parse_unified_diff("").is_none());
    assert!(parse_unified_diff("Binary files a/img.png and b/img.png differ\n").is_none());
}

/// 字节大小格式化覆盖 B / KB / MB 三档。
#[::core::prelude::v1::test]
fn format_byte_size_units() {
    assert_eq!(format_byte_size(512), "512 B");
    assert_eq!(format_byte_size(2048), "2.0 KB");
    assert_eq!(format_byte_size(1_427_661), "1.36 MB");
}

/// `is_unloaded` 区分空占位差异与已载入内容。
#[::core::prelude::v1::test]
fn patch_is_unloaded_distinguishes_default_and_loaded() {
    assert!(Patch::default().is_unloaded());
    let loaded = Patch {
        diff: Comparison::text(b"a\n", b"b\n").map(Arc::new),
        ..Default::default()
    };
    assert!(!loaded.is_unloaded());
}

/// 压力测试：4,000 行 Rust 源码（400 处改动）验证差异构造、词法高亮缓存与行内词级缓存复用耗时。
#[::core::prelude::v1::test]
fn large_diff_comparison_syntax_and_inline_cache_stress() {
    let mut old_buf = String::with_capacity(180_000);
    let mut new_buf = String::with_capacity(180_000);
    for i in 0..4_000usize {
        let old_line = format!("pub fn compute_{i}(value: usize) -> usize {{ value + {i} }}\n");
        let new_line = if i % 10 == 0 {
            format!(
                "pub fn compute_{i}(value: usize) -> usize {{ value.saturating_mul({i} + 2) }}\n"
            )
        } else {
            old_line.clone()
        };
        old_buf.push_str(&old_line);
        new_buf.push_str(&new_line);
    }
    let t_cmp = std::time::Instant::now();
    let Some(diff) = Comparison::text(old_buf.as_bytes(), new_buf.as_bytes()) else {
        return;
    };
    let cmp_ms = t_cmp.elapsed();

    let mut patch = Patch {
        diff: Some(Arc::new(diff)),
        ..Default::default()
    };
    let t_lex = std::time::Instant::now();
    patch.ensure_syntax_cache(syntax::Lang::Rust);
    let lex_ms = t_lex.elapsed();
    assert!(patch.syntax_cache.is_some());

    let t_lex_hit = std::time::Instant::now();
    patch.ensure_syntax_cache(syntax::Lang::Rust);
    let lex_hit_us = t_lex_hit.elapsed();

    let t_proj = std::time::Instant::now();
    patch.project(true, true, 0);
    let proj_cold = t_proj.elapsed();
    let cached_pairs = patch.inline_spans_cache.borrow().len();

    let t_proj_warm = std::time::Instant::now();
    patch.project(false, true, 120);
    let proj_warm = t_proj_warm.elapsed();
    assert_eq!(patch.inline_spans_cache.borrow().len(), cached_pairs);

    eprintln!(
        "[STRESS][desktop::diff] 4000 lines/400 edits: cmp={cmp_ms:?}, lex_cold={lex_ms:?}, lex_hit={lex_hit_us:?}, proj_split={proj_cold:?}, proj_unified_cols120={proj_warm:?}, inline_pairs={cached_pairs}"
    );
}
