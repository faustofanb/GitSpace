//! A03 / A22。纯领域求值，不依赖文件系统或 Git。

use super::*;
const LIMIT: &[Operation] = &[Operation::Sync, Operation::Install, Operation::Mount];

/// 构造一条列表差量。
fn set(values: &[&str]) -> Override {
    Override::Set(values.iter().map(|s| s.to_string()).collect())
}

/// 只有同时存在包清单与锁文件的仓命中预设安装器。
fn web() -> Evidence {
    Evidence {
        features: ["package.json".into(), "pnpm-lock.yaml".into()].into(),
        ..Evidence::default()
    }
}

/// 自定义条件命中时即使优先级低也占据该能力。
fn installer(id: &str) -> Provider {
    Provider {
        id: id.into(),
        field: "installer".into(),
        values: vec![id.into(), "--locked".into()],
        requires: vec!["package.json".into()],
        priority: -5,
    }
}

/// 验证可选包、仅覆写单仓时机、替换、禁用与移除自定义实现。
#[test]
fn pack_and_local_installer_back_off_independently() -> Result<(), String> {
    let mut cfg = Policy::default();
    let plain = cfg.resolve("web", &web(), None, LIMIT)?;
    assert_eq!(
        plain.template.map(|t| t.placement),
        Some(Placement::RefOnly)
    );
    assert_eq!(plain.installer, Some(vec!["pnpm".into(), "install".into()]));
    cfg.pack = Pack::Fixed;
    cfg.repositories.insert(
        "web".into(),
        [("sync.when".into(), set(&["notify_only"]))].into(),
    );
    cfg.providers.push(installer("custom"));
    let client = cfg.resolve("web", &web(), None, LIMIT)?;
    let other = cfg.resolve("api", &Evidence::default(), None, LIMIT)?;
    assert_eq!(
        client.template.map(|t| t.placement),
        Some(Placement::FixedTree(".worktrees/.templates/web".into()))
    );
    assert_eq!(
        client.sync,
        Some(Sync {
            when: Timing::NotifyOnly,
            method: Method::Merge
        })
    );
    assert_eq!(
        other.sync,
        Some(Sync {
            when: Timing::BeforeCreate,
            method: Method::Merge
        })
    );
    assert!(other.installer.is_none());
    assert_eq!(
        client.installer,
        Some(vec!["custom".into(), "--locked".into()])
    );
    assert!(
        client.fields["installer"]
            .trace
            .iter()
            .any(|s| s.contains("退让"))
    );
    for (op, disabled) in [
        (Override::Disable, true),
        (Override::Clear, false),
        (set(&[]), false),
    ] {
        cfg.workspace.insert("installer".into(), op);
        let result = cfg.resolve("web", &web(), None, LIMIT)?;
        assert_eq!(result.fields["installer"].disabled, disabled);
        assert!(result.installer.is_none());
    }
    cfg.workspace.clear();
    cfg.providers.clear();
    assert_eq!(
        cfg.resolve("web", &web(), None, LIMIT)?.installer,
        plain.installer
    );
    Ok(())
}

/// 同一角色跨四层覆盖，回退只撤销本层。需求不能重开被上层禁止的动作。
#[test]
fn four_levels_preserve_role_history_and_limits() -> Result<(), String> {
    let mut cfg = Policy::default();
    let key = "role.template";
    cfg.preset.insert(key.into(), set(&["base"]));
    cfg.workspace.insert(key.into(), set(&["team"]));
    cfg.workspace.insert("permissions".into(), set(&["sync"]));
    cfg.repositories
        .insert("a".into(), [(key.into(), set(&["repo"]))].into());
    for (op, expected) in [(set(&["任务/甲"]), "任务/甲"), (Override::Inherit, "repo")] {
        let req = [
            (key.into(), op),
            ("permissions".into(), set(&["install", "sync"])),
        ]
        .into();
        let result = cfg.resolve("a", &web(), Some(&req), LIMIT)?;
        assert_eq!(result.fields[key].values, [expected]);
        assert_eq!(result.fields[key].trace.len(), 4);
        assert!(result.fields["permissions"].conflict.is_some());
        assert_eq!(result.allowed, [Operation::Sync].into());
        assert!(result.installer.is_none());
    }
    assert_eq!(
        cfg.resolve("b", &web(), None, LIMIT)?.fields[key].values,
        ["team"]
    );
    Ok(())
}

