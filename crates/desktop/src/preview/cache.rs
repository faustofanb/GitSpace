//! 单工作区有界 LRU Git 只读缓存。按物理仓库（`RepoKey`）与完整对象共享不可变的已提交对象，支持工作树复用。

use gitspace_domain::{
    CheckoutIdentity, RepoKey,
    history::{Change, LineOrigin, Oid, Side},
    review::Comparison,
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const MAX_FILES_ENTRIES: usize = 64;
const MAX_PATCH_ENTRIES: usize = 32;
const MAX_WORKING_PATCH_ENTRIES: usize = 16;
const MAX_WORKING_PATCH_ENTRY_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_PATCH_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_GLOBAL_PATCH_BUDGET_BYTES: usize = 24 * 1024 * 1024;
const MAX_ORIGINS_ENTRIES: usize = 24;

static GLOBAL_PATCH_BYTES: AtomicUsize = AtomicUsize::new(0);
static GLOBAL_PATCH_LIMIT_BYTES: AtomicUsize = AtomicUsize::new(DEFAULT_GLOBAL_PATCH_BUDGET_BYTES);

/// 变更文件列表缓存键，绑定物理仓库键与完整提交对象（主仓与工作树共享）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FilesKey {
    /// 单次提交相对指定父提交的变更列表。
    Commit {
        /// 物理仓库键（含工作区键与公共目录身份）。
        repo: RepoKey,
        /// 目标提交完整对象号。
        oid: Oid,
        /// 父提交索引。
        parent: usize,
    },
    /// 两个任意完整提交之间的变更列表。
    Compare {
        /// 物理仓库键。
        repo: RepoKey,
        /// 左侧完整对象号。
        left: Oid,
        /// 右侧完整对象号。
        right: Oid,
    },
}

/// 不可变已提交差异缓存键。工作区、索引、未跟踪与冲突内容禁止进入此键。
#[derive(Clone, Debug, PartialEq, Eq)]
struct PatchKey {
    repo: RepoKey,
    side_parent: Option<Oid>,
    side_oid: Oid,
    code: char,
    path: PathBuf,
    previous: Option<PathBuf>,
    ignore_ws: bool,
}

impl PatchKey {
    /// 仅接受 `Side::Commit`，其余可变状态一律返回 `None`。
    fn from_change(checkout: &CheckoutIdentity, change: &Change, ignore_ws: bool) -> Option<Self> {
        let Side::Commit { parent, oid } = &change.side else {
            return None;
        };
        Some(Self {
            repo: checkout.repo.clone(),
            side_parent: parent.clone(),
            side_oid: oid.clone(),
            code: change.code,
            path: change.path.clone(),
            previous: change.previous.clone(),
            ignore_ws,
        })
    }
}

/// 已解析的不可变差异载荷，使用 `Arc` 共享以减少大文本复制。
#[derive(Clone)]
pub(super) struct CachedPatch {
    /// 解析后的两侧文本比较结果。
    pub(super) diff: Option<Arc<Comparison>>,
    /// 不可切分或二进制时的说明文字。
    pub(super) note: String,
    /// 回退展示的原始文本。
    pub(super) raw: Option<Arc<str>>,
    /// 大文件基于统一差异补丁渲染的仅变更块模式（不支持整文件展开与分块暂存）。
    pub(super) hunk_only: bool,
    /// 仅变更块模式下对应 `Comparison` 起始行下标的 `@@ ... @@` 补丁头映射。
    pub(super) hunk_headers: Arc<std::collections::BTreeMap<usize, String>>,
    /// 行尾缺少换行符的源码行索引集合（仅作视觉提示，不污染源码文本与复制结果）。
    pub(super) no_eof_newline: Arc<std::collections::BTreeSet<usize>>,
    /// 包含原始 `\t` 的行文本映射（仅在文件含 Tab 时非空，供复制时保真还原 `\t`）。
    pub(super) tab_lines: Arc<std::collections::BTreeMap<usize, String>>,
    /// 当前差异文本已展开的 Tab 宽度。
    pub(super) tab_width: u8,
    /// 与主题无关的逐行词法高亮缓存（命中缓存时免除 UI 线程重 lex）。
    pub(super) syntax_cache: Option<(
        super::git::syntax::Lang,
        Arc<Vec<super::git::syntax::LineTokens>>,
    )>,
    /// 新增行数。
    pub(super) added: usize,
    /// 删除行数。
    pub(super) removed: usize,
    /// 最宽行字符字节长度。
    pub(super) widest: usize,
    /// 估算内存占用，用于有界淘汰。
    pub(super) bytes: usize,
}

