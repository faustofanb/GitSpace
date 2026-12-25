//! 文件事件只标记本区路径。后台合并刷新，不在通知回调中读写文件或索引。

use super::{Arc, BTreeSet, Kind, LocalVault, PROJECT_PREFIX, PathBuf, Shelf, fs, io};
use gitspace_application::Registry;
use gitspace_application::documents::DocumentStore;
use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::sync::Mutex;

/// 自上次核对以来的路径。无法定位的事件升级成全区校对。
#[derive(Default)]
struct Changes {
    paths: BTreeSet<PathBuf>,
    rescan: bool,
}

/// 句柄随本区文档视图释放，不跨工作区订阅。
pub struct DocumentWatch {
    _watcher: RecommendedWatcher,
    pending: Arc<Mutex<Changes>>,
    /// 监听事件递增序号（每当队列新增路径或置位 `rescan` 时递增，供单轮询循环零锁感知变化）。
    event_seq: Arc<std::sync::atomic::AtomicU64>,
    vault: LocalVault,
}

impl DocumentWatch {
    /// 返回最近一次文件监听事件序号。
    pub fn event_seq(&self) -> u64 {
        self.event_seq.load(std::sync::atomic::Ordering::Acquire)
    }

    /// 可在 UI 线程查询是否有新请求，回调从不持锁进行文件操作。
    pub fn pending(&self) -> bool {
        self.pending
            .lock()
            .map(|c| c.rescan || !c.paths.is_empty())
            .unwrap_or(true)
    }

    /// 按路径消费一批事件，期间新事件留到下一批。失败后下次须完整校对。
    pub fn refresh(&self, old: &Shelf, full: bool) -> io::Result<Shelf> {
        self.refresh_cancellable(old, full, &crate::CancelToken::new())
    }

    /// 可取消的按路径监听刷新。取消或失败均标记下次完整校对。
    pub fn refresh_cancellable(
        &self,
        old: &Shelf,
        full: bool,
        cancel: &crate::CancelToken,
    ) -> io::Result<Shelf> {
        let changes = std::mem::take(
            &mut *self
                .pending
                .lock()
                .map_err(|_| io::Error::other("监听队列不可读"))?,
        );
        let paths = (!full && !changes.rescan).then_some(&changes.paths);
        let result = self
            .vault
            .update_cancellable(Some(old), paths, false, cancel);
        if result.is_err()
            && let Ok(mut pending) = self.pending.lock()
        {
            pending.rescan = true;
        }
        result
    }
}

/// 判定监听事件相对路径应忽略、增量入队还是升级全量重扫。
#[derive(Debug, PartialEq, Eq)]
enum WatchDecision {
    Ignore,
    Track,
    Rescan,
}

fn classify_watch_path(
    layout: &gitspace_domain::documents::Layout,
    rel: &std::path::Path,
    virt: &std::path::Path,
    is_dir: bool,
    is_project: bool,
    queue_full: bool,
) -> WatchDecision {
    if rel
        .components()
        .any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
        || layout.is_excluded_path(rel)
    {
        return WatchDecision::Ignore;
    }
    let matched = if is_project {
        layout.kind(virt) == Some(Kind::Project)
    } else {
        layout.kind(virt).is_some()
    };
    if matched && !queue_full {
        WatchDecision::Track
    } else if is_dir || queue_full {
        WatchDecision::Rescan
    } else {
        WatchDecision::Ignore
    }
}

/// 在不持锁、不访问磁盘 `stat` 的前提下，根据 `notify` 事件类型粗略判定是否涉及目录创建/删除。
fn event_is_dir_hint(kind: &notify::EventKind) -> bool {
    matches!(
        kind,
        notify::EventKind::Create(notify::event::CreateKind::Folder)
            | notify::EventKind::Remove(notify::event::RemoveKind::Folder)
    )
}

