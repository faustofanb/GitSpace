//! A06 / A07 / A22 中的纯决策测试，不启动 Git。

use super::*;
use crate::{
    RepoKey, WorkspaceKey,
    discovery::{Evidence, Override, Provider},
    history::{Reference, Status},
    policy::Policy,
};

/// 两条本地引用，仅分支名不同。
fn sample() -> Result<(Task, History), String> {
    let common = DirectoryIdentity {
        path: "repo/.git".into(),
        inode: 1,
        created: None,
    };
    let workspace = WorkspaceKey(Uuid::nil());
    let primary = CheckoutIdentity {
        repo: RepoKey { workspace, common },
        git_dir: "repo/.git".into(),
        relative_path: "repo".into(),
    };
    let task = Task {
        key: DocKey {
            workspace,
            id: "用户 / 改动".into(),
        },
        opened: Uuid::nil(),
        round: 2,
        primary: primary.clone(),
    };
    let id = Oid::parse(&"9".repeat(40)).ok_or("测试对象无效")?;
    let refs = ["source", "local"]
        .into_iter()
        .map(|name| Reference {
            name: format!("refs/heads/{name}"),
            oid: id.clone(),
            commit: Some(id.clone()),
            upstream: None,
            symbolic: None,
            ahead_behind: None,
            upstream_gone: false,
        })
        .collect();
    Ok((
        task,
        History {
            checkout: primary,
            head: Head::Branch("source".into()),
            oid: Some(id),
            remotes: vec![],
            occupied: vec![],
            refs,
            status: Status::default(),
            commits: vec![],
            has_more: false,
            stashes: vec![],
            reflog: vec![],
        },
    ))
}

/// 挂载权限由调用端给出。
fn resolve(p: &Policy) -> Result<Effective, String> {
    p.resolve(
        "repo",
        &Evidence::default(),
        None,
        &[Operation::Mount, Operation::Install, Operation::Sync],
    )
}

/// 默认值只提议当前分支，游离状态必须明确指定。固定树和同名模板不重复检出。
#[test]
fn same_and_explicit_modes_differ() -> Result<(), String> {
    let (_, mut h) = sample()?;
    let mut cfg = Policy::default();
    let e = resolve(&cfg)?;
    let baseline = Baseline::resolve(&h, &e, true)?;
    assert!(baseline.suggested && baseline.method.is_none());
    h.head = Head::Detached("detached".into());
    assert!(Baseline::resolve(&h, &e, true).is_err());
    let set = |s: &str| Override::Set(vec![s.into()]);
    cfg.workspace.insert("role.upstream".into(), set("source"));
    cfg.workspace.insert("role.template".into(), set("source"));
    cfg.workspace
        .insert("template.path".into(), set("trees/fixed/{repo}"));
    cfg.workspace
        .insert("template.placement".into(), set("fixed_tree"));
    assert_eq!(
        Baseline::resolve(&h, &resolve(&cfg)?, true)?.placement,
        Placement::Upstream
    );
    cfg.workspace.insert("role.template".into(), set("local"));
    cfg.workspace.insert("sync.when".into(), set("per_plan"));
    let e = resolve(&cfg)?;
    assert_eq!(Baseline::resolve(&h, &e, false)?.method, None);
    let fixed = Baseline::resolve(&h, &e, true)?;
    assert_eq!(fixed.method, Some(Method::Merge));
    assert_eq!(
        fixed.placement,
        Placement::FixedTree("trees/fixed/repo".into())
    );
    cfg.workspace
        .insert("template.placement".into(), set("main_checkout"));
    assert!(Baseline::resolve(&h, &resolve(&cfg)?, true).is_err());
    h.head = Head::Branch("local".into());
    assert_eq!(
        Baseline::resolve(&h, &resolve(&cfg)?, false)?.placement,
        Placement::MainCheckout
    );
    cfg.workspace
        .insert("template.placement".into(), set("upstream"));
    assert_eq!(
        Baseline::resolve(&h, &resolve(&cfg)?, false)?.name,
        "source"
    );
    cfg.workspace
        .insert("template.placement".into(), set("ref_only"));
    cfg.workspace.insert("sync.when".into(), set("notify_only"));
    assert_eq!(Baseline::resolve(&h, &resolve(&cfg)?, true)?.method, None);
    Ok(())
}