/// 简单有界 LRU 表（容量不超过几十条，`VecDeque` 维护访问顺序，零额外依赖）。
struct Lru<K, V> {
    entries: VecDeque<(K, V)>,
    max_entries: usize,
}

impl<K: PartialEq, V: Clone> Lru<K, V> {
    fn new(max_entries: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            max_entries: max_entries.max(1),
        }
    }

    fn get(&mut self, key: &K) -> Option<V> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let (k, v) = self.entries.remove(pos)?;
        let out = v.clone();
        self.entries.push_back((k, v));
        Some(out)
    }

    fn insert(&mut self, key: K, value: V) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(pos);
        }
        self.entries.push_back((key, value));
        while self.entries.len() > self.max_entries {
            self.entries.pop_front();
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

/// 工作区/索引/未跟踪文件短期差异缓存键，绑定文件或索引物理指纹 `(len, mtime_ns)`。
#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkingPatchKey {
    checkout: CheckoutIdentity,
    path: PathBuf,
    side: Side,
    ignore_ws: bool,
    stamp: (u64, i128),
}

/// 单工作区独占的 Git 只读缓存。禁止跨工作区共享实例，同物理仓主检出与工作树共享不可变提交对象。
pub(super) struct GitCache {
    files: Lru<FilesKey, Arc<Vec<Change>>>,
    patches: Lru<PatchKey, CachedPatch>,
    working_patches: Lru<WorkingPatchKey, CachedPatch>,
    patch_bytes: usize,
    max_patch_bytes: usize,
    origins: Lru<(RepoKey, Oid, PathBuf), Arc<Vec<LineOrigin>>>,
}

impl Default for GitCache {
    fn default() -> Self {
        Self {
            files: Lru::new(MAX_FILES_ENTRIES),
            patches: Lru::new(MAX_PATCH_ENTRIES),
            working_patches: Lru::new(MAX_WORKING_PATCH_ENTRIES),
            patch_bytes: 0,
            max_patch_bytes: DEFAULT_PATCH_BYTES,
            origins: Lru::new(MAX_ORIGINS_ENTRIES),
        }
    }
}

impl GitCache {
    /// 动态调整差异补丁缓存字节上限（单位 MiB，钳制在 4..=128 MiB），并同步抬高全局上限以免被硬编码 24 MiB 静默截断。
    pub(super) fn set_budget_mb(&mut self, mb: usize) {
        let bytes = mb.clamp(4, 128) * 1024 * 1024;
        self.max_patch_bytes = bytes;
        let _ = GLOBAL_PATCH_LIMIT_BYTES.fetch_max(bytes, Ordering::Relaxed);
        self.evict_patches();
    }

