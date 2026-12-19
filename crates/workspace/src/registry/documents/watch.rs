//! 文件事件只标记本区路径。后台合并刷新，不在通知回调中读写文件或索引。

use super::{Arc, BTreeSet, LocalVault, PathBuf, Shelf, io};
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
        let changes = std::mem::take(
            &mut *self
                .pending
                .lock()
                .map_err(|_| io::Error::other("监听队列不可读"))?,
        );
        let paths = (!full && !changes.rescan).then_some(&changes.paths);
        let result = self.vault.update(Some(old), paths, false);
        if result.is_err()
            && let Ok(mut pending) = self.pending.lock()
        {
            pending.rescan = true;
        }
        result
    }
}

impl LocalVault {
    /// 只监听本次已确认的新根，忽略读取事件，不跟随目录软链。
    pub fn watch(&self) -> io::Result<DocumentWatch> {
        self.check()?;
        let pending = Arc::new(Mutex::new(Changes::default()));
        let events = pending.clone();
        let root = self.root().to_path_buf();
        let layout = self.layout().clone();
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
                let Ok(relative) = path.strip_prefix(&root) else {
                    changes.rescan = true;
                    break;
                };
                if relative
                    .file_name()
                    .is_some_and(|s| s.as_encoded_bytes().starts_with(b"."))
                {
                    continue;
                }
                if layout.kind(relative).is_some() && changes.paths.len() < 1024 {
                    changes.paths.insert(relative.to_owned());
                } else {
                    // 目录的删除或改名会同时影响后代，必须重新核对 ID。
                    changes.rescan = true;
                }
            }
        };
        let mut watcher =
            RecommendedWatcher::new(callback, Config::default().with_follow_symlinks(false))
                .map_err(io::Error::other)?;
        watcher
            .watch(self.root(), RecursiveMode::Recursive)
            .map_err(io::Error::other)?;
        Ok(DocumentWatch {
            _watcher: watcher,
            pending,
            vault: self.clone(),
        })
    }
}
