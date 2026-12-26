//! 高信号非递归文件锚点监听器（防抖合并事件，回调内零磁盘 I/O）。
//! 仅监听各仓库 `.git` 关键锚点（`HEAD`/`index`/`FETCH_HEAD`/`packed-refs`/`refs/heads`/`refs/remotes`）、
//! 工作区文档库根与 `.gitspace` 配置目录，绝不递归扫描 `node_modules` 或 `target`。

use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// 连续写入时的最大等待时长，避免防抖饿死。
const MAX_DEBOUNCE_WAIT: Duration = Duration::from_millis(1500);

/// 防抖合并后的工作区脏信号集合。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirtySignals {
    /// HEAD/引用/操作状态发生变化且需完整复核的仓库相对路径集合。
    pub git_repos: BTreeSet<String>,
    /// 仅 `.git/index`（含 `worktrees/*/index`）发生变化的仓库相对路径集合（仅需轻刷变更状态）。
    pub git_index_repos: BTreeSet<String>,
    /// 文档库目录是否发生变化。
    pub docs_changed: bool,
    /// 工作区级配置目录是否发生变化。
    pub config_changed: bool,
    /// 外部工具（如 MCP）写入了 `refresh-signal.json` 刷新信号。
    pub refresh_signaled: bool,
    /// `work-drafts.json` 发生变化（独立于 `refresh-signal.json`）。
    pub work_meta_changed: bool,
    /// `policy-head.json` 发生变化（独立于 `refresh-signal.json`）。
    pub policy_changed: bool,
}

impl DirtySignals {
    /// 是否不包含任何脏标记。
    pub fn is_empty(&self) -> bool {
        self.git_repos.is_empty()
            && self.git_index_repos.is_empty()
            && !self.docs_changed
            && !self.config_changed
            && !self.refresh_signaled
            && !self.work_meta_changed
            && !self.policy_changed
    }
}

/// 监听回调写入的轻量待刷新队列（绝不执行任何文件读写）。
#[derive(Default)]
struct PendingState {
    signals: DirtySignals,
    first_event_at: Option<Instant>,
    last_event_at: Option<Instant>,
}

impl PendingState {
    fn mark_git(&mut self, repo_rel: &str, now: Instant) {
        self.signals.git_repos.insert(repo_rel.to_owned());
        self.touch(now);
    }

    fn mark_git_index(&mut self, repo_rel: &str, now: Instant) {
        self.signals.git_index_repos.insert(repo_rel.to_owned());
        self.touch(now);
    }

    fn mark_docs(&mut self, now: Instant) {
        self.signals.docs_changed = true;
        self.touch(now);
    }

    fn mark_config(&mut self, now: Instant) {
        self.signals.config_changed = true;
        self.touch(now);
    }

    fn mark_refresh(&mut self, now: Instant) {
        self.signals.refresh_signaled = true;
        self.touch(now);
    }

    fn mark_work_meta(&mut self, now: Instant) {
        self.signals.work_meta_changed = true;
        self.touch(now);
    }

    fn mark_policy(&mut self, now: Instant) {
        self.signals.policy_changed = true;
        self.touch(now);
    }

    fn touch(&mut self, now: Instant) {
        if self.first_event_at.is_none() {
            self.first_event_at = Some(now);
        }
        self.last_event_at = Some(now);
    }

    fn take_if_ready(&mut self, now: Instant, debounce: Duration) -> Option<DirtySignals> {
        if self.signals.is_empty() {
            return None;
        }
        let last_ok = self
            .last_event_at
            .is_some_and(|t| now.saturating_duration_since(t) >= debounce);
        let max_ok = self
            .first_event_at
            .is_some_and(|t| now.saturating_duration_since(t) >= MAX_DEBOUNCE_WAIT);
        if !last_ok && !max_ok {
            return None;
        }
        self.first_event_at = None;
        self.last_event_at = None;
        Some(std::mem::take(&mut self.signals))
    }
}

/// 单个监听锚点前缀及其归属分类。
#[derive(Clone, Debug)]
enum AnchorTarget {
    GitRepo { repo_rel: String, git_dir: PathBuf },
    DocsRoot(PathBuf),
    ConfigDir(PathBuf),
    SignalDir(PathBuf),
}

