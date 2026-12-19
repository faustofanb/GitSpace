//! 文本保真和文档根约束均使用合成样本。

use super::*;
use uuid::Uuid;

/// 需求模板不借用实际项目或业务编号。
fn draft() -> Draft {
    Draft {
        id: "DEMO-1".into(),
        kind: Kind::Requirement,
        title: "初始标题".into(),
        body: "# 初始标题\n\n正文段落\n".into(),
    }
}

/// 状态写入只动目标标量，未知属性、单引号、BOM、注释和 CRLF 都保留。
#[test]
fn state_edit_preserves_all_unowned_bytes() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let (path, text) = draft().render(key, &layout, 2026)?;
    let rich = format!(
        "\u{feff}{}",
        text.replace(
            "state: new",
            "state: 'new'  # 状态\n进度说明:\n  字段: \"中文: # 原样\""
        )
        .replace('\n', "\r\n")
    );
    let next = Document::replace_property(&rich, &layout, Property::State, "working")?;
    assert_eq!(next, rich.replacen("'new'", "'working'", 1));
    assert_eq!(
        Document::parse(key, &layout, &path, &next)?
            .state
            .as_deref(),
        Some("working")
    );
    let changed = Document::edit(
        &next,
        &layout,
        &Changes {
            title: Some("标题 # 2".into()),
            body: None,
        },
    )?;
    assert_eq!(
        Document::parse(key, &layout, &path, &changed)?.title,
        "标题 # 2"
    );
    assert!(changed.contains("中文: # 原样"));
    Ok(())
}

/// 非本区、未来版本、别名、重复键和多个一级标题不能覆盖原文。
#[test]
fn rejects_ambiguous_yaml_and_scope() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let (path, text) = draft().render(key, &layout, 2026)?;
    for (old, new) in [
        ("state: new", "state: new\nstate: other"),
        ("state: new", "state: &s new\nalias: *s"),
        ("schema_version: 1", "schema_version: 2"),
        (
            "state: new",
            "state: new\nrelations: [{kind: related, id: DEMO-2, workspace: 00000000-0000-0000-0000-000000000000}]",
        ),
        ("正文段落", "[[../其他区/文件]]"),
        ("正文段落", "[[DEMO-1]]"),
        (
            "正文段落",
            "[[00000000-0000-0000-0000-000000000000::DEMO-2]]",
        ),
        ("正文段落", "# 第二个标题"),
    ] {
        assert!(
            Document::parse(key, &layout, &path, &text.replace(old, new)).is_err(),
            "{new}"
        );
    }
    assert!(Document::parse(WorkspaceKey(Uuid::new_v4()), &layout, &path, &text).is_err());
    Ok(())
}

/// 路径和属性映射可覆盖。代码块不贡献链接，正文别名和锚点正确归一。
#[test]
fn layout_and_links_are_scoped() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    let mut layout = Layout {
        requirements: "任务".into(),
        primary: "记录.md".into(),
        fields: [("title".into(), "标题".into())].into(),
        ..Layout::default()
    };
    let mut d = draft();
    d.body
        .push_str("[[DEMO-2#锚点|乙]]\n\n~~~\n[[代码]]\n~~~\n");
    let (path, text) = d.render(key, &layout, 2026)?;
    assert_eq!(path, Path::new("任务/2026/DEMO-1__初始标题/记录.md"));
    assert!(text.contains("标题: "));
    let doc = Document::parse(key, &layout, &path, &text)?;
    assert_eq!(doc.references.len(), 1);
    assert!(doc.references.iter().any(|r| r.target == "DEMO-2"));
    layout.fields.insert("state".into(), "标题".into());
    assert!(layout.validate().is_err());
    assert!(
        Layout {
            knowledge: "../旧资料".into(),
            ..Layout::default()
        }
        .validate()
        .is_err()
    );
    Ok(())
}

/// 无引号属性中的井号与制表符分隔的行尾注释分别保留，正文采用自身的换行格式。
#[test]
fn preserves_inline_comment_and_body_line_endings() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let (path, text) = draft().render(key, &layout, 2026)?;
    let source = text
        .replace("title: \"初始标题\"", "title: 版本#1\t# 人工说明")
        .replace("# 初始标题\n\n正文段落\n", "# 初始标题\r\n\r\n正文段落\r\n");
    let edit = Changes {
        title: Some("版本#2".into()),
        body: Some("# 标题\n\n补充\n".into()),
    };
    let updated = Document::edit(&source, &layout, &edit)?;
    assert!(updated.contains("title: 版本#2\t# 人工说明\n"));
    assert!(updated.ends_with("# 标题\r\n\r\n补充\r\n"));
    assert_eq!(
        Document::parse(key, &layout, &path, &updated)?.title,
        "版本#2"
    );
    Ok(())
}
