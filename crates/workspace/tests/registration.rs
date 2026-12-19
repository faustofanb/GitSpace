//! A01 / A02 / A22 隔离集成。仅在单独获准后执行，test-core 不包含此目标。

use gitspace_application::{
    Registry, confirm_registration,
    policy::{PolicyStore, Source, confirm_policy, preview_policy},
    prepare_registration, preview_workspace, reconcile_candidates, restore, switch_workspace,
};
use gitspace_domain::{
    Head, Observation,
    policy::{Pack, Timing},
};
use gitspace_workspace::{LocalRegistry, LocalWorkspace};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

/// 测试只允许在自己创建的临时目录内初始化无提交仓和孤立挂载。
fn setup(temp: &Path, dir: &Path, args: &[&str]) -> io::Result<()> {
    if !dir.canonicalize()?.starts_with(temp) {
        return Err(io::Error::other("目录超出隔离区域"));
    }
    let mut git = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            git.env_remove(key);
        }
    }
    let result = git
        .current_dir(dir)
        .env("HOME", temp)
        .env("XDG_CONFIG_HOME", temp)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .output()?;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "临时仓准备失败 · {args:?} · {}",
            result.status
        )));
    }
    Ok(())
}

/// 合成两客户，使用不同分支、同名后端、旧资料哨兵和真实外部挂载。无真实远端或客户路径。
#[test]
fn two_customers_three_repositories_and_restart() -> io::Result<()> {
    // 临时 Git 仓和测试挂载必须留在源码工作树内，不得回退到系统临时目录。
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let target = workspace.join("target");
    if target.canonicalize()? != target {
        return Err(io::Error::other(
            "本工程 target 指向其他位置，已停止准备测试仓",
        ));
    }
    let temp = tempfile::tempdir_in(target)?;
    let base = temp.path().canonicalize()?;
    let data = base.join("user-data");
    let registry = LocalRegistry::at(data.clone());
    let mut ids = Vec::new();
    for (i, name) in ["甲", "乙"].into_iter().enumerate() {
        let root = base.join(name);
        fs::create_dir(&root)?;
        if i == 0 {
            setup(&base, &root, &["init", "--template=", "-b", "aggregate"])?;
        }
        let branch = format!("开发/{name}");
        for repo in ["backend", "web", "设备", "不选"] {
            let dir = root.join(repo);
            fs::create_dir(&dir)?;
            setup(&base, &dir, &["init", "--template=", "-b", &branch])?;
        }
        let backend = root.join("backend");
        let linked = base.join(format!("外部 {name}"));
        setup(
            &base,
            &backend,
            &[
                "worktree",
                "add",
                "--orphan",
                "-b",
                "occupied",
                linked
                    .to_str()
                    .ok_or_else(|| io::Error::other("临时路径编码"))?,
            ],
        )?;
        fs::write(root.join("AGENTS.md"), "web 暂停使用，请核实")?;
        fs::write(
            root.join("web/package.json"),
            r#"{"packageManager":"npm@10","scripts":{"postinstall":"touch script-ran"}}"#,
        )?;
        fs::write(root.join("web/pnpm-lock.yaml"), "")?;
        fs::create_dir(root.join("knowledge"))?;
        let sentinels = ["praxis.toml", "legacy.db", "knowledge/历史.md"];
        for path in sentinels {
            fs::write(root.join(path), "原样保留")?;
        }
        let head = fs::read(backend.join(".git/HEAD"))?;
        let pointer = fs::read(linked.join(".git"))?;
        let catalog = registry.load()?;
        let reader = LocalWorkspace::new(registry.clone(), catalog.clone());
        let mut snapshot = preview_workspace(&reader, &root)?;
        assert!(reconcile_candidates(&registry, &catalog, &mut snapshot)?.is_empty());
        assert_eq!(snapshot.independent_count(), if i == 0 { 5 } else { 4 });
        let repo = |name: &str| {
            snapshot
                .entries
                .iter()
                .find(|r| r.relative_path == Path::new(name))
                .and_then(Observation::repository)
                .ok_or_else(|| io::Error::other("应为独立仓"))
        };
        assert_eq!(repo("backend")?.head, Head::Branch(branch));
        assert!(
            repo("backend")?
                .occupied
                .iter()
                .any(|tree| tree.path == linked)
        );
        assert!(repo("web")?.evidence.fields["tool.node"].conflict.is_some());
        let choice = BTreeSet::from(["backend", "web", "设备"].map(PathBuf::from));
        let plan = prepare_registration(&registry, &catalog, &snapshot, &choice)?;
        assert_eq!(registry.load()?, catalog);
        if i == 0 {
            assert!(!data.exists());
        }
        let session = confirm_registration(&registry, &reader, plan)?;
        ids.push(
            session
                .catalog
                .active
                .ok_or_else(|| io::Error::other("未激活工作区"))?,
        );
        assert_eq!(session.profile.map(|p| p.paths()), Some(choice));
        if i == 0 {
            verify_policy(&registry, &session.catalog, &root)?;
        }
        assert_eq!(fs::read(backend.join(".git/HEAD"))?, head);
        assert_eq!(fs::read(linked.join(".git"))?, pointer);
        assert!(!root.join("web/script-ran").exists());
        for path in sentinels {
            assert_eq!(fs::read_to_string(root.join(path))?, "原样保留");
        }
    }
    assert_ne!(ids[0], ids[1]);
    for index in [0, 1, 0] {
        switch_workspace(&registry, &registry.load()?, ids[index])?;
        let session = restore(&LocalRegistry::at(data.clone()))?;
        let profile = session
            .profile
            .ok_or_else(|| io::Error::other("恢复失败"))?;
        assert_eq!(profile.workspace.root.path, base.join(["甲", "乙"][index]));
        assert_eq!(
            registry.inputs(ids[index], Source::Active)?.active.pack,
            if index == 0 {
                Pack::Fixed
            } else {
                Pack::General
            }
        );
        assert!(
            profile
                .repositories
                .iter()
                .all(|item| item.repo.workspace == ids[index])
        );
    }
    Ok(())
}