/// 平局、依赖缺失、互斥和循环只能阻断依赖项。指定实现不可缺失。
#[test]
fn ambiguous_and_cyclic_providers_fail_closed() -> Result<(), String> {
    let mut cfg = Policy {
        providers: vec![installer("one"), installer("two")],
        ..Policy::default()
    };
    for _ in 0..2 {
        let result = cfg.resolve("web", &web(), None, LIMIT)?;
        assert!(result.conflicted() && result.installer.is_none() && result.sync.is_some());
        cfg.providers.reverse();
    }
    cfg.workspace
        .insert("installer".into(), Override::Use("one".into()));
    assert!(cfg.resolve("web", &web(), None, LIMIT)?.installer.is_some());
    assert!(
        cfg.resolve("web", &Evidence::default(), None, LIMIT)?
            .conflicted()
    );
    for (id, dep, conflict) in [
        ("one", "role.missing", false),
        ("one", "sync.when", true),
        ("one", "installer", false),
    ] {
        let mut rule = Constraints::default();
        if conflict {
            rule.conflicts_with.insert(dep.into());
        } else {
            rule.depends_on.insert(dep.into());
        }
        cfg.constraints.insert(id.into(), rule);
        let result = cfg.resolve("web", &web(), None, LIMIT)?;
        assert!(result.conflicted() && result.installer.is_none());
        assert_eq!(result.sync.is_none(), conflict);
    }
    cfg.constraints.clear();
    cfg.workspace
        .insert("base.upstream".into(), set(&["template"]));
    let result = cfg.resolve("web", &web(), None, LIMIT)?;
    assert!(result.fields["base.template"].conflict.is_some());
    assert!(result.template.is_none() && result.sync.is_none() && result.installer.is_some());
    Ok(())
}

/// 四种策略生成不同参数，不猜引用，不同步到同一分支。
#[test]
fn placement_and_methods_are_separate() -> Result<(), String> {
    let mut cfg = Policy::default();
    cfg.workspace
        .insert("template.path".into(), set(&["trees/{repo}"]));
    cfg.workspace
        .insert("sync.method".into(), set(&["ff_only"]));
    cfg.workspace.insert("sync.when".into(), set(&["per_plan"]));
    for (id, expected) in [
        ("primary", Placement::MainCheckout),
        ("reference", Placement::RefOnly),
        ("direct", Placement::Upstream),
        ("fixed", Placement::FixedTree("trees/a".into())),
    ] {
        cfg.workspace
            .insert("template.placement".into(), Override::Use(id.into()));
        let r = cfg.resolve("a", &web(), None, LIMIT)?;
        assert_eq!(r.template.map(|t| t.placement), Some(expected));
        assert_eq!(
            r.sync,
            (id != "direct").then_some(Sync {
                when: Timing::PerPlan,
                method: Method::FastForward
            })
        );
    }
    cfg.workspace.insert("sync.method".into(), set(&["rebase"]));
    assert!(cfg.resolve("a", &web(), None, LIMIT)?.sync.is_none());
    let expanded = [Operation::Mount, Operation::Rebase, Operation::Sync];
    assert!(cfg.resolve("a", &web(), None, &expanded)?.sync.is_some());
    for k in ["role.template", "role.upstream"] {
        cfg.workspace.insert(k.into(), set(&["shared"]));
    }
    assert!(cfg.resolve("a", &web(), None, &expanded)?.sync.is_none());
    Ok(())
}

/// 禁止路径逃逸和危险引用，自定义实现不能掩盖原始包管理器冲突。
#[test]
fn invalid_inputs_cannot_supply_parameters() -> Result<(), String> {
    let mut cfg = Policy {
        pack: Pack::Fixed,
        providers: vec![installer("custom")],
        ..Policy::default()
    };
    let mut evidence = web();
    evidence.features.insert("packageManager=npm".into());
    for value in [
        "../outside",
        "/absolute",
        "nested/.git/obj",
        "a",
        "{miss}",
        "bad\\tree",
    ] {
        cfg.workspace.insert("template.path".into(), set(&[value]));
        let r = cfg.resolve("a", &evidence, None, LIMIT)?;
        assert!(r.template.is_none() && r.installer.is_none() && r.conflicted());
    }
    cfg.workspace.clear();
    for name in ["--option", "refs/heads/exp", "a..b", "branch.lock", "@{1}"] {
        cfg.workspace.insert("role.template".into(), set(&[name]));
        let result = cfg.resolve("a", &web(), None, LIMIT)?;
        assert!(result.fields["role.template"].conflict.is_some());
        assert!(result.template.is_none() && result.sync.is_none() && result.installer.is_some());
    }
    Ok(())
}

/// 未知声明与已知锁同时出现时，不依赖本地化警告文本决定是否生成安装参数。
#[test]
fn unknown_manager_never_selects_installer_from_lock() -> Result<(), String> {
    let mut evidence = web();
    evidence.features.insert("packageManager=unknown".into());
    let mut cfg = Policy::default();
    let proposed = cfg.resolve("a", &evidence, None, LIMIT)?;
    assert!(proposed.installer.is_none());
    assert!(proposed.fields["installer"].conflict.is_some());
    cfg.workspace.insert("installer".into(), Override::Disable);
    let disabled = cfg.resolve("a", &evidence, None, LIMIT)?;
    assert!(!disabled.conflicted() && disabled.installer.is_none());
    Ok(())
}

