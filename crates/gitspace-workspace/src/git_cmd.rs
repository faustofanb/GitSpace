//! Serialized, fail-closed Git subprocess runner.
//!
//! Coordinates concurrent operations against worktrees sharing the same common `.git`
//! directory to avoid `.git/index.lock` races, and disables interactive prompts so
//! background workers never hang.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use crate::error::{Result, WorkspaceError};

static GIT_BIN_OVERRIDE: RwLock<Option<String>> = RwLock::new(None);

/// Set or clear an in-process override for the Git executable path without mutating process env.
pub fn set_git_binary_override(path: Option<&str>) {
    if let Ok(mut slot) = GIT_BIN_OVERRIDE.write() {
        *slot = path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
    }
}

/// Process-wide lock registry keyed by canonical Git common directory.
fn repo_locks() -> &'static Mutex<HashMap<PathBuf, Arc<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Acquire a per-repository lock guard for mutating Git operations.
pub fn lock_repo(repo_dir: &Path) -> Arc<Mutex<()>> {
    let common = resolve_common_dir(repo_dir).unwrap_or_else(|| repo_dir.to_path_buf());
    let mut map = repo_locks().lock().unwrap_or_else(|e| e.into_inner());
    map.entry(common)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Resolve the shared `.git` common directory for any main checkout or linked worktree.
pub fn resolve_common_dir(dir: &Path) -> Option<PathBuf> {
    let out = run_git_raw(dir, &["rev-parse", "--git-common-dir"], &[], None).ok()?;
    let trimmed = out.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    let abs = if path.is_absolute() { path } else { dir.join(path) };
    Some(std::fs::canonicalize(&abs).unwrap_or(abs))
}

/// Resolve the Git executable path, preferring in-process override, `GITSPACE_GIT_BIN`, or Homebrew Git before `PATH`.
pub fn git_executable() -> PathBuf {
    if let Ok(slot) = GIT_BIN_OVERRIDE.read() {
        if let Some(ref explicit) = *slot {
            return PathBuf::from(explicit);
        }
    }
    if let Ok(explicit) = std::env::var("GITSPACE_GIT_BIN") {
        if !explicit.trim().is_empty() {
            return PathBuf::from(explicit);
        }
    }
    for candidate in ["/opt/homebrew/bin/git", "/usr/local/bin/git"] {
        let p = Path::new(candidate);
        if p.is_file() {
            return p.to_path_buf();
        }
    }
    PathBuf::from("git")
}

/// Run a read-only Git command in `dir` and return decoded UTF-8 stdout.
pub fn run_git(dir: &Path, args: &[&str]) -> Result<String> {
    run_git_raw(dir, args, &[], None)
}

/// Run a Git command with extra environment variables and optional stdin payload.
pub fn run_git_with_env(
    dir: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin_bytes: Option<&[u8]>,
) -> Result<String> {
    run_git_raw(dir, args, envs, stdin_bytes)
}

/// Run a mutating Git command serialized by the repository common-dir lock.
pub fn run_git_locked(
    dir: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin_bytes: Option<&[u8]>,
) -> Result<String> {
    let mutex = lock_repo(dir);
    let _guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    // A lock held by another process is transient. Only retry literal, single-file
    // staging commands that failed before Git acquired the index, never a commit/hook.
    let mut delays = [30, 60, 120, 240].into_iter();
    loop {
        let result = run_git_raw(dir, args, envs, stdin_bytes);
        if stdin_bytes.is_none() && envs.is_empty()
            && let Err(WorkspaceError::GitCommand { stderr, .. }) = &result
            && retry_index_collision(args, stderr)
            && let Some(ms) = delays.next()
        {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            continue;
        }
        return result;
    }
}

/// Reject unrelated locks, permission errors and operations with other side effects.
fn retry_index_collision(args: &[&str], stderr: &str) -> bool {
    matches!(args,
        ["--literal-pathspecs", "add", "--", _] |
        ["--literal-pathspecs", "reset", "HEAD", "--", _])
        && stderr.lines().next().is_some_and(|line| {
            line.starts_with("fatal: Unable to create '")
                && line.trim_end_matches('.').ends_with("/index.lock': File exists")
        })
}

/// Status and diff are observations. Never let them refresh the on-disk index.
fn observing_index(args: &[&str]) -> bool {
    let args = args.strip_prefix(&["--literal-pathspecs"]).unwrap_or(args);
    matches!(args.first(), Some(&"status" | &"diff"))
}

/// Launch the configured executable, inheriting explicit per-operation overrides.
fn run_git_raw(
    dir: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin_bytes: Option<&[u8]>,
) -> Result<String> {
    let mut cmd = Command::new(git_executable());
    cmd.arg("-c")
        .arg("core.quotePath=false")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C.UTF-8")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if observing_index(args) {
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
    }
    // Finder launches with a minimal PATH. Let Git's hooks resolve Node and
    // package managers just like a workspace command, without skipping hooks.
    if matches!(args.first(), Some(&"commit" | &"cherry-pick")) {
        cmd.env("PATH", login_shell_path());
    }
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }

    for (k, v) in envs {
        cmd.env(k, v);
    }

    let mut child = cmd.spawn()?;
    if let Some(payload) = stdin_bytes {
        use std::io::Write;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(payload)?;
        }
    }

    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(WorkspaceError::GitCommand {
            repo_dir: dir.to_path_buf(),
            args: args.join(" "),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Resolve the user's preferred interactive login shell (e.g. `/bin/zsh` on macOS).
pub fn user_login_shell() -> String {
    if let Ok(sh) = std::env::var("SHELL") {
        let trimmed = sh.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_file() {
            return trimmed.to_string();
        }
    }
    #[cfg(target_os = "macos")]
    {
        if Path::new("/bin/zsh").is_file() {
            return "/bin/zsh".to_string();
        }
    }
    if Path::new("/bin/bash").is_file() {
        "/bin/bash".to_string()
    } else {
        "sh".to_string()
    }
}

/// Resolve and cache the user's login-shell `PATH` so GUI-launched `.app` bundles
/// see Homebrew, Java/Maven, Node/pnpm, Cargo, and `~/.local/bin` commands.
pub fn login_shell_path() -> &'static str {
    static CACHED_PATH: OnceLock<String> = OnceLock::new();
    CACHED_PATH
        .get_or_init(|| {
            let mut dirs: Vec<String> = Vec::new();
            let mut push_unique = |entry: &str| {
                let t = entry.trim();
                if !t.is_empty() && !dirs.iter().any(|d| d == t) {
                    dirs.push(t.to_string());
                }
            };

            let shell = user_login_shell();
            if let Ok(out) = Command::new(&shell)
                .args(["-l", "-c", "printf '__GITSPACE_PATH__%s__END__' \"$PATH\""])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            {
                if out.status.success() {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    if let Some(start) = stdout.find("__GITSPACE_PATH__") {
                        let rest = &stdout[start + "__GITSPACE_PATH__".len()..];
                        if let Some(end) = rest.find("__END__") {
                            for seg in rest[..end].split(':') {
                                push_unique(seg);
                            }
                        }
                    }
                }
            }

            if let Ok(cur) = std::env::var("PATH") {
                for seg in cur.split(':') {
                    push_unique(seg);
                }
            }

            if let Ok(home) = std::env::var("PNPM_HOME") {
                if Path::new(&home).is_absolute() && Path::new(&home).is_dir() {
                    push_unique(&home);
                }
            }
            for fallback in [
                "/opt/homebrew/bin",
                "/opt/homebrew/sbin",
                "/usr/local/bin",
                "/usr/local/sbin",
                "/usr/bin",
                "/bin",
                "/usr/sbin",
                "/sbin",
            ] {
                if Path::new(fallback).is_dir() {
                    push_unique(fallback);
                }
            }
            if let Ok(home) = std::env::var("HOME") {
                for rel in [".local/bin", "Library/pnpm", ".local/share/pnpm", ".volta/bin", ".cargo/bin", ".bun/bin"] {
                    let p = PathBuf::from(&home).join(rel);
                    if p.is_dir() {
                        push_unique(&p.to_string_lossy());
                    }
                }
            }

            dirs.join(":")
        })
        .as_str()
}

/// Check whether `git -C dir <args>` exits with code 0 without treating non-zero as an error.
pub fn run_git_status_ok(dir: &Path, args: &[&str]) -> bool {
    let mut cmd = Command::new(git_executable());
    if observing_index(args) {
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
    }
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod index_lock_tests {
    use super::*;

    /// Exercise both review queries, including the path-specific post-add check.
    #[test]
    fn status_queries_and_lock_retries_are_narrowly_scoped() {
        let add = ["--literal-pathspecs", "add", "--", "a"];
        let collision = "fatal: Unable to create '/tmp/a b/.git/worktrees/task/index.lock': File exists\n\nAnother git process";
        assert!(observing_index(&["status", "--porcelain", "-z"]));
        assert!(observing_index(&["--literal-pathspecs", "status", "--", "a"]));
        assert!(observing_index(&["diff", "--cached"]));
        assert!(!observing_index(&add));
        assert!(retry_index_collision(&add, collision));
        assert!(!retry_index_collision(&["commit"], collision));
        assert!(!retry_index_collision(&add, &collision.replace("index.lock", "HEAD.lock")));
        assert!(!retry_index_collision(&add, &collision.replace("File exists", "Permission denied")));
    }
}