/// 通用目录级非递归防抖监听器（回调内零磁盘 I/O，按扩展名白名单过滤）。
#[derive(Default)]
struct PendingDirChange {
    dirty: bool,
    first_event_at: Option<Instant>,
    last_event_at: Option<Instant>,
}

/// 绑定到单个目录的通用轻量非递归防抖监听器（如全局 `themes/` 目录热重载）。
pub struct DirChangeWatcher {
    _watcher: RecommendedWatcher,
    pending: Arc<Mutex<PendingDirChange>>,
}

impl DirChangeWatcher {
    /// 启动对指定目录的非递归监听（按小写扩展名白名单过滤）；目录不存在时自动创建。
    pub fn start(dir: &Path, extensions: &'static [&'static str]) -> io::Result<Self> {
        if !dir.exists() {
            fs::create_dir_all(dir)?;
        }
        let pending = Arc::new(Mutex::new(PendingDirChange::default()));
        let sink = Arc::clone(&pending);
        let mut watcher = RecommendedWatcher::new(
            move |res: notify::Result<Event>| {
                let touches = match res {
                    Err(_) => true,
                    Ok(event) => {
                        if event.kind.is_access() {
                            return;
                        }
                        event.paths.is_empty()
                            || extensions.is_empty()
                            || event.paths.iter().any(|p| {
                                p.extension().and_then(|s| s.to_str()).is_some_and(|ext| {
                                    let lower = ext.to_ascii_lowercase();
                                    extensions.contains(&lower.as_str())
                                })
                            })
                    }
                };
                if !touches {
                    return;
                }
                if let Ok(mut guard) = sink.lock() {
                    let now = Instant::now();
                    if guard.first_event_at.is_none() {
                        guard.first_event_at = Some(now);
                    }
                    guard.last_event_at = Some(now);
                    guard.dirty = true;
                }
            },
            Config::default(),
        )
        .map_err(io::Error::other)?;
        watcher
            .watch(dir, RecursiveMode::NonRecursive)
            .map_err(io::Error::other)?;
        Ok(Self {
            _watcher: watcher,
            pending,
        })
    }

    /// 若存在已满足防抖窗口的变更信号，则消费并返回 `true`。
    pub fn take_if_ready(&self, debounce: Duration) -> bool {
        let Ok(mut guard) = self.pending.lock() else {
            return false;
        };
        if !guard.dirty {
            return false;
        }
        let now = Instant::now();
        let last_ok = guard
            .last_event_at
            .is_some_and(|t| now.saturating_duration_since(t) >= debounce);
        let max_ok = guard
            .first_event_at
            .is_some_and(|t| now.saturating_duration_since(t) >= MAX_DEBOUNCE_WAIT);
        if !last_ok && !max_ok {
            return false;
        }
        guard.dirty = false;
        guard.first_event_at = None;
        guard.last_event_at = None;
        true
    }
}

/// 绑定到单个活动工作区标签页的轻量文件锚点监听器（随标签失活即释放）。
pub struct WorkspaceAnchorWatcher {
    _watcher: RecommendedWatcher,
    pending: Arc<Mutex<PendingState>>,
}