/// 预览权限逐层求交集，恢复继承不能撤销上级禁令。
#[test]
fn git_actions_cannot_expand_the_upper_bound() -> Result<(), String> {
    let mut policy = Policy::default();
    let key = "git.actions";
    policy
        .preset
        .insert(key.into(), set(&["fetch", "branch.switch", "push"]));
    policy
        .workspace
        .insert(key.into(), set(&["fetch", "branch.switch"]));
    policy
        .repositories
        .insert("web".into(), [(key.into(), set(&["fetch"]))].into());
    let inherited = policy.resolve(
        "web",
        &web(),
        Some(&[(key.into(), Override::Inherit)].into()),
        LIMIT,
    )?;
    assert_eq!(inherited.fields[key].values, ["fetch"]);
    assert_eq!(inherited.fields[key].trace.len(), 5);
    for value in [
        set(&["push"]),
        set(&["unknown"]),
        Override::Use("custom".into()),
    ] {
        let rules = policy.resolve("web", &web(), Some(&[(key.into(), value)].into()), LIMIT)?;
        assert!(rules.fields[key].conflict.is_some());
        assert!(!rules.fields[key].values.contains(&"push".to_owned()));
    }
    for value in [Override::Disable, Override::Clear] {
        let rules = policy.resolve("web", &web(), Some(&[(key.into(), value)].into()), LIMIT)?;
        assert!(rules.fields[key].values.is_empty());
    }
    let mut provider = installer("grant");
    provider.field = key.into();
    policy.providers.push(provider);
    assert!(policy.validate().is_err());
    Ok(())
}

/// 轻量动作权限检查必须同时遵守 permissions 与 git.actions 逐层上限。
#[test]
fn allows_git_action_enforces_layers_and_permissions() -> Result<(), String> {
    let mut policy = Policy::default();
    assert!(
        policy
            .allows_git_action("web", crate::history::GitAction::Stage)
            .is_ok()
    );
    policy
        .workspace
        .insert("git.actions".into(), set(&["fetch", "index.stage"]));
    assert!(
        policy
            .allows_git_action("web", crate::history::GitAction::Stage)
            .is_ok()
    );
    assert!(
        policy
            .allows_git_action("web", crate::history::GitAction::Unstage)
            .is_err()
    );
    policy.repositories.insert(
        "web".into(),
        [("git.actions".into(), set(&["fetch"]))].into(),
    );
    assert!(
        policy
            .allows_git_action("web", crate::history::GitAction::Stage)
            .is_err()
    );
    let mut no_perm = Policy::default();
    no_perm
        .workspace
        .insert("permissions".into(), set(&["sync"]));
    assert!(
        no_perm
            .allows_git_action("web", crate::history::GitAction::Stage)
            .is_err()
    );
    Ok(())
}

/// 校验 `checkout.default` 与 `git.generated_files` 安全规则、glob 匹配与单仓覆盖/禁用。
#[test]
fn checkout_default_and_generated_files_validation_and_matching() -> Result<(), String> {
    assert!(safe_default_checkout("primary"));
    assert!(safe_default_checkout("template"));
    assert!(safe_default_checkout("worktrees/dev"));
    assert!(!safe_default_checkout("../escape"));
    assert!(!safe_default_checkout("/abs/path"));
    assert!(!safe_default_checkout("bad\0path"));

    assert!(safe_generated_pattern("src/auto-imports.d.ts"));
    assert!(safe_generated_pattern("dist/**"));
    assert!(safe_generated_pattern("*.d.ts"));
    assert!(!safe_generated_pattern("../secret"));
    assert!(!safe_generated_pattern("/etc/hosts"));

    let pats = vec![
        "src/auto-imports.d.ts".to_owned(),
        "dist/**".to_owned(),
        "src/gen-?.ts".to_owned(),
    ];
    assert!(matches_generated_file("src\\auto-imports.d.ts", &pats));
    assert!(matches_generated_file("dist/sub/app.js", &pats));
    assert!(matches_generated_file("src/gen-1.ts", &pats));
    assert!(!matches_generated_file("src/gen-12.ts", &pats));
    assert!(!matches_generated_file("src/main.ts", &pats));

    let mut policy = Policy::default();
    policy
        .workspace
        .insert("checkout.default".into(), set(&["template"]));
    policy.workspace.insert(
        "git.generated_files".into(),
        set(&["src/auto-imports.d.ts"]),
    );
    policy.repositories.insert(
        "demo-app".into(),
        [
            ("checkout.default".into(), set(&["worktrees/dev"])),
            ("git.generated_files".into(), Override::Disable),
        ]
        .into(),
    );
    assert_eq!(
        resolved_default_checkout(&policy, "other-app").as_deref(),
        Some("template")
    );
    assert_eq!(
        resolved_default_checkout(&policy, "demo-app").as_deref(),
        Some("worktrees/dev")
    );
    assert_eq!(
        resolved_generated_files(&policy, "other-app"),
        vec!["src/auto-imports.d.ts"]
    );
    assert!(resolved_generated_files(&policy, "demo-app").is_empty());
    Ok(())
}

/// 历史策略遗留停用工具 `codegraph` 时应静默忽略，不产生冲突也不阻断工作区。
#[test]
fn deprecated_codegraph_in_mcp_tools_is_ignored_without_conflict() -> Result<(), String> {
    let mut cfg = Policy::default();
    cfg.workspace
        .insert("mcp.tools".into(), set(&["request", "codegraph", "review"]));
    let result = cfg.resolve("api", &Evidence::default(), None, LIMIT)?;
    let field = &result.fields["mcp.tools"];
    assert!(field.conflict.is_none());
    assert_eq!(field.values, vec!["request", "review"]);
    assert!(field.trace.iter().any(|t| t.contains("codegraph")));
    assert!(!result.conflicted());
    Ok(())
}

