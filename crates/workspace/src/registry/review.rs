//! 审阅的受管文件、原生 Git 索引与批注回读。旧快照和暂存保护不使用可删除索引保存。

mod notes;
mod stage;
use super::{LocalRegistry, read_json, read_regular, write_json};
use crate::{LocalVault, LocalWorkspace, VaultStatus};
use gitspace_application::{
    documents::{DocumentStore, Page},
    history::HistoryReader,
    policy::Fingerprint,
    review::{Approval, Book, Facts, Note, ReviewPort, Sides, Stamp},
    trees::TreePort,
};
use gitspace_domain::{
    history::{Change, ConflictView, History, Oid, Side, work_path},
    trees::{Binding, Task},
};
use gitspace_git::{history, review as git};
use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use uuid::Uuid;

/// 仅在当前审阅可见期间订阅。通知只置脏标记，真正写入还须重读全部输入。
pub struct ReviewWatch {
    _watcher: RecommendedWatcher,
    changed: Arc<AtomicBool>,
}

impl ReviewWatch {
    /// 失效后保留警告，直到用户主动重读。
    pub fn changed(&self) -> bool {
        self.changed.load(Ordering::Acquire)
    }
}

/// 仓内可见内容。符号链接只核对链接本身，不能沿它读取其他树。
pub(crate) fn working(root: &Path, path: &Path) -> io::Result<(Vec<u8>, bool)> {
    if !work_path(path) {
        return Err(io::Error::other("文件路径越过工作树"));
    }
    let full = root.join(path);
    let parent = full
        .parent()
        .ok_or_else(|| io::Error::other("缺少父路径"))?;
    for p in parent.ancestors().take_while(|p| *p != root) {
        match p.symlink_metadata() {
            Ok(m)
                if m.is_dir()
                    && matches!(p.join(".git").symlink_metadata(),Err(e) if e.kind()==io::ErrorKind::NotFound) =>
                {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            _ => return Err(io::Error::other("文件父路径包含嵌套仓或重定向")),
        }
    }
    match full.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((vec![], false)),
        Err(e) => Err(e),
        Ok(m) if m.is_symlink() => Ok((
            fs::read_link(&full)?
                .as_os_str()
                .as_encoded_bytes()
                .to_vec(),
            false,
        )),
        Ok(m) if m.is_file() && full.canonicalize()? == full => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if m.nlink() != 1 {
                    return Err(io::Error::other("拒绝读取有其他硬链接的文件"));
                }
            }
            Ok((read_regular(&full, 16 * 1024 * 1024)?, true))
        }
        _ => Err(io::Error::other("文件类型不允许审阅")),
    }
}

/// 指纹还包括文件权限和是否缺失，空文件与删除不能共享审批。
pub(super) fn work_stamp(root: &Path, changes: &[Change]) -> io::Result<Fingerprint> {
    let mut stamps = vec![];
    let files = changes
        .iter()
        .flat_map(|c| std::iter::once(&c.path).chain(&c.previous))
        .collect::<BTreeSet<_>>();
    for path in files {
        let (bytes, normal) = working(root, path)?;
        let mode = match root.join(path).symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
            Ok(m) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    Some(m.mode())
                }
                #[cfg(not(unix))]
                Some(u32::from(m.permissions().readonly()))
            }
        };
        stamps.push((path, mode, normal, Fingerprint::bytes(&bytes)));
    }
    Fingerprint::of(&stamps)
}

impl LocalWorkspace {
    /// 任务审阅和单仓差异共用原始两侧、索引及工作文件检查，行号不会依赖补丁头。
    pub fn checkout_sides(
        &self,
        checkout: &gitspace_domain::CheckoutIdentity,
        head: Option<&Oid>,
        c: &Change,
    ) -> io::Result<Sides> {
        self.check_cancelled()?;
        let root = self.checkout_root(checkout)?;
        Self::check_preview_path(&root, c)?;
        self.read_sides(checkout, head, c)
    }