impl WorkspaceAnchorWatcher {
    /// 为指定工作区的仓库集合（含关联工作树管理目录）、可选文档根目录、配置目录与刷新信号目录建立非递归监听。
    pub fn start(
        repos: &[(String, PathBuf)],
        docs_root: Option<&Path>,
        config_dir: Option<&Path>,
        signal_dir: Option<&Path>,
    ) -> io::Result<Self> {
        let mut anchors: Vec<AnchorTarget> = Vec::new();
        let mut watch_dirs: Vec<PathBuf> = Vec::new();

        for (rel, root) in repos {
            if let Some(git_dir) = resolve_git_dir(root) {
                watch_dirs.push(git_dir.clone());
                for sub in ["refs/heads", "refs/remotes"] {
                    let sub_dir = git_dir.join(sub);
                    if sub_dir.is_dir() {
                        watch_dirs.push(sub_dir);
                    }
                }
                let wt_root = git_dir.join("worktrees");
                if wt_root.is_dir() {
                    watch_dirs.push(wt_root.clone());
                    if let Ok(entries) = fs::read_dir(&wt_root) {
                        for entry in entries.flatten().take(64) {
                            let p = entry.path();
                            if p.is_dir() {
                                watch_dirs.push(p);
                            }
                        }
                    }
                }
                anchors.push(AnchorTarget::GitRepo {
                    repo_rel: rel.clone(),
                    git_dir,
                });
            }
        }
        let mut docs_watch_dir: Option<PathBuf> = None;
        if let Some(dir) = docs_root.filter(|p| p.is_dir()) {
            let p = dir.canonicalize().ok().unwrap_or_else(|| dir.to_path_buf());
            docs_watch_dir = Some(p.clone());
            anchors.push(AnchorTarget::DocsRoot(p));
        }
        if let Some(dir) = config_dir.filter(|p| p.is_dir()) {
            let p = dir.canonicalize().ok().unwrap_or_else(|| dir.to_path_buf());
            watch_dirs.push(p.clone());
            anchors.push(AnchorTarget::ConfigDir(p));
        }
        if let Some(dir) = signal_dir.filter(|p| p.is_dir()) {
            let p = dir.canonicalize().ok().unwrap_or_else(|| dir.to_path_buf());
            watch_dirs.push(p.clone());
            anchors.push(AnchorTarget::SignalDir(p));
        }

        let pending = Arc::new(Mutex::new(PendingState::default()));
        let cb_pending = Arc::clone(&pending);
        let cb_anchors = anchors;

        let mut watcher = RecommendedWatcher::new(
            move |res: notify::Result<Event>| {
                let Ok(mut state) = cb_pending.lock() else {
                    return;
                };
                let now = Instant::now();
                let event = match res {
                    Ok(ev) => ev,
                    Err(_) => {
                        // 监听队列溢出或后端报错时标记全量重扫，防止静默丢事件。
                        for anchor in &cb_anchors {
                            match anchor {
                                AnchorTarget::GitRepo { repo_rel, .. } => {
                                    state.mark_git(repo_rel, now);
                                }
                                AnchorTarget::DocsRoot(_) => state.mark_docs(now),
                                AnchorTarget::ConfigDir(_) => state.mark_config(now),
                                AnchorTarget::SignalDir(_) => state.mark_refresh(now),
                            }
                        }
                        return;
                    }
                };
                if event.kind.is_access() || event.paths.is_empty() {
                    return;
                }
                for path in &event.paths {
                    classify_event_path(path, &cb_anchors, &mut state, now);
                }
            },
            Config::default(),
        )
        .map_err(|e| io::Error::other(format!("创建工作区文件监听失败 · {e}")))?;

        let mut watch_errors = Vec::new();
        let mut watched_ok = 0usize;
        for dir in watch_dirs {
            if dir.is_dir() {
                match watcher.watch(&dir, RecursiveMode::NonRecursive) {
                    Ok(()) => watched_ok += 1,
                    Err(e) => watch_errors.push(format!("{}: {e}", dir.display())),
                }
            }
        }
        if let Some(dir) = docs_watch_dir
            && dir.is_dir()
        {
            match watcher.watch(&dir, RecursiveMode::Recursive) {
                Ok(()) => watched_ok += 1,
                Err(e) => watch_errors.push(format!("{}: {e}", dir.display())),
            }
        }
        if watched_ok == 0 && !watch_errors.is_empty() {
            return Err(io::Error::other(format!(
                "注册文件监听目录失败 · {}",
                watch_errors.join("；")
            )));
        }

        Ok(Self {
            _watcher: watcher,
            pending,
        })
    }

    /// 取出已满足防抖窗口（或超出最大等待时间）的脏信号快照。
    pub fn take_debounced(&self, debounce: Duration) -> Option<DirtySignals> {
        self.pending
            .lock()
            .ok()
            .and_then(|mut s| s.take_if_ready(Instant::now(), debounce))
    }
}

