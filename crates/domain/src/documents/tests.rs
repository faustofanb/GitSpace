//! 文本保真和文档根约束均使用合成样本。

use super::*;
use uuid::Uuid;

/// 需求模板不借用实际项目或业务编号。
fn draft() -> Draft {
    Draft {
        id: "DEMO-1".into(),
        kind: Kind::Requirement,
        title: "初始标题".into(),
        slug: None,
        tags: Vec::new(),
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

/// 非本区、未来版本、别名、重复键、跨区双链与自指 relation 仍硬阻断；
/// 存量文档的多 H1、非法路径双链与正文自链降级为健康告警，新建草稿仍严格拒绝。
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
        (
            "state: new",
            "state: new\nrelations: [{kind: related, id: DEMO-1}]",
        ),
        (
            "正文段落",
            "[[00000000-0000-0000-0000-000000000000::DEMO-2]]",
        ),
    ] {
        assert!(
            Document::parse(key, &layout, &path, &text.replace(old, new)).is_err(),
            "{new}"
        );
    }
    // 已有文档的畸形路径双链、正文自链与多 H1 降级为非阻断健康告警（不拖垮全库索引）。
    for (bad_body, expected_code) in [
        ("[[../其他区/文件]]", HealthCode::BrokenLink),
        ("[[DEMO-1]]", HealthCode::BrokenLink),
        ("# 第二个标题", HealthCode::MultipleH1),
    ] {
        let doc = Document::parse(key, &layout, &path, &text.replace("正文段落", bad_body))?;
        assert!(
            doc.health_warnings.iter().any(|w| w.code == expected_code),
            "{bad_body}: {:?}",
            doc.health_warnings
        );
        assert!(doc.references.is_empty());
        // 但新建草稿仍然严格拒绝。
        let mut bad_draft = draft();
        bad_draft.body = format!("# 初始标题\n\n{bad_body}\n");
        assert!(bad_draft.render(key, &layout, 2026).is_err(), "{bad_body}");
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

/// 项目与架构文档识别：生成 `proj-*` 确定性 ID、拒绝越界与新建，并准确归类通用角色。
#[test]
fn project_documents_are_parsed_readonly_and_classified() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let arch_path = Path::new("@project/docs/02-架构与交互设计.md");
    let readme_path = Path::new("@project/README.md");
    let agents_path = Path::new("@project/AGENTS.md");
    let escaped = Path::new("@project/../secret.md");

    assert_eq!(layout.kind(arch_path), Some(Kind::Project));
    assert_eq!(layout.kind(readme_path), Some(Kind::Project));
    assert_eq!(layout.kind(escaped), None);
    assert_eq!(layout.kind(Path::new("@project")), None);
    assert!(layout.is_project_doc_dir("docs"));
    assert!(layout.is_project_doc_dir("Architecture"));
    assert!(!layout.is_project_doc_dir("src"));

    let mut bad_layout = layout.clone();
    bad_layout.requirements = PROJECT_PREFIX.into();
    assert!(bad_layout.validate().is_err());

    let proj_draft = Draft {
        id: "P1".into(),
        kind: Kind::Project,
        title: "禁止新建".into(),
        slug: None,
        tags: Vec::new(),
        body: "# 禁止新建\n".into(),
    };
    assert!(proj_draft.render(key, &layout, 2026).is_err());

    let arch_doc = Document::parse(
        key,
        &layout,
        arch_path,
        "---\ntitle: 架构设计文档\nid: custom-id\n---\n# 架构设计文档\n\n参考 [[项目总览]]\n",
    )?;
    assert_eq!(arch_doc.kind, Kind::Project);
    assert!(arch_doc.key.id.starts_with("proj-"));
    assert!(arch_doc.key.id.len() <= 80);
    assert_eq!(arch_doc.title, "架构设计文档");
    assert!(arch_doc.state.is_none());
    assert!(arch_doc.round.is_none());
    assert!(arch_doc.project.is_none());
    assert_eq!(
        project_role(arch_path, &arch_doc.title),
        ProjectRole::Architecture
    );

    let readme_doc = Document::parse(key, &layout, readme_path, "# GitSpace\n\n项目说明\n")?;
    assert_eq!(readme_doc.title, "GitSpace");
    assert_eq!(
        project_role(readme_path, &readme_doc.title),
        ProjectRole::General
    );

    let agents_doc = Document::parse(key, &layout, agents_path, "# 仓库协作约定\n")?;
    assert_eq!(
        project_role(agents_path, &agents_doc.title),
        ProjectRole::Spec
    );

    let nested_readme = Document::parse(key, &layout, Path::new("@project/backend/README.md"), "")?;
    assert_eq!(nested_readme.title, "backend · README");

    let long_path = format!(
        "@project/docs/architecture-overview-section/{}.md",
        "架构设计说明".repeat(6)
    );
    let long_doc = Document::parse(key, &layout, Path::new(&long_path), "# 超长标题\n")?;
    assert!(long_doc.key.id.starts_with("proj-"));
    assert!(long_doc.key.id.len() <= 80);
    assert!(valid_id(&long_doc.key.id));
    Ok(())
}

/// 启用按月归档布局时，新需求落在 `YYYY/MM/<id>__<slug>/需求.md` 且可无损回读解析。
#[test]
fn group_by_month_renders_month_folder_and_parses() -> Result<(), String> {
    let key = WorkspaceKey::fresh();
    let layout = Layout {
        group_by_month: true,
        ..Layout::default()
    };
    let (path, text) = draft().render_at(key, &layout, 2026, Some(12))?;
    assert_eq!(path, Path::new("需求/2026/12/DEMO-1__初始标题/需求.md"));
    let parsed = Document::parse(key, &layout, &path, &text)?;
    assert_eq!(parsed.kind, Kind::Requirement);
    assert_eq!(parsed.key.id, "DEMO-1");
    assert!(draft().render_at(key, &layout, 2026, Some(13)).is_err());
    Ok(())
}

/// 显式指定的简短中文概述应写入目录名与 frontmatter，并可在回读时恢复。
#[test]
fn explicit_draft_slug_renders_and_round_trips() -> Result<(), String> {
    let key = WorkspaceKey::fresh();
    let layout = Layout::default();
    let d = Draft {
        id: "REQ-20261220-901".into(),
        kind: Kind::Requirement,
        title: "为工作树与分支增加可配置的简短中文需求概述强校验机制".into(),
        slug: Some("  工作树中文简述配置  ".into()),
        tags: Vec::new(),
        body: "# 标题\n\n内容\n".into(),
    };
    let (path, text) = d.render_at(key, &layout, 2026, None)?;
    assert_eq!(
        path,
        Path::new("需求/2026/REQ-20261220-901__工作树中文简述配置/需求.md")
    );
    let parsed = Document::parse(key, &layout, &path, &text)?;
    assert_eq!(parsed.slug.as_deref(), Some("工作树中文简述配置"));
    Ok(())
}

/// 脚本文档解析、敏感文件名拦截、数字编号前缀与相对 Markdown 链接提取。
#[test]
fn script_docs_numeric_prefix_and_relative_links() -> Result<(), String> {
    let key = WorkspaceKey::fresh();
    let mut layout = Layout {
        extra_dirs: vec![ExtraDocDir {
            id: "ops_sql".into(),
            label: "运维SQL".into(),
            path: "scripts/sql".into(),
            writable: true,
            visible: true,
            extensions: vec!["sql".into(), "sh".into()],
        }],
        hidden_dirs: vec!["需求/2024".into(), "@root:project".into()],
        exclude_dirs: vec!["archive/old".into()],
        ..Layout::default()
    };
    layout.validate()?;
    assert!(layout.is_hidden_path("需求/2024/REQ-1"));
    assert!(layout.is_hidden_path("@root:project"));
    assert!(!layout.is_hidden_path("需求/2025/REQ-2"));
    assert!(layout.is_excluded_path(Path::new("archive/old/a.md")));
    assert!(!layout.is_excluded_path(Path::new("archive/new/a.md")));

    // 敏感文件名必须拦截
    assert!(layout.kind(Path::new(".env")).is_none());
    assert!(layout.kind(Path::new("知识/.env.local")).is_none());
    assert!(layout.kind(Path::new("@extra/ops_sql/id_rsa")).is_none());
    assert!(layout.kind(Path::new("知识/cert.pem")).is_none());

    // 需求目录下嵌套子文档与脚本识别
    let sql_path = Path::new("需求/2026/REQ-20261221-002__增强/02-存量清理.sql");
    assert_eq!(layout.kind(sql_path), Some(Kind::Knowledge));
    let sql_doc = Document::parse(
        key,
        &layout,
        sql_path,
        "-- 关联 [[REQ-20261221-002]]\nSELECT 1;\n",
    )?;
    assert_eq!(sql_doc.format, DocFormat::Script("sql".into()));
    assert_eq!(
        sql_doc.owner_requirement.as_deref(),
        Some("REQ-20261221-002")
    );
    assert!(
        sql_doc
            .references
            .iter()
            .any(|r| r.target == "REQ-20261221-002")
    );
    assert!(Document::check_edit_for(sql_path, "SELECT 1;\n", "SELECT 2;\n", &layout).is_ok());
    let edited = Document::edit_for(
        sql_path,
        "SELECT 1;\r\n",
        &layout,
        &Changes {
            title: None,
            body: Some("SELECT 2;\n".into()),
        },
    )?;
    assert_eq!(edited, "SELECT 2;\r\n");

    // 额外目录只读/可写映射
    let extra_sql = Path::new("@extra/ops_sql/01-init.sql");
    assert_eq!(layout.kind(extra_sql), Some(Kind::Knowledge));
    layout.extra_dirs[0].writable = false;
    assert_eq!(layout.kind(extra_sql), Some(Kind::Project));

    // 数字编号前缀解析与格式化
    assert_eq!(parse_numeric_prefix("01-调研.md"), Some(1));
    assert_eq!(parse_numeric_prefix("12_cleanup.sql"), Some(12));
    assert_eq!(parse_numeric_prefix("2026年总结.md"), None);
    let cfg = SessionDocsConfig::default();
    assert_eq!(
        cfg.format_filename(3, "存量清理", "sql")?,
        "03-存量清理.sql"
    );
    assert_eq!(
        cfg.format_filename(3, "05-已有前缀", "md")?,
        "05-已有前缀.md"
    );

    // Markdown 站内相对链接与 aliases 解析
    let md_path = Path::new("需求/2026/REQ-20261221-002__增强/01-方案.md");
    let md_doc = Document::parse(
        key,
        &layout,
        md_path,
        "---\naliases: [方案草稿, tech-plan]\n---\n# 方案\n\n见 [SQL](./02-存量清理.sql) 与 [外链](https://example.com) 和 [文档](../../../知识/总览.md#sec)\n",
    )?;
    assert_eq!(md_doc.aliases, vec!["方案草稿", "tech-plan"]);
    assert!(
        md_doc
            .references
            .iter()
            .any(|r| r.target == "需求/2026/REQ-20261221-002__增强/02-存量清理.sql")
    );
    assert!(md_doc.references.iter().any(|r| r.target == "知识/总览"));
    assert!(
        !md_doc
            .references
            .iter()
            .any(|r| r.target.contains("example.com"))
    );
    Ok(())
}

#[test]
fn requirement_business_tags_render_parse_upsert_and_clear() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let d = Draft {
        id: "REQ-20261222-099".into(),
        kind: Kind::Requirement,
        title: "业务标签测试".into(),
        slug: Some("业务标签".into()),
        tags: vec![" 质检，#MES;mes ".into(), "报工".into(), String::new()],
        body: "# 业务标签测试\n\n保持正文逐字节不变。\n".into(),
    };
    let (path, raw) = d.render_at(key, &layout, 2026, None)?;
    assert!(raw.contains("tags: [\"质检\", \"MES\", \"报工\"]"));
    let parsed = Document::parse(key, &layout, &path, &raw)?;
    assert_eq!(parsed.tags, vec!["质检", "MES", "报工"]);

    // 兼容多行 YAML 列表解析与覆盖替换。
    let multi = "---\nschema_version: 1\nid: \"REQ-20261222-098\"\nworkspace: \"".to_owned()
        + &key.0.to_string()
        + "\"\ntitle: \"多行标签\"\nslug: \"多行\"\nstate: new\nround: 1\nacceptance: pending\ntags:\n  - 采购\n  - 入库\n---\n# 多行标签\n\n正文。\n";
    let p_multi = Document::parse(
        key,
        &layout,
        Path::new("需求/2026/REQ-20261222-098__多行/需求.md"),
        &multi,
    )?;
    assert_eq!(p_multi.tags, vec!["采购", "入库"]);

    let updated = Document::upsert_tags(&multi, &layout, &["库存".into(), "盘点".into()])?;
    let p_upd = Document::parse(
        key,
        &layout,
        Path::new("需求/2026/REQ-20261222-098__多行/需求.md"),
        &updated,
    )?;
    assert_eq!(p_upd.tags, vec!["库存", "盘点"]);
    assert_eq!(p_upd.state.as_deref(), Some("new"));
    assert_eq!(&updated[p_upd.body_start..], "# 多行标签\n\n正文。\n");

    let cleared = Document::upsert_tags(&updated, &layout, &[])?;
    let p_clr = Document::parse(
        key,
        &layout,
        Path::new("需求/2026/REQ-20261222-098__多行/需求.md"),
        &cleared,
    )?;
    assert!(p_clr.tags.is_empty());
    assert_eq!(&cleared[p_clr.body_start..], "# 多行标签\n\n正文。\n");
    Ok(())
}

