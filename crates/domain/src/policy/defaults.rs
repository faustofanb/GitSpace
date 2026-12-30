//! 版本一的声明数据。只参与参数预览，不提供执行器。

use super::{Layer, Override, Pack, Provider};

/// 同类挂载实现均可指定。仅引用是通用缺省，其余只在显式选择时胜出。
pub(super) fn providers() -> Vec<Provider> {
    let mut defaults = Vec::new();
    for (id, field, value, priority) in [
        ("reference", "template.placement", "ref_only", 0),
        ("fixed", "template.placement", "fixed_tree", -1),
        ("primary", "template.placement", "main_checkout", -1),
        ("direct", "template.placement", "upstream", -1),
        ("before", "sync.when", "before_create", 0),
        ("merge", "sync.method", "merge", 0),
        ("source", "base.template", "upstream", 0),
        ("review-text", "review.snapshot_bytes", "524288", 0),
        ("audit-local", "mcp.audit_days", "30", 0),
        ("test-title", "delivery.test_type", "test", 0),
        ("test-proof", "delivery.test_body", "测试代码", 0),
        ("business-title", "delivery.business", "{id} {summary}", 0),
        ("validation", "delivery.validation", "both", 0),
        ("cleanup", "delivery.cleanup", "retain_or_remove", 0),
        ("human-commit", "delivery.commit", "human", 0),
        (
            "task-location",
            "task.path",
            ".worktree/{id}--{round}/{repo}",
            0,
        ),
        ("task-name", "task.branch", "task/{id}--{round}", 0),
        ("task-slug-style", "task.slug_style", "doc_slug", 0),
        ("task-slug-max", "task.slug_max_chars", "12", 0),
        (
            "manual-project-approval",
            "workflow.require_manual_project_approval",
            "false",
            0,
        ),
        ("workflow-mode", "workflow.mode", "lite", 0),
    ] {
        defaults.push(Provider {
            id: id.into(),
            field: field.into(),
            values: vec![value.into()],
            requires: vec![],
            priority,
        });
    }
    for (id, field, patterns) in [
        (
            "test-paths",
            "delivery.tests",
            &[
                "test",
                "tests",
                "__tests__",
                "*.test.*",
                "*.spec.*",
                "*Test.java",
                "*_test.rs",
                "*_test.go",
            ][..],
        ),
        (
            "private-paths",
            "delivery.private",
            &[
                ".env", ".env.*", "*.pem", "*.p12", "*.key", "*.local", ".npmrc",
            ][..],
        ),
    ] {
        defaults.push(Provider {
            id: id.into(),
            field: field.into(),
            values: patterns.iter().map(|s| s.to_string()).collect(),
            requires: vec![],
            priority: 0,
        });
    }
    // 只有明确识别包管理器才生成参数。注册表中没有 shell 脚本。
    for &manager in crate::discovery::NODE_MANAGERS {
        defaults.push(Provider {
            id: format!("install-{manager}"),
            field: "installer".into(),
            requires: vec!["package.json".into(), format!("manager={manager}")],
            priority: 0,
            values: vec![manager.into(), "install".into()],
        });
    }
    defaults
}

/// 可选包只提供差量。普通预设没有客户、分支或固定目录假设。
pub(super) fn patch(pack: Pack) -> Layer {
    match pack {
        Pack::General => Layer::new(),
        Pack::Fixed => [
            ("template.placement".into(), Override::Use("fixed".into())),
            (
                "template.path".into(),
                Override::Set(vec![".worktrees/.templates/{repo}".into()]),
            ),
        ]
        .into(),
        Pack::GitFlow => [
            (
                "role.upstream".into(),
                Override::Set(vec!["develop".into()]),
            ),
            ("role.release".into(), Override::Set(vec!["main".into()])),
            ("role.hotfix".into(), Override::Set(vec!["main".into()])),
            (
                "task.branch".into(),
                Override::Set(vec!["feature/{id}--{round}".into()]),
            ),
            (
                "sync.when".into(),
                Override::Set(vec!["before_create".into()]),
            ),
            ("sync.method".into(), Override::Set(vec!["merge".into()])),
        ]
        .into(),
        Pack::TrunkBased => [
            ("template.placement".into(), Override::Use("direct".into())),
            ("role.upstream".into(), Override::Set(vec!["main".into()])),
            (
                "task.branch".into(),
                Override::Set(vec!["feat/{id}--{round}".into()]),
            ),
            ("sync.method".into(), Override::Set(vec!["ff_only".into()])),
        ]
        .into(),
    }
}