    fn evict_patches(&mut self) {
        let global_limit = GLOBAL_PATCH_LIMIT_BYTES.load(Ordering::Relaxed);
        while self.patches.entries.len() > MAX_PATCH_ENTRIES
            || self.patch_bytes > self.max_patch_bytes
            || (GLOBAL_PATCH_BYTES.load(Ordering::Relaxed) > global_limit
                && !self.patches.entries.is_empty())
        {
            if let Some((_, evicted)) = self.patches.entries.pop_front() {
                self.patch_bytes = self.patch_bytes.saturating_sub(evicted.bytes);
                let _ = GLOBAL_PATCH_BYTES.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_sub(evicted.bytes))
                });
            } else {
                self.patch_bytes = 0;
                break;
            }
        }
    }

    /// 读取已缓存的变更文件列表并更新 LRU 顺序。
    pub(super) fn get_files(&mut self, key: &FilesKey) -> Option<Arc<Vec<Change>>> {
        self.files.get(key)
    }

    /// 写入提交或版本对比的文件列表。
    pub(super) fn insert_files(&mut self, key: FilesKey, files: Arc<Vec<Change>>) {
        self.files.insert(key, files);
    }

    /// 仅在 `change.side` 为不可变 `Side::Commit` 时查询差异缓存。
    pub(super) fn get_patch(
        &mut self,
        checkout: &CheckoutIdentity,
        change: &Change,
        ignore_ws: bool,
    ) -> Option<CachedPatch> {
        let key = PatchKey::from_change(checkout, change, ignore_ws)?;
        self.patches.get(&key)
    }

    /// 写入不可变提交差异，同时受条目数与总字节预算双上限约束。
    pub(super) fn insert_patch(
        &mut self,
        checkout: &CheckoutIdentity,
        change: &Change,
        ignore_ws: bool,
        patch: CachedPatch,
    ) {
        let Some(key) = PatchKey::from_change(checkout, change, ignore_ws) else {
            return;
        };
        if patch.bytes > self.max_patch_bytes {
            return;
        }
        if let Some(pos) = self.patches.entries.iter().position(|(k, _)| k == &key)
            && let Some((_, old)) = self.patches.entries.remove(pos)
        {
            self.patch_bytes = self.patch_bytes.saturating_sub(old.bytes);
            let _ = GLOBAL_PATCH_BYTES.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(old.bytes))
            });
        }
        self.patch_bytes = self.patch_bytes.saturating_add(patch.bytes);
        GLOBAL_PATCH_BYTES.fetch_add(patch.bytes, Ordering::Relaxed);
        self.patches.entries.push_back((key, patch));
        self.evict_patches();
    }

    /// 查询不可变提交文件的逐行作者缓存。
    pub(super) fn get_origins(
        &mut self,
        checkout: &CheckoutIdentity,
        oid: &Oid,
        path: &Path,
    ) -> Option<Arc<Vec<LineOrigin>>> {
        let key = (checkout.repo.clone(), oid.clone(), path.to_path_buf());
        self.origins.get(&key)
    }

    /// 写入逐行作者缓存。
    pub(super) fn insert_origins(
        &mut self,
        checkout: &CheckoutIdentity,
        oid: Oid,
        path: PathBuf,
        items: Arc<Vec<LineOrigin>>,
    ) {
        self.origins
            .insert((checkout.repo.clone(), oid, path), items);
    }

    /// 读取工作区/索引/未跟踪文件的短期差异缓存（须传入当前物理指纹 `(len, mtime_ns)`）。
    pub(super) fn get_working_patch(
        &mut self,
        checkout: &CheckoutIdentity,
        change: &Change,
        ignore_ws: bool,
        stamp: (u64, i128),
    ) -> Option<CachedPatch> {
        if !matches!(change.side, Side::Working | Side::Index | Side::New) {
            return None;
        }
        let key = WorkingPatchKey {
            checkout: checkout.clone(),
            path: change.path.clone(),
            side: change.side.clone(),
            ignore_ws,
            stamp,
        };
        self.working_patches.get(&key)
    }

    /// 写入工作区/索引/未跟踪文件短期差异缓存（单条上限 2 MiB，容量上限 16）。
    pub(super) fn insert_working_patch(
        &mut self,
        checkout: &CheckoutIdentity,
        change: &Change,
        ignore_ws: bool,
        stamp: (u64, i128),
        patch: CachedPatch,
    ) {
        if !matches!(change.side, Side::Working | Side::Index | Side::New)
            || patch.bytes > MAX_WORKING_PATCH_ENTRY_BYTES
        {
            return;
        }
        let key = WorkingPatchKey {
            checkout: checkout.clone(),
            path: change.path.clone(),
            side: change.side.clone(),
            ignore_ws,
            stamp,
        };
        self.working_patches.insert(key, patch);
    }

    /// 清空本工作区全部缓存。
    pub(super) fn clear_all(&mut self) {
        self.files.clear();
        self.patches.clear();
        self.working_patches.clear();
        let released = self.patch_bytes;
        self.patch_bytes = 0;
        if released > 0 {
            let _ = GLOBAL_PATCH_BYTES.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(released))
            });
        }
        self.origins.clear();
    }
}