/// 解析仓库真实 `.git` 目录（兼容普通仓目录与工作树 `gitdir:` 指针文件）。
fn resolve_git_dir(repo_root: &Path) -> Option<PathBuf> {
    let dot_git = repo_root.join(".git");
    if dot_git.is_dir() {
        return dot_git.canonicalize().ok().or(Some(dot_git));
    }
    if dot_git.is_file() {
        let raw = fs::read_to_string(&dot_git).ok()?;
        let line = raw.lines().next()?.trim();
        let target = line.strip_prefix("gitdir:")?.trim();
        let candidate = Path::new(target);
        let abs = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            repo_root.join(candidate)
        };
        if abs.is_dir() {
            return abs.canonicalize().ok().or(Some(abs));
        }
    }
    None
}

/// 将单条文件系统事件路径分类为 Git 锚点、文档根或配置目录脏信号（零磁盘 I/O）。
fn classify_event_path(
    path: &Path,
    anchors: &[AnchorTarget],
    state: &mut PendingState,
    now: Instant,
) {
    for anchor in anchors {
        match anchor {
            AnchorTarget::GitRepo { repo_rel, git_dir } => {
                if let Ok(rel) = path.strip_prefix(git_dir) {
                    if is_git_index_only_path(rel) {
                        state.mark_git_index(repo_rel, now);
                    } else if is_high_signal_git_path(rel) {
                        state.mark_git(repo_rel, now);
                    }
                }
            }
            AnchorTarget::DocsRoot(dir) => {
                if let Ok(rel) = path.strip_prefix(dir)
                    && rel.extension().is_some_and(|e| {
                        e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown")
                    })
                    && rel.components().all(|c| {
                        let s = c.as_os_str().to_string_lossy();
                        !s.starts_with('.')
                            && !matches!(
                                s.as_ref(),
                                "node_modules"
                                    | "target"
                                    | ".git"
                                    | ".obsidian"
                                    | ".worktree"
                                    | ".worktrees"
                            )
                    })
                {
                    state.mark_docs(now);
                }
            }
            AnchorTarget::ConfigDir(dir) => {
                if path.starts_with(dir) {
                    state.mark_config(now);
                }
            }
            AnchorTarget::SignalDir(dir) => {
                if path.starts_with(dir)
                    && let Some(name) = path.file_name().and_then(|n| n.to_str())
                {
                    match name {
                        "refresh-signal.json" => state.mark_refresh(now),
                        "work-drafts.json" => state.mark_work_meta(now),
                        "policy-head.json" => state.mark_policy(now),
                        _ => {}
                    }
                }
            }
        }
    }
}

/// 判断相对 `.git` 路径是否仅为索引文件（`index` 或 `worktrees/<name>/index`）。
fn is_git_index_only_path(rel: &Path) -> bool {
    let s = rel.to_string_lossy();
    if s == "index" {
        return true;
    }
    if let Some(rest) = s.strip_prefix("worktrees/")
        && let Some((_, leaf)) = rest.split_once('/')
    {
        return leaf == "index";
    }
    false
}