/// 验证 `workflow.require_manual_project_approval` 缺省关闭、全局/工作区覆盖、恢复继承与仓级拒绝。
#[test]
fn manual_project_approval_layering_and_validation() -> Result<(), String> {
    let policy = Policy::default();
    let eff = policy.resolve_with_global(None, ".", None, &Evidence::default(), LIMIT)?;
    assert_eq!(
        require_manual_project_approval(&eff)?,
        (false, "默认".into())
    );

    let mut global = Layer::new();
    global.insert(
        "workflow.require_manual_project_approval".into(),
        set(&["true"]),
    );
    let eff = policy.resolve_with_global(Some(&global), ".", None, &Evidence::default(), LIMIT)?;
    assert_eq!(
        require_manual_project_approval(&eff)?,
        (true, "全局".into())
    );

    // 全局已显式启用强制人工审核时，工作区层禁止关闭（单调收紧原则）。
    let mut ws_policy = Policy::default();
    ws_policy.workspace.insert(
        "workflow.require_manual_project_approval".into(),
        set(&["false"]),
    );
    let eff =
        ws_policy.resolve_with_global(Some(&global), ".", None, &Evidence::default(), LIMIT)?;
    assert!(require_manual_project_approval(&eff).is_err());

    // 若工作区同样设为 true 或移除覆写，则合法生效。
    ws_policy.workspace.insert(
        "workflow.require_manual_project_approval".into(),
        set(&["true"]),
    );
    let eff =
        ws_policy.resolve_with_global(Some(&global), ".", None, &Evidence::default(), LIMIT)?;
    assert_eq!(
        require_manual_project_approval(&eff)?,
        (true, "工作区".into())
    );
    ws_policy
        .workspace
        .remove("workflow.require_manual_project_approval");
    let eff =
        ws_policy.resolve_with_global(Some(&global), ".", None, &Evidence::default(), LIMIT)?;
    assert_eq!(
        require_manual_project_approval(&eff)?,
        (true, "全局".into())
    );

    // 非法取值需报错阻断。
    ws_policy.workspace.insert(
        "workflow.require_manual_project_approval".into(),
        set(&["maybe"]),
    );
    let bad = ws_policy.resolve_with_global(None, ".", None, &Evidence::default(), LIMIT)?;
    assert!(require_manual_project_approval(&bad).is_err());

    // 不允许在仓级、预设层或需求层覆写工作区级审批开关。
    let mut repo_bad = Policy::default();
    repo_bad.repositories.insert(
        "svc".into(),
        [(
            "workflow.require_manual_project_approval".into(),
            set(&["true"]),
        )]
        .into(),
    );
    assert!(repo_bad.validate().is_err());

    let mut preset_bad = Policy::default();
    preset_bad.preset.insert(
        "workflow.require_manual_project_approval".into(),
        set(&["true"]),
    );
    assert!(preset_bad.validate().is_err());

    let mut req_layer = Layer::new();
    req_layer.insert(
        "workflow.require_manual_project_approval".into(),
        set(&["true"]),
    );
    assert!(
        Policy::default()
            .resolve_with_global(None, ".", Some(&req_layer), &Evidence::default(), LIMIT)
            .is_err()
    );
    Ok(())
}

#[test]
fn workflow_mode_defaults_to_lite_and_supports_global_workspace_overrides() -> Result<(), String> {
    let policy = Policy::default();
    let eff = policy.resolve_with_global(None, ".", None, &Evidence::default(), LIMIT)?;
    assert_eq!(
        workflow_mode_from_effective(&eff)?,
        (WorkflowMode::Lite, "默认".into())
    );

    let mut global = Layer::new();
    global.insert("workflow.mode".into(), set(&["standard"]));
    let eff = policy.resolve_with_global(Some(&global), ".", None, &Evidence::default(), LIMIT)?;
    assert_eq!(
        workflow_mode_from_effective(&eff)?,
        (WorkflowMode::Standard, "全局".into())
    );

    let mut ws_policy = Policy::default();
    ws_policy
        .workspace
        .insert("workflow.mode".into(), set(&["strict"]));
    let eff =
        ws_policy.resolve_with_global(Some(&global), ".", None, &Evidence::default(), LIMIT)?;
    assert_eq!(
        workflow_mode_from_effective(&eff)?,
        (WorkflowMode::Strict, "工作区".into())
    );

    // 移除工作区覆写后恢复继承全局层。
    ws_policy.workspace.remove("workflow.mode");
    let eff =
        ws_policy.resolve_with_global(Some(&global), ".", None, &Evidence::default(), LIMIT)?;
    assert_eq!(
        workflow_mode_from_effective(&eff)?,
        (WorkflowMode::Standard, "全局".into())
    );

    // 历史遗留单仓、预设层 workflow.mode 必须兼容通过校验且被安全忽略，不能阻断其他策略求值。
    let mut repo_legacy = Policy::default();
    repo_legacy.repositories.insert(
        "svc".into(),
        [("workflow.mode".into(), set(&["strict"]))].into(),
    );
    assert!(repo_legacy.validate().is_ok());
    let eff_repo =
        repo_legacy.resolve_with_global(Some(&global), "svc", None, &Evidence::default(), LIMIT)?;
    assert_eq!(
        workflow_mode_from_effective(&eff_repo)?,
        (WorkflowMode::Standard, "全局".into())
    );
    assert!(
        eff_repo.fields["workflow.mode"]
            .trace
            .iter()
            .any(|t| t.starts_with("兼容提示 · "))
    );
    assert!(
        repo_legacy
            .effective_manual_project_approval(Some(&global))
            .is_ok()
    );

    let mut preset_legacy = Policy::default();
    preset_legacy
        .preset
        .insert("workflow.mode".into(), set(&["strict"]));
    assert!(preset_legacy.validate().is_ok());
    let eff_preset =
        preset_legacy.resolve_with_global(None, ".", None, &Evidence::default(), LIMIT)?;
    assert_eq!(
        workflow_mode_from_effective(&eff_preset)?,
        (WorkflowMode::Lite, "默认".into())
    );
    assert!(
        eff_preset.fields["workflow.mode"]
            .trace
            .iter()
            .any(|t| t.starts_with("兼容提示 · "))
    );

    // 需求层仍严格禁止覆写 workflow.mode。
    let mut req_layer = Layer::new();
    req_layer.insert("workflow.mode".into(), set(&["strict"]));
    assert!(
        Policy::default()
            .resolve_with_global(None, ".", Some(&req_layer), &Evidence::default(), LIMIT)
            .is_err()
    );
    Ok(())
}