/// 变量清洗、提供方退让和白名单冲突互不干扰。
#[test]
fn names_and_explicit_initializer() -> Result<(), String> {
    let (task, _) = sample()?;
    let mut cfg = Policy::default();
    let plain = Layout::resolve(&task, &resolve(&cfg)?)?;
    assert_eq!(plain.branch, "task/用户___改动--2");
    assert!(plain.files.is_empty());
    cfg.providers.push(Provider {
        id: "custom-path".into(),
        field: "task.path".into(),
        requires: vec![],
        priority: -1,
        values: vec!["other/{repo}/{round}".into()],
    });
    cfg.workspace.insert(
        "init.copy".into(),
        Override::Set(vec![".settings".into(), "etc/文件".into()]),
    );
    cfg.workspace.insert(
        "init.command".into(),
        Override::Set(vec!["prepare".into(), "--local".into()]),
    );
    let custom = Layout::resolve(&task, &resolve(&cfg)?)?;
    assert_eq!(custom.path, PathBuf::from("other/repo/2"));
    assert_eq!(
        custom.initialize,
        Some(vec!["prepare".into(), "--local".into()])
    );
    assert_eq!(custom.files.len(), 2);
    cfg.workspace
        .insert("init.link".into(), Override::Set(vec![".Settings".into()]));
    assert!(Layout::resolve(&task, &resolve(&cfg)?).is_err());
    cfg.workspace.insert("init.link".into(), Override::Disable);
    cfg.workspace.insert("init.copy".into(), Override::Clear);
    assert!(Layout::resolve(&task, &resolve(&cfg)?)?.files.is_empty());
    cfg.workspace
        .insert("task.branch".into(), Override::Disable);
    assert!(Layout::resolve(&task, &resolve(&cfg)?).is_err());
    Ok(())
}

/// `seed_entries` 合并复制/软链白名单，忽略禁用项并拦截冲突、碰撞与越界路径。
#[test]
fn seed_entries_parses_copy_link_and_rejects_conflicts() -> Result<(), String> {
    let mut cfg = Policy::default();
    cfg.workspace.insert(
        "init.copy".into(),
        Override::Set(vec!["apps/web/.env.development".into()]),
    );
    cfg.workspace
        .insert("init.link".into(), Override::Set(vec![".local.yml".into()]));
    let entries = seed_entries(&resolve(&cfg)?)?;
    assert_eq!(
        entries,
        vec![
            (PathBuf::from("apps/web/.env.development"), false),
            (PathBuf::from(".local.yml"), true),
        ]
    );

    // 禁用 `init.link` 后仅保留复制项；冲突或无关字段冲突分别处理。
    cfg.workspace.insert("init.link".into(), Override::Disable);
    assert_eq!(
        seed_entries(&resolve(&cfg)?)?,
        vec![(PathBuf::from("apps/web/.env.development"), false)]
    );

    let mut eff = resolve(&cfg)?;
    eff.fields.entry("init.copy".into()).or_default().conflict = Some("来源冲突".into());
    let err = seed_entries(&eff)
        .err()
        .ok_or_else(|| "预期 init.copy 冲突报错".to_owned())?;
    assert!(err.contains("init.copy"), "{err}");

    let mut unrelated_conflict = resolve(&cfg)?;
    unrelated_conflict
        .fields
        .entry("job.custom".into())
        .or_default()
        .conflict = Some("无关冲突".into());
    assert_eq!(
        seed_entries(&unrelated_conflict)?,
        vec![(PathBuf::from("apps/web/.env.development"), false)]
    );

    // 大小写碰撞与越界路径均拒绝。
    cfg.workspace.insert(
        "init.link".into(),
        Override::Set(vec!["APPS/web/.env.development".into()]),
    );
    assert!(seed_entries(&resolve(&cfg)?).is_err());

    cfg.workspace.insert("init.link".into(), Override::Disable);
    cfg.workspace
        .insert("init.copy".into(), Override::Set(vec!["../secret".into()]));
    assert!(seed_entries(&resolve(&cfg)?).is_err());
    Ok(())
}