#[test]
fn tags_edge_cases_singular_crlf_unclosed_and_normalize() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let path = Path::new("需求/2026/REQ-20261222-097__边界/需求.md");

    // 控制字符先过滤再剥 `#`，超长截断后去除尾部空白。
    let normalized = normalize_tags(["\u{0000}#质检".into(), format!("{}   tail", "a".repeat(30))]);
    assert_eq!(normalized[0], "质检");
    assert_eq!(normalized[1], "a".repeat(30));

    // 单数 `tag:` 兼容读取并能在更新/清空时一并清理，不会在清空后复活。
    let singular = format!(
        "---\nschema_version: 1\nid: \"REQ-20261222-097\"\nworkspace: \"{}\"\ntitle: \"单数\"\nslug: \"边界\"\nstate: new\nround: 1\nacceptance: pending\ntag: legacy\n---\n# 单数\n\n正文。\n",
        key.0
    );
    let parsed = Document::parse(key, &layout, path, &singular)?;
    assert_eq!(parsed.tags, vec!["legacy"]);
    let cleared = Document::upsert_tags(&singular, &layout, &[])?;
    assert!(
        Document::parse(key, &layout, path, &cleared)?
            .tags
            .is_empty()
    );
    let migrated = Document::upsert_tags(&singular, &layout, &["新标签".into()])?;
    let p_mig = Document::parse(key, &layout, path, &migrated)?;
    assert_eq!(p_mig.tags, vec!["新标签"]);
    let cleared_mig = Document::upsert_tags(&migrated, &layout, &[])?;
    assert!(
        Document::parse(key, &layout, path, &cleared_mig)?
            .tags
            .is_empty()
    );

    // CRLF Frontmatter 保持换行符且正文不变化。
    let crlf = format!(
        "---\r\nschema_version: 1\r\nid: \"REQ-20261222-097\"\r\nworkspace: \"{}\"\r\ntitle: \"CRLF\"\r\nslug: \"边界\"\r\nstate: new\r\nround: 1\r\nacceptance: pending\r\n---\r\n# CRLF\r\n\r\n正文。\r\n",
        key.0
    );
    let crlf_upd = Document::upsert_tags(&crlf, &layout, &["看板".into()])?;
    assert!(crlf_upd.contains("tags: [\"看板\"]\r\n"));
    let p_crlf = Document::parse(key, &layout, path, &crlf_upd)?;
    assert_eq!(p_crlf.tags, vec!["看板"]);
    assert_eq!(&crlf_upd[p_crlf.body_start..], "# CRLF\r\n\r\n正文。\r\n");

    // 未闭合 Frontmatter 拒绝写入，不 prepend 第二块 YAML 头。
    let unclosed = "---\nschema_version: 1\ntitle: \"坏头\"\n# 正文\n";
    assert!(Document::upsert_tags(unclosed, &layout, &["看板".into()]).is_err());

    // Layout::validate 包含 tags，禁止把其他字段映射到 `tags` 引发冲突。
    let mut bad_layout = Layout::default();
    bad_layout.fields.insert("state".into(), "tags".into());
    assert!(bad_layout.validate().is_err());
    Ok(())
}

