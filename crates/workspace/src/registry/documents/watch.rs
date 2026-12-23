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
    vault: LocalVault,
}

impl DocumentWatch {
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

impl LocalVault {
    /// 监听已确认文档根，并尽力监听工作区项目文档目录与已启用的额外目录（失败不降级主监听）。
    pub fn watch(&self) -> io::Result<DocumentWatch> {
        self.check()?;
        let pending = Arc::new(Mutex::new(Changes::default()));
        let events = pending.clone();
        let root = self.root().to_path_buf();
        let ws_root = self.workspace_root().to_path_buf();
        let ws_root_for_cb = ws_root.clone();
        let layout = self.layout().clone();
        let show_project_docs = layout.show_project_docs;
        let mut extra_roots: Vec<(String, PathBuf)> = Vec::new();
        for extra in &layout.extra_dirs {
            if extra.visible
                && let Ok((abs, _)) = self.resolve_extra_dir(&extra.id)
            {
                extra_roots.push((extra.id.clone(), abs));
            }
        }
        let extra_roots_for_cb = extra_roots.clone();
        let callback = move |event: notify::Result<Event>| {
            let Ok(mut changes) = events.lock() else {
                return;
            };
            let Ok(event) = event else {
                changes.rescan = true;
                return;
            };
            if event.kind.is_access() {
                return;
            }
            if event.need_rescan() || event.paths.is_empty() {
                changes.rescan = true;
            }
            for path in event.paths {
                if changes.rescan {
                    break;
                }
                if let Ok(relative) = path.strip_prefix(&root) {
                    if relative
                        .components()
                        .any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
                    {
                        continue;
                    }
                    // 粘贴图片落盘 `assets/` 不影响文档索引，跳过避免无谓全库重扫。
                    let is_asset_img = relative
                        .components()
                        .any(|c| c.as_os_str() == std::ffi::OsStr::new("assets"))
                        && relative
                            .extension()
                            .and_then(|s| s.to_str())
                            .is_some_and(|e| {
                                matches!(
                                    e.to_ascii_lowercase().as_str(),
                                    "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg"
                                )
                            });
                    if is_asset_img {
                        continue;
                    }
                    if layout.kind(relative).is_some() && changes.paths.len() < 1024 {
                        changes.paths.insert(relative.to_owned());
                    } else {
                        // 目录的删除或改名会同时影响后代，必须重新核对 ID。
                        changes.rescan = true;
                    }
                } else if let Some((id, extra_rel)) = extra_roots_for_cb
                    .iter()
                    .find_map(|(id, abs)| path.strip_prefix(abs).ok().map(|r| (id, r)))
                {
                    if extra_rel
                        .components()
                        .any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
                    {
                        continue;
                    }
                    let virt = PathBuf::from(gitspace_domain::documents::EXTRA_PREFIX)
                        .join(id)
                        .join(extra_rel);
                    if layout.kind(&virt).is_some() && changes.paths.len() < 1024 {
                        changes.paths.insert(virt);
                    } else {
                        changes.rescan = true;
                    }
                } else if let Ok(ws_rel) = path.strip_prefix(&ws_root_for_cb) {
                    if !layout.show_project_docs {
                        continue;
                    }
                    if ws_rel
                        .components()
                        .any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
                        || layout.is_excluded_path(ws_rel)
                        || ws_rel.components().any(|c| {
                            c.as_os_str().to_str().is_some_and(|n| {
                                super::PROJECT_SKIP_DIRS
                                    .iter()
                                    .any(|s| s.eq_ignore_ascii_case(n))
                            })
                        })
                    {
                        continue;
                    }
                    let virt = PathBuf::from(PROJECT_PREFIX).join(ws_rel);
                    if layout.kind(&virt) == Some(Kind::Project) && changes.paths.len() < 1024 {
                        changes.paths.insert(virt);
                    } else if path.symlink_metadata().map(|m| m.is_dir()).unwrap_or(true)
                        || changes.paths.len() >= 1024
                    {
                        // 目录创建/改名/删除或批事件超限触发全量重扫，避免残留幽灵项目文档。
                        changes.rescan = true;
                    }
                } else {
                    changes.rescan = true;
                    break;
                }
            }
        };
        let mut watcher =
            RecommendedWatcher::new(callback, Config::default().with_follow_symlinks(false))
                .map_err(io::Error::other)?;
        watcher
            .watch(self.root(), RecursiveMode::Recursive)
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
            vault: self.clone(),
        })
    }
}