    /// 任务审阅保留既有文件上限，单仓预览须先核对自己的未跟踪路径约束。
    fn read_sides(
        &self,
        checkout: &gitspace_domain::CheckoutIdentity,
        head: Option<&Oid>,
        c: &Change,
    ) -> io::Result<Sides> {
        let root = self.checkout_root(checkout)?;
        let old = c.previous.as_ref().unwrap_or(&c.path);
        let from = |file: &Path, oid: Option<&Oid>| -> io::Result<(Vec<u8>, bool)> {
            match git::blob(&root, file, oid)? {
                Some(entry) => Ok((
                    git::content(&root, &entry)?,
                    matches!(entry.mode.as_str(), "100644" | "100755"),
                )),
                None => Ok((vec![], false)),
            }
        };
        let empty = || (vec![], false);
        let (left, right) = match &c.side {
            Side::New => (empty(), working(&root, &c.path)?),
            Side::Working => (from(old, None)?, working(&root, &c.path)?),
            Side::Index => (
                match head {
                    Some(id) => from(old, Some(id))?,
                    None => empty(),
                },
                from(&c.path, None)?,
            ),
            Side::Commit { parent, oid } => (
                if let Some(parent) = parent {
                    from(old, Some(parent))?
                } else {
                    empty()
                },
                from(&c.path, Some(oid))?,
            ),
            Side::Conflict => (empty(), working(&root, &c.path)?),
        };
        let fallback = if c.side == Side::Conflict
            || left.0 == right.0
            || left.0.contains(&0)
            || right.0.contains(&0)
        {
            String::from_utf8_lossy(&self.diff(checkout, c)?)
                .chars()
                .take(4096)
                .collect()
        } else {
            format!(
                "原始字节 {} → {} · 文件不可安全切分时只核对整项",
                left.0.len(),
                right.0.len()
            )
        };
        let ordinary =
            c.side == Side::Working && left.1 && right.1 && git::unconverted(&root, &c.path)?;
        if self.checkout_root(checkout)? != root {
            return Err(io::Error::other("检出位置已变化"));
        }
        Ok(Sides {
            left: left.0,
            right: right.0,
            ordinary,
            fallback,
        })
    }

    /// 只读未合并索引。切换比较侧时前后复核版本，选择任一侧都不会改写冲突文件。
    pub fn conflict_sides(&self, h: &History, c: &Change, view: ConflictView) -> io::Result<Sides> {
        self.check_cancelled()?;
        if c.side != Side::Conflict || !h.status.changes.contains(c) {
            return Err(io::Error::other("冲突文件与当前检出不符"));
        }
        let root = self.checkout_root(&h.checkout)?;
        let entries = git::unmerged(&root, &c.path)?;
        let read = |stage: usize| match &entries[stage - 1] {
            Some(blob) => git::content(&root, blob),
            None => Ok(vec![]),
        };
        let (a, b) = view.stages();
        let left = read(a)?;
        let right = match b {
            Some(i) => read(i)?,
            None => working(&root, &c.path)?.0,
        };
        if self.checkout_root(&h.checkout)? != root || git::unmerged(&root, &c.path)? != entries {
            return Err(io::Error::other("冲突版本已改变，请刷新"));
        }
        let describe = |stage: usize| {
            entries[stage - 1]
                .as_ref()
                .map(|e| format!("{}   {}", e.mode, e.oid.short()))
                .unwrap_or_else(|| "无此版本".into())
        };
        let fallback = format!(
            "{} → {}   ·   {} → {} 字节",
            describe(a),
            b.map(describe).unwrap_or_else(|| "工作文件".into()),
            left.len(),
            right.len()
        );
        Ok(Sides {
            left,
            right,
            ordinary: false,
            fallback,
        })
    }