/// 验证顶层键替换不误撞嵌套同名键、无 YAML 文档全量受管守卫、GFM 表格双链提取与来源/写权限模型。
#[test]
fn frontmatter_top_level_guard_gfm_links_and_origin_policy() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let path = Path::new("知识/DEMO-NEST__测试.md");
    let source = format!(
        "---\nschema_version: 1\nid: DEMO-NEST\nworkspace: \"{}\"\nmeta:\n  title: \"嵌套标题\"\ntitle: \"顶层标题\"\n---\n# 顶层标题\n\n| 列 | 关联 |\n| --- | --- |\n| 见 [[DOC-2#第二节\\|文档二]] | [[DOC-3]] |\n\n## 第二节\n\n正文内容。\n",
        key.0
    );
    let patched = Document::patch_frontmatter(
        &source,
        &layout,
        &FrontmatterPatch {
            title: Some("新顶层".into()),
            aliases: Some(vec!["别名甲".into()]),
            set_custom: [("owner".into(), serde_json::json!("team-a"))].into(),
            ..FrontmatterPatch::default()
        },
    )?;
    assert!(patched.contains("  title: \"嵌套标题\""));
    assert!(patched.contains("title: \"新顶层\""));
    assert!(patched.contains("aliases: [\"别名甲\"]"));
    assert!(patched.contains("owner: \"team-a\""));

    let doc = Document::parse(key, &layout, path, &patched)?;
    assert_eq!(doc.title, "新顶层");
    assert_eq!(doc.origin, DocOrigin::VaultKnowledge);
    assert_eq!(doc.write_policy, WritePolicy::Writable);
    assert!(doc.references.iter().any(|r| r.target == "DOC-2"));
    assert!(doc.references.iter().any(|r| r.target == "DOC-3"));
    assert!(doc.rich_links.iter().any(|l| {
        l.normalized_target == "DOC-2"
            && l.anchor.as_deref() == Some("第二节")
            && l.alias.as_deref() == Some("文档二")
            && l.context.contains("见 [[DOC-2#第二节\\|文档二]]")
    }));
    assert_eq!(doc.outline.len(), 2);
    assert_eq!(doc.sections.len(), 2);

    // 禁止通过 patch_frontmatter 修改任何受管字段。
    assert!(
        Document::patch_frontmatter(
            &patched,
            &layout,
            &FrontmatterPatch {
                set_custom: [("state".into(), serde_json::json!("done"))].into(),
                ..FrontmatterPatch::default()
            }
        )
        .is_err()
    );

    // 无 YAML 原文新增 YAML 时拦截全部 15 个受管字段（如 id / state / round / relations）。
    let plain = "# 纯笔记\n\n内容\n";
    for bad in [
        "---\nid: fake\n---\n# 纯笔记\n",
        "---\nstate: done\n---\n# 纯笔记\n",
        "---\nround: 9\n---\n# 纯笔记\n",
        "---\nrelations: []\n---\n# 纯笔记\n",
    ] {
        assert!(Document::check_edit(plain, bad, &layout).is_err(), "{bad}");
    }

    // 只读 @extra 与 @project 的来源和写权限明确区分。
    let mut ro_layout = layout.clone();
    ro_layout.extra_dirs.push(ExtraDocDir {
        id: "ref_sql".into(),
        label: "只读SQL".into(),
        path: "sql".into(),
        writable: false,
        visible: true,
        extensions: vec!["sql".into()],
    });
    let extra_doc = Document::parse(
        key,
        &ro_layout,
        Path::new("@extra/ref_sql/a.sql"),
        "SELECT 1;\n",
    )?;
    assert_eq!(
        extra_doc.origin,
        DocOrigin::ExtraDir {
            id: "ref_sql".into(),
            writable: false
        }
    );
    assert_eq!(
        extra_doc.write_policy,
        WritePolicy::ReadOnly(ReadOnlyReason::ExtraDirReadOnly)
    );
    Ok(())
}