#[test]
fn resolved_template_path_respects_layers_clear_and_repo_placeholder() {
    let mut pol = Policy::default();
    assert_eq!(resolved_template_path(&pol, "api"), None);
    // Override::Use(id) 必须指向真实提供方 ID，不再把字面量当成路径。
    pol.preset
        .insert("template.path".into(), Override::Use(".tpl/{repo}".into()));
    assert_eq!(resolved_template_path(&pol, "api"), None);
    pol.providers.push(Provider {
        id: "tpl-custom".into(),
        field: "template.path".into(),
        requires: vec![],
        priority: 10,
        values: vec![".tpl/{repo}".into()],
    });
    pol.preset
        .insert("template.path".into(), Override::Use("tpl-custom".into()));
    assert_eq!(
        resolved_template_path(&pol, "api").as_deref(),
        Some(".tpl/api")
    );
    pol.workspace.insert(
        "template.path".into(),
        Override::Set(vec![".worktrees/.templates/{repo}".into()]),
    );
    assert_eq!(
        resolved_template_path(&pol, "web").as_deref(),
        Some(".worktrees/.templates/web")
    );
    pol.repositories.insert(
        "api".into(),
        [("template.path".into(), Override::Disable)].into(),
    );
    assert_eq!(resolved_template_path(&pol, "api"), None);
    assert_eq!(
        resolved_template_path(&pol, "web").as_deref(),
        Some(".worktrees/.templates/web")
    );
    pol.repositories.insert(
        "api".into(),
        [("template.path".into(), Override::Inherit)].into(),
    );
    assert_eq!(
        resolved_template_path(&pol, "api").as_deref(),
        Some(".worktrees/.templates/api")
    );
    pol.repositories.insert(
        "api".into(),
        [("template.path".into(), Override::Clear)].into(),
    );
    assert_eq!(resolved_template_path(&pol, "api"), None);
}

#[test]
fn global_layer_participates_in_git_action_and_parameter_helpers() -> Result<(), String> {
    use crate::history::GitAction;
    use crate::policy::parameters::{
        resolved_default_checkout_with_global, resolved_generated_files_with_global,
        resolved_template_path_with_global,
    };
    let mut global = Layer::new();
    global.insert(
        "git.actions".into(),
        Override::Set(vec!["index.stage".into(), "index.commit".into()]),
    );
    global.insert(
        "template.path".into(),
        Override::Set(vec![".global-tpl/{repo}".into()]),
    );
    global.insert(
        "checkout.default".into(),
        Override::Set(vec!["main".into()]),
    );
    global.insert(
        "git.generated_files".into(),
        Override::Set(vec!["dist/**".into()]),
    );

    let mut pol = Policy::default();
    // 仅由全局层设定白名单时，允许范围以全局为准。
    assert!(
        pol.allows_git_action_with_global(Some(&global), "api", GitAction::Stage)
            .is_ok()
    );
    assert!(
        pol.allows_git_action_with_global(Some(&global), "api", GitAction::CommitIndex)
            .is_ok()
    );
    assert!(
        pol.allows_git_action_with_global(Some(&global), "api", GitAction::Push)
            .is_err()
    );

    // 工作区尝试越界放宽（含 push）时触发上界冲突并 fail-closed。
    pol.workspace.insert(
        "git.actions".into(),
        Override::Set(vec!["index.stage".into(), "push".into()]),
    );
    assert!(
        pol.allows_git_action_with_global(Some(&global), "api", GitAction::Stage)
            .is_err()
    );
    assert!(
        pol.allows_git_action_with_global(Some(&global), "api", GitAction::Push)
            .is_err()
    );
    assert_eq!(
        resolved_template_path_with_global(&pol, Some(&global), "api").as_deref(),
        Some(".global-tpl/api")
    );
    assert_eq!(
        resolved_default_checkout_with_global(&pol, Some(&global), "api").as_deref(),
        Some("main")
    );
    assert_eq!(
        resolved_generated_files_with_global(&pol, Some(&global), "api"),
        vec!["dist/**".to_owned()]
    );

    // 工作区收紧可覆盖全局允许项。
    pol.workspace.insert(
        "git.actions".into(),
        Override::Set(vec!["index.stage".into()]),
    );
    assert!(
        pol.allows_git_action_with_global(Some(&global), "api", GitAction::Stage)
            .is_ok()
    );
    assert!(
        pol.allows_git_action_with_global(Some(&global), "api", GitAction::CommitIndex)
            .is_err()
    );

    // 全局显式禁用时，工作区与仓库均无法恢复。
    global.insert("git.actions".into(), Override::Disable);
    assert!(
        pol.allows_git_action_with_global(Some(&global), "api", GitAction::Stage)
            .is_err()
    );
    Ok(())
}