/// 分支前缀、大小写和 Unicode 归一化碰撞均保留原分支。
#[test]
fn prevent_branch_and_directory_aliases() -> Result<(), String> {
    let (task, mut h) = sample()?;
    let mut layout = Layout::resolve(&task, &resolve(&Policy::default())?)?;
    for name in [
        "../escape",
        "a/../../outside",
        "a/.Git/objects",
        "/tmp/file",
        "a/b/",
        "{other}",
        "*.env",
        "a\\b",
    ] {
        assert!(!safe_relative(name))
    }
    let root = Path::new("workspace");
    available(&h, &layout, root)?;
    layout.branch = "Source/child".into();
    assert!(available(&h, &layout, root).is_err());
    h.refs[0].name = "refs/heads/Café".into();
    layout.branch = "cafe\u{301}".into();
    assert!(available(&h, &layout, root).is_err());
    Ok(())
}

/// `task.slug_style=zh_short` 严格校验：手填纯英文或超长也会直接报错，留空从中文标题提炼短句。
#[test]
fn slug_style_zh_short_and_ascii_rules() -> Result<(), String> {
    let Err(err_en) = resolve_slug(
        Some("cicd-upgrade"),
        Some("本地CI与CD升级"),
        Some("本地CI与CD升级，支持多环境部署"),
        SlugStyle::ZhShort,
        12,
    ) else {
        return Err("预期拒绝纯英文 slug".into());
    };
    assert!(err_en.contains("不含中文"));
    assert!(err_en.contains("重新生成"));

    let Err(err_long) = resolve_slug(
        Some("这是一个超过十二个字上限的中文需求概述"),
        None,
        None,
        SlugStyle::ZhShort,
        12,
    ) else {
        return Err("预期拒绝超长中文 slug".into());
    };
    assert!(err_long.contains("不超过 12 字"));

    assert_eq!(
        resolve_slug(Some("中文简述配置"), None, None, SlugStyle::ZhShort, 12,)?,
        "中文简述配置"
    );
    assert_eq!(
        resolve_slug(
            None,
            None,
            Some("工作树中文简述，支持策略强校验与设置界面配置"),
            SlugStyle::ZhShort,
            12,
        )?,
        "工作树中文简述"
    );
    assert!(
        resolve_slug(
            None,
            None,
            Some("english-only-title"),
            SlugStyle::ZhShort,
            12
        )
        .is_err()
    );

    assert!(resolve_slug(Some("中文标识"), None, None, SlugStyle::Ascii, 12).is_err());
    assert_eq!(
        resolve_slug(Some("cicd-up"), None, None, SlugStyle::Ascii, 12)?,
        "cicd-up"
    );

    let (task, _) = sample()?;
    let mut cfg = Policy::default();
    cfg.workspace.insert(
        "task.branch".into(),
        Override::Set(vec!["feature/{id}__{slug}".into()]),
    );
    cfg.workspace.insert(
        "task.path".into(),
        Override::Set(vec![".worktrees/{id}__{slug}".into()]),
    );
    cfg.workspace.insert(
        "task.slug_style".into(),
        Override::Set(vec!["zh_short".into()]),
    );
    cfg.workspace.insert(
        "task.slug_max_chars".into(),
        Override::Set(vec!["10".into()]),
    );
    let eff = resolve(&cfg)?;
    let layout = Layout::resolve_with_slug(
        &task,
        Some("中文简述"),
        Some("忽略长标题，因为有简称"),
        &eff,
    )?;
    assert_eq!(layout.branch, "feature/用户___改动__中文简述");
    assert_eq!(
        layout.path,
        PathBuf::from(".worktrees/用户___改动__中文简述")
    );
    Ok(())
}