    /// 只对已核实的检出订阅工作目录和独立管理目录。
    pub fn watch_review(&self, tree: &Binding) -> io::Result<ReviewWatch> {
        let root = self.checkout_root(&tree.checkout)?;
        let changed = Arc::new(AtomicBool::new(false));
        let mark = changed.clone();
        let git = tree.checkout.git_dir.clone();
        let observed = git.clone();
        let mut watcher = RecommendedWatcher::new(
            move |result: notify::Result<notify::Event>| {
                if result.is_ok_and(|event| {
                    event.kind.is_access()
                        || !event.paths.is_empty()
                            && event.paths.iter().all(|p| {
                                p.starts_with(&observed)
                                    && p.file_name().is_some_and(|n| n != "index" && n != "HEAD")
                            })
                }) {
                    return;
                }
                mark.store(true, Ordering::Release)
            },
            Config::default().with_follow_symlinks(false),
        )
        .map_err(io::Error::other)?;
        watcher
            .watch(&root, RecursiveMode::Recursive)
            .map_err(io::Error::other)?;
        watcher
            .watch(&git, RecursiveMode::NonRecursive)
            .map_err(io::Error::other)?;
        Ok(ReviewWatch {
            _watcher: watcher,
            changed,
        })
    }

    /// 文件名以工作区、轮次、立项号和物理仓摘要隔离。
    pub(super) fn review_path(&self, task: &Task) -> io::Result<PathBuf> {
        Ok(self
            .registry
            .folder(task.key.workspace)
            .join(format!("review-{}.json", Fingerprint::of(task)?.0)))
    }

    /// 重用文档根的布局和身份校验。
    pub(super) fn review_vault(&self, page: &Page) -> io::Result<LocalVault> {
        let entry = self.catalog.find(page.document.key.workspace)?;
        match self.registry.inspect_vault(entry)? {
            VaultStatus::Ready(vault) => Ok(vault),
            _ => Err(io::Error::other("批注文档根不可用")),
        }
    }

    /// 当前版本的所有侧。持有索引锁时仍可比对输入，无需释放锁让另一写者插入。
    fn evidence(
        &self,
        tree: &Binding,
        policy: &Fingerprint,
    ) -> io::Result<(Stamp, Vec<Change>, Option<String>)> {
        let root = self.checkout_root(&tree.checkout)?;
        let head = gitspace_git::trees::resolve(&root, &tree.branch)?;
        let git_dir = &tree.checkout.git_dir;
        let raw = read_regular(&git_dir.join("index"), 64 * 1024 * 1024)?;
        let index = Fingerprint::of(&(
            Fingerprint::bytes(&raw),
            Fingerprint::bytes(&git::entries(&root, None)?),
        ))?;
        let status = history::read_status(&root, git_dir)?;
        let work = work_stamp(&root, &status.changes)?;
        let mut changes = status.changes;
        if head != tree.base {
            changes.extend(history::range(
                &root,
                Side::Commit {
                    parent: Some(tree.base.clone()),
                    oid: head.clone(),
                },
            )?)
        }
        if head != gitspace_git::trees::resolve(&root, &tree.branch)?
            || read_regular(&git_dir.join("index"), 64 * 1024 * 1024)? != raw
        {
            return Err(io::Error::other("审阅期间提交或索引变化，请重新加载"));
        }
        Ok((
            Stamp {
                head,
                index,
                work,
                policy: policy.clone(),
            },
            changes,
            status.operation,
        ))
    }
}

impl ReviewPort for LocalWorkspace {
    /// 取得已绑定索引的规范条目，不能把缓存时间戳当作代码变动。
    fn semantic_index(&self, tree: &Binding) -> io::Result<Fingerprint> {
        let root = self.checkout_root(&tree.checkout)?;
        git::entries(&root, None).map(|v| Fingerprint::bytes(&v))
    }
    /// 只比较同一物理仓的其他受管任务，旧版或其他工作区不参与重叠提示。
    fn facts(&self, tree: &Binding, policy: &Fingerprint) -> io::Result<Facts> {
        let task = tree
            .owner
            .as_ref()
            .ok_or_else(|| io::Error::other("固定模板不能进入任务审阅"))?;
        let (stamp, changes, operation) = self.evidence(tree, policy)?;
        let mut overlap = vec![];
        let paths = changes.iter().map(|c| &c.path).collect::<BTreeSet<_>>();
        for peer in self.journal(&task.primary)?.bindings {
            if peer.receipt == tree.receipt {
                continue;
            }
            let Some(other) = &peer.owner else { continue };
            let Ok(root) = self.checkout_root(&peer.checkout) else {
                continue;
            };
            if let Ok(status) = history::read_status(&root, &peer.checkout.git_dir) {
                for c in status.changes.iter().filter(|c| paths.contains(&c.path)) {
                    overlap.push(format!(
                        "{} 第 {} 轮 · {}",
                        other.key.id,
                        other.round,
                        c.path.display()
                    ))
                }
            }
        }
        overlap.sort();
        overlap.dedup();
        Ok(Facts {
            stamp,
            changes,
            operation,
            overlap,
        })
    }