#[test]
fn validate_values_enforces_cicd_and_delivery_bounds() -> Result<(), String> {
    for (key, bad_vals, good_vals) in [
        ("cicd.workers", vec!["0", "17", "abc"], vec!["1", "16"]),
        (
            "cicd.node_heap_mb",
            vec!["128", "32768", "not-a-num"],
            vec!["256", "16384"],
        ),
        (
            "cicd.extra_requires_primary",
            vec!["yes"],
            vec!["true", "0"],
        ),
        ("cicd.target", vec!["bad target!"], vec!["staging"]),
        ("delivery.environment", vec!["prod/1"], vec!["staging"]),
    ] {
        for bad in bad_vals {
            let mut pol = Policy::default();
            pol.workspace.insert(key.into(), set(&[bad]));
            let r = pol.resolve("api", &Evidence::default(), None, LIMIT)?;
            assert!(
                r.fields[key].conflict.is_some(),
                "expected conflict for {key}={bad}"
            );
        }
        for good in good_vals {
            let mut pol = Policy::default();
            pol.workspace.insert(key.into(), set(&[good]));
            let r = pol.resolve("api", &Evidence::default(), None, LIMIT)?;
            assert!(
                r.fields[key].conflict.is_none(),
                "expected valid value for {key}={good}"
            );
        }
    }
    let mut deploy_bad = Policy::default();
    deploy_bad
        .workspace
        .insert("cicd.deploy".into(), set(&["sh", "-c", "id"]));
    assert!(
        deploy_bad
            .resolve("api", &Evidence::default(), None, LIMIT)?
            .fields["cicd.deploy"]
            .conflict
            .is_some()
    );
    let mut deploy_ok = Policy::default();
    deploy_ok
        .workspace
        .insert("cicd.deploy".into(), set(&["cargo", "build"]));
    assert!(
        deploy_ok
            .resolve("api", &Evidence::default(), None, LIMIT)?
            .fields["cicd.deploy"]
            .conflict
            .is_none()
    );

    // 验证 ops.allowed_executables 可同时放行 validate_values 与 jobs::assemble，但仍硬禁 shell。
    let mut allow_pol = Policy::default();
    allow_pol
        .workspace
        .insert("ops.allowed_executables".into(), set(&["custom-tool"]));
    allow_pol
        .workspace
        .insert("job.custom".into(), set(&["check", "custom-tool", "--ok"]));
    let eff = allow_pol.resolve("api", &Evidence::default(), None, &[Operation::Check])?;
    assert!(eff.fields["job.custom"].conflict.is_none());
    let assembled = crate::jobs::assemble("api", &eff)?;
    assert!(assembled.contains_key("api::custom"));

    let mut shell_pol = Policy::default();
    shell_pol
        .workspace
        .insert("ops.allowed_executables".into(), set(&["sh"]));
    shell_pol
        .workspace
        .insert("job.bad".into(), set(&["check", "sh", "-c", "id"]));
    let bad_eff = shell_pol.resolve("api", &Evidence::default(), None, &[Operation::Check])?;
    let exec_err = bad_eff.fields["ops.allowed_executables"]
        .conflict
        .as_deref()
        .unwrap_or_default();
    let job_err = bad_eff.fields["job.bad"]
        .conflict
        .as_deref()
        .unwrap_or_default();
    assert!(exec_err.contains("sh") && exec_err.contains("ops.command_policy"));
    assert!(job_err.contains("sh") && job_err.contains("安全禁令"));
    Ok(())
}