/// 验证一键修复预览（补齐 H1、降级多余 H1、替换断链目标）保留 Frontmatter 与代码块。
#[test]
fn quick_fix_previews_preserve_frontmatter_and_fences() -> Result<(), String> {
    let layout = Layout::default();
    let src = "---\ntitle: \"示例\"\n---\n# 主标题\n\n见 [[旧目标#锚|别名]] 与 `[[旧目标]]`\n\n```\n# 代码注释\n[[旧目标]]\n```\n\n# 多余标题\n";
    let demoted = preview_quick_fix(src, &layout, "示例", &QuickFixKind::DemoteExtraH1)?;
    assert!(demoted.contains("# 主标题\n"));
    assert!(demoted.contains("# 代码注释\n"));
    assert!(demoted.contains("## 多余标题\n"));
    let fixed_link = preview_quick_fix(
        &demoted,
        &layout,
        "示例",
        &QuickFixKind::ReplaceWikiTarget {
            from: "旧目标".into(),
            to: "新目标".into(),
        },
    )?;
    assert!(fixed_link.contains("[[新目标#锚|别名]]"));
    assert!(fixed_link.contains("`[[旧目标]]`"));
    assert!(fixed_link.contains("```\n# 代码注释\n[[旧目标]]\n```"));
    Ok(())
}

