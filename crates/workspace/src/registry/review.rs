//! 审阅的受管文件、原生 Git 索引与批注回读。旧快照和暂存保护不使用可删除索引保存。

mod notes;
mod stage;
use super::{LocalRegistry, read_json, read_regular, write_json};
use crate::{LocalVault, LocalWorkspace, VaultStatus, identity};
use gitspace_application::{
    Registry,
    documents::{DocumentStore, Page},
    history::HistoryReader,
    policy::Fingerprint,
    review::{Approval, Book, Facts, Note, ReviewPort, Sides, Stamp},
    trees::TreePort,
};
use gitspace_domain::{
    CheckoutIdentity,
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

/// 受管需求任务树与官方文档库页面的匹配上下文。
struct ManagedReviewContext {
    primary_name: String,
    binding: Binding,
    task: Task,
    page: Arc<Page>,
}

impl LocalWorkspace {
    /// 任务审阅和单仓差异共用原始两侧、索引及工作文件检查，行号不会依赖补丁头。
    pub fn checkout_sides(
        &self,
        checkout: &CheckoutIdentity,
        head: Option<&Oid>,
        c: &Change,
    ) -> io::Result<Sides> {
        self.check_cancelled()?;
        let root = self.checkout_root(checkout)?;
        Self::check_preview_path(&root, c)?;
        self.read_sides_at(&root, checkout, head, c)
    }

    /// 在已核验的 `root` 上批量读取两侧内容（`cat-file --batch` 跳过 >2 MiB 大对象），尾部使用零子进程身份复核。
    fn read_sides_at(
        &self,
        root: &Path,
        checkout: &gitspace_domain::CheckoutIdentity,
        head: Option<&Oid>,
        c: &Change,
    ) -> io::Result<Sides> {
        const MAX_COMPARE_BLOB: u64 = 2 * 1024 * 1024;
        let before_git_dir = identity(&checkout.git_dir)?;
        let old = c.previous.as_ref().unwrap_or(&c.path);
        let cancel = Some(&self.cancel);
        let meta_for = |file: &Path, oid: Option<&Oid>| -> io::Result<Option<git::Blob>> {
            git::blob_cancellable(root, file, oid, cancel)
        };
        let mut left_meta: Option<git::Blob> = None;
        let mut right_meta: Option<git::Blob> = None;
        let mut left_work: Option<(Vec<u8>, bool)> = None;
        let mut right_work: Option<(Vec<u8>, bool)> = None;
        match &c.side {
            Side::New => {
                left_work = Some((vec![], false));
                right_work = Some(working(root, &c.path)?);
            }
            Side::Working => {
                left_meta = meta_for(old, None)?;
                right_work = Some(working(root, &c.path)?);
            }
            Side::Index => {
                left_meta = match head {
                    Some(id) => meta_for(old, Some(id))?,
                    None => None,
                };
                right_meta = meta_for(&c.path, None)?;
            }
            Side::Commit { parent, oid } => {
                left_meta = match parent {
                    Some(parent) => meta_for(old, Some(parent))?,
                    None => None,
                };
                right_meta = meta_for(&c.path, Some(oid))?;
            }
            Side::Conflict => {
                left_work = Some((vec![], false));
                right_work = Some(working(root, &c.path)?);
            }
            Side::TreeToWorking { .. } => {
                return Err(io::Error::other("检查点到工作区差异请通过影子库适配器读取"));
            }
        }
        let mut batch_oids: Vec<&Oid> = Vec::new();
        let left_slot = left_meta.as_ref().map(|b| {
            let idx = batch_oids.len();
            batch_oids.push(&b.oid);
            idx
        });
        let right_slot = right_meta.as_ref().map(|b| {
            let idx = batch_oids.len();
            batch_oids.push(&b.oid);
            idx
        });
        let batch_data = if batch_oids.is_empty() {
            Vec::new()
        } else {
            git::read_blobs_batch(root, &batch_oids, MAX_COMPARE_BLOB, cancel)?
        };
        let unpack = |meta: Option<git::Blob>,
                      slot: Option<usize>,
                      work: Option<(Vec<u8>, bool)>|
         -> (Vec<u8>, bool, bool) {
            if let Some((bytes, normal)) = work {
                return (bytes, normal, false);
            }
            match (meta, slot) {
                (Some(b), Some(idx)) => {
                    let normal = matches!(b.mode.as_str(), "100644" | "100755");
                    match batch_data.get(idx).and_then(|v| v.clone()) {
                        Some(bytes) => (bytes, normal, false),
                        None => (vec![], false, true),
                    }
                }
                _ => (vec![], false, false),
            }
        };
        let (left_bytes, left_normal, left_oversize) = unpack(left_meta, left_slot, left_work);
        let (right_bytes, right_normal, right_oversize) =
            unpack(right_meta, right_slot, right_work);
        let fallback = if c.side == Side::Conflict
            || (!left_oversize && !right_oversize && left_bytes == right_bytes)
            || left_bytes.contains(&0)
            || right_bytes.contains(&0)
        {
            String::from_utf8_lossy(&self.diff(checkout, c)?)
                .chars()
                .take(4096)
                .collect()
        } else if left_oversize || right_oversize {
            "对象超过 2 MiB · 请基于 Git 统一补丁核对".to_owned()
        } else {
            format!(
                "原始字节 {} → {} · 文件不可安全切分时只核对整项",
                left_bytes.len(),
                right_bytes.len()
            )
        };
        let ordinary = match c.side {
            Side::Working => {
                left_normal
                    && right_normal
                    && !left_oversize
                    && !right_oversize
                    && git::unconverted_cancellable(root, &c.path, cancel)?
            }
            Side::Index => left_normal && right_normal && !left_oversize && !right_oversize,
            _ => false,
        };
        if root.canonicalize()? != root || identity(&checkout.git_dir)? != before_git_dir {
            return Err(io::Error::other("检出位置已变化"));
        }
        Ok(Sides {
            left: left_bytes,
            right: right_bytes,
            ordinary,
            fallback,
        })
    }

    /// 只读未合并索引。切换比较侧时前后复核版本，选择任一侧都不会改写冲突文件。
    pub fn conflict_sides(&self, h: &History, c: &Change, view: ConflictView) -> io::Result<Sides> {
        const MAX_COMPARE_BLOB: u64 = 2 * 1024 * 1024;
        self.check_cancelled()?;
        if c.side != Side::Conflict || !h.status.changes.contains(c) {
            return Err(io::Error::other("冲突文件与当前检出不符"));
        }
        let root = self.checkout_root(&h.checkout)?;
        let before_git_dir = identity(&h.checkout.git_dir)?;
        let cancel = Some(&self.cancel);
        let entries = git::unmerged_cancellable(&root, &c.path, cancel)?;
        let (a, b) = view.stages();
        let mut batch_oids: Vec<&Oid> = Vec::new();
        let slot_a = entries[a - 1].as_ref().map(|blob| {
            let idx = batch_oids.len();
            batch_oids.push(&blob.oid);
            idx
        });
        let slot_b = b.and_then(|stage| entries[stage - 1].as_ref()).map(|blob| {
            let idx = batch_oids.len();
            batch_oids.push(&blob.oid);
            idx
        });
        let batch_data = if batch_oids.is_empty() {
            Vec::new()
        } else {
            git::read_blobs_batch(&root, &batch_oids, MAX_COMPARE_BLOB, cancel)?
        };
        let left_oversize =
            slot_a.is_some_and(|idx| batch_data.get(idx).and_then(|v| v.as_ref()).is_none());
        let right_oversize =
            slot_b.is_some_and(|idx| batch_data.get(idx).and_then(|v| v.as_ref()).is_none());
        let left = match slot_a {
            Some(idx) => batch_data
                .get(idx)
                .and_then(|v| v.clone())
                .unwrap_or_default(),
            None => vec![],
        };
        let right = match b {
            Some(_) => match slot_b {
                Some(idx) => batch_data
                    .get(idx)
                    .and_then(|v| v.clone())
                    .unwrap_or_default(),
                None => vec![],
            },
            None => working(&root, &c.path)?.0,
        };
        if root.canonicalize()? != root
            || identity(&h.checkout.git_dir)? != before_git_dir
            || git::unmerged_cancellable(&root, &c.path, cancel)? != entries
        {
            return Err(io::Error::other("冲突版本已改变，请刷新"));
        }
        let describe = |stage: usize| {
            entries[stage - 1]
                .as_ref()
                .map(|e| format!("{}   {}", e.mode, e.oid.short()))
                .unwrap_or_else(|| "无此版本".into())
        };
        let mut fallback = format!(
            "{} → {}   ·   {} → {} 字节",
            describe(a),
            b.map(describe).unwrap_or_else(|| "工作文件".into()),
            left.len(),
            right.len()
        );
        let (left, right) = if left_oversize || right_oversize {
            fallback.push_str("（含超过 2 MiB 的大文件版本，已跳过逐行对比）");
            (vec![], vec![])
        } else {
            (left, right)
        };
        Ok(Sides {
            left,
            right,
            ordinary: false,
            fallback,
        })
    }

    /// 在受管需求任务树下查找当前检出对应的需求文档与主仓上下文（独立检出返回 `Ok(None)`）。
    fn resolve_managed_review_context(
        &self,
        checkout: &CheckoutIdentity,
    ) -> io::Result<Option<ManagedReviewContext>> {
        self.resolve_managed_review_context_inner(checkout, false)
    }

    fn resolve_managed_review_context_inner(
        &self,
        checkout: &CheckoutIdentity,
        locked: bool,
    ) -> io::Result<Option<ManagedReviewContext>> {
        if self.catalog.active != Some(checkout.repo.workspace) {
            return Ok(None);
        }
        let entry = self.catalog.find(checkout.repo.workspace)?;
        let profile = self.registry.read(entry)?;
        let Some(primary_co) = profile
            .repositories
            .into_iter()
            .find(|r| r.repo == checkout.repo)
        else {
            return Ok(None);
        };
        let Some(primary_name) = primary_co.relative_path.to_str().map(ToOwned::to_owned) else {
            return Ok(None);
        };
        let journal = self.journal(&primary_co)?;
        let co_git_canon = super::actions::canonical_git_dir(&checkout.git_dir);
        let Some(binding) = journal
            .bindings
            .into_iter()
            .find(|b| super::actions::canonical_git_dir(&b.checkout.git_dir) == co_git_canon)
        else {
            return Ok(None);
        };
        let Some(task) = binding.owner.clone() else {
            return Ok(None);
        };
        let vault_status = if locked {
            self.registry.inspect_vault_locked(entry)?
        } else {
            self.registry.inspect_vault(entry)?
        };
        let VaultStatus::Ready(vault) = vault_status else {
            return Ok(None);
        };
        let fast_page = vault
            .resolve_requirement_dir(&task.key.id)
            .ok()
            .and_then(|dir| {
                let root_canon = vault.root().canonicalize().ok()?;
                let doc_path = dir.join(&vault.layout().primary);
                let rel = doc_path.strip_prefix(&root_canon).ok()?.to_path_buf();
                let raw = super::read_regular(&doc_path, 4 * 1024 * 1024).ok()?;
                let text = String::from_utf8(raw).ok()?;
                let parsed = gitspace_application::documents::Page::parse(
                    entry.key,
                    vault.layout(),
                    rel,
                    text.into(),
                )
                .ok()?;
                (parsed.document.key == task.key).then(|| Arc::new(parsed))
            });
        let page = if let Some(p) = fast_page {
            p
        } else {
            let shelf = vault.refresh(None, false)?;
            let Some(page) = shelf.library.pages.get(&task.key.id).cloned() else {
                return Ok(None);
            };
            if page.document.key != task.key {
                return Ok(None);
            }
            page
        };
        Ok(Some(ManagedReviewContext {
            primary_name,
            binding,
            task,
            page,
        }))
    }

    /// 若当前检出为受管需求任务树，返回需求 ID 及本轮官方 `review-notes.md` 批注列表。
    pub fn list_checkout_review_notes(
        &self,
        checkout: &CheckoutIdentity,
    ) -> io::Result<Option<(String, Vec<Note>)>> {
        let Some(ctx) = self.resolve_managed_review_context(checkout)? else {
            return Ok(None);
        };
        let all = <Self as ReviewPort>::notes(self, &ctx.page)?;
        let scoped = all
            .into_iter()
            .filter(|n| n.binding == ctx.binding.receipt && n.round == ctx.task.round)
            .collect();
        Ok(Some((ctx.task.key.id, scoped)))
    }

    /// 在受管需求任务树内将行级批注同步写入官方 `review-notes.md`（非受管树返回 `Ok(None)`）。
    pub fn sync_checkout_review_note(
        &self,
        checkout: &CheckoutIdentity,
        change: &Change,
        left: bool,
        line_no: usize,
        body: String,
    ) -> io::Result<Option<(String, Uuid)>> {
        let Some(ctx) = self.resolve_managed_review_context(checkout)? else {
            return Ok(None);
        };
        let review = gitspace_application::review::open(
            self,
            ctx.page.clone(),
            &ctx.primary_name,
            Some(change),
            None,
        )?;
        let line_idx = review
            .lines
            .as_ref()
            .and_then(|cmp| {
                cmp.0.iter().position(|line| {
                    if left {
                        line.old == Some(line_no)
                    } else {
                        line.new == Some(line_no)
                    }
                })
            })
            .ok_or_else(|| io::Error::other("目标行在当前需求审阅差异中不可定位，未同步"))?;
        let before_ids: BTreeSet<Uuid> = <Self as ReviewPort>::notes(self, &ctx.page)?
            .into_iter()
            .map(|n| n.id)
            .collect();
        gitspace_application::review::confirm(
            self,
            &review,
            gitspace_application::review::Edit::Reject(line_idx, body),
        )?;
        let new_id = <Self as ReviewPort>::notes(self, &ctx.page)?
            .into_iter()
            .find(|n| !before_ids.contains(&n.id))
            .map(|n| n.id)
            .ok_or_else(|| io::Error::other("同步需求批注后未找到新建条目"))?;
        Ok(Some((ctx.task.key.id, new_id)))
    }

    /// 在受管需求任务树内将关联批注标记为已核销（非受管树返回 `Ok(false)`）。
    pub fn resolve_checkout_review_note(
        &self,
        checkout: &CheckoutIdentity,
        note_id: Uuid,
    ) -> io::Result<bool> {
        let Some(ctx) = self.resolve_managed_review_context(checkout)? else {
            return Ok(false);
        };
        let review = gitspace_application::review::open(
            self,
            ctx.page,
            &ctx.primary_name,
            None,
            Some(note_id),
        )?;
        gitspace_application::review::confirm(
            self,
            &review,
            gitspace_application::review::Edit::Resolve(note_id),
        )?;
        Ok(true)
    }

    /// 备份并重置被外部修改导致校验失败的 `review-notes.md`，返回备份文件路径（持工作区与物理仓锁）。
    pub fn recover_external_review_notes(
        &self,
        checkout: &CheckoutIdentity,
    ) -> io::Result<PathBuf> {
        let _guard = self.registry.lock_workspace(checkout.repo.workspace)?;
        let _repo = self.repo_lock(checkout)?;
        let ctx = self
            .resolve_managed_review_context_inner(checkout, true)?
            .ok_or_else(|| io::Error::other("当前检出不是受管需求任务树，无需重置审阅文档"))?;
        let vault = self.review_vault_locked(&ctx.page)?;
        vault.recover_external_review_notes(&ctx.page)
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

    /// 重用文档根的布局和身份校验（调用方须已持有工作区锁）。
    pub(super) fn review_vault_locked(&self, page: &Page) -> io::Result<LocalVault> {
        let entry = self.catalog.find(page.document.key.workspace)?;
        match self.registry.inspect_vault_locked(entry)? {
            VaultStatus::Ready(vault) => Ok(vault),
            _ => Err(io::Error::other("批注文档根不可用")),
        }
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

    /// 轻量读取指定检出位置的当前工作区与暂存区状态（不扫历史提交与引用树）。
    pub fn checkout_status(
        &self,
        checkout: &CheckoutIdentity,
    ) -> io::Result<gitspace_domain::history::Status> {
        let root = self.checkout_root(checkout)?;
        history::read_status(&root, &checkout.git_dir)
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
        self.read_sides_at(&root, &tree.checkout, head.as_ref(), c)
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
        let _guard = self
            .registry
            .lock_workspace(r.tree.checkout.repo.workspace)?;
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
            let vault = self.review_vault_locked(approved.page())?;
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