/// 复用真实仓扫描，主动消除锁冲突后只给 Web 改时机，确认前后均不得执行脚本或创建模板。
fn verify_policy(
    registry: &LocalRegistry,
    catalog: &gitspace_application::Catalog,
    root: &Path,
) -> io::Result<()> {
    let key = catalog.active.ok_or_else(|| io::Error::other("无活动区"))?;
    let reader = LocalWorkspace::new(registry.clone(), catalog.clone());
    let package = root.join("web/package.json");
    let manifest = fs::read_to_string(&package)?.replace("npm@10", "pnpm@10");
    fs::write(&package, &manifest)?;
    fs::write(
        registry.policy_path(key),
        r#"{
        "schema_version":1,"pack":"fixed",
        "providers":[{"id":"local","field":"installer","values":["custom","install"],"requires":["package.json","pnpm-lock.yaml"]}],
        "repositories":{"web":{"sync.when":{"set":["notify_only"]}}}
    }"#,
    )?;
    let plan = preview_policy(registry, &reader, catalog, Source::Draft)?;
    assert!(registry.inputs(key, Source::Active)?.version.is_none());
    for row in plan.repositories() {
        let web = row.checkout.relative_path == Path::new("web");
        assert_eq!(
            row.proposed.sync.as_ref().map(|s| s.when),
            Some(if web {
                Timing::NotifyOnly
            } else {
                Timing::BeforeCreate
            })
        );
        assert_eq!(
            row.proposed.fields["installer"].provider.as_deref(),
            web.then_some("local")
        );
    }
    confirm_policy(registry, &reader, plan)?;
    assert_eq!(fs::read_to_string(package)?, manifest);
    assert!(!root.join(".worktrees").exists());
    Ok(())
}