/// 将监听路径规范化以对齐 macOS `/var` ↔ `/private/var` 等软链前缀（失败时回退原路径）。
fn normalize_watch_root(path: &std::path::Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// 在不持 `events` 锁的前提下处理一批 `notify` 事件并分类决策，避免回调持锁阻塞或删文件误触发全量重扫。
fn process_watch_event(
    event: &Event,
    root: &std::path::Path,
    ws_root: &std::path::Path,
    extra_roots: &[(String, PathBuf)],
    layout: &gitspace_domain::documents::Layout,
    tracked_count: usize,
) -> (bool, Vec<PathBuf>) {
    if event.kind.is_access() {
        return (false, Vec::new());
    }
    if event.need_rescan() || event.paths.is_empty() {
        return (true, Vec::new());
    }
    let is_dir_hint = event_is_dir_hint(&event.kind);
    let mut tracked = Vec::new();
    let mut rescan = false;
    for path in &event.paths {
        if rescan {
            break;
        }
        let canon_opt = path.strip_prefix(root).ok().map(|r| (0u8, "", r));
        let hit = canon_opt
            .or_else(|| {
                extra_roots.iter().find_map(|(id, abs)| {
                    path.strip_prefix(abs).ok().map(|r| (1u8, id.as_str(), r))
                })
            })
            .or_else(|| path.strip_prefix(ws_root).ok().map(|r| (2u8, "", r)));
        let Some((bucket, extra_id, rel)) = hit else {
            rescan = true;
            break;
        };
        if bucket == 0 {
            if rel
                .components()
                .any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
                || layout.is_excluded_path(rel)
            {
                continue;
            }
            // 粘贴图片落盘 `assets/` 不影响文档索引，跳过避免无谓全库重扫。
            let is_asset_img = rel
                .components()
                .any(|c| c.as_os_str() == std::ffi::OsStr::new("assets"))
                && rel.extension().and_then(|s| s.to_str()).is_some_and(|e| {
                    matches!(
                        e.to_ascii_lowercase().as_str(),
                        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg"
                    )
                });
            if is_asset_img {
                continue;
            }
            match classify_watch_path(
                layout,
                rel,
                rel,
                is_dir_hint,
                false,
                tracked_count + tracked.len() >= 1024,
            ) {
                WatchDecision::Track => tracked.push(rel.to_owned()),
                WatchDecision::Rescan => rescan = true,
                WatchDecision::Ignore => {}
            }
        } else if bucket == 1 {
            if rel
                .components()
                .any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
                || layout.is_excluded_path(rel)
            {
                continue;
            }
            let virt = PathBuf::from(gitspace_domain::documents::EXTRA_PREFIX)
                .join(extra_id)
                .join(rel);
            match classify_watch_path(
                layout,
                rel,
                &virt,
                is_dir_hint,
                false,
                tracked_count + tracked.len() >= 1024,
            ) {
                WatchDecision::Track => tracked.push(virt),
                WatchDecision::Rescan => rescan = true,
                WatchDecision::Ignore => {}
            }
        } else {
            if !layout.show_project_docs {
                continue;
            }
            if rel
                .components()
                .any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
                || layout.is_excluded_path(rel)
                || rel.components().any(|c| {
                    c.as_os_str().to_str().is_some_and(|n| {
                        super::PROJECT_SKIP_DIRS
                            .iter()
                            .any(|s| s.eq_ignore_ascii_case(n))
                    })
                })
            {
                continue;
            }
            let virt = PathBuf::from(PROJECT_PREFIX).join(rel);
            // 仅显式目录创建/删除事件才触发目录级 Rescan；删除不存在普通文件返回 Ignore。
            match classify_watch_path(
                layout,
                rel,
                &virt,
                is_dir_hint,
                true,
                tracked_count + tracked.len() >= 1024,
            ) {
                WatchDecision::Track => tracked.push(virt),
                WatchDecision::Rescan => rescan = true,
                WatchDecision::Ignore => {}
            }
        }
    }
    (rescan, tracked)
}

impl LocalVault {
    /// 监听已确认文档根，并尽力监听工作区项目文档目录与已启用的额外目录（失败不降级主监听）。
    pub fn watch(&self) -> io::Result<DocumentWatch> {
        self.check()?;
        let pending = Arc::new(Mutex::new(Changes::default()));
        let event_seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let events = pending.clone();
        let seq_for_cb = event_seq.clone();
        let root = normalize_watch_root(self.root());
        let ws_root = normalize_watch_root(self.workspace_root());
        let ws_root_for_cb = ws_root.clone();
        let layout = self.layout().clone();
        let show_project_docs = layout.show_project_docs;
        let mut extra_roots: Vec<(String, PathBuf)> = Vec::new();
        for extra in &layout.extra_dirs {
            if extra.visible
                && let Ok((abs, _)) = self.resolve_extra_dir(&extra.id)
            {
                extra_roots.push((extra.id.clone(), normalize_watch_root(&abs)));
            }
        }
        let extra_roots_for_cb = extra_roots.clone();
        let root_for_cb = root.clone();
        let callback = move |event: notify::Result<Event>| {
            let Ok(event) = event else {
                if let Ok(mut changes) = events.lock() {
                    changes.rescan = true;
                }
                seq_for_cb.fetch_add(1, std::sync::atomic::Ordering::Release);
                return;
            };
            let tracked_hint = events.lock().map(|c| c.paths.len()).unwrap_or(0);
            let (rescan, tracked) = process_watch_event(
                &event,
                &root_for_cb,
                &ws_root_for_cb,
                &extra_roots_for_cb,
                &layout,
                tracked_hint,
            );
            if !rescan && tracked.is_empty() {
                return;
            }
            if let Ok(mut changes) = events.lock() {
                if rescan {
                    changes.rescan = true;
                    seq_for_cb.fetch_add(1, std::sync::atomic::Ordering::Release);
                } else {
                    let mut changed = false;
                    for p in tracked {
                        if changes.paths.insert(p) {
                            changed = true;
                        }
                    }
                    if changed {
                        seq_for_cb.fetch_add(1, std::sync::atomic::Ordering::Release);
                    }
                }
            }
        };
        let mut watcher =
            RecommendedWatcher::new(callback, Config::default().with_follow_symlinks(false))
                .map_err(io::Error::other)?;
        watcher
            .watch(&root, RecursiveMode::Recursive)
            .map_err(io::Error::other)?;
        if show_project_docs {
            // 收集工作区根与已登记子仓根，补齐子仓 README.md / AGENTS.md 与子仓 docs/ 实时监听。
            let mut project_bases: Vec<PathBuf> = vec![ws_root.clone()];
            if let Ok(profile) = self.registry.read(&self.entry) {
                for repo in profile.repositories {
                    let rel = repo.relative_path;
                    if rel != std::path::Path::new(".") && !rel.as_os_str().is_empty() {
                        let abs = ws_root.join(rel);
                        if abs.symlink_metadata().is_ok_and(|m| m.is_dir())
                            && !abs.starts_with(self.root())
                        {
                            project_bases.push(abs);
                        }
                    }
                }
            }
            for base in project_bases {
                let _ = watcher.watch(&base, RecursiveMode::NonRecursive);
                if let Ok(rd) = fs::read_dir(&base) {
                    for entry in rd.flatten() {
                        let os_name = entry.file_name();
                        if os_name.as_encoded_bytes().starts_with(b".") {
                            continue;
                        }
                        let Some(name) = os_name.to_str() else {
                            continue;
                        };
                        if let Ok(ty) = entry.file_type()
                            && !ty.is_symlink()
                            && ty.is_dir()
                            && self.layout().is_project_doc_dir(name)
                        {
                            let dir = entry.path();
                            if !dir.starts_with(self.root()) {
                                let _ = watcher.watch(&dir, RecursiveMode::Recursive);
                            }
                        }
                    }
                }
            }
        }
        for (_, abs) in extra_roots {
            let _ = watcher.watch(&abs, RecursiveMode::Recursive);
        }
        Ok(DocumentWatch {
            _watcher: watcher,
            pending,
            event_seq,
            vault: self.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{WatchDecision, classify_watch_path};
    use gitspace_domain::documents::Layout;
    use std::path::Path;

    #[test]
    fn classify_watch_path_ignores_excluded_dirs_and_unsupported_files() {
        let layout = Layout::default();
        assert_eq!(
            classify_watch_path(
                &layout,
                Path::new("node_modules/pkg/readme.md"),
                Path::new("node_modules/pkg/readme.md"),
                false,
                false,
                false,
            ),
            WatchDecision::Ignore
        );
        assert_eq!(
            classify_watch_path(
                &layout,
                Path::new("dist/bundle.js"),
                Path::new("dist/bundle.js"),
                false,
                false,
                false,
            ),
            WatchDecision::Ignore
        );
        assert_eq!(
            classify_watch_path(
                &layout,
                Path::new("知识/binary.dat"),
                Path::new("知识/binary.dat"),
                false,
                false,
                false,
            ),
            WatchDecision::Ignore
        );
        assert_eq!(
            classify_watch_path(
                &layout,
                Path::new("知识/note.md"),
                Path::new("知识/note.md"),
                false,
                false,
                false,
            ),
            WatchDecision::Track
        );
        assert_eq!(
            classify_watch_path(
                &layout,
                Path::new("知识/new_dir"),
                Path::new("知识/new_dir"),
                true,
                false,
                false,
            ),
            WatchDecision::Rescan
        );
    }

    #[test]
    fn process_watch_event_does_not_rescan_when_project_file_removed() {
        use super::process_watch_event;
        use notify::{
            Event, EventKind,
            event::{RemoveKind, RenameMode},
        };
        use std::path::PathBuf;

        let layout = Layout::default();
        let ws_root = PathBuf::from("/tmp/demo-ws");
        let root = ws_root.join(".gitspace-vault");
        let ev_rm_file =
            Event::new(EventKind::Remove(RemoveKind::File)).add_path(ws_root.join("Cargo.lock"));
        let (rescan, tracked) = process_watch_event(&ev_rm_file, &root, &ws_root, &[], &layout, 0);
        assert!(!rescan);
        assert!(tracked.is_empty());

        let ev_rm_any = Event::new(EventKind::Modify(notify::event::ModifyKind::Name(
            RenameMode::Any,
        )))
        .add_path(ws_root.join("temp.txt"));
        let (rescan2, tracked2) = process_watch_event(&ev_rm_any, &root, &ws_root, &[], &layout, 0);
        assert!(!rescan2);
        assert!(tracked2.is_empty());

        let ev_rm_dir =
            Event::new(EventKind::Remove(RemoveKind::Folder)).add_path(ws_root.join("docs"));
        let (rescan3, _) = process_watch_event(&ev_rm_dir, &root, &ws_root, &[], &layout, 0);
        assert!(rescan3);
    }
}