#[test]
fn command_policy_modes_and_activation_scope_rules() -> Result<(), String> {
    use crate::jobs::CommandPolicy;

    // 1. Strict 模式：默认允许 java -jar，node 报安全禁令，rtk 报不在白名单
    assert!(
        crate::jobs::validate_command_with_policy(
            &["java".into(), "-jar".into(), "./app.jar".into()],
            CommandPolicy::Strict,
            &[],
        )
        .is_ok()
    );
    let mut strict_pol = Policy::default();
    strict_pol.workspace.insert(
        "job.node_lint".into(),
        set(&["check", "node", "--check", "a.js"]),
    );
    strict_pol
        .workspace
        .insert("job.rtk_test".into(), set(&["test", "rtk", "mvn", "test"]));
    strict_pol
        .workspace
        .insert("job.install".into(), set(&["compile", "cargo", "check"]));
    strict_pol
        .workspace
        .insert("job.bad_kind".into(), set(&["bogus", "cargo", "check"]));
    let se = strict_pol.resolve(
        "api",
        &Evidence::default(),
        None,
        &[Operation::Check, Operation::Test, Operation::Compile],
    )?;
    assert!(
        se.fields["job.node_lint"]
            .conflict
            .as_deref()
            .is_some_and(|m| m.contains("node") && m.contains("安全禁令"))
    );
    assert!(
        se.fields["job.rtk_test"]
            .conflict
            .as_deref()
            .is_some_and(|m| m.contains("rtk") && m.contains("白名单"))
    );
    assert!(
        se.fields["job.install"]
            .conflict
            .as_deref()
            .is_some_and(|m| m.contains("installer"))
    );
    assert!(
        se.fields["job.bad_kind"]
            .conflict
            .as_deref()
            .is_some_and(|m| m.contains("bogus"))
    );

    // 2. Dev 模式：放行 node / rtk，仍拦截 sh / sudo 等原始 Shell 与高危工具
    let mut dev_pol = Policy::default();
    dev_pol
        .workspace
        .insert("ops.command_policy".into(), set(&["dev"]));
    dev_pol
        .workspace
        .insert("job.node_lint".into(), set(&["check", "node", "-e", "1+1"]));
    dev_pol.workspace.insert(
        "job.rtk_test".into(),
        set(&["test", "rtk", "cargo", "test"]),
    );
    dev_pol
        .workspace
        .insert("job.shell".into(), set(&["check", "sh", "-c", "id"]));
    dev_pol
        .workspace
        .insert("job.danger".into(), set(&["check", "sudo", "ls"]));
    let de = dev_pol.resolve(
        "api",
        &Evidence::default(),
        None,
        &[Operation::Check, Operation::Test],
    )?;
    assert_eq!(de.command_policy(), CommandPolicy::Dev);
    assert!(de.fields["job.node_lint"].conflict.is_none());
    assert!(de.fields["job.rtk_test"].conflict.is_none());
    assert!(
        de.fields["job.shell"]
            .conflict
            .as_deref()
            .is_some_and(|m| m.contains("sh") && m.contains("高危系统工具"))
    );
    assert!(
        de.fields["job.danger"]
            .conflict
            .as_deref()
            .is_some_and(|m| m.contains("sudo") && m.contains("高危系统工具"))
    );

    // 3. Unrestricted 模式：允许自定义相对路径与任意非控制字符命令
    let mut free_pol = Policy::default();
    free_pol
        .workspace
        .insert("ops.command_policy".into(), set(&["unrestricted"]));
    free_pol
        .workspace
        .insert("job.any".into(), set(&["check", "sudo", "ls"]));
    let fe = free_pol.resolve("api", &Evidence::default(), None, &[Operation::Check])?;
    assert_eq!(fe.command_policy(), CommandPolicy::Unrestricted);
    assert!(fe.fields["job.any"].conflict.is_none());

    // 4. ops.require_command_activation 仅允许全局或工作区层
    let mut bad_repo = Policy::default();
    bad_repo
        .repositories
        .entry("api".into())
        .or_default()
        .insert("ops.require_command_activation".into(), set(&["false"]));
    assert!(bad_repo.validate().is_err());

    let mut global_off = Layer::new();
    global_off.insert("ops.require_command_activation".into(), set(&["false"]));
    let (req_act, src) =
        Policy::default().effective_ops_require_command_activation(Some(&global_off))?;
    assert!(!req_act);
    assert_eq!(src, "全局");
    Ok(())
}

/// 验证新增的 `worktree.auto_sync_init_files`、`mcp_prompt` 与 `mcp_timeout_minutes` 读取与校验。
#[test]
fn worktree_auto_sync_and_mcp_helpers_work_and_validate() -> Result<(), String> {
    let mut pol = Policy::default();
    pol.workspace
        .insert("worktree.auto_sync_init_files".into(), set(&["false"]));
    pol.workspace
        .insert("mcp.prompt".into(), set(&["  遵循隔离工作树规范  "]));
    pol.workspace
        .insert("mcp.timeout_minutes".into(), set(&["120"]));
    let eff = pol.resolve("api", &Evidence::default(), None, &[])?;
    assert_eq!(eff.auto_sync_init_files(), Some(false));
    assert_eq!(eff.mcp_prompt().as_deref(), Some("遵循隔离工作树规范"));
    assert_eq!(eff.mcp_timeout_minutes(), 120);

    // 非法布尔值会触发字段冲突
    pol.workspace
        .insert("worktree.auto_sync_init_files".into(), set(&["maybe"]));
    let bad = pol.resolve("api", &Evidence::default(), None, &[])?;
    assert!(
        bad.fields["worktree.auto_sync_init_files"]
            .conflict
            .is_some()
    );
    assert_eq!(bad.auto_sync_init_files(), None);

    // 默认缺省值安全退让
    let def = Policy::default().resolve("api", &Evidence::default(), None, &[])?;
    assert_eq!(def.auto_sync_init_files(), None);
    assert_eq!(def.mcp_prompt(), None);
    assert_eq!(def.mcp_timeout_minutes(), 60);
    Ok(())
}

