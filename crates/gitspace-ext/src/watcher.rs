//! Debounced, zero-idle-CPU filesystem watcher for GitSpace aggregate workspaces.
//!
//! Uses `notify::recommended_watcher` (macOS native FSEvents) to watch:
//! - `<ws_root>/.worktrees` (NonRecursive — new/removed REQ folders)
//! - Each sub-repository's `.git` dir (NonRecursive — HEAD/index/FETCH_HEAD) + `.git/refs/heads`
//! - Active REQ linked worktree directories (filtered strictly against build/dependency noise)
//!
//! Coalesces event bursts with a 500ms debounce + 1.8s minimum cooldown, then wakes the GPUI
//! main thread cleanly without polling so edits from Claude Code, Codex, `winc`, or `cmux`
//! appear automatically in the sidebar and AI Review queue.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use gitcomet_ui_kit::gpui::{App, AsyncApp};
use notify::{Event, EventKind, RecursiveMode, Watcher};

use crate::state::{CachedWorkspace, refresh_workspace_for};

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(500);
const MIN_REFRESH_COOLDOWN: Duration = Duration::from_millis(1800);
const MAX_WATCHED_ACTIVE_WORKTREES: usize = 12;

/// Handle keeping a background workspace watcher alive until replaced or dropped.
pub struct WorkspaceWatcherHandle {
    pub root_dir: PathBuf,
    watched_worktrees: HashSet<PathBuf>,
    stop: Arc<AtomicBool>,
}

impl WorkspaceWatcherHandle {
    pub fn matches_workspace(&self, ws: &CachedWorkspace) -> bool {
        if self.root_dir != ws.config.root_dir {
            return false;
        }
        let next_wts = collect_active_worktrees(ws);
        self.watched_worktrees == next_wts
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for WorkspaceWatcherHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn collect_active_worktrees(ws: &CachedWorkspace) -> HashSet<PathBuf> {
    ws.overview
        .active_tasks
        .iter()
        .flat_map(|t| t.repos.iter().map(|r| r.worktree_path.clone()))
        .filter(|p| p.is_dir())
        .take(MAX_WATCHED_ACTIVE_WORKTREES)
        .collect()
}

/// Filter out noisy build artifacts, dependency caches, git objects, and internal metadata
/// so Maven/pnpm builds and SQLite WAL writes never trigger redundant rescans.
pub fn is_relevant_fs_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    // Ignore macOS / editor / build / internal DB noise.
    for noise in [
        "/.git/objects",
        "/.git/logs",
        "/.git/fsmonitor",
        "/node_modules/",
        "/target/",
        "/dist/",
        "/.pnpm-store/",
        "/.gitspace/",
        "/.praxis/",
        "/.mnemon/",
        "/.archify/",
        "/.idea/",
        "/.vscode/",
        "/.vite/",
        "/.turbo/",
        "/.next/",
        "/.nuxt/",
        "/__pycache__/",
    ] {
        if s.contains(noise) {
            return false;
        }
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if name == ".DS_Store"
            || name.ends_with(".swp")
            || name.ends_with(".swo")
            || name.ends_with(".tmp")
            || name.ends_with('~')
            || name.ends_with(".log")
            || name.ends_with(".db-wal")
            || name.ends_with(".db-shm")
            || name.ends_with(".lock")
        {
            return false;
        }
    }
    true
}

fn is_relevant_event(event: &Event) -> bool {
    matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    ) && event.paths.iter().any(|p| is_relevant_fs_path(p))
}