    /// 从对应 blob 和实际文件生成两侧内容。改名只在左侧使用旧路径。
    fn sides(&self, tree: &Binding, c: &Change) -> io::Result<Sides> {
        let root = self.checkout_root(&tree.checkout)?;
        let head = if c.side == Side::Index {
            Some(gitspace_git::trees::resolve(&root, &tree.branch)?)
        } else {
            None
        };
        self.read_sides(&tree.checkout, head.as_ref(), c)
    }

    /// 记录属于本仓本轮，不随索引重建删除。
    fn book(&self, task: &Task) -> io::Result<Book> {
        if self.catalog.active != Some(task.key.workspace) {
            return Err(io::Error::other("错误的审阅上下文"));
        }
        match read_json(&self.review_path(task)?) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Book::default()),
            result => result,
        }
    }

    /// 只有单独验证过原文才能从批注文档恢复核销记录。
    fn notes(&self, page: &Page) -> io::Result<Vec<Note>> {
        self.review_vault(page)?.review_notes(page)
    }

    /// 缺失的旧前像仅导致回退全量复审。
    fn snapshot(&self, task: &Task, id: Uuid) -> io::Result<Option<Vec<u8>>> {
        if self.catalog.active != Some(task.key.workspace) {
            return Err(io::Error::other("错误的快照归属"));
        }
        let path = notes::snapshot_path(&self.registry, task, id)?;
        match read_regular(&path, 1024 * 1024) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            result => result.map(Some),
        }
    }

    /// 独占登记和仓。先复查版本，再独立处理索引、批注及审批。
    fn apply_review(&self, approved: Approval<'_>) -> io::Result<()> {
        let r = approved.review();
        let _guard = self.registry.lock_registry()?;
        let _repo = self.repo_lock(&r.tree.checkout)?;
        let mut update = approved.recheck(self)?;
        let file = self.review_path(&r.task)?;
        if let Some(contents) = update.stage {
            let selected = r
                .current
                .as_ref()
                .ok_or_else(|| io::Error::other("缺少暂存目标"))?;
            let old_changes = &r.facts.changes;
            let original = update.book.accepted.clone();
            // 即使索引交换后进程立即中断，也只能回到复审，不能沿用旧批准。
            update.book.accepted.clear();
            write_json(&file, &update.book, true)?;
            let expected = self.stage_index(
                &r.tree,
                &r.facts.stamp,
                old_changes,
                selected,
                contents.as_deref(),
            )?;
            let (stamp, changes, _) = self.evidence(&r.tree, &r.facts.stamp.policy)?;
            if stamp.index != expected || stamp.head != r.facts.stamp.head {
                return Err(io::Error::other(
                    "暂存后索引或 HEAD 再次变化，旧批准已清除，请复审",
                ));
            }
            update.book.bind(&stamp, &changes);
            update.book.accepted = original
                .into_iter()
                .filter(|c| c.path != selected.path && changes.contains(c))
                .collect();
        }
        if let Some(notes) = update.notes {
            let vault = self.review_vault(approved.page())?;
            if let Some((id, bytes)) = update.snapshot {
                notes::save_snapshot(&self.registry, &r.task, id, &bytes)?;
            }
            vault.save_review(approved.page(), &r.notes, &notes)?;
        }
        write_json(&file, &update.book, true)?;
        if self.book(&r.task)? != update.book {
            return Err(io::Error::other("审阅凭据回读不一致，请复审"));
        }
        Ok(())
    }
}