/// 回归：高版本 `schema_version`、兼容别名受管字段、`set_custom` 写 `title`/`tags`、
/// Callout 首段富文本保留、双链标题 slug 一致性及围栏/GFM `\|` 替换边界。
#[test]
fn review_regressions_schema_callout_slug_and_quick_fix() -> Result<(), String> {
    let key = WorkspaceKey::fresh();
    let layout = Layout::default();
    let path = Path::new("知识/reg.md");

    // 1. compat 分支与 patch_frontmatter 均拒绝 schema_version != 1
    let v2 = "---\nschema_version: 2\ntitle: \"未来格式\"\n---\n# 未来格式\n";
    assert!(Document::parse(key, &layout, path, v2).is_err());
    assert!(Document::patch_frontmatter(v2, &layout, &FrontmatterPatch::default()).is_err());

    // 2. compat 受管别名与 title/tags/alias 禁止经 set_custom 绕过
    let base = "---\ntitle: \"普通笔记\"\n---\n# 普通笔记\n";
    for forbidden in [
        "status",
        "需求状态",
        "需求简称",
        "需求编号",
        "title",
        "tags",
        "alias",
    ] {
        assert!(
            Document::patch_frontmatter(
                base,
                &layout,
                &FrontmatterPatch {
                    set_custom: [(forbidden.into(), serde_json::json!("x"))].into(),
                    ..FrontmatterPatch::default()
                }
            )
            .is_err(),
            "should block {forbidden}"
        );
    }
    // 无 YAML 原文新增未闭合 frontmatter 必须报错
    assert!(Document::check_edit("# 纯笔记\n", "---\nstate: done\n", &layout).is_err());

    // 3. Callout 首段保留加粗、行内代码、超链与双链
    let callout_md =
        "> [!warning]- 注意\n> 查看 **重点**、`code`、[链接](a.md) 与 [[DOC-1|文档一]]。\n";
    let ast = super::markdown_ast::parse_markdown_doc(callout_md, 0);
    let Some(super::markdown_ast::MarkdownBlock::Callout { blocks, .. }) = ast.blocks.first()
    else {
        panic!("expected callout");
    };
    let Some(super::markdown_ast::MarkdownBlock::Paragraph { inline, .. }) = blocks.first() else {
        panic!("expected paragraph inside callout");
    };
    assert!(inline.spans.iter().any(|(_, s)| s.bold));
    assert!(inline.spans.iter().any(|(_, s)| s.code));
    assert_eq!(inline.links.len(), 2);

    // 4. 含双链标题在 structure 与 markdown_ast 之间 slug 完全一致
    let h_md = "# 参考 [[DOC-1|文档一]]\n\n> ## 引用标题\n";
    let parsed_s = super::structure::extract_structure(h_md, 0, path, key, None, false)?;
    let parsed_a = super::markdown_ast::parse_markdown_doc(h_md, 0);
    assert_eq!(parsed_s.outline.len(), 2);
    for h in &parsed_s.outline {
        assert!(
            parsed_a.heading_blocks.contains_key(&h.slug),
            "missing slug {} in {:?}",
            h.slug,
            parsed_a.heading_blocks
        );
    }

    // 5. GFM 表格转义管道 `\|` 与嵌套围栏代码保护
    let table_fix = preview_quick_fix(
        "````md\n```\n[[OLD]]\n```\n# 嵌套标题\n````\n\n| 列 |\n| --- |\n| [[OLD\\|别名]] |\n",
        &layout,
        "示例",
        &QuickFixKind::ReplaceWikiTarget {
            from: "OLD".into(),
            to: "NEW".into(),
        },
    )?;
    assert!(table_fix.contains("```\n[[OLD]]\n```"));
    assert!(table_fix.contains("[[NEW\\|别名]]"));
    Ok(())
}