impl Drop for GitCache {
    fn drop(&mut self) {
        let released = self.patch_bytes;
        self.patch_bytes = 0;
        if released > 0 {
            let _ = GLOBAL_PATCH_BYTES.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(released))
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitspace_domain::{DirectoryIdentity, RepoKey, WorkspaceKey};

    fn sample_checkout(workspace: WorkspaceKey, name: &str) -> CheckoutIdentity {
        let git_dir = PathBuf::from(format!("/{name}/.git"));
        CheckoutIdentity {
            repo: RepoKey {
                workspace,
                common: DirectoryIdentity {
                    path: git_dir.clone(),
                    inode: 1,
                    created: None,
                },
            },
            git_dir,
            relative_path: name.into(),
        }
    }

    fn sample_worktree(primary: &CheckoutIdentity, wt_name: &str) -> CheckoutIdentity {
        CheckoutIdentity {
            repo: primary.repo.clone(),
            git_dir: primary.repo.common.path.join("worktrees").join(wt_name),
            relative_path: format!(".worktrees/{wt_name}").into(),
        }
    }

    fn sample_oid(ch: char) -> Option<Oid> {
        Oid::parse(&ch.to_string().repeat(40))
    }

    fn sample_patch(bytes: usize) -> CachedPatch {
        CachedPatch {
            diff: None,
            note: String::new(),
            raw: None,
            hunk_only: false,
            hunk_headers: Arc::default(),
            no_eof_newline: Arc::default(),
            tab_lines: Arc::default(),
            tab_width: 4,
            syntax_cache: None,
            added: 1,
            removed: 0,
            widest: 10,
            bytes,
        }
    }

    /// 验证工作区、索引、未跟踪与冲突变更永不进入差异缓存，且跨工作区同名路径不串用。
    #[test]
    fn rejects_mutable_sides_and_isolates_checkouts() {
        let mut cache = GitCache::default();
        let co_a = sample_checkout(WorkspaceKey::fresh(), "backend");
        let co_b = sample_checkout(WorkspaceKey::fresh(), "backend");
        let Some(oid) = sample_oid('a') else { return };

        for side in [Side::Working, Side::Index, Side::New, Side::Conflict] {
            let change = Change {
                side,
                code: 'M',
                path: "src/lib.rs".into(),
                previous: None,
            };
            cache.insert_patch(&co_a, &change, false, sample_patch(100));
            assert!(cache.get_patch(&co_a, &change, false).is_none());
        }

        let commit_change = Change {
            side: Side::Commit { parent: None, oid },
            code: 'M',
            path: "src/lib.rs".into(),
            previous: None,
        };
        cache.insert_patch(&co_a, &commit_change, false, sample_patch(128));
        assert!(cache.get_patch(&co_a, &commit_change, false).is_some());
        assert!(cache.get_patch(&co_a, &commit_change, true).is_none());
        assert!(cache.get_patch(&co_b, &commit_change, false).is_none());
    }

    /// 验证同物理仓的主检出与关联工作树共享不可变提交文件、补丁与 Blame 缓存。
    #[test]
    fn shares_immutable_caches_across_linked_worktrees() {
        let mut cache = GitCache::default();
        let primary = sample_checkout(WorkspaceKey::fresh(), "backend");
        let wt = sample_worktree(&primary, "task-1");
        let Some(oid) = sample_oid('c') else { return };

        let files_key_primary = FilesKey::Commit {
            repo: primary.repo.clone(),
            oid: oid.clone(),
            parent: 0,
        };
        let files_key_wt = FilesKey::Commit {
            repo: wt.repo.clone(),
            oid: oid.clone(),
            parent: 0,
        };
        cache.insert_files(files_key_primary, Arc::new(vec![]));
        assert!(cache.get_files(&files_key_wt).is_some());

        let commit_change = Change {
            side: Side::Commit {
                parent: None,
                oid: oid.clone(),
            },
            code: 'M',
            path: "src/lib.rs".into(),
            previous: None,
        };
        cache.insert_patch(&primary, &commit_change, false, sample_patch(256));
        assert!(cache.get_patch(&wt, &commit_change, false).is_some());

        cache.insert_origins(&primary, oid.clone(), "src/lib.rs".into(), Arc::new(vec![]));
        assert!(
            cache
                .get_origins(&wt, &oid, Path::new("src/lib.rs"))
                .is_some()
        );
    }

    /// 压力测试：高频写入 200 条工作区/暂存区短期差异验证容量上限 16 的 LRU 淘汰与动态全局预算抬升。
    #[test]
    fn working_patches_lru_cap_and_dynamic_global_budget_stress() {
        let mut cache = GitCache::default();
        let co = sample_checkout(WorkspaceKey::fresh(), "stress-repo");
        cache.set_budget_mb(64);
        assert_eq!(cache.max_patch_bytes, 64 * 1024 * 1024);

        let started = std::time::Instant::now();
        for i in 0..200u64 {
            let change = Change {
                side: Side::Working,
                code: 'M',
                path: format!("src/mod_{i}.rs").into(),
                previous: None,
            };
            cache.insert_working_patch(
                &co,
                &change,
                false,
                (1024 + i, i as i128),
                sample_patch(4096),
            );
        }
        let elapsed = started.elapsed();

        assert_eq!(
            cache.working_patches.entries.len(),
            MAX_WORKING_PATCH_ENTRIES
        );
        // 最近 16 条应命中，最早插入的条目应已被 LRU 淘汰。
        let evicted = Change {
            side: Side::Working,
            code: 'M',
            path: "src/mod_0.rs".into(),
            previous: None,
        };
        assert!(
            cache
                .get_working_patch(&co, &evicted, false, (1024, 0))
                .is_none()
        );
        let latest = Change {
            side: Side::Working,
            code: 'M',
            path: "src/mod_199.rs".into(),
            previous: None,
        };
        assert!(
            cache
                .get_working_patch(&co, &latest, false, (1024 + 199, 199))
                .is_some()
        );

        // 超出单条 2 MiB 上限的工作区补丁应被直接拒绝缓存。
        let oversized = Change {
            side: Side::Working,
            code: 'M',
            path: "src/huge.rs".into(),
            previous: None,
        };
        cache.insert_working_patch(
            &co,
            &oversized,
            false,
            (4 * 1024 * 1024, 1),
            sample_patch(3 * 1024 * 1024),
        );
        assert!(
            cache
                .get_working_patch(&co, &oversized, false, (4 * 1024 * 1024, 1))
                .is_none()
        );
        // 动态全局预算应高于默认 24 MiB。
        assert!(GLOBAL_PATCH_LIMIT_BYTES.load(Ordering::Relaxed) >= 64 * 1024 * 1024);
        eprintln!(
            "[STRESS][desktop::cache] 200 working-patch inserts + LRU checks elapsed={:?}, retained={}",
            elapsed,
            cache.working_patches.entries.len()
        );
    }

    /// 验证总字节预算超限及动态下调 `set_budget_mb` 时均按 LRU 顺序淘汰旧条目。
    #[test]
    fn evicts_patches_when_byte_budget_exceeded_or_shrunk() {
        let mut cache = GitCache::default();
        let co = sample_checkout(WorkspaceKey::fresh(), "backend");
        let Some(oid_a) = sample_oid('a') else { return };
        let Some(oid_b) = sample_oid('b') else { return };
        let change_a = Change {
            side: Side::Commit {
                parent: None,
                oid: oid_a,
            },
            code: 'M',
            path: "a.rs".into(),
            previous: None,
        };
        let change_b = Change {
            side: Side::Commit {
                parent: None,
                oid: oid_b,
            },
            code: 'M',
            path: "b.rs".into(),
            previous: None,
        };
        cache.insert_patch(&co, &change_a, false, sample_patch(7 * 1024 * 1024));
        cache.insert_patch(&co, &change_b, false, sample_patch(7 * 1024 * 1024));
        assert!(cache.get_patch(&co, &change_a, false).is_none());
        assert!(cache.get_patch(&co, &change_b, false).is_some());

        // 动态下调预算至 4 MiB 时应立即淘汰 7 MiB 的缓存项
        cache.set_budget_mb(4);
        assert!(cache.get_patch(&co, &change_b, false).is_none());
        assert_eq!(cache.patch_bytes, 0);
    }
}