/// Spawn a debounced watcher for `ws` and return its lifecycle handle.
/// Fires `refresh_workspace_for` on the GPUI app whenever relevant filesystem changes settle.
pub fn spawn_workspace_watcher(ws: &CachedWorkspace, cx: &mut App) -> WorkspaceWatcherHandle {
    let root_dir = ws.config.root_dir.clone();
    let worktrees_dir = ws.config.root_dir.join(&ws.config.worktree_root);
    let watched_worktrees = collect_active_worktrees(ws);

    let mut non_recursive_dirs: Vec<PathBuf> = Vec::new();
    let mut recursive_dirs: Vec<PathBuf> = Vec::new();

    if worktrees_dir.is_dir() {
        non_recursive_dirs.push(worktrees_dir);
    }
    for repo in &ws.overview.repositories {
        if !repo.exists {
            continue;
        }
        let git_dir = repo.abs_path.join(".git");
        if git_dir.is_dir() {
            non_recursive_dirs.push(git_dir.clone());
            let heads = git_dir.join("refs").join("heads");
            if heads.is_dir() {
                recursive_dirs.push(heads);
            }
            let wt_meta = git_dir.join("worktrees");
            if wt_meta.is_dir() {
                recursive_dirs.push(wt_meta);
            }
        }
    }
    for wt in &watched_worktrees {
        recursive_dirs.push(wt.clone());
    }

    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let (signal_tx, signal_rx) = mpsc::channel::<()>();

    // Lightweight OS thread owning the `RecommendedWatcher` and 500ms coalescing debouncer.
    thread::Builder::new()
        .name("gitspace-fs-watch".to_string())
        .spawn(move || {
            let (raw_tx, raw_rx) = mpsc::channel::<notify::Result<Event>>();
            let Ok(mut watcher) = notify::recommended_watcher(move |res| {
                let _ = raw_tx.send(res);
            }) else {
                return;
            };

            for dir in non_recursive_dirs {
                let _ = watcher.watch(&dir, RecursiveMode::NonRecursive);
            }
            for dir in recursive_dirs {
                let _ = watcher.watch(&dir, RecursiveMode::Recursive);
            }

            let mut dirty = false;
            let mut last_event = Instant::now();
            let mut last_emit = Instant::now() - MIN_REFRESH_COOLDOWN;

            loop {
                if stop_bg.load(Ordering::Relaxed) {
                    break;
                }
                let wait = if dirty {
                    Duration::from_millis(120)
                } else {
                    Duration::from_millis(600)
                };
                match raw_rx.recv_timeout(wait) {
                    Ok(Ok(ev)) => {
                        if is_relevant_event(&ev) {
                            dirty = true;
                            last_event = Instant::now();
                        }
                    }
                    Ok(Err(_)) => {}
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                if dirty
                    && last_event.elapsed() >= DEBOUNCE_WINDOW
                    && last_emit.elapsed() >= MIN_REFRESH_COOLDOWN
                {
                    dirty = false;
                    last_emit = Instant::now();
                    if signal_tx.send(()).is_err() {
                        break;
                    }
                }
            }
            drop(watcher);
        })
        .ok();

    // Bridge debounced wakeups cleanly onto the GPUI app loop (zero idle CPU).
    let stop_bridge = Arc::clone(&stop);
    let trigger_path = ws
        .overview
        .repositories
        .iter()
        .find(|r| r.exists)
        .map(|r| r.abs_path.clone())
        .unwrap_or_else(|| root_dir.clone());
    let rx_shared = Arc::new(std::sync::Mutex::new(signal_rx));

    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            if stop_bridge.load(Ordering::Relaxed) {
                break;
            }
            let rx_c = Arc::clone(&rx_shared);
            let got = cx
                .background_executor()
                .spawn(async move {
                    let guard = rx_c.lock().ok()?;
                    guard.recv().ok()
                })
                .await;
            if got.is_none() || stop_bridge.load(Ordering::Relaxed) {
                break;
            }
            let p = trigger_path.clone();
            let _ = cx.update(|cx| {
                refresh_workspace_for(&p, None, cx);
            });
        }
    })
    .detach();

    WorkspaceWatcherHandle {
        root_dir,
        watched_worktrees,
        stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_build_and_db_noise_while_keeping_git_and_source_changes() {
        assert!(!is_relevant_fs_path(Path::new("/ws/repo/node_modules/vue/index.js")));
        assert!(!is_relevant_fs_path(Path::new("/ws/repo/target/classes/Foo.class")));
        assert!(!is_relevant_fs_path(Path::new("/ws/repo/.git/objects/ab/1234")));
        assert!(!is_relevant_fs_path(Path::new("/ws/.praxis/workspace.db-wal")));
        assert!(!is_relevant_fs_path(Path::new("/ws/.DS_Store")));

        assert!(is_relevant_fs_path(Path::new("/ws/repo/.git/HEAD")));
        assert!(is_relevant_fs_path(Path::new("/ws/repo/.git/index")));
        assert!(is_relevant_fs_path(Path::new("/ws/repo/.git/refs/heads/local")));
        assert!(is_relevant_fs_path(Path::new(
            "/ws/.worktrees/REQ-20261212-002/backend/src/Service.java"
        )));
    }
}