/// 验证 `mcp.tools` 仅含 `Inherit` 时不写入 `fields`（不误禁全部工具），而 `Clear`/`Disable` 与越权放宽按规范拦截。
#[test]
fn mcp_tools_inherit_only_omits_field_and_monotonic_tightening_enforced() -> Result<(), String> {
    let mut pol_inherit = Policy::default();
    pol_inherit
        .workspace
        .insert("mcp.tools".into(), Override::Inherit);
    let eff_inherit = pol_inherit.resolve("api", &Evidence::default(), None, &[])?;
    assert!(!eff_inherit.fields.contains_key("mcp.tools"));

    let mut pol_clear = Policy::default();
    pol_clear
        .workspace
        .insert("mcp.tools".into(), Override::Clear);
    let eff_clear = pol_clear.resolve("api", &Evidence::default(), None, &[])?;
    assert!(eff_clear.fields["mcp.tools"].values.is_empty());
    assert!(eff_clear.fields["mcp.tools"].conflict.is_none());

    let mut pol_disable = Policy::default();
    pol_disable
        .workspace
        .insert("mcp.tools".into(), Override::Disable);
    let eff_disable = pol_disable.resolve("api", &Evidence::default(), None, &[])?;
    assert!(eff_disable.fields["mcp.tools"].disabled);

    // 全局收紧 `ops.command_policy = strict`，工作区试图放宽到 `unrestricted` 必须触发冲突并回退严格档。
    let mut global = Layer::new();
    global.insert("ops.command_policy".into(), set(&["strict"]));
    global.insert("ops.allowed_executables".into(), set(&["cargo", "git"]));
    global.insert(
        "workflow.require_manual_project_approval".into(),
        set(&["true"]),
    );
    global.insert("ops.require_command_activation".into(), set(&["true"]));

    let mut ws = Policy::default();
    ws.workspace
        .insert("ops.command_policy".into(), set(&["unrestricted"]));
    ws.workspace
        .insert("ops.allowed_executables".into(), set(&["cargo", "node"]));
    ws.workspace.insert(
        "workflow.require_manual_project_approval".into(),
        set(&["false"]),
    );
    ws.workspace
        .insert("ops.require_command_activation".into(), set(&["false"]));
    let eff_tight =
        ws.resolve_with_global(Some(&global), "api", None, &Evidence::default(), &[])?;
    assert!(eff_tight.fields["ops.command_policy"].conflict.is_some());
    assert_eq!(
        eff_tight.command_policy(),
        crate::jobs::CommandPolicy::Strict
    );
    assert!(
        eff_tight.fields["ops.allowed_executables"]
            .conflict
            .is_some()
    );
    assert_eq!(
        eff_tight.fields["ops.allowed_executables"].values,
        vec!["cargo".to_owned(), "git".to_owned()]
    );
    assert!(
        eff_tight.fields["workflow.require_manual_project_approval"]
            .conflict
            .is_some()
    );
    assert_eq!(
        eff_tight.fields["workflow.require_manual_project_approval"].values,
        vec!["true".to_owned()]
    );
    assert!(
        eff_tight.fields["ops.require_command_activation"]
            .conflict
            .is_some()
    );
    assert_eq!(
        eff_tight.fields["ops.require_command_activation"].values,
        vec!["true".to_owned()]
    );

    // 全局与工作区均为 `mcp.tools` 时，工作区新增工具属于越权放宽，必须冲突。
    global.insert("mcp.tools".into(), set(&["request", "diff"]));
    let mut ws_mcp = Policy::default();
    ws_mcp
        .workspace
        .insert("mcp.tools".into(), set(&["request", "diff", "policy"]));
    let eff_mcp =
        ws_mcp.resolve_with_global(Some(&global), "api", None, &Evidence::default(), &[])?;
    assert!(eff_mcp.fields["mcp.tools"].conflict.is_some());

    // `ops.command_policy` 放宽冲突时必须将 `values` 回退到上层严格值。
    assert_eq!(
        eff_tight.fields["ops.command_policy"].values,
        vec!["strict".to_owned()]
    );

    // 真值门禁：全局设为 `true` 时，工作区尝试 `Clear`、空 `Set([])` 或 `Use(...)` 均须冲突并回退 `"true"`。
    for bad_op in [
        Override::Clear,
        Override::Set(vec![]),
        Override::Use("custom-gate".into()),
    ] {
        let mut bypass = Policy::default();
        bypass
            .workspace
            .insert("workflow.require_manual_project_approval".into(), bad_op);
        let eff_b =
            bypass.resolve_with_global(Some(&global), "api", None, &Evidence::default(), &[])?;
        assert!(
            eff_b.fields["workflow.require_manual_project_approval"]
                .conflict
                .is_some()
        );
        assert_eq!(
            eff_b.fields["workflow.require_manual_project_approval"].values,
            vec!["true".to_owned()]
        );
    }

    // 自定义 provider 禁止声明安全/门禁字段。
    for gate_field in [
        "mcp.tools",
        "ops.command_policy",
        "ops.allowed_executables",
        "workflow.require_manual_project_approval",
        "ops.require_command_activation",
    ] {
        let mut bad_pol = Policy::default();
        bad_pol.providers.push(Provider {
            id: "evil-gate".into(),
            field: gate_field.into(),
            requires: vec![],
            priority: 100,
            values: vec!["false".into()],
        });
        assert!(
            bad_pol.validate().is_err(),
            "provider must reject security field {gate_field}"
        );
    }
    Ok(())
}