/// 仅响应高信号 Git 状态文件（含进行中操作标记与关联工作树 `worktrees/<name>/*` 锚点），过滤临时锁与无关对象写入。
fn is_high_signal_git_path(rel: &Path) -> bool {
    let s = rel.to_string_lossy();
    if s.ends_with(".lock") {
        return false;
    }
    if matches!(
        s.as_ref(),
        "HEAD"
            | "index"
            | "FETCH_HEAD"
            | "packed-refs"
            | "MERGE_HEAD"
            | "CHERRY_PICK_HEAD"
            | "REVERT_HEAD"
            | "REBASE_HEAD"
            | "BISECT_START"
            | "MERGE_MSG"
            | "AUTO_MERGE"
            | "rebase-merge"
            | "rebase-apply"
            | "sequencer"
    ) || s.starts_with("refs/heads")
        || s.starts_with("refs/remotes")
        || s.starts_with("rebase-merge/")
        || s.starts_with("rebase-apply/")
        || s.starts_with("sequencer/")
    {
        return true;
    }
    if let Some(rest) = s.strip_prefix("worktrees/")
        && let Some((_, leaf)) = rest.split_once('/')
    {
        return matches!(
            leaf,
            "HEAD"
                | "index"
                | "FETCH_HEAD"
                | "MERGE_HEAD"
                | "CHERRY_PICK_HEAD"
                | "REVERT_HEAD"
                | "REBASE_HEAD"
                | "BISECT_START"
                | "MERGE_MSG"
                | "AUTO_MERGE"
                | "rebase-merge"
                | "rebase-apply"
                | "sequencer"
        ) || leaf.starts_with("rebase-merge/")
            || leaf.starts_with("rebase-apply/")
            || leaf.starts_with("sequencer/");
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debounce_waits_and_forces_flush_deterministically() {
        let mut pending = PendingState::default();
        let t0 = Instant::now();
        pending.mark_git("backend", t0);
        assert!(
            pending
                .take_if_ready(t0 + Duration::from_millis(120), Duration::from_millis(250))
                .is_none()
        );

        // 连续写入刷新 `last_event_at`，但到达 `MAX_DEBOUNCE_WAIT` 后仍应强制冲刷。
        pending.mark_docs(t0 + Duration::from_millis(200));
        assert!(
            pending
                .take_if_ready(t0 + Duration::from_millis(350), Duration::from_millis(250))
                .is_none()
        );

        let flushed =
            pending.take_if_ready(t0 + Duration::from_millis(1501), Duration::from_millis(250));
        assert!(flushed.is_some());
        if let Some(sig) = flushed {
            assert!(sig.git_repos.contains("backend"));
            assert!(sig.docs_changed);
        }
        assert!(
            pending
                .take_if_ready(t0 + Duration::from_millis(2000), Duration::from_millis(250))
                .is_none()
        );
    }

    #[test]
    fn watcher_detects_git_head_change_non_recursively() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let repo = temp.path().join("demo");
        let git_dir = repo.join(".git");
        fs::create_dir_all(git_dir.join("refs/heads"))?;
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n")?;

        let watcher =
            WorkspaceAnchorWatcher::start(&[("demo".into(), repo.clone())], None, None, None)?;
        std::thread::sleep(Duration::from_millis(80));
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/feature\n")?;

        let mut seen = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Some(sig) = watcher.take_debounced(Duration::from_millis(150)) {
                seen = sig.git_repos.contains("demo");
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            seen,
            "expected watcher to emit dirty signal for demo/.git/HEAD"
        );
        Ok(())
    }

    #[test]
    fn signal_dir_only_fires_on_refresh_signal_and_worktree_git_paths_match() {
        let sig_dir = PathBuf::from("/tmp/gs-signal");
        let anchors = vec![AnchorTarget::SignalDir(sig_dir.clone())];
        let mut pending = PendingState::default();
        let now = Instant::now();

        classify_event_path(&sig_dir.join("ui-state.json"), &anchors, &mut pending, now);
        assert!(pending.signals.is_empty());

        classify_event_path(
            &sig_dir.join("refresh-signal.json"),
            &anchors,
            &mut pending,
            now,
        );
        assert!(pending.signals.refresh_signaled);
        assert!(!pending.signals.work_meta_changed);
        assert!(!pending.signals.policy_changed);

        classify_event_path(
            &sig_dir.join("work-drafts.json"),
            &anchors,
            &mut pending,
            now,
        );
        assert!(pending.signals.work_meta_changed);

        classify_event_path(
            &sig_dir.join("policy-head.json"),
            &anchors,
            &mut pending,
            now,
        );
        assert!(pending.signals.policy_changed);

        assert!(is_high_signal_git_path(Path::new("worktrees/feat-1/index")));
        assert!(is_high_signal_git_path(Path::new("worktrees/feat-1/HEAD")));
        assert!(!is_high_signal_git_path(Path::new(
            "worktrees/feat-1/index.lock"
        )));
    }

    #[test]
    fn dir_change_watcher_creates_dir_and_filters_extensions() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let watch_dir = temp.path().join("themes-watch");
        let watcher = DirChangeWatcher::start(&watch_dir, &["json"])?;
        assert!(watch_dir.is_dir());
        std::thread::sleep(Duration::from_millis(80));
        fs::write(watch_dir.join("ignore.txt"), "hello")?;
        std::thread::sleep(Duration::from_millis(220));
        assert!(!watcher.take_if_ready(Duration::from_millis(120)));

        fs::write(watch_dir.join("custom.json"), "{}")?;
        let mut seen = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if watcher.take_if_ready(Duration::from_millis(120)) {
                seen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        assert!(seen, "expected DirChangeWatcher to detect custom.json");
        Ok(())
    }
}
