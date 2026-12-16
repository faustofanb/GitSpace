//! Use real local Git repositories. Never consult or mutate any project checkout.
use gitspace_workspace::{
    WorkspaceConfig, commit_staged, git_cmd::run_git, ops::review_pick, scan_workspace,
};
use std::{fs, path::Path};

/// Create an isolated main checkout with a deterministic local Git identity.
fn init(path: &Path) {
    fs::create_dir_all(path).unwrap();
    run_git(path, &["init", "-b", "product/dev"]).unwrap();
    for (key, val) in [
        ("user.email", "demo@example.invalid"),
        ("user.name", "Tester"),
        ("commit.gpgsign", "false"),
        ("core.hooksPath", ".husky"),
    ] {
        run_git(path, &["config", key, val]).unwrap();
    }
    edit(path, "base", "one");
}

/// Make one independent commit through the same helper as the review drawer.
fn edit(path: &Path, file: &str, text: &str) {
    fs::write(path.join(file), text).unwrap();
    run_git(path, &["add", "--", file]).unwrap();
    let result = commit_staged("demo", path, file, false);
    assert!(result.ok, "{}", result.message);
}

/// Restrict only this test process to the minimal GUI PATH. The fixture hook
/// verifies the real package manager when available, without installing anything.
#[cfg(unix)]
#[test]
fn gui_hook_paths_and_failures() {
    use std::{os::unix::fs::PermissionsExt, process::Command};
    if std::env::var_os("GITSPACE_TEST_MINIMAL_ENV").is_none() {
        let mut test = Command::new(std::env::current_exe().unwrap());
        if Command::new("/bin/sh")
            .args([
                "-c",
                "command -v pnpm >/dev/null && command -v node >/dev/null",
            ])
            .status()
            .unwrap()
            .success()
        {
            test.env("GITSPACE_TEST_CHECK_PNPM", "1");
        }
        assert!(
            test.args(["--exact", "gui_hook_paths_and_failures", "--nocapture"])
                .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                .env("GITSPACE_TEST_MINIMAL_ENV", "1")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init(root);
    let hooks = root.join(".husky");
    fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("pre-commit");
    fs::write(&hook,"#!/bin/sh\nset -e\nif [ -n \"$GITSPACE_TEST_CHECK_PNPM\" ]; then\n command -v pnpm >.husky/pnpm-found\n command -v node >/dev/null\nfi\necho passed >.husky/check\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    edit(root, "feature", "two");
    assert!(hooks.join("check").exists());
    if std::env::var_os("GITSPACE_TEST_CHECK_PNPM").is_some() {
        assert!(
            !fs::read_to_string(hooks.join("pnpm-found"))
                .unwrap()
                .is_empty()
        );
        println!("pnpm and node found by pre-commit with minimal GUI PATH");
    }
    let old = run_git(root, &["rev-parse", "HEAD"]).unwrap();
    fs::write(&hook, "#!/bin/sh\necho lint-rejected >&2\nexit 1\n").unwrap();
    fs::write(root.join("feature"), "three").unwrap();
    run_git(root, &["add", "--", "feature"]).unwrap();
    let failure = commit_staged("demo", root, "private draft", false);
    assert!(!failure.ok && failure.message.contains("lint-rejected"));
    assert!(!failure.message.contains("private draft"));
    assert_eq!(run_git(root, &["rev-parse", "HEAD"]).unwrap(), old);
    assert_eq!(
        run_git(root, &["diff", "--cached", "--name-only"])
            .unwrap()
            .trim(),
        "feature"
    );
}

/// The template contains a local-only commit. Only the subsequent task commits
/// may reach the delivery checkout, in order, after stale and dirty checks.
#[test]
fn review_delivery_uses_patch_equivalence_and_revalidates() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let main = root.join("demo");
    init(&main);
    let tpl = root.join(".worktrees/.templates/demo");
    let task = root.join(".worktrees/REQ-20261216-001__review/REQ-20261216-001__review__demo");
    run_git(
        &main,
        &["worktree", "add", "-b", "local", tpl.to_str().unwrap()],
    )
    .unwrap();
    edit(&tpl, "private-template", "local settings");
    run_git(
        &main,
        &[
            "worktree",
            "add",
            "-b",
            "praxis/REQ-20261216-001__review",
            task.to_str().unwrap(),
            "local",
        ],
    )
    .unwrap();
    fs::write(
        root.join("gitspace.toml"),
        r#"schema_version = 3
[workspace]
id = "example"
name = "Example"
worktree_root = ".worktrees"
[[systems]]
id = "app"
name = "App"
[[systems.repositories]]
id = "demo"
name = "Demo"
kind = "pnpm-web"
path = "demo"
default_branch = "local"
template_branches = ["product/dev"]
"#,
    )
    .unwrap();
    edit(&task, "feature-A", "task-a");
    let ws = WorkspaceConfig::load_from_dir(&root).unwrap();
    let overview = scan_workspace(&ws).unwrap();
    let source = &overview.active_tasks[0].repos[0];
    let repo = &ws.repositories[0];
    let preview = || review_pick::preview(source, repo).unwrap();
    let first = preview();
    assert_eq!(first.pending.len(), 1);
    let selected = vec![first.pending[0].0.clone()];
    edit(&task, "feature-B", "task-b");
    assert!(review_pick::apply(source, repo, &first, &selected).is_err());
    let both = preview();
    assert_eq!(both.pending.len(), 2);
    fs::write(main.join("local-change"), "keep").unwrap();
    assert!(preview().blocked.is_some());
    assert!(review_pick::apply(source, repo, &both, &selected).is_err());
    fs::remove_file(main.join("local-change")).unwrap();
    run_git(&main, &["switch", "-c", "wrong"]).unwrap();
    assert!(review_pick::apply(source, repo, &both, &selected).is_err());
    run_git(&main, &["switch", "product/dev"]).unwrap();
    assert!(
        review_pick::apply(source, repo, &both, &selected)
            .unwrap()
            .ok
    );
    assert!(!main.join("private-template").exists() && !main.join("feature-B").exists());
    let remaining = preview();
    assert_eq!((remaining.applied, remaining.pending.len()), (1, 1));
    assert_eq!(remaining.pending[0].1, "feature-B");
    assert!(review_pick::apply(source, repo, &remaining, &selected).is_err());
    let oid = remaining.pending[0].0.clone();
    assert!(
        review_pick::apply(source, repo, &remaining, &[oid])
            .unwrap()
            .ok
    );
    assert!(preview().pending.is_empty());
    assert_eq!(
        run_git(&main, &["rev-list", "--count", "HEAD"])
            .unwrap()
            .trim(),
        "3"
    );
    assert_eq!(run_git(&task, &["status", "--porcelain"]).unwrap(), "");
}
