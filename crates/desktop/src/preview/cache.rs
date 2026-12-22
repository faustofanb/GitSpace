//! 单工作区有界 LRU Git 只读缓存。严格按检出身份与完整对象隔离，仅缓存不可变的已提交对象。

use gitspace_domain::{
    CheckoutIdentity,
    history::{Change, LineOrigin, Oid, Side},
    review::Comparison,
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::Arc,
};

const MAX_FILES_ENTRIES: usize = 64;
const MAX_PATCH_ENTRIES: usize = 32;
const MAX_PATCH_BYTES: usize = 12 * 1024 * 1024;
const MAX_ORIGINS_ENTRIES: usize = 24;

/// 变更文件列表缓存键，绑定检出身份与完整提交对象。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FilesKey {
    /// 单次提交相对指定父提交的变更列表。
    Commit {
        /// 检出身份（含工作区键与公共目录身份）。
        checkout: CheckoutIdentity,
        /// 目标提交完整对象号。
        oid: Oid,
        /// 父提交索引。
        parent: usize,
    },
    /// 两个任意完整提交之间的变更列表。
    Compare {
        /// 检出身份。
        checkout: CheckoutIdentity,
        /// 左侧完整对象号。
        left: Oid,
        /// 右侧完整对象号。
        right: Oid,
    },
}

impl FilesKey {
    /// 取出所属检出身份，用于刷新时按仓精确失效。
    fn checkout(&self) -> &CheckoutIdentity {
        match self {
            Self::Commit { checkout, .. } | Self::Compare { checkout, .. } => checkout,
        }
    }
}

/// 不可变已提交差异缓存键。工作区、索引、未跟踪与冲突内容禁止进入此键。
#[derive(Clone, Debug, PartialEq, Eq)]
struct PatchKey {
    checkout: CheckoutIdentity,
    side_parent: Option<Oid>,
    side_oid: Oid,
    code: char,
    path: PathBuf,
    previous: Option<PathBuf>,
}

impl PatchKey {
    /// 仅接受 `Side::Commit`，其余可变状态一律返回 `None`。
    fn from_change(checkout: &CheckoutIdentity, change: &Change) -> Option<Self> {
        let Side::Commit { parent, oid } = &change.side else {
            return None;
        };
        Some(Self {
            checkout: checkout.clone(),
            side_parent: parent.clone(),
            side_oid: oid.clone(),
            code: change.code,
            path: change.path.clone(),
            previous: change.previous.clone(),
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

    fn retain(&mut self, keep: impl Fn(&K) -> bool) {
        self.entries.retain(|(k, _)| keep(k));
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

/// 单工作区独占的 Git 只读缓存。禁止跨工作区共享实例。
pub(super) struct GitCache {
    files: Lru<FilesKey, Arc<Vec<Change>>>,
    patches: Lru<PatchKey, CachedPatch>,
    patch_bytes: usize,
    origins: Lru<(CheckoutIdentity, Oid, PathBuf), Arc<Vec<LineOrigin>>>,
}

impl Default for GitCache {
    fn default() -> Self {
        Self {
            files: Lru::new(MAX_FILES_ENTRIES),
            patches: Lru::new(MAX_PATCH_ENTRIES),
            patch_bytes: 0,
            origins: Lru::new(MAX_ORIGINS_ENTRIES),
        }
    }
}

impl GitCache {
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
    ) -> Option<CachedPatch> {
        let key = PatchKey::from_change(checkout, change)?;
        self.patches.get(&key)
    }

    /// 写入不可变提交差异，同时受条目数与总字节预算双上限约束。
    pub(super) fn insert_patch(
        &mut self,
        checkout: &CheckoutIdentity,
        change: &Change,
        patch: CachedPatch,
    ) {
        let Some(key) = PatchKey::from_change(checkout, change) else {
            return;
        };
        if patch.bytes > MAX_PATCH_BYTES {
            return;
        }
        if let Some(pos) = self.patches.entries.iter().position(|(k, _)| k == &key)
            && let Some((_, old)) = self.patches.entries.remove(pos)
        {
            self.patch_bytes = self.patch_bytes.saturating_sub(old.bytes);
        }
        self.patch_bytes = self.patch_bytes.saturating_add(patch.bytes);
        self.patches.entries.push_back((key, patch));
        while self.patches.entries.len() > MAX_PATCH_ENTRIES || self.patch_bytes > MAX_PATCH_BYTES {
            if let Some((_, evicted)) = self.patches.entries.pop_front() {
                self.patch_bytes = self.patch_bytes.saturating_sub(evicted.bytes);
            } else {
                self.patch_bytes = 0;
                break;
            }
        }
    }

    /// 查询不可变提交文件的逐行作者缓存。
    pub(super) fn get_origins(
        &mut self,
        checkout: &CheckoutIdentity,
        oid: &Oid,
        path: &Path,
    ) -> Option<Arc<Vec<LineOrigin>>> {
        let key = (checkout.clone(), oid.clone(), path.to_path_buf());
        self.origins.get(&key)
    }

    /// 写入逐行作者缓存。
    pub(super) fn insert_origins(
        &mut self,
        checkout: CheckoutIdentity,
        oid: Oid,
        path: PathBuf,
        items: Arc<Vec<LineOrigin>>,
    ) {
        self.origins.insert((checkout, oid, path), items);
    }

    /// 写操作或显式刷新后清除指定检出位置的全部缓存项。
    pub(super) fn clear_checkout(&mut self, checkout: &CheckoutIdentity) {
        self.files.retain(|k| k.checkout() != checkout);
        let mut bytes = 0usize;
        self.patches.retain(|k| &k.checkout != checkout);
        for (_, v) in &self.patches.entries {
            bytes = bytes.saturating_add(v.bytes);
        }
        self.patch_bytes = bytes;
        self.origins.retain(|(co, _, _)| co != checkout);
    }

    /// 清空本工作区全部缓存。
    #[allow(dead_code)]
    pub(super) fn clear_all(&mut self) {
        self.files.clear();
        self.patches.clear();
        self.patch_bytes = 0;
        self.origins.clear();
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
            cache.insert_patch(&co_a, &change, sample_patch(100));
            assert!(cache.get_patch(&co_a, &change).is_none());
        }

        let commit_change = Change {
            side: Side::Commit {
                parent: None,
                oid,
            },
            code: 'M',
            path: "src/lib.rs".into(),
            previous: None,
        };
        cache.insert_patch(&co_a, &commit_change, sample_patch(128));
        assert!(cache.get_patch(&co_a, &commit_change).is_some());
        assert!(cache.get_patch(&co_b, &commit_change).is_none());
    }

    /// 验证总字节预算超限时按 FIFO/LRU 顺序淘汰旧条目。
    #[test]
    fn evicts_patches_when_byte_budget_exceeded() {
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
        cache.insert_patch(&co, &change_a, sample_patch(7 * 1024 * 1024));
        cache.insert_patch(&co, &change_b, sample_patch(7 * 1024 * 1024));
        assert!(cache.get_patch(&co, &change_a).is_none());
        assert!(cache.get_patch(&co, &change_b).is_some());
    }
}