/// 回归：子文档 frontmatter 中的 `需求编号` 不得劫持所属主需求 ID 造成重复冲突；
/// 常见中英文状态映射与 `upsert_state` 兼容键（`state` / `需求状态` / `status`）保持单一更新。
#[test]
fn subdoc_req_number_isolated_and_state_upsert_compat_keys() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    let layout = Layout::default();
    let req_doc = Document::parse(
        key,
        &layout,
        Path::new("需求/2026/REQ-20261201-001__demo/需求.md"),
        "---\n需求编号: REQ-20261201-001\n标题: 主需求\n需求状态: 已完成\n---\n# 主需求\n",
    )?;
    assert_eq!(req_doc.key.id, "REQ-20261201-001");
    assert_eq!(req_doc.state.as_deref(), Some("done"));

    let sub_doc = Document::parse(
        key,
        &layout,
        Path::new("需求/2026/REQ-20261201-001__demo/01-调研.md"),
        "---\n需求编号: REQ-20261201-001\n标题: 调研子文档\n---\n# 调研子文档\n",
    )?;
    assert_ne!(sub_doc.key.id, "REQ-20261201-001");

    for (raw, expected) in [
        ("已完成", "done"),
        ("completed", "done"),
        ("implemented", "review"),
        ("待验收", "review"),
        ("进行中", "active"),
        ("in_progress", "active"),
        ("待分诊", "new"),
    ] {
        let src = format!("---\ntitle: 测试\nstate: \"{raw}\"\n---\n# 测试\n");
        let parsed = Document::parse(
            key,
            &layout,
            Path::new("需求/2026/REQ-20261201-002__t/需求.md"),
            &src,
        )?;
        assert_eq!(parsed.state.as_deref(), Some(expected), "raw={raw}");
    }

    let zh_src = "---\n标题: 中文状态\n需求状态: 待分诊\n---\n# 中文状态\n";
    let zh_updated = Document::upsert_state(zh_src, &layout, "active")?;
    assert!(zh_updated.contains("需求状态: 进行中"));
    assert!(!zh_updated.contains("\nstate:"));
    let zh_reparsed = Document::parse(
        key,
        &layout,
        Path::new("需求/2026/REQ-20261201-003__zh/需求.md"),
        &zh_updated,
    )?;
    assert_eq!(zh_reparsed.state.as_deref(), Some("active"));

    let status_src = "---\ntitle: StatusKey\nstatus: open\n---\n# StatusKey\n";
    let status_updated = Document::upsert_state(status_src, &layout, "done")?;
    assert!(status_updated.contains("status: done"));
    assert!(!status_updated.contains("\nstate:"));
    Ok(())
}

/// 回归：脚本双链仅提取显式注释行（`--` / `#` / `//` / `/*` / `*`），跳过代码与 JSON 二维数组且零告警。
#[test]
fn script_links_only_extract_from_comment_lines_without_warnings() -> Result<(), String> {
    let key = WorkspaceKey(Uuid::new_v4());
    let src = "\
-- 关联 [[REQ-20261201-001]]
# 参考 [[REQ-20261201-002]]
// 见 [[REQ-20261201-003]]
/* 块注 [[REQ-20261201-004]] */
 * 续行 [[REQ-20261201-005]]
const matrix = [[1, 2], [3, 4]];
SELECT '[[NOT_A_LINK]]';
";
    let (links, warnings) = extract_script_links(src, key, None)?;
    let targets: Vec<&str> = links.iter().map(|l| l.raw_target.as_str()).collect();
    assert_eq!(
        targets,
        vec![
            "REQ-20261201-001",
            "REQ-20261201-002",
            "REQ-20261201-003",
            "REQ-20261201-004",
            "REQ-20261201-005",
        ]
    );
    assert!(warnings.is_empty());
    Ok(())
}
