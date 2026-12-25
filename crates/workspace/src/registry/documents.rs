//! 独立文档根与同目录条件写。缓存、版本前像和工作区索引均留在用户数据区。

mod index;
#[cfg(test)]
mod tests;
mod watch;
mod work;

use super::{
    LocalRegistry, Registry, WorkspaceRef, private_directory, read_json, read_regular,
    require_directory, write_json,
};
use crate::{CancelToken, identity};
use gitspace_application::{
    documents::{BatchStateSummary, DocumentStore, Library, Page, SaveError, Sources, WritePlan},
    policy::Fingerprint,
};
use gitspace_domain::{
    DirectoryIdentity, WorkspaceKey,
    documents::{
        Document, ExtraDocDir, Kind, Layout, MAX_VAULT_SCAN_FILES, PROJECT_PREFIX, is_extra_path,
        is_project_path, is_sensitive_doc_name, parse_extra_path, strip_project_prefix,
    },
};
pub use index::IndexStats;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};
use uuid::Uuid;
pub use watch::DocumentWatch;

/// 单文件输入上限。超出时保留原文和上次可用索引。
const LIMIT: u64 = 4 * 1024 * 1024;

/// 项目/架构文档与额外目录自动识别上限与跳过目录，防止误扫超大构建产物。
const MAX_PROJECT_DOCS: usize = 512;
const MAX_PROJECT_DEPTH: usize = 10;
const MAX_EXTRA_DOCS: usize = 2048;
const MAX_EXTRA_DEPTH: usize = 12;
pub(super) const PROJECT_SKIP_DIRS: &[&str] = &[
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    "vendor",
    "Pods",
    "coverage",
    "__pycache__",
];

/// 初始化前可选的本区命名和新根位置。现有目录不予接管。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    pub(super) schema_version: u32,
    root: Option<PathBuf>,
    #[serde(default)]
    layout: Layout,
}

impl Settings {
    /// 一次读取得到候选和原文字节版本。缺少设置时才使用内置预设。
    fn read(path: &Path) -> io::Result<(Self, Option<Fingerprint>)> {
        let bytes = match read_regular(path, 128 * 1024) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok((
                    Self {
                        schema_version: 1,
                        root: None,
                        layout: Layout::default(),
                    },
                    None,
                ));
            }
            Err(e) => return Err(e),
        };
        let settings: Self = serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} 格式异常 · 第 {} 行 {} 列",
                    path.display(),
                    e.line(),
                    e.column()
                ),
            )
        })?;
        if settings.schema_version != 1 {
            return Err(io::Error::other("文档设置版本不受支持，请保留原文核对"));
        }
        settings.layout.validate().map_err(io::Error::other)?;
        Ok((settings, Some(Fingerprint::bytes(&bytes))))
    }
}

/// 经用户确认的目录身份固定，重启不能自动采纳被替换的目录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    schema_version: u32,
    workspace: WorkspaceKey,
    location: DirectoryIdentity,
    layout: Layout,
}

/// 首次使用时的初始化预览，消费前必须在锁内复核。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultPlan {
    workspace: WorkspaceRef,
    path: PathBuf,
    settings: Settings,
    settings_version: Option<Fingerprint>,
    parent: DirectoryIdentity,
}

impl VaultPlan {
    /// 本次将创建的精确目录。
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// 将生效的目录及属性映射。
    pub fn layout(&self) -> &Layout {
        &self.settings.layout
    }

    /// 返回真正改变内置预设的工作区差量，属性映射逐项展示。
    pub fn overrides(&self) -> Vec<&'static str> {
        let default = Layout::default();
        let layout = self.layout();
        [
            (self.settings.root.is_some(), "文档根"),
            (layout.requirements != default.requirements, "需求目录"),
            (layout.primary != default.primary, "主文件名"),
            (layout.review != default.review, "批注文件名"),
            (layout.knowledge != default.knowledge, "知识目录"),
            (!layout.fields.is_empty(), "属性映射"),
        ]
        .into_iter()
        .filter_map(|(different, label)| different.then_some(label))
        .collect()
    }
}

/// 已绑定时只恢复既有文档根，未绑定时只返回待确认计划。
pub enum VaultStatus {
    /// 等待用户明确创建。
    Proposed(VaultPlan),
    /// 既有且身份有效的文档根。
    Ready(LocalVault),
}

/// 每次访问都核对当前登记、卷和文档目录身份。
#[derive(Clone, Debug)]
pub struct LocalVault {
    pub(super) registry: LocalRegistry,
    entry: WorkspaceRef,
    binding: Binding,
    // 仅 requirement_create 单次创建句柄自行处理原话和附件，避免再写一份整理稿。
    pub(crate) separate_intake: bool,
}

impl LocalRegistry {
    /// 用户可在启用前写入此处，文档目录不能隐式提供应用配置。
    pub fn document_settings(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("document-settings.json")
    }

    /// 当前区和物理目录必须一致。挂载卷缺失时禁止创建缺失根或重建空索引。
    fn check_entry(&self, entry: &WorkspaceRef) -> io::Result<()> {
        self.check_scope(entry.key)?;
        let catalog = self.load()?;
        let active_ok = match &self.pinned {
            Some(scope) => scope == entry,
            None => catalog.active == Some(entry.key),
        };
        if !active_ok
            || catalog.find(entry.key)? != entry
            || identity(&entry.root.path)? != entry.root
        {
            return Err(io::Error::other("工作区、挂载卷或登记版本变化，请重新载入"));
        }
        require_directory(&self.folder(entry.key))
    }

    /// 校验并保存 `document-settings.json`；若本区已存在 `vault.json`，同步更新其 `layout` 并清理旧索引以便立即生效。
    pub(super) fn apply_documents_settings(&self, key: WorkspaceKey, raw: &str) -> io::Result<()> {
        let _guard = self.lock_workspace(key)?;
        self.check_scope(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let settings: Settings = serde_json::from_str(raw.trim()).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("文档设置格式错误 · {e}"),
            )
        })?;
        if settings.schema_version != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "不支持的文档设置结构",
            ));
        }
        settings
            .layout
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let catalog = self.load()?;
        let entry = catalog.find(key)?;
        self.check_extra_dirs_scope(entry, &settings.layout.extra_dirs)?;
        let settings_path = self.document_settings(key);
        write_json(&settings_path, &settings, settings_path.exists())?;
        let vault_path = dir.join("vault.json");
        if vault_path.exists() {
            let mut binding: Binding = read_json(&vault_path)?;
            if binding.workspace == key && binding.schema_version == 1 {
                binding.layout = settings.layout;
                write_json(&vault_path, &binding, true)?;
                let idx = dir.join("documents-index.sqlite3");
                match fs::remove_file(&idx) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }

    /// 原子修改本区文档库布局（供界面一键隐藏/恢复目录、一键加入目录复用），同步持久化至设置与绑定。
    pub fn mutate_document_layout(
        &self,
        key: WorkspaceKey,
        mutate: impl FnOnce(&mut Layout) -> Result<(), String>,
    ) -> io::Result<Layout> {
        let _guard = self.lock_workspace(key)?;
        self.check_scope(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let catalog = self.load()?;
        let entry = catalog.find(key)?;
        let (mut settings, _) = Settings::read(&self.document_settings(key))?;
        let vault_path = dir.join("vault.json");
        let existing_binding = if vault_path.exists() {
            let b: Binding = read_json(&vault_path)?;
            if b.workspace == key && b.schema_version == 1 {
                settings.layout = b.layout.clone();
                if settings.root.is_none() {
                    settings.root = Some(b.location.path.clone());
                }
                Some(b)
            } else {
                None
            }
        } else {
            None
        };
        mutate(&mut settings.layout).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        settings
            .layout
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        self.check_extra_dirs_scope(entry, &settings.layout.extra_dirs)?;
        let settings_path = self.document_settings(key);
        write_json(&settings_path, &settings, settings_path.exists())?;
        if let Some(mut binding) = existing_binding {
            binding.layout = settings.layout.clone();
            write_json(&vault_path, &binding, true)?;
            let idx = dir.join("documents-index.sqlite3");
            match fs::remove_file(&idx) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(settings.layout)
    }

    /// 校验额外加入目录不越界进入应用登记目录或其他工作区目录。
    fn check_extra_dirs_scope(
        &self,
        entry: &WorkspaceRef,
        extra_dirs: &[ExtraDocDir],
    ) -> io::Result<()> {
        if extra_dirs.is_empty() {
            return Ok(());
        }
        let others = self.load()?.workspaces;
        for extra in extra_dirs {
            let raw = PathBuf::from(extra.path.trim());
            let candidate = if raw.is_absolute() {
                raw
            } else {
                entry.root.path.join(raw)
            };
            if candidate
                .components()
                .any(|c| matches!(c, Component::ParentDir))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("额外目录不得包含 .. ：{}", extra.path),
                ));
            }
            let check_path = candidate.canonicalize().unwrap_or(candidate);
            if check_path.starts_with(self.directory())
                || self.directory().starts_with(&check_path)
                || check_path.starts_with(entry.root.path.join(".gitspace-local"))
                || entry
                    .root
                    .path
                    .join(".gitspace-local")
                    .starts_with(&check_path)
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("额外目录不得指向或包含登记数据目录：{}", extra.label),
                ));
            }
            for other in &others {
                if other.key == entry.key {
                    continue;
                }
                if check_path.starts_with(&other.root.path)
                    || other.root.path.starts_with(&check_path)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("额外目录不得与其他工作区重叠：{}", extra.label),
                    ));
                }
            }
        }
        Ok(())
    }

    /// 只对照注册表中的目录预留信息，绝不遍历其他工作区的文档或挂载卷。
    fn check_vault_scope(&self, entry: &WorkspaceRef, path: &Path) -> io::Result<()> {
        if !path.is_absolute()
            || path.starts_with(self.directory())
            || self.directory().starts_with(path)
            || path.starts_with(entry.root.path.join(".gitspace-local"))
            || entry.root.path.join(".gitspace-local").starts_with(path)
        {
            return Err(io::Error::other("文档根必须与登记数据目录分离"));
        }
        if path == entry.root.path {
            return Err(io::Error::other("文档根不能直接设为工作区根目录"));
        }
        for other in self.load()?.workspaces {
            if other.key == entry.key {
                // 允许当前工作区自身内的子目录（如 .gitspace-vault、knowledge 或自选子目录）。
                if other.root.path.starts_with(path) {
                    return Err(io::Error::other("文档根不能包含工作区根目录"));
                }
                continue;
            }
            if path.starts_with(&other.root.path) || other.root.path.starts_with(path) {
                return Err(io::Error::other("自选文档根不能与其他客户目录重叠"));
            }
            // 只核对登记表中已保留的文档根，外部受限句柄不能直接读取其他工作区配置。
            let folder = self.workspace_folder(&other, false)?;
            require_directory(&folder)?;
            let binding = match read_json::<Binding>(&folder.join("vault.json")) {
                Ok(binding) if binding.workspace == other.key && binding.schema_version == 1 => {
                    binding
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                _ => return Err(io::Error::other("无法核对已预留的文档根")),
            };
            if path.starts_with(&binding.location.path) || binding.location.path.starts_with(path) {
                return Err(io::Error::other("不同工作区的文档根不得相同或嵌套"));
            }
        }
        Ok(())
    }

    /// 绑定工作区内或自选位置上的已有文档目录（如 `knowledge/`），绝不改写其下任何文件。
    pub fn bind_existing_vault(
        &self,
        entry: &WorkspaceRef,
        path: PathBuf,
        mut layout: Layout,
    ) -> io::Result<LocalVault> {
        let _guard = self.lock_workspace(entry.key)?;
        self.bind_existing_vault_locked(entry, path, &mut layout)
    }

    /// 持有登记锁时执行的绑定实现。
    fn bind_existing_vault_locked(
        &self,
        entry: &WorkspaceRef,
        path: PathBuf,
        layout: &mut Layout,
    ) -> io::Result<LocalVault> {
        self.check_entry(entry)?;
        require_directory(&path)?;
        if path.canonicalize()? != path {
            return Err(io::Error::other("文档根含软链或路径不规范，已拒绝绑定"));
        }
        self.check_vault_scope(entry, &path)?;
        if layout.id_prefix.is_empty() {
            layout.id_prefix = "REQ".into();
        }
        layout.validate().map_err(io::Error::other)?;
        let folder = self.folder(entry.key);
        let binding = Binding {
            schema_version: 1,
            workspace: entry.key,
            location: identity(&path)?,
            layout: layout.clone(),
        };
        if binding.location.path != path {
            return Err(io::Error::other("文档根实际路径已改变"));
        }
        let vault_path = folder.join("vault.json");
        let replace = vault_path.exists();
        write_json(&vault_path, &binding, replace)?;
        // 同步记录到 document-settings.json，方便设置页展示与编辑。
        let settings_path = self.document_settings(entry.key);
        let settings = Settings {
            schema_version: 1,
            root: Some(path),
            layout: layout.clone(),
        };
        let replace_settings = settings_path.exists();
        let _ = write_json(&settings_path, &settings, replace_settings);
        // 删除旧查询索引以强制干净重建。
        let idx = folder.join("documents-index.sqlite3");
        match fs::remove_file(&idx) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let vault = LocalVault {
            separate_intake: false,
            registry: self.clone(),
            entry: entry.clone(),
            binding,
        };
        vault.check()?;
        Ok(vault)
    }

    /// 只查本机绑定和根身份，自动识别空 `.gitspace-vault` 并平滑切换至含文档的 `<workspace>/knowledge`。
    pub fn inspect_vault(&self, entry: &WorkspaceRef) -> io::Result<VaultStatus> {
        self.inspect_vault_inner(entry, false)
    }

    /// 供已持有 `lock_workspace(entry.key)` 的调用方复用，避免不可重入文件锁同线程自阻塞。
    pub(crate) fn inspect_vault_locked(&self, entry: &WorkspaceRef) -> io::Result<VaultStatus> {
        self.inspect_vault_inner(entry, true)
    }

    fn inspect_vault_inner(
        &self,
        entry: &WorkspaceRef,
        already_locked: bool,
    ) -> io::Result<VaultStatus> {
        self.check_entry(entry)?;
        let folder = self.folder(entry.key);
        let default_managed = entry.root.path.join(".gitspace-vault");
        let legacy_managed = entry.root.path.join(".gitspace-v2/vault");
        let knowledge_dir = entry.root.path.join("knowledge");
        let has_knowledge_md = dir_has_markdown(&knowledge_dir);

        match read_json::<Binding>(&folder.join("vault.json")) {
            Ok(binding) => {
                // 若当前绑定的是空的默认库（含 .gitspace-v2/vault）且工作区下存在含 Markdown 的 `knowledge/`，自动关联过去。
                let is_empty_managed = (binding.location.path == default_managed
                    || binding.location.path == legacy_managed)
                    && !dir_has_markdown(&binding.location.path);
                if is_empty_managed && has_knowledge_md {
                    let mut layout = binding.layout.clone();
                    let _guard = (!already_locked)
                        .then(|| self.try_lock_workspace(entry.key))
                        .transpose()
                        .ok()
                        .flatten();
                    if (already_locked || _guard.is_some())
                        && let Ok(vault) = self.bind_existing_vault_locked(
                            entry,
                            knowledge_dir.clone(),
                            &mut layout,
                        )
                    {
                        return Ok(VaultStatus::Ready(vault));
                    }
                }
                self.check_vault_scope(entry, &binding.location.path)?;
                let vault = LocalVault {
                    separate_intake: false,
                    registry: self.clone(),
                    entry: entry.clone(),
                    binding,
                };
                vault.check()?;
                return Ok(VaultStatus::Ready(vault));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let (settings, settings_version) = Settings::read(&self.document_settings(entry.key))?;
        if let Some(custom) = &settings.root
            && require_directory(custom).is_ok()
            && custom.canonicalize().is_ok_and(|c| c == *custom)
        {
            let mut layout = settings.layout.clone();
            let _guard = (!already_locked)
                .then(|| self.try_lock_workspace(entry.key))
                .transpose()
                .ok()
                .flatten();
            if (already_locked || _guard.is_some())
                && let Ok(vault) =
                    self.bind_existing_vault_locked(entry, custom.clone(), &mut layout)
            {
                return Ok(VaultStatus::Ready(vault));
            }
        }
        if settings.root.is_none() && has_knowledge_md {
            let mut layout = settings.layout.clone();
            let _guard = (!already_locked)
                .then(|| self.try_lock_workspace(entry.key))
                .transpose()
                .ok()
                .flatten();
            if (already_locked || _guard.is_some())
                && let Ok(vault) =
                    self.bind_existing_vault_locked(entry, knowledge_dir.clone(), &mut layout)
            {
                return Ok(VaultStatus::Ready(vault));
            }
        }
        let (path, parent) = if let Some(path) = &settings.root {
            let parent = path
                .parent()
                .ok_or_else(|| io::Error::other("文档根需要已存在的父目录"))?;
            if !path.is_absolute()
                || path.to_str().is_none()
                || parent.canonicalize()? != parent
                || path
                    .components()
                    .any(|part| matches!(part, Component::ParentDir))
            {
                return Err(io::Error::other("自选文档根路径无效"));
            }
            (path.clone(), identity(parent)?)
        } else {
            missing(&default_managed)?;
            (default_managed, entry.root.clone())
        };
        self.check_vault_scope(entry, &path)?;
        missing(&path)?;
        Ok(VaultStatus::Proposed(VaultPlan {
            workspace: entry.clone(),
            path,
            settings,
            settings_version,
            parent,
        }))
    }

    /// 新根只由明确确认创建。原目录、业务仓及第三方文件都不回收。
    pub fn enable_vault(&self, plan: VaultPlan) -> io::Result<LocalVault> {
        let _guard = self.lock_workspace(plan.workspace.key)?;
        if !matches!(self.inspect_vault_locked(&plan.workspace)?,VaultStatus::Proposed(current) if current==plan)
        {
            return Err(io::Error::other("文档根或配置已变化，请重新预览"));
        }
        private_directory(&plan.path)?;
        for name in [
            &plan.settings.layout.requirements,
            &plan.settings.layout.knowledge,
        ] {
            private_directory(&plan.path.join(name))?;
        }
        let binding = Binding {
            schema_version: 1,
            workspace: plan.workspace.key,
            location: identity(&plan.path)?,
            layout: plan.settings.layout,
        };
        if binding.location.path != plan.path {
            return Err(io::Error::other("文档根实际路径已改变"));
        }
        self.check_entry(&plan.workspace)?;
        write_json(
            &self.folder(plan.workspace.key).join("vault.json"),
            &binding,
            false,
        )?;
        let vault = LocalVault {
            separate_intake: false,
            registry: self.clone(),
            entry: plan.workspace,
            binding,
        };
        vault.check()?;
        Ok(vault)
    }
}

/// 有界探测目录（含子目录）是否至少包含一个非隐藏 Markdown 文件，跳过软链。
fn dir_has_markdown(root: &Path) -> bool {
    if require_directory(root).is_err() || root.canonicalize().ok().as_deref() != Some(root) {
        return false;
    }
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for item in rd.flatten() {
            seen += 1;
            if seen > 2048 {
                return false;
            }
            let os_name = item.file_name();
            if os_name.as_encoded_bytes().starts_with(b".")
                || os_name
                    .to_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case("assets"))
            {
                continue;
            }
            let Ok(ty) = item.file_type() else {
                continue;
            };
            if ty.is_symlink() {
                continue;
            }
            let p = item.path();
            if ty.is_file() && p.extension().is_some_and(|ext| ext == "md") {
                return true;
            }
            if ty.is_dir() && p.components().count() <= 32 {
                stack.push(p);
            }
        }
    }
    false
}

/// symlink_metadata 也能发现断链。权限错误不等于空目录。
fn missing(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::other(format!(
            "已有未绑定位置，未读取或覆盖 · {}",
            path.display()
        ))),
    }
}

/// 文件元数据轻量指纹，用于在全量扫描与编辑态监测时零全文读取检测变更。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    /// 文件字节大小。
    pub size: u64,
    /// 修改时间（Unix 纳秒）。
    pub modified_ns: i128,
    /// Unix inode 号（非 Unix 平台为 `0`）。
    pub inode: u64,
}

impl FileStamp {
    /// 从普通文件元数据提取字节数、修改时间戳与 Unix inode。
    fn from_meta(meta: &fs::Metadata) -> Self {
        let modified_ns = meta
            .modified()
            .ok()
            .map(|t| match t.duration_since(UNIX_EPOCH) {
                Ok(d) => d.as_nanos() as i128,
                Err(e) => -(e.duration().as_nanos() as i128),
            })
            .unwrap_or(0);
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            meta.ino()
        };
        #[cfg(not(unix))]
        let inode = 0;
        Self {
            size: meta.len(),
            modified_ns,
            inode,
        }
    }
}

/// 读取首部最多 8 KiB 检测是否含 NUL 字节，快速跳过伪装为 `.md` 的二进制文件。
fn is_probably_binary(head: &[u8]) -> bool {
    head.contains(&0)
}

/// 文档读取结果，区分超大/二进制、非 UTF-8 快跳与正常 UTF-8 原文。
enum RawRead {
    Text(Arc<str>),
    SkippedLargeOrBinary,
    SkippedNonUtf8,
}

/// 不可变本区投影。缓存异常时原文仍可查看与搜索。
#[derive(Clone, Debug)]
pub struct Shelf {
    /// 本次核对后的有效文档、关系和异常（使用 `Arc` 避免桌面端渲染每帧深拷贝）。
    pub library: Arc<Library>,
    /// 缓存未能发布的原因。原文保存与缓存更新分别报告。
    pub warning: Option<String>,
    /// 本次索引因超过 4 MiB 上限或包含二进制内容而快速跳过的文件数。
    pub skipped_large: usize,
    /// 本次扫描跳过的文件总数（含超大、二进制、非 UTF-8、硬链接、非普通文件与超上限项）。
    pub skipped_count: usize,
    /// 是否触发单次扫描上限 `MAX_VAULT_SCAN_FILES`。
    pub truncated: bool,
    /// 最多记录前 20 条跳过样例，供设置面板排查。
    pub skipped_samples: Vec<String>,
    /// 本次扫描安全跳过的符号链接路径清单（不阻断全库索引）。
    pub skipped_symlinks: Vec<PathBuf>,
    /// 本次刷新通过元数据指纹直接复用内存解析结果的文档数。
    pub reused_cached: usize,
    pub(crate) stamps: BTreeMap<PathBuf, FileStamp>,
    sources: Sources,
    revision: Fingerprint,
}

/// 文档扫描收集结果。
pub(crate) struct CollectedSources {
    pub(crate) sources: Sources,
    pub(crate) stamps: BTreeMap<PathBuf, FileStamp>,
    pub(crate) skipped_large: usize,
    pub(crate) skipped_count: usize,
    pub(crate) truncated: bool,
    pub(crate) skipped_samples: Vec<String>,
    pub(crate) reused_cached: usize,
    pub(crate) skipped_symlinks: Vec<PathBuf>,
}

/// 扫描得到的待读取路径清单与上限状态。
struct ScannedPaths {
    paths: BTreeSet<PathBuf>,
    skipped_symlinks: Vec<PathBuf>,
    truncated: bool,
    skipped_count: usize,
}

/// 记录最多 20 条跳过样例，避免日志或内存膨胀。
fn record_skip_sample(samples: &mut Vec<String>, count: &mut usize, path: &Path, reason: &str) {
    *count += 1;
    if samples.len() < 20 {
        samples.push(format!("{}（{reason}）", path.display()));
    }
}

impl LocalVault {
    /// 只向调用方暴露已确认的位置。
    pub fn root(&self) -> &Path {
        &self.binding.location.path
    }

    /// 返回当前文档库绑定的工作区根目录。
    pub fn workspace_root(&self) -> &Path {
        &self.entry.root.path
    }

    /// 返回文档在磁盘上的真实路径（兼容文档库文档、`@project/` 与 `@extra/<id>/`）。
    pub fn disk_path(&self, page: &Page) -> PathBuf {
        if let Some(rel) = strip_project_prefix(&page.path) {
            self.entry.root.path.join(rel)
        } else if let Some((extra_id, rel)) = parse_extra_path(&page.path)
            && let Ok((base, _)) = self.resolve_extra_dir(extra_id)
        {
            base.join(rel)
        } else {
            self.root().join(&page.path)
        }
    }

    /// 解析并核验额外加入目录的真实磁盘路径（拒绝软链、登记目录与跨工作区越界）。
    pub fn resolve_extra_dir(&self, id: &str) -> io::Result<(PathBuf, &ExtraDocDir)> {
        let cfg = self
            .layout()
            .extra_dir(id)
            .ok_or_else(|| io::Error::other(format!("未配置额外目录：{id}")))?;
        let raw = PathBuf::from(cfg.path.trim());
        let candidate = if raw.is_absolute() {
            raw
        } else {
            self.entry.root.path.join(raw)
        };
        if candidate
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(io::Error::other("额外目录路径包含越界组件"));
        }
        require_directory(&candidate)?;
        let canon = candidate.canonicalize()?;
        if canon != candidate {
            return Err(io::Error::other("额外目录含符号链接，已拒绝访问"));
        }
        if canon.starts_with(self.entry.root.path.join(".gitspace-local"))
            || self
                .entry
                .root
                .path
                .join(".gitspace-local")
                .starts_with(&canon)
            || canon.starts_with(self.registry.directory())
            || self.registry.directory().starts_with(&canon)
        {
            return Err(io::Error::other("额外目录不能与登记数据目录重叠"));
        }
        if canon.starts_with(self.root()) || self.root().starts_with(&canon) {
            return Err(io::Error::other("额外目录不能与文档库目录相同或嵌套"));
        }
        if let Ok(cat) = self.registry.load() {
            for other in cat.workspaces {
                if other.key == self.entry.key {
                    continue;
                }
                if canon.starts_with(&other.root.path) || other.root.path.starts_with(&canon) {
                    return Err(io::Error::other("额外目录不能与其他客户工作区重叠"));
                }
            }
        }
        Ok((canon, cfg))
    }

    /// 本地投影所在的独立命名空间。
    pub(super) fn data(&self) -> PathBuf {
        self.registry.folder(self.entry.key)
    }

    /// 目录断开、被换成软链或绑定改变时，停止对账，保留旧投影。
    pub(super) fn check(&self) -> io::Result<()> {
        self.registry.check_entry(&self.entry)?;
        let current: Binding = read_json(&self.data().join("vault.json"))?;
        if current != self.binding
            || current.schema_version != 1
            || current.workspace != self.entry.key
            || identity(self.root())? != self.binding.location
        {
            return Err(io::Error::other(
                "文档根离线、身份或布局已改变，已冻结原记录",
            ));
        }
        current.layout.validate().map_err(io::Error::other)?;
        Ok(())
    }

    /// 从受管根或工作区根逐段核对，绝不通过软链或父目录组件读写。
    pub(super) fn location(&self, relative: &Path, create: bool) -> io::Result<PathBuf> {
        if let Some(repo_rel) = strip_project_prefix(relative) {
            if create {
                return Err(io::Error::other("项目文档为只读发现，不能经文档库写入"));
            }
            if self.layout().kind(relative) != Some(Kind::Project) {
                return Err(io::Error::other("项目文档路径不合法"));
            }
            let ws_root = &self.entry.root.path;
            let parent = repo_rel
                .parent()
                .ok_or_else(|| io::Error::other("无父目录"))?;
            let mut current = ws_root.to_path_buf();
            for part in parent.components() {
                let Component::Normal(name) = part else {
                    return Err(io::Error::other("项目文档路径越界"));
                };
                current.push(name);
                require_directory(&current)?;
            }
            let canonical = current.canonicalize()?;
            if canonical != current || !canonical.starts_with(ws_root) {
                return Err(io::Error::other("项目文档父目录已改变或越界"));
            }
            let full = ws_root.join(repo_rel);
            if full.starts_with(self.root()) {
                return Err(io::Error::other(
                    "文档库目录内的文件不应作为项目文档重复读取",
                ));
            }
            return Ok(full);
        }
        if let Some((extra_id, extra_rel)) = parse_extra_path(relative) {
            let (extra_root, cfg) = self.resolve_extra_dir(extra_id)?;
            if create && !cfg.writable {
                return Err(io::Error::other("该额外目录为只读挂载，禁止写入"));
            }
            if self.layout().kind(relative).is_none() || is_sensitive_doc_name(relative) {
                return Err(io::Error::other("额外目录文件路径不合法或为敏感文件"));
            }
            let parent = extra_rel
                .parent()
                .ok_or_else(|| io::Error::other("无父目录"))?;
            let mut current = extra_root.clone();
            for part in parent.components() {
                let Component::Normal(name) = part else {
                    return Err(io::Error::other("额外目录路径越界"));
                };
                current.push(name);
                match require_directory(&current) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound && create && cfg.writable => {
                        private_directory(&current)?
                    }
                    result => result?,
                }
            }
            let canonical = current.canonicalize()?;
            if canonical != current || !canonical.starts_with(&extra_root) {
                return Err(io::Error::other("额外目录父目录已改变或越界"));
            }
            return Ok(extra_root.join(extra_rel));
        }
        if self.layout().kind(relative).is_none() {
            return Err(io::Error::other("路径不属于文档布局"));
        }
        let parent = relative
            .parent()
            .ok_or_else(|| io::Error::other("无父目录"))?;
        let mut current = self.root().to_path_buf();
        for part in parent.components() {
            let Component::Normal(name) = part else {
                return Err(io::Error::other("文档路径越界"));
            };
            current.push(name);
            match require_directory(&current) {
                Err(e) if e.kind() == io::ErrorKind::NotFound && create => {
                    private_directory(&current)?
                }
                result => result?,
            }
        }
        if current.canonicalize()? != current {
            return Err(io::Error::other("文档父目录已改变"));
        }
        Ok(self.root().join(relative))
    }

    /// 安全校验文件路径与硬链接边界，并按需跳过超大/二进制/非 UTF-8 文件。
    fn raw_checked(&self, path: &Path, skip_non_text: bool) -> io::Result<(RawRead, FileStamp)> {
        let file = self.location(path, false)?;
        self.raw_checked_at(&file, skip_non_text)
    }

    /// 对已完成父目录安全校验的文件路径执行读取，避免索引循环内重复 `canonicalize`。
    fn raw_checked_at(&self, file: &Path, skip_non_text: bool) -> io::Result<(RawRead, FileStamp)> {
        let meta = file.symlink_metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 {
                return Err(io::Error::other("文档有额外硬链接，已停止读取"));
            }
        }
        if !meta.is_file() {
            return Err(io::Error::other("目标不是普通文件"));
        }
        let stamp = FileStamp::from_meta(&meta);
        if skip_non_text && meta.len() > LIMIT {
            return Ok((RawRead::SkippedLargeOrBinary, stamp));
        }
        let mut reader = File::open(file)?.take(LIMIT + 1);
        let mut head = [0u8; 8192];
        let mut head_len = 0usize;
        while head_len < head.len() {
            let n = reader.read(&mut head[head_len..])?;
            if n == 0 {
                break;
            }
            head_len += n;
        }
        if skip_non_text && is_probably_binary(&head[..head_len]) {
            return Ok((RawRead::SkippedLargeOrBinary, stamp));
        }
        let mut bytes = Vec::with_capacity(head_len.min(meta.len() as usize));
        bytes.extend_from_slice(&head[..head_len]);
        reader.read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            if skip_non_text {
                return Ok((RawRead::SkippedLargeOrBinary, stamp));
            }
            return Err(io::Error::other("文件超过 4 MiB 上限"));
        }
        let text = match String::from_utf8(bytes) {
            Ok(s) => Arc::from(s),
            Err(_) if skip_non_text => return Ok((RawRead::SkippedNonUtf8, stamp)),
            Err(_) => return Err(io::Error::other("文档不是 UTF-8，请在外部核对原文")),
        };
        Ok((RawRead::Text(text), stamp))
    }

    /// 原文读取不依赖缓存。拒绝跨目录硬链接和不可无损表示的文件。
    fn raw(&self, path: &Path) -> io::Result<Arc<str>> {
        match self.raw_checked(path, false)?.0 {
            RawRead::Text(text) => Ok(text),
            RawRead::SkippedLargeOrBinary => Err(io::Error::other("文件超过 4 MiB 上限")),
            RawRead::SkippedNonUtf8 => Err(io::Error::other("文档不是 UTF-8，请在外部核对原文")),
        }
    }

    /// 诊断通道独立于索引和版本支持。无法确认归属时只提供路径，交由外部编辑器检查。
    pub fn read_original(&self, path: &Path) -> io::Result<Arc<str>> {
        self.check()?;
        let text = self.raw(path)?;
        if !Document::belongs_to(self.workspace(), self.layout(), &text) {
            return Err(io::Error::other(
                "无法唯一核对文档归属，请在外部编辑器检查文件",
            ));
        }
        self.check()?;
        Ok(text)
    }

    /// 自动发现工作区根及已登记仓库下的顶层 Markdown 与通用项目/架构文档目录（严格只读与有界）。
    fn project_paths(&self) -> BTreeSet<PathBuf> {
        let mut paths = BTreeSet::new();
        if !self.layout().show_project_docs {
            return paths;
        }
        let ws_root = &self.entry.root.path;
        let vault_root = self.root();
        if require_directory(ws_root).is_err()
            || ws_root.canonicalize().ok().as_deref() != Some(ws_root.as_path())
        {
            return paths;
        }
        let mut bases = BTreeSet::new();
        bases.insert(PathBuf::new());
        if let Ok(profile) = self.registry.read(&self.entry) {
            for repo in profile.repositories {
                let rel = repo.relative_path;
                if rel != Path::new(".")
                    && !rel.as_os_str().is_empty()
                    && rel.components().all(|c| matches!(c, Component::Normal(_)))
                {
                    bases.insert(rel);
                }
            }
        }
        let skip_dir = |name: &str, full: &Path| {
            name.starts_with('.')
                || PROJECT_SKIP_DIRS
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(name))
                || full.starts_with(vault_root)
        };
        let mut stack: Vec<(PathBuf, usize)> = Vec::new();
        for base_rel in bases {
            let base_dir = if base_rel.as_os_str().is_empty() {
                ws_root.to_path_buf()
            } else {
                ws_root.join(&base_rel)
            };
            if require_directory(&base_dir).is_err()
                || base_dir.canonicalize().ok().as_deref() != Some(base_dir.as_path())
                || base_dir.starts_with(vault_root)
            {
                continue;
            }
            let Ok(rd) = fs::read_dir(&base_dir) else {
                continue;
            };
            for entry in rd.flatten() {
                if paths.len() >= MAX_PROJECT_DOCS {
                    return paths;
                }
                let os_name = entry.file_name();
                if os_name.as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                let Some(name) = os_name.to_str() else {
                    continue;
                };
                let Ok(ty) = entry.file_type() else {
                    continue;
                };
                if ty.is_symlink() {
                    continue;
                }
                let rel = if base_rel.as_os_str().is_empty() {
                    PathBuf::from(name)
                } else {
                    base_rel.join(name)
                };
                let full = ws_root.join(&rel);
                if full.starts_with(vault_root) {
                    continue;
                }
                if ty.is_file() {
                    let virt = PathBuf::from(PROJECT_PREFIX).join(&rel);
                    if self.layout().kind(&virt) == Some(Kind::Project) {
                        paths.insert(virt);
                    }
                } else if ty.is_dir()
                    && !skip_dir(name, &full)
                    && !self.layout().is_excluded_path(&rel)
                    && self.layout().is_project_doc_dir(name)
                {
                    stack.push((rel, 1));
                }
            }
        }
        while let Some((rel_dir, depth)) = stack.pop() {
            if depth > MAX_PROJECT_DEPTH || paths.len() >= MAX_PROJECT_DOCS {
                continue;
            }
            let full_dir = ws_root.join(&rel_dir);
            if require_directory(&full_dir).is_err()
                || full_dir.canonicalize().ok().as_deref() != Some(full_dir.as_path())
                || full_dir.starts_with(vault_root)
            {
                continue;
            }
            let Ok(rd) = fs::read_dir(&full_dir) else {
                continue;
            };
            for entry in rd.flatten() {
                if paths.len() >= MAX_PROJECT_DOCS {
                    return paths;
                }
                let os_name = entry.file_name();
                if os_name.as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                let Some(name) = os_name.to_str() else {
                    continue;
                };
                let Ok(ty) = entry.file_type() else {
                    continue;
                };
                if ty.is_symlink() {
                    continue;
                }
                let rel = rel_dir.join(name);
                let full = ws_root.join(&rel);
                if full.starts_with(vault_root) {
                    continue;
                }
                if ty.is_dir() {
                    if !skip_dir(name, &full)
                        && !self.layout().is_excluded_path(&rel)
                        && depth < MAX_PROJECT_DEPTH
                    {
                        stack.push((rel, depth + 1));
                    }
                } else if ty.is_file() {
                    let virt = PathBuf::from(PROJECT_PREFIX).join(&rel);
                    if self.layout().kind(&virt) == Some(Kind::Project) {
                        paths.insert(virt);
                    }
                }
            }
        }
        paths
    }

    /// 有界遍历所有 `visible` 的额外加入文档目录，跳过软链、隐藏项、排除目录与敏感文件。
    fn extra_paths(&self) -> BTreeSet<PathBuf> {
        let mut paths = BTreeSet::new();
        for extra in &self.layout().extra_dirs {
            if !extra.visible {
                continue;
            }
            let Ok((extra_root, _)) = self.resolve_extra_dir(&extra.id) else {
                continue;
            };
            let mut stack = vec![(PathBuf::new(), 0usize)];
            while let Some((rel_dir, depth)) = stack.pop() {
                if depth > MAX_EXTRA_DEPTH || paths.len() >= MAX_EXTRA_DOCS {
                    break;
                }
                let full_dir = if rel_dir.as_os_str().is_empty() {
                    extra_root.clone()
                } else {
                    extra_root.join(&rel_dir)
                };
                if require_directory(&full_dir).is_err()
                    || full_dir.canonicalize().ok().as_deref() != Some(full_dir.as_path())
                {
                    continue;
                }
                let Ok(rd) = fs::read_dir(&full_dir) else {
                    continue;
                };
                for entry in rd.flatten() {
                    if paths.len() >= MAX_EXTRA_DOCS {
                        return paths;
                    }
                    let os_name = entry.file_name();
                    if os_name.as_encoded_bytes().starts_with(b".") {
                        continue;
                    }
                    let Some(name) = os_name.to_str() else {
                        continue;
                    };
                    let Ok(ty) = entry.file_type() else {
                        continue;
                    };
                    if ty.is_symlink() {
                        continue;
                    }
                    let rel = if rel_dir.as_os_str().is_empty() {
                        PathBuf::from(name)
                    } else {
                        rel_dir.join(name)
                    };
                    if ty.is_dir() {
                        let skip = self.layout().is_excluded_path(&rel);
                        if !skip && depth < MAX_EXTRA_DEPTH {
                            stack.push((rel, depth + 1));
                        }
                    } else if ty.is_file() {
                        let virt = PathBuf::from(gitspace_domain::documents::EXTRA_PREFIX)
                            .join(&extra.id)
                            .join(&rel);
                        if !is_sensitive_doc_name(&virt) && self.layout().kind(&virt).is_some() {
                            paths.insert(virt);
                        }
                    }
                }
            }
        }
        paths
    }

    /// 轻量探测单篇文档当前的磁盘 `FileStamp`（零全文读取，供编辑态实时检测外部修改）。
    pub fn check_file_stamp(&self, path: &Path) -> io::Result<FileStamp> {
        self.check()?;
        let full = self.location(path, false)?;
        let meta = full.symlink_metadata()?;
        if !meta.is_file() {
            return Err(io::Error::other("目标不是普通文件"));
        }
        Ok(FileStamp::from_meta(&meta))
    }

    /// 按决策 3A 安全落盘粘贴/拖入的本地图片：
    /// 需求目录内文档存入 `<需求目录>/assets/`；普通知识文档存入 `<文档所在目录>/assets/`。
    /// 返回 `(绝对路径, 相对文档的 Markdown 引用路径)`。
    pub fn save_pasted_image(
        &self,
        doc_path: &Path,
        filename_hint: &str,
        bytes: &[u8],
    ) -> io::Result<(PathBuf, String)> {
        self.check()?;
        if bytes.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "图片数据为空"));
        }
        if bytes.len() as u64 > MAX_ASSET_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "粘贴图片超过 16 MiB 上限",
            ));
        }
        let Some(inferred_ext) = infer_image_ext(bytes) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "数据不是受支持的图片格式（仅支持 png/jpg/jpeg/webp/gif）",
            ));
        };
        let _lock = self.registry.lock_workspace(self.workspace())?;
        self.check()?;
        let base_write = self.layout().write_policy(doc_path, None, None);
        if !base_write.is_writable() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                base_write.reason_text(),
            ));
        }
        let doc_abs = self.location(doc_path, false)?;
        let doc_meta = doc_abs.symlink_metadata()?;
        if !doc_meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "目标文档不是普通文件或为符号链接",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if doc_meta.nlink() != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "目标文档存在额外硬链接，拒绝写入附件",
                ));
            }
        }
        // fail-closed 复核磁盘最新文档（及所属需求全部主文档）写权限，防止向已完成/已结案的冻结需求写入附件。
        let raw = self.raw(doc_path)?;
        let parsed = Document::parse(self.workspace(), self.layout(), doc_path, &raw)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if !parsed.write_policy.is_writable() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                parsed.write_policy.reason_text(),
            ));
        }
        let vault_canon = self.root().canonicalize()?;
        if let Some(req_id) = self.layout().owner_requirement_id(doc_path) {
            let req_dir = self.resolve_requirement_dir(&req_id)?;
            for entry in fs::read_dir(&req_dir)? {
                let entry = entry?;
                let meta = entry.path().symlink_metadata()?;
                if !meta.file_type().is_file() {
                    continue;
                }
                let entry_canon = entry.path().canonicalize()?;
                let Ok(rel) = entry_canon.strip_prefix(&vault_canon) else {
                    continue;
                };
                if self.layout().kind(rel) == Some(Kind::Requirement) {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        if meta.nlink() != 1 {
                            return Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "需求主文档存在额外硬链接，拒绝写入附件",
                            ));
                        }
                    }
                    let req_raw = self.raw(rel)?;
                    let req_doc = Document::parse(self.workspace(), self.layout(), rel, &req_raw)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    if !req_doc.write_policy.is_writable() {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            req_doc.write_policy.reason_text(),
                        ));
                    }
                }
            }
        }
        let doc_parent = doc_abs
            .parent()
            .ok_or_else(|| io::Error::other("无法定位文档所在目录"))?;
        let anchor_root = if let Some((extra_id, _)) = parse_extra_path(doc_path) {
            self.resolve_extra_dir(extra_id)?.0
        } else {
            self.root().canonicalize()?
        };
        let base_dir = if let Some(req_id) = self.layout().owner_requirement_id(doc_path) {
            self.resolve_requirement_dir(&req_id)
                .unwrap_or_else(|_| doc_parent.to_path_buf())
        } else {
            doc_parent.to_path_buf()
        };
        let base_canon = base_dir.canonicalize()?;
        if !base_canon.starts_with(&anchor_root) {
            return Err(io::Error::other("目标目录越出允许边界"));
        }
        let assets_dir = base_canon.join("assets");
        match assets_dir.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&assets_dir)?,
            Err(e) => return Err(e),
            Ok(m) if !m.is_dir() => {
                return Err(io::Error::other("assets 不是普通目录或为符号链接"));
            }
            Ok(_) => {}
        }
        let assets_canon = assets_dir.canonicalize()?;
        if !assets_canon.starts_with(&anchor_root) {
            return Err(io::Error::other("assets 目录越出允许边界"));
        }
        // 始终以真实魔数扩展名为准，清洗仅针对 stem，避免纯中文名丢失 `.png`/`.jpg`。
        let stem_hint = Path::new(filename_hint)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("image");
        let safe_name = sanitize_asset_filename(&format!("{stem_hint}.{inferred_ext}"));
        let ts_slug = jiff::Zoned::now().strftime("%Y%m%d-%H%M%S").to_string();
        let mut fname = format!("{ts_slug}-{safe_name}");
        let mut dest = assets_canon.join(&fname);
        let mut seq = 1usize;
        while dest.symlink_metadata().is_ok() {
            fname = format!("{ts_slug}-{seq}-{safe_name}");
            dest = assets_canon.join(&fname);
            seq += 1;
        }
        let mut temp = tempfile::NamedTempFile::new_in(&assets_canon)?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&dest).map_err(|e| e.error)?;
        #[cfg(unix)]
        File::open(&assets_canon)?.sync_all()?;
        // 计算相对于文档所在目录的 Markdown 路径（如需求子目录 `notes/a.md` 返回 `../assets/...`）。
        let doc_parent_canon = doc_parent.canonicalize()?;
        let rel_md = if let Ok(sub) = assets_canon.strip_prefix(&doc_parent_canon) {
            format!("{}/{fname}", sub.display().to_string().replace('\\', "/"))
        } else if let Ok(up) = doc_parent_canon.strip_prefix(&base_canon) {
            let prefix = "../".repeat(up.components().count());
            format!("{prefix}assets/{fname}")
        } else {
            format!("assets/{fname}")
        };
        Ok((dest, rel_md))
    }

    /// 安全解析文档正文引用的本地相对图片路径（先百分号解码，允许边界内 `..`，拦截符号链接、硬链接与超限文件）。
    pub fn resolve_local_image(&self, doc_path: &Path, raw_rel: &str) -> Option<PathBuf> {
        let trimmed = raw_rel.trim();
        if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains('\\') {
            return None;
        }
        let raw_clean = trimmed.split(['#', '?']).next()?.trim();
        let decoded = decode_percent_utf8_ws(raw_clean)?;
        if decoded.is_empty()
            || decoded.starts_with('/')
            || decoded.contains('\\')
            || decoded.chars().any(char::is_control)
        {
            return None;
        }
        let rel = Path::new(&decoded);
        let ext_ok = rel.extension().and_then(|s| s.to_str()).is_some_and(|e| {
            let lower = e.to_ascii_lowercase();
            ALLOWED_IMAGE_EXTS.contains(&lower.as_str()) || lower == "svg"
        });
        if !ext_ok {
            return None;
        }
        let (anchor_root, doc_abs) = if let Some(proj_rel) = strip_project_prefix(doc_path) {
            (
                self.workspace_root().canonicalize().ok()?,
                self.workspace_root().join(proj_rel),
            )
        } else if let Some((extra_id, extra_rel)) = parse_extra_path(doc_path) {
            let (base, _) = self.resolve_extra_dir(extra_id).ok()?;
            (base.clone(), base.join(extra_rel))
        } else {
            (self.root().canonicalize().ok()?, self.root().join(doc_path))
        };
        let parent = doc_abs.parent()?.canonicalize().ok()?;
        let mut normalized = parent;
        for comp in rel.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => normalized.push(seg),
                Component::ParentDir => {
                    if !normalized.pop() || !normalized.starts_with(&anchor_root) {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        let meta = normalized.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > MAX_ASSET_BYTES {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 {
                return None;
            }
        }
        let canon = normalized.canonicalize().ok()?;
        if !canon.starts_with(&anchor_root) {
            return None;
        }
        Some(canon)
    }

    /// 从文档库根目录遍历全部非隐藏 Markdown 与启用的脚本文档，并合并项目文档与额外目录。
    /// 遇孤立符号链接文件安全跳过并记入 `skipped_symlinks`；若已有索引目录被替换为符号链接则报错阻断。
    fn paths(&self, previous: Option<&Shelf>) -> io::Result<ScannedPaths> {
        let mut dirs = vec![PathBuf::new()];
        let mut paths = BTreeSet::new();
        let mut skipped_symlinks = Vec::new();
        let mut truncated = false;
        let mut skipped_count = 0usize;
        while let Some(relative) = dirs.pop() {
            let dir = if relative.as_os_str().is_empty() {
                self.root().to_path_buf()
            } else {
                self.root().join(&relative)
            };
            if require_directory(&dir).is_err()
                || dir.canonicalize().ok().as_deref() != Some(dir.as_path())
            {
                return Err(io::Error::other(
                    "文档库内目录已改变或存在符号链接，已停止索引",
                ));
            }
            let Ok(rd) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in rd {
                let Ok(entry) = entry else {
                    continue;
                };
                if entry.file_name().as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                let path = if relative.as_os_str().is_empty() {
                    PathBuf::from(entry.file_name())
                } else {
                    relative.join(entry.file_name())
                };
                if is_project_path(&path) || is_extra_path(&path) {
                    continue;
                }
                let Ok(ty) = entry.file_type() else {
                    continue;
                };
                if ty.is_symlink() {
                    // 已有被索引文档的目录被替换为软链时仍硬拦截，防止整批误判为删除。
                    let had_children = previous
                        .is_some_and(|old| old.sources.keys().any(|k| k.starts_with(&path)));
                    if had_children {
                        return Err(io::Error::other(format!(
                            "文档库内已有目录被替换为符号链接（{}），请恢复原目录后重试",
                            path.display()
                        )));
                    }
                    skipped_symlinks.push(path);
                    continue;
                }
                if ty.is_dir() {
                    let excluded = self.layout().is_excluded_path(&path);
                    if !excluded && path.components().count() <= 32 {
                        dirs.push(path);
                    }
                } else if ty.is_file() && self.layout().kind(&path).is_some() {
                    if paths.len() >= MAX_VAULT_SCAN_FILES {
                        truncated = true;
                        skipped_count += 1;
                        continue;
                    }
                    paths.insert(path);
                }
            }
        }
        for p in self.project_paths() {
            if paths.len() >= MAX_VAULT_SCAN_FILES {
                truncated = true;
                skipped_count += 1;
            } else {
                paths.insert(p);
            }
        }
        for p in self.extra_paths() {
            if paths.len() >= MAX_VAULT_SCAN_FILES {
                truncated = true;
                skipped_count += 1;
            } else {
                paths.insert(p);
            }
        }
        Ok(ScannedPaths {
            paths,
            skipped_symlinks,
            truncated,
            skipped_count,
        })
    }

    /// 监听按路径合并。项目文档异常绝不污染 `sources` / `issues` 以免冻结文档库索引。
    pub(crate) fn collect(
        &self,
        previous: Option<&Shelf>,
        changed: Option<&BTreeSet<PathBuf>>,
    ) -> io::Result<Sources> {
        Ok(self
            .collect_cancellable(previous, changed, &CancelToken::new())?
            .sources)
    }

    /// 可取消的文档收集：每 64 个文件检查取消令牌，基于文件元数据指纹零读取复用未改文档，
    /// 对已完成父目录校验的普通文档避免重复 `canonicalize`，并将硬链接/非 UTF-8/超大/二进制记入跳过统计。
    pub(crate) fn collect_cancellable(
        &self,
        previous: Option<&Shelf>,
        changed: Option<&BTreeSet<PathBuf>>,
        cancel: &CancelToken,
    ) -> io::Result<CollectedSources> {
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
        }
        self.check()?;
        let mut sources = Sources::new();
        let mut stamps = BTreeMap::new();
        let mut skipped_large = 0usize;
        let mut skipped_count = 0usize;
        let mut skipped_samples = Vec::new();
        let mut reused_cached = 0usize;
        let mut truncated = false;
        let (paths, skipped_symlinks) = if let (Some(old), Some(paths)) = (previous, changed) {
            sources = old.sources.clone();
            stamps = old.stamps.clone();
            (paths.clone(), old.skipped_symlinks.clone())
        } else {
            let scanned = self.paths(previous)?;
            truncated = scanned.truncated;
            skipped_count = scanned.skipped_count;
            (scanned.paths, scanned.skipped_symlinks)
        };
        for (idx, path) in paths.into_iter().enumerate() {
            if idx.is_multiple_of(64) && cancel.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
            }
            let is_proj = is_project_path(&path);
            let is_ext = is_extra_path(&path);
            let project = is_proj
                || parse_extra_path(&path)
                    .and_then(|(id, _)| self.layout().extra_dir(id))
                    .is_some_and(|d| !d.writable);
            // 全量扫描时 `paths()` 已逐级核验文档库父目录与软链，直接 `join` 免去每文件两次 `canonicalize`。
            let file_path = if changed.is_none() && !is_proj && !is_ext {
                Ok(self.root().join(&path))
            } else {
                self.location(&path, false)
            };
            let file = match file_path {
                Ok(f) => f,
                Err(_) if project => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound && changed.is_some() => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Err(e) => {
                    sources.insert(path.clone(), Err(e.to_string()));
                    stamps.remove(&path);
                    continue;
                }
            };
            let meta = file.symlink_metadata();
            let stamp = match meta {
                Err(_) if project => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound && changed.is_some() => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Ok(ref m) if m.is_file() => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        if m.nlink() != 1 {
                            sources.remove(&path);
                            stamps.remove(&path);
                            if !project {
                                record_skip_sample(
                                    &mut skipped_samples,
                                    &mut skipped_count,
                                    &path,
                                    "硬链接",
                                );
                            }
                            continue;
                        }
                    }
                    FileStamp::from_meta(m)
                }
                Ok(_) => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    if !project {
                        record_skip_sample(
                            &mut skipped_samples,
                            &mut skipped_count,
                            &path,
                            "非普通文件",
                        );
                    }
                    continue;
                }
                Err(e) => {
                    sources.insert(path.clone(), Err(e.to_string()));
                    stamps.remove(&path);
                    continue;
                }
            };
            // 仅在全量扫描（非监听显式标记变更路径）时复用元数据未变的缓存页，避免粗粒度 mtime 漏读同秒等长修改。
            if changed.is_none()
                && let Some(old) = previous
                && old.stamps.get(&path) == Some(&stamp)
                && let Some(Ok(page)) = old.sources.get(&path)
            {
                sources.insert(path.clone(), Ok(page.clone()));
                stamps.insert(path, stamp);
                reused_cached += 1;
                continue;
            }
            if stamp.size > LIMIT {
                skipped_large += 1;
                record_skip_sample(
                    &mut skipped_samples,
                    &mut skipped_count,
                    &path,
                    "超过 4 MiB",
                );
                sources.remove(&path);
                stamps.remove(&path);
                continue;
            }
            let (raw, actual_stamp) = match self.raw_checked_at(&file, true) {
                Ok((RawRead::SkippedLargeOrBinary, _)) => {
                    skipped_large += 1;
                    record_skip_sample(
                        &mut skipped_samples,
                        &mut skipped_count,
                        &path,
                        "超大或二进制",
                    );
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Ok((RawRead::SkippedNonUtf8, _)) => {
                    record_skip_sample(
                        &mut skipped_samples,
                        &mut skipped_count,
                        &path,
                        "非 UTF-8 编码",
                    );
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Ok((RawRead::Text(text), s)) => (text, s),
                Err(_) if project => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound && changed.is_some() => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Err(e) => {
                    sources.insert(path.clone(), Err(e.to_string()));
                    stamps.remove(&path);
                    continue;
                }
            };
            let parsed = match previous.and_then(|old| old.sources.get(&path)) {
                Some(Ok(page)) if raw == page.raw => {
                    reused_cached += 1;
                    Ok(page.clone())
                }
                _ => Page::parse(self.workspace(), self.layout(), path.clone(), raw).map(Arc::new),
            };
            if project && parsed.is_err() {
                sources.remove(&path);
                stamps.remove(&path);
                continue;
            }
            stamps.insert(path.clone(), actual_stamp);
            sources.insert(path, parsed);
        }
        self.check()?;
        Ok(CollectedSources {
            sources,
            stamps,
            skipped_large,
            skipped_count,
            truncated,
            skipped_samples,
            reused_cached,
            skipped_symlinks,
        })
    }

    /// 核对全部文件。强制重建只替换验证通过的临时索引。
    pub fn refresh(&self, old: Option<&Shelf>, rebuild: bool) -> io::Result<Shelf> {
        self.update_cancellable(old, None, rebuild, &CancelToken::new())
    }

    /// 可取消的全量文档核对，支持超大/二进制快跳与元数据指纹复用。
    pub fn refresh_cancellable(
        &self,
        old: Option<&Shelf>,
        rebuild: bool,
        cancel: &CancelToken,
    ) -> io::Result<Shelf> {
        self.update_cancellable(old, None, rebuild, cancel)
    }

    /// 可取消的文档扫描与索引发布实现（无全局锁；仅在 SQLite 投影阶段持有轻量 `vault-index.lock`）。
    fn update_cancellable(
        &self,
        old: Option<&Shelf>,
        paths: Option<&BTreeSet<PathBuf>>,
        rebuild: bool,
        cancel: &CancelToken,
    ) -> io::Result<Shelf> {
        if old.is_some_and(|s| s.library.workspace != self.workspace()) {
            return Err(io::Error::other("不允许跨区增量更新"));
        }
        self.update_cancellable_locked(old, paths, rebuild, cancel)
    }

    /// 扫描文档并仅在 SQLite 索引投影阶段短时获取 `vault-index.lock`（锁忙时保留内存快照不失败）。
    fn update_cancellable_locked(
        &self,
        old: Option<&Shelf>,
        paths: Option<&BTreeSet<PathBuf>>,
        rebuild: bool,
        cancel: &CancelToken,
    ) -> io::Result<Shelf> {
        let collected = self.collect_cancellable(old, paths, cancel)?;
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
        }
        let library = Arc::new(Library::assemble(self.workspace(), &collected.sources));
        let revision = library.fingerprint()?;
        let mut shelf = Shelf {
            library,
            sources: collected.sources,
            stamps: collected.stamps,
            skipped_large: collected.skipped_large,
            skipped_count: collected.skipped_count,
            truncated: collected.truncated,
            skipped_samples: collected.skipped_samples,
            skipped_symlinks: collected.skipped_symlinks,
            reused_cached: collected.reused_cached,
            revision,
            warning: None,
        };
        let has_identity_conflict = shelf.library.issues.values().any(|msg| {
            msg.contains("重复 ID")
                || msg.contains("工作区或路径不符")
                || msg.contains("工作区不匹配")
                || msg.contains("不支持此文档版本")
                || msg.contains("schema_version")
        });
        if !has_identity_conflict {
            match self.registry.lock_vault_index(self.workspace(), cancel) {
                Ok(_idx_lock) => {
                    if let Err(error) = self.project_cancellable(&shelf, rebuild, cancel) {
                        if error.kind() == io::ErrorKind::Interrupted {
                            return Err(error);
                        }
                        shelf.warning = Some(format!("索引未更新，改用原文查询 · {error}"));
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => return Err(err),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    shelf.warning = Some("索引正由其他任务更新，本次先行展示最新原文".into());
                }
                Err(err) => {
                    shelf.warning = Some(format!("索引暂不可用，改用原文查询 · {err}"));
                }
            }
            if !shelf.library.issues.is_empty() && shelf.warning.is_none() {
                shelf.warning = Some(format!(
                    "有 {} 篇文档未通过解析校验，已索引其余有效文档",
                    shelf.library.issues.len()
                ));
            }
        } else {
            shelf.warning = Some("有文档未通过校验，保留上次有效索引".into());
        }
        self.check()?;
        Ok(shelf)
    }
}

impl DocumentStore for LocalVault {
    /// 文档命名空间来自登记版本。
    fn workspace(&self) -> WorkspaceKey {
        self.entry.key
    }
    /// 本区独立布局。
    fn layout(&self) -> &Layout {
        &self.binding.layout
    }
    /// 日期仅用于第一次建目录。
    fn year(&self) -> i16 {
        jiff::Zoned::now().year()
    }
    /// 月份仅在启用 `group_by_month` 时用于首次创建需求目录。
    fn month(&self) -> u8 {
        jiff::Zoned::now().month() as u8
    }

    /// 同卷临时写，保存旧版后再次对账。编辑冲突交回用户，不执行自动覆盖。
    fn publish_document(&self, plan: WritePlan) -> Result<(), SaveError> {
        let _lock = self.registry.lock_workspace(self.workspace())?;
        self.publish_locked(plan)
    }
}

impl LocalVault {
    /// 交付时持有登记和仓锁，复用相同的条件写入，不二次获取不可重入的文件锁。
    pub(crate) fn publish_locked(&self, plan: WritePlan) -> Result<(), SaveError> {
        self.check()?;
        let page = plan.proposed();
        // 追加接口单独持锁。回写路径复核领域判定，禁止旧缓存绕过受保护原件。
        if matches!(
            page.document.write_policy,
            gitspace_domain::documents::WritePolicy::ReadOnly(
                gitspace_domain::documents::ReadOnlyReason::OriginalArchive
            )
        ) {
            return Err(io::Error::other(page.document.write_policy.reason_text()).into());
        }
        if page.document.kind == Kind::Project {
            return Err(io::Error::other("项目文档为只读发现，不能经文档库保存").into());
        }
        if page.document.key.workspace != self.workspace() || page.raw.len() as u64 > LIMIT {
            return Err(io::Error::other("文档归属不符或超过 4 MiB").into());
        }
        let compare = || -> Result<(), SaveError> {
            let disk = match self.raw(&page.path) {
                Ok(raw) if !Document::belongs_to(self.workspace(), self.layout(), &raw) => {
                    return Err(io::Error::other(
                        "磁盘版归属不符或无法确认，禁止覆盖或回显，请在外部检查",
                    )
                    .into());
                }
                Ok(raw) => Some(raw),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            plan.compare(disk)
        };
        compare()?;
        // 优先借助 v2/v3/v4 SQLite 索引的 FileStamp 快速校验 ID 唯一性；若索引不可用或存在任何变动则回退全量核对。
        let fast_ok = if let Some(idx_entries) = self.load_index_entries() {
            let root_canon = self.root().canonicalize().ok();
            let current_paths = self.paths(None)?.paths;
            let all_match = root_canon.is_some_and(|rc| {
                current_paths.len() == idx_entries.len()
                    && current_paths.iter().all(|p| {
                        let Some(disk_path) = self.resolve_indexed_disk_path(&rc, p) else {
                            return false;
                        };
                        idx_entries.get(p).is_some_and(|(_, _, stamp)| {
                            disk_path.symlink_metadata().is_ok_and(|m| {
                                #[cfg(unix)]
                                let single_link = {
                                    use std::os::unix::fs::MetadataExt;
                                    m.nlink() == 1
                                };
                                #[cfg(not(unix))]
                                let single_link = true;
                                m.is_file() && single_link && FileStamp::from_meta(&m) == *stamp
                            })
                        })
                    })
            });
            if all_match {
                let target_id = &page.document.key.id;
                for (p, (id, _, _)) in &idx_entries {
                    if p != &page.path && id == target_id {
                        return Err(io::Error::other(format!(
                            "{} · 重复 ID · {target_id}",
                            p.display()
                        ))
                        .into());
                    }
                }
                // 新文档或变更引用时仍走严格环路与关系检查，避免漏检依赖环。
                let has_strict_rels = page
                    .document
                    .references
                    .iter()
                    .any(|r| r.kind != gitspace_domain::documents::Relation::Wiki);
                !has_strict_rels
            } else {
                false
            }
        } else {
            false
        };
        if !fast_ok {
            let before = self.collect(None, None)?;
            plan.validate(&before)?;
        }
        let dest = self.location(&page.path, plan.original().is_none())?;
        let dir = dest
            .parent()
            .ok_or_else(|| io::Error::other("缺少文档父目录"))?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(page.raw.as_bytes())?;
        temp.as_file().sync_all()?;
        if let Some(old) = plan.original() {
            // 恢复前像不能随查询缓存重建而消失。
            let history = self.data().join("recovery");
            match private_directory(&history) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => require_directory(&history)?,
                result => result?,
            }
            let ext = old
                .path
                .extension()
                .and_then(|s| s.to_str())
                .filter(|s| gitspace_domain::documents::valid_extension(s))
                .unwrap_or("md");
            let name = format!("{}-{}.{ext}", old.document.key.id, Uuid::new_v4());
            let mut backup = tempfile::NamedTempFile::new_in(&history)?;
            backup.write_all(old.raw.as_bytes())?;
            backup.as_file().sync_all()?;
            backup
                .persist_noclobber(history.join(name))
                .map_err(|e| e.error)?;
            #[cfg(unix)]
            File::open(&history)?.sync_all()?;
        }
        self.check()?;
        compare()?;
        if let Some(decision) = plan.decision() {
            // 独立收据必须先落盘。只有目标文档反向引用该操作且作用域一致才生效。
            self.record_decision(decision, page)?;
            self.check()?;
            compare()?;
        }
        if plan.original().is_some() {
            temp.persist(&dest)
        } else {
            temp.persist_noclobber(&dest)
        }
        .map_err(|e| e.error)?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        self.check()?;
        if self.raw(&page.path)? != page.raw {
            return Err(io::Error::other("保存后原文发生变化，请核对磁盘与恢复前像").into());
        }
        // 仅首次写入规范目录化需求时存档，不在编辑、立项或状态变更时重写首版。
        if !self.separate_intake
            && plan.original().is_none()
            && page.document.kind == Kind::Requirement
            && dir
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|name| name.starts_with(&format!("{}__", page.document.key.id)))
        {
            let snapshot = format!("> 首版正文快照（未单独提供用户原话）\n\n{}", page.body());
            self.append_original_locked(&page.document.key.id, Some(&snapshot), &[])
                .map_err(|e| {
                    io::Error::other(format!("需求已创建，首版归档失败，请追加原文 · {e}"))
                })?;
        }
        Ok(())
    }

    /// 一次性批量更新多个轻量需求的状态（单次持锁、跳过受管需求、保留恢复前像、末尾仅执行一次增量刷新）。
    pub fn batch_set_requirement_state(
        &self,
        ids: &[String],
        state: &str,
    ) -> io::Result<(Shelf, BatchStateSummary)> {
        self.check()?;
        let target = state.trim();
        if !matches!(target, "new" | "active" | "review" | "done") {
            return Err(io::Error::other(format!("不支持的需求状态 · {target}")));
        }
        let _lock = self.registry.lock_workspace(self.workspace())?;
        let shelf = self.update_cancellable_locked(None, None, false, &CancelToken::new())?;
        let mut summary = BatchStateSummary::default();
        let mut changed_paths = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for raw_id in ids {
            let id = raw_id.trim();
            if id.is_empty() || !seen.insert(id.to_owned()) {
                continue;
            }
            let Some(page) = shelf.library.pages.get(id) else {
                summary
                    .failed
                    .push((id.to_owned(), "未找到需求文档".into()));
                continue;
            };
            if page.document.kind != Kind::Requirement {
                summary
                    .failed
                    .push((id.to_owned(), "目标不是需求文档".into()));
                continue;
            }
            if page.document.project.is_some() {
                summary.skipped_managed.push(id.to_owned());
                continue;
            }
            if page.document.state.as_deref() == Some(target) {
                summary.unchanged.push(id.to_owned());
                continue;
            }
            let updated_raw = match Document::upsert_state(&page.raw, self.layout(), target) {
                Ok(s) => s,
                Err(e) => {
                    summary.failed.push((id.to_owned(), e));
                    continue;
                }
            };
            if let Err(e) = Page::parse(
                self.workspace(),
                self.layout(),
                page.path.clone(),
                Arc::from(updated_raw.as_str()),
            ) {
                summary.failed.push((id.to_owned(), e));
                continue;
            }
            let write_res = (|| -> io::Result<()> {
                let dest = self.location(&page.path, false)?;
                let dir = dest
                    .parent()
                    .ok_or_else(|| io::Error::other("缺少文档父目录"))?;
                let mut temp = tempfile::NamedTempFile::new_in(dir)?;
                temp.write_all(updated_raw.as_bytes())?;
                temp.as_file().sync_all()?;
                let history = self.data().join("recovery");
                match private_directory(&history) {
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        require_directory(&history)?
                    }
                    result => result?,
                }
                let ext = page
                    .path
                    .extension()
                    .and_then(|s| s.to_str())
                    .filter(|s| gitspace_domain::documents::valid_extension(s))
                    .unwrap_or("md");
                let name = format!("{}-{}.{ext}", page.document.key.id, Uuid::new_v4());
                let mut backup = tempfile::NamedTempFile::new_in(&history)?;
                backup.write_all(page.raw.as_bytes())?;
                backup.as_file().sync_all()?;
                backup
                    .persist_noclobber(history.join(name))
                    .map_err(|e| e.error)?;
                #[cfg(unix)]
                File::open(&history)?.sync_all()?;
                temp.persist(&dest).map_err(|e| e.error)?;
                #[cfg(unix)]
                File::open(dir)?.sync_all()?;
                Ok(())
            })();
            match write_res {
                Ok(()) => {
                    changed_paths.insert(page.path.clone());
                    summary.updated.push(id.to_owned());
                }
                Err(e) => {
                    summary.failed.push((id.to_owned(), e.to_string()));
                }
            }
        }
        let next = if changed_paths.is_empty() {
            shelf
        } else {
            self.update_cancellable_locked(
                Some(&shelf),
                Some(&changed_paths),
                false,
                &CancelToken::new(),
            )?
        };
        Ok((next, summary))
    }
}

/// 滚动 `handoff.md` 的单行上限（防止交接文档随轮次无限膨胀）。
pub const MAX_HANDOFF_LINES: usize = 120;
/// 原始需求附件单张图片上限（16 MiB）。
const MAX_ASSET_BYTES: u64 = 16 * 1024 * 1024;
/// 允许附着到 `assets/` 的图片扩展名白名单（小写）。
const ALLOWED_IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif"];

/// 需求会话滚动交接摘要（覆盖式写入 `<req_dir>/handoff.md`，固定五段结构，硬上限 120 行）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffDigest {
    /// 所属需求 ID。
    pub req_id: String,
    /// 更新时间戳（ISO 或本地可读时间，留空时自动填入当前时间）。
    #[serde(default)]
    pub updated_at: String,
    /// 当前目标与范围（单段或简短要点）。
    pub goal: String,
    /// 已完成的关键变更或里程碑。
    #[serde(default)]
    pub completed: Vec<String>,
    /// 已敲定的关键设计/业务决策。
    #[serde(default)]
    pub decisions: Vec<String>,
    /// 当前阻塞项、未决风险或外部依赖。
    #[serde(default)]
    pub blockers_or_risks: Vec<String>,
    /// 下一轮立即可执行的动作。
    #[serde(default)]
    pub next_actions: Vec<String>,
    /// 关联证据引用（文件、提交、测试或日志路径）。
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

/// 需求目录三层产物快照（原始需求 / 滚动 Handoff / 图片资产 / 其他子文档）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequirementArtifacts {
    /// 所属需求 ID。
    pub req_id: String,
    /// 需求目录绝对路径。
    pub req_dir: PathBuf,
    /// 是否存在 `原始需求.md`。
    pub has_original: bool,
    /// 是否存在 `handoff.md`。
    pub has_handoff: bool,
    /// `handoff.md` 当前行数（不存在时为 `0`）。
    pub handoff_lines: usize,
    /// `assets/` 目录下的合法图片文件名清单（已排序）。
    pub assets: Vec<String>,
    /// 需求目录下除主档、`原始需求.md`、`handoff.md` 外的普通文档文件名清单（已排序）。
    pub extra_docs: Vec<String>,
}

/// 在已定位的需求目录内轻量检查三层产物（跳过符号链接与隐藏文件）。
pub fn inspect_requirement_dir_artifacts(req_id: &str, req_dir: &Path) -> RequirementArtifacts {
    let mut info = RequirementArtifacts {
        req_id: req_id.to_owned(),
        req_dir: req_dir.to_path_buf(),
        ..RequirementArtifacts::default()
    };
    let original_path = req_dir.join("原始需求.md");
    if original_path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        info.has_original = true;
    }
    let handoff_path = req_dir.join("handoff.md");
    if handoff_path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        info.has_handoff = true;
        if let Ok(raw) = read_regular(&handoff_path, 128 * 1024) {
            info.handoff_lines = String::from_utf8_lossy(&raw).lines().count();
        }
    }
    let assets_dir = req_dir.join("assets");
    if assets_dir.symlink_metadata().is_ok_and(|m| m.is_dir())
        && let Ok(rd) = fs::read_dir(&assets_dir)
    {
        for entry in rd.flatten() {
            let Ok(ty) = entry.file_type() else {
                continue;
            };
            if !ty.is_file() || ty.is_symlink() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if Path::new(&name)
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(is_allowed_image_ext)
            {
                info.assets.push(name);
            }
        }
        info.assets.sort();
    }
    if let Ok(rd) = fs::read_dir(req_dir) {
        for entry in rd.flatten() {
            let Ok(ty) = entry.file_type() else {
                continue;
            };
            if !ty.is_file() || ty.is_symlink() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.starts_with('.')
                || name == "需求.md"
                || name == "原始需求.md"
                || name == "handoff.md"
            {
                continue;
            }
            info.extra_docs.push(name);
        }
        info.extra_docs.sort();
    }
    info
}

/// 将 `HandoffDigest` 渲染为固定五段结构的 Markdown，按段分配行预算以保证 `<= 120` 行且不截断「下一步」。
pub fn format_handoff_markdown(digest: &HandoffDigest) -> String {
    let ts = if digest.updated_at.trim().is_empty() {
        jiff::Zoned::now()
            .strftime("%Y-%m-%d %H:%M:%S %z")
            .to_string()
    } else {
        digest.updated_at.trim().to_owned()
    };
    let clean_inline = |s: &str| s.replace('\r', "").replace('\n', " ").trim().to_owned();
    let has_evidence = digest.evidence_refs.iter().any(|s| !s.trim().is_empty());

    // 固定框架行：标题(2)+说明(2)+目标(3)+四/五段标题与空行(15或18)。
    let section_count = if has_evidence { 5 } else { 4 };
    let header_lines = 4 + 3 + section_count * 2;
    let total_item_budget = MAX_HANDOFF_LINES
        .saturating_sub(header_lines)
        .max(section_count);

    let raw_sections: Vec<(&str, Vec<String>, usize)> = {
        let mut secs = vec![
            (
                "2. 已完成",
                digest
                    .completed
                    .iter()
                    .map(|s| clean_inline(s))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>(),
                18usize,
            ),
            (
                "3. 关键决策",
                digest
                    .decisions
                    .iter()
                    .map(|s| clean_inline(s))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>(),
                16usize,
            ),
            (
                "4. 阻塞与风险",
                digest
                    .blockers_or_risks
                    .iter()
                    .map(|s| clean_inline(s))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>(),
                14usize,
            ),
            (
                "5. 下一步",
                digest
                    .next_actions
                    .iter()
                    .map(|s| clean_inline(s))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>(),
                14usize,
            ),
        ];
        if has_evidence {
            secs.push((
                "证据引用",
                digest
                    .evidence_refs
                    .iter()
                    .map(|s| clean_inline(s))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>(),
                14usize,
            ));
        }
        secs
    };

    // 先为每段分配保底行（至少 1 行，且「下一步」优先保留至少 4 行或实际条数），再按需分配剩余预算。
    let mut allocs: Vec<usize> = raw_sections
        .iter()
        .map(|(title, items, cap)| {
            let need = items.len().clamp(1, *cap);
            if *title == "5. 下一步" {
                need.min(4)
            } else {
                need.min(2)
            }
        })
        .collect();
    let mut used: usize = allocs.iter().sum();
    if used < total_item_budget {
        let mut spare = total_item_budget - used;
        for (i, (_, items, cap)) in raw_sections.iter().enumerate() {
            let want = items.len().clamp(1, *cap);
            if want > allocs[i] && spare > 0 {
                let extra = (want - allocs[i]).min(spare);
                allocs[i] += extra;
                spare -= extra;
            }
        }
    } else if used > total_item_budget {
        for a in &mut allocs {
            if used <= total_item_budget {
                break;
            }
            if *a > 1 {
                *a -= 1;
                used -= 1;
            }
        }
    }

    let mut lines: Vec<String> = Vec::with_capacity(MAX_HANDOFF_LINES);
    lines.push(format!(
        "# {} · Handoff 交接摘要",
        clean_inline(&digest.req_id)
    ));
    lines.push(String::new());
    lines.push(format!(
        "> 更新时间：{ts}  |  覆盖式滚动摘要（上限 {MAX_HANDOFF_LINES} 行）"
    ));
    lines.push(String::new());
    lines.push("## 1. 目标".into());
    let goal = clean_inline(&digest.goal);
    lines.push(if goal.is_empty() {
        "（待补充）".into()
    } else {
        goal
    });
    lines.push(String::new());
    for (idx, (title, items, _)) in raw_sections.iter().enumerate() {
        lines.push(format!("## {title}"));
        let max_items = allocs[idx].max(1);
        if items.is_empty() {
            lines.push("- （暂无）".into());
        } else if items.len() <= max_items {
            for item in items {
                lines.push(format!("- {item}"));
            }
        } else {
            let show = max_items.saturating_sub(1);
            for item in items.iter().take(show) {
                lines.push(format!("- {item}"));
            }
            let omitted = items.len() - show;
            lines.push(format!("- …（已压缩省略 {omitted} 条旧条目）"));
        }
        lines.push(String::new());
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn infer_image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

fn backup_recovery_copy(data_dir: &Path, doc_id: &str, ext: &str, old_bytes: &[u8]) {
    let history = data_dir.join("recovery");
    let dir_ok = match private_directory(&history) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => require_directory(&history).is_ok(),
        Err(_) => false,
    };
    if !dir_ok {
        return;
    }
    let name = format!("{doc_id}-{}.{ext}", Uuid::new_v4());
    if let Ok(mut temp) = tempfile::NamedTempFile::new_in(&history)
        && temp.write_all(old_bytes).is_ok()
        && temp.as_file().sync_all().is_ok()
    {
        let _ = temp.persist_noclobber(history.join(name));
    }
}

fn is_allowed_image_ext(ext: &str) -> bool {
    let lower = ext.trim().to_ascii_lowercase();
    ALLOWED_IMAGE_EXTS.iter().any(|e| *e == lower)
}

/// 安全 URL 百分号解码（仅返回合法 UTF-8）。
fn decode_percent_utf8_ws(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Ok(hi), Ok(lo)) = (
                std::str::from_utf8(&bytes[i + 1..i + 2]),
                std::str::from_utf8(&bytes[i + 2..i + 3]),
            )
            && let (Ok(h), Ok(l)) = (u8::from_str_radix(hi, 16), u8::from_str_radix(lo, 16))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn sanitize_asset_filename(name: &str) -> String {
    let path = Path::new(name.trim());
    let raw_stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let raw_ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()));
    let stem_clean: String = raw_stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem_trimmed = stem_clean.trim_matches(|c| c == '.' || c == '_' || c == '-');
    let mut stem = if stem_trimmed.is_empty() {
        "image".to_owned()
    } else {
        stem_trimmed.to_owned()
    };
    if stem.len() > 70 {
        stem.truncate(70);
    }
    match raw_ext {
        Some(ext) => format!("{stem}.{ext}"),
        None => format!("{stem}.png"),
    }
}

fn atomic_write_regular(path: &Path, content: &[u8]) -> io::Result<()> {
    if let Ok(meta) = path.symlink_metadata()
        && !meta.is_file()
    {
        return Err(io::Error::other(format!(
            "目标不是普通文件或为符号链接，拒绝写入：{}",
            path.display()
        )));
    }
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("目标文件缺少父目录"))?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(content)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn validate_req_id_token(req_id: &str) -> io::Result<&str> {
    let id = req_id.trim();
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") || id.len() > 128
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("需求 ID 非法：{id}"),
        ));
    }
    Ok(id)
}

impl LocalVault {
    /// 安全定位指定需求 ID 对应的目录（拒绝符号链接与目录越界）。
    pub fn resolve_requirement_dir(&self, req_id: &str) -> io::Result<PathBuf> {
        self.check()?;
        let id = validate_req_id_token(req_id)?;
        let req_root = self.root().join(&self.binding.layout.requirements);
        if require_directory(&req_root).is_err() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("文档库中未找到需求目录：{}", req_root.display()),
            ));
        }
        let vault_canon = self.root().canonicalize()?;
        let prefix = format!("{id}__");
        let mut stack = vec![(req_root, 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 4 {
                continue;
            }
            if dir.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
                continue;
            }
            let Ok(rd) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in rd.flatten() {
                let Ok(ty) = entry.file_type() else {
                    continue;
                };
                if ty.is_symlink() || !ty.is_dir() {
                    continue;
                }
                let os_name = entry.file_name();
                let Some(name) = os_name.to_str() else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                let full = entry.path();
                if name == id || name.starts_with(&prefix) {
                    let canon = full.canonicalize()?;
                    if !canon.starts_with(&vault_canon) {
                        return Err(io::Error::other(format!(
                            "需求目录越出文档库边界：{}",
                            full.display()
                        )));
                    }
                    return Ok(canon);
                }
                stack.push((full, depth + 1));
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("未找到需求 {id} 的目录，请确认需求已建档"),
        ))
    }

    /// 将索引中的相对路径（含库内、`@project/` 与 `@extra/<id>/`）安全映射为真实磁盘路径。
    fn resolve_indexed_disk_path(&self, vault_root_canon: &Path, rel: &Path) -> Option<PathBuf> {
        if let Some(sub) = strip_project_prefix(rel) {
            if !sub.components().all(|c| matches!(c, Component::Normal(_))) {
                return None;
            }
            return Some(self.entry.root.path.join(sub));
        }
        if let Some((extra_id, sub)) = parse_extra_path(rel) {
            if !sub.components().all(|c| matches!(c, Component::Normal(_))) {
                return None;
            }
            let (base, _) = self.resolve_extra_dir(extra_id).ok()?;
            return Some(base.join(sub));
        }
        if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            return None;
        }
        Some(vault_root_canon.join(rel))
    }

    /// 检查指定需求的三层产物存在状态与附件清单。
    pub fn inspect_requirement_artifacts(&self, req_id: &str) -> io::Result<RequirementArtifacts> {
        let dir = self.resolve_requirement_dir(req_id)?;
        Ok(inspect_requirement_dir_artifacts(req_id.trim(), &dir))
    }

    /// 直接按已知相对需求目录路径检查产物（避免重复遍历整棵 `knowledge/需求/`）。
    pub fn inspect_requirement_dir_artifacts_at(
        &self,
        req_id: &str,
        req_dir_rel: &Path,
    ) -> io::Result<RequirementArtifacts> {
        if !req_dir_rel
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            return self.inspect_requirement_artifacts(req_id);
        }
        let candidate = self.root().join(req_dir_rel);
        if candidate.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            Ok(inspect_requirement_dir_artifacts(req_id.trim(), &candidate))
        } else {
            self.inspect_requirement_artifacts(req_id)
        }
    }

    /// 直接按已知相对需求目录路径读取 `handoff.md`（不存在返回 `Ok(None)`，避免全树遍历）。
    pub fn read_requirement_handoff_at(
        &self,
        req_id: &str,
        req_dir_rel: &Path,
    ) -> io::Result<Option<String>> {
        if !req_dir_rel
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            return self.read_requirement_handoff(req_id);
        }
        let dir = self.root().join(req_dir_rel);
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return self.read_requirement_handoff(req_id);
        }
        let path = dir.join("handoff.md");
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
            Ok(meta) if !meta.is_file() => Err(io::Error::other(format!(
                "handoff.md 不是普通文件或为符号链接：{}",
                path.display()
            ))),
            Ok(_) => {
                let bytes = read_regular(&path, 128 * 1024)?;
                String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
            }
        }
    }

    /// 读取指定需求的 `handoff.md` 内容（不存在时返回 `Ok(None)`）。
    pub fn read_requirement_handoff(&self, req_id: &str) -> io::Result<Option<String>> {
        let dir = self.resolve_requirement_dir(req_id)?;
        let path = dir.join("handoff.md");
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
            Ok(meta) if !meta.is_file() => Err(io::Error::other(format!(
                "handoff.md 不是普通文件或为符号链接：{}",
                path.display()
            ))),
            Ok(_) => {
                let bytes = read_regular(&path, 128 * 1024)?;
                String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
            }
        }
    }

    /// 从需求文档路径或编号中提取 4 位年份（供桌面端与 MCP 共用）。
    pub fn extract_req_year(path: Option<&Path>, id: &str) -> Option<String> {
        if let Some(p) = path {
            for comp in p.components() {
                if let Some(s) = comp.as_os_str().to_str()
                    && s.len() == 4
                    && s.bytes().all(|b| b.is_ascii_digit())
                    && (s.starts_with("20") || s.starts_with("19"))
                {
                    return Some(s.to_owned());
                }
            }
        }
        let rest = id.strip_prefix("REQ-").unwrap_or(id);
        let prefix = rest.get(..4)?;
        (prefix.bytes().all(|b| b.is_ascii_digit())
            && (prefix.starts_with("20") || prefix.starts_with("19")))
        .then(|| prefix.to_owned())
    }

    /// 在已持有登记锁的前提下写入 `handoff.md`。
    fn compact_requirement_handoff_locked(
        &self,
        id: &str,
        digest: &HandoffDigest,
    ) -> io::Result<PathBuf> {
        let dir = self.resolve_requirement_dir(id)?;
        let mut normalized = digest.clone();
        normalized.req_id = id.to_owned();
        let content = format_handoff_markdown(&normalized);
        let dest = dir.join("handoff.md");
        if let Ok(prev) = read_regular(&dest, 128 * 1024) {
            backup_recovery_copy(&self.data(), id, "md", &prev);
        }
        atomic_write_regular(&dest, content.as_bytes())?;
        Ok(dest)
    }

    /// 将 `HandoffDigest` 覆盖压缩写入 `<req_dir>/handoff.md`（固定五段结构，硬上限 120 行，持登记锁并备份前像）。
    pub fn compact_requirement_handoff(
        &self,
        req_id: &str,
        digest: &HandoffDigest,
    ) -> io::Result<PathBuf> {
        let _lock = self.registry.lock_workspace(self.workspace())?;
        let id = validate_req_id_token(req_id)?;
        self.compact_requirement_handoff_locked(id, digest)
    }

    /// 带乐观冲突保护的五段 `handoff.md` 覆盖压缩写入（供桌面端内联编辑使用）。
    /// 在持有登记锁期间比对 `expected_before` 并写回，避免 TOCTOU 竞态。
    pub fn compact_requirement_handoff_checked(
        &self,
        req_id: &str,
        digest: &HandoffDigest,
        expected_before: Option<&str>,
    ) -> io::Result<PathBuf> {
        let _lock = self.registry.lock_workspace(self.workspace())?;
        let id = validate_req_id_token(req_id)?;
        let current = self.read_requirement_handoff(id)?;
        if current.as_deref() != expected_before {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "handoff.md 已被外部修改，请先刷新核对后再保存",
            ));
        }
        self.compact_requirement_handoff_locked(id, digest)
    }

    /// 追加用户提交的原始需求文本与图片附件至 `<req_dir>/原始需求.md` 与 `<req_dir>/assets/`（持登记锁并备份前像）。
    pub fn append_original_requirement(
        &self,
        req_id: &str,
        text: Option<&str>,
        image_sources: &[PathBuf],
    ) -> io::Result<(PathBuf, Vec<String>)> {
        let _lock = self.registry.lock_workspace(self.workspace())?;
        let id = validate_req_id_token(req_id)?;
        self.append_original_locked(id, text, image_sources)
    }

    /// 新建和后续追加共用一条持锁写入路径，保留用户给出的空格和换行。
    fn append_original_locked(
        &self,
        id: &str,
        text: Option<&str>,
        image_sources: &[PathBuf],
    ) -> io::Result<(PathBuf, Vec<String>)> {
        let trimmed_text = text.filter(|s| !s.trim().is_empty());
        if trimmed_text.is_none() && image_sources.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "请至少填写原始需求文本或附带一张图片",
            ));
        }
        let dir = self.resolve_requirement_dir(id)?;
        let vault_canon = self.root().canonicalize()?;
        let ts_slug = jiff::Zoned::now().strftime("%Y%m%d-%H%M%S").to_string();
        let ts_human = jiff::Zoned::now()
            .strftime("%Y-%m-%d %H:%M:%S %z")
            .to_string();

        // 先完整校验所有图片，避免半写入。
        let mut validated: Vec<(PathBuf, String)> = Vec::with_capacity(image_sources.len());
        for src in image_sources {
            let meta = src.symlink_metadata().map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("无法访问附件文件（{}）：{e}", src.display()),
                )
            })?;
            if !meta.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("附件必须为普通文件且禁止符号链接：{}", src.display()),
                ));
            }
            if meta.len() > MAX_ASSET_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("附件图片超过 16 MiB 上限：{}", src.display()),
                ));
            }
            let ext_ok = src
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(is_allowed_image_ext);
            if !ext_ok {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "不支持的图片扩展名（仅支持 png/jpg/jpeg/webp/gif）：{}",
                        src.display()
                    ),
                ));
            }
            let base = src
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("image.png");
            validated.push((src.clone(), sanitize_asset_filename(base)));
        }

        let mut saved_names: Vec<String> = Vec::with_capacity(validated.len());
        if !validated.is_empty() {
            let assets_dir = dir.join("assets");
            match assets_dir.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir(&assets_dir)?;
                }
                Err(e) => return Err(e),
                Ok(m) if !m.is_dir() => {
                    return Err(io::Error::other(format!(
                        "assets 目录异常或为符号链接：{}",
                        assets_dir.display()
                    )));
                }
                Ok(_) => {}
            }
            let assets_canon = assets_dir.canonicalize()?;
            if !assets_canon.starts_with(&vault_canon) {
                return Err(io::Error::other("assets 目录越出文档库边界"));
            }
            for (idx, (src, clean_name)) in validated.into_iter().enumerate() {
                // 同秒同名截图不覆盖前次附件，文件增长也不能绕过读取上限。
                let candidate = format!("{ts_slug}-{idx}-{}-{clean_name}", Uuid::new_v4().simple());
                let dest = assets_canon.join(&candidate);
                let bytes = read_regular(&src, MAX_ASSET_BYTES)?;
                let mut tmp = tempfile::NamedTempFile::new_in(&assets_canon)?;
                tmp.write_all(&bytes)?;
                tmp.as_file().sync_all()?;
                tmp.persist_noclobber(&dest).map_err(|e| e.error)?;
                saved_names.push(candidate);
            }
        }

        let original_path = dir.join("原始需求.md");
        let existing = match original_path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                format!("# {id} · 原始需求存档\n\n> 只追加保留用户提交的原始文本与截图附件。\n")
            }
            Err(e) => return Err(e),
            Ok(m) if !m.is_file() => {
                return Err(io::Error::other(format!(
                    "原始需求.md 不是普通文件或为符号链接：{}",
                    original_path.display()
                )));
            }
            Ok(_) => {
                let bytes = read_regular(&original_path, LIMIT)?;
                backup_recovery_copy(&self.data(), id, "md", &bytes);
                String::from_utf8(bytes)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
            }
        };

        let mut next = existing;
        if !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(&format!("\n## 追加记录 · {ts_human}\n\n"));
        if let Some(txt) = trimmed_text {
            next.push_str(txt);
            next.push('\n');
            if !saved_names.is_empty() {
                next.push('\n');
            }
        }
        for name in &saved_names {
            next.push_str(&format!("![{name}](assets/{name})\n"));
        }
        if next.len() as u64 > LIMIT {
            return Err(io::Error::other("原始需求归档将超过 4 MiB，保留已有记录"));
        }
        atomic_write_regular(&original_path, next.as_bytes())?;
        Ok((original_path, saved_names))
    }

    /// 将需求中沉淀出的长期结论晋升为 `knowledge/知识/` 下的正式知识文档（保留 Obsidian 双链）。
    pub fn promote_requirement_knowledge(
        &self,
        req_id: &str,
        title: &str,
        slug: &str,
        body: &str,
    ) -> io::Result<PathBuf> {
        let id = validate_req_id_token(req_id)?;
        let title_clean = title.trim();
        if title_clean.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "知识文档标题不能为空",
            ));
        }
        let body_clean = body.trim();
        if body_clean.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "知识文档正文不能为空",
            ));
        }
        let know_id = format!(
            "KNOW-{}-{}",
            jiff::Zoned::now().strftime("%Y%m%d"),
            Uuid::new_v4().simple().to_string()[..6].to_ascii_uppercase()
        );
        let stripped_body = body_clean
            .lines()
            .filter(|l| !l.trim_start().starts_with("# "))
            .collect::<Vec<_>>()
            .join("\n");
        let full_body = format!(
            "# {title_clean}\n\n> 来源需求：[[{id}]]\n\n{}\n",
            stripped_body.trim()
        );
        let draft = gitspace_domain::documents::Draft {
            id: know_id,
            kind: Kind::Knowledge,
            title: title_clean.to_owned(),
            slug: (!slug.trim().is_empty()).then(|| slug.trim().to_owned()),
            tags: Vec::new(),
            body: full_body,
        };
        let page =
            gitspace_application::documents::create_document(self, &draft).map_err(
                |e| match e {
                    SaveError::Conflict(_) => io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "创建知识文档失败 · 目标文件已存在或发生并发冲突",
                    ),
                    SaveError::Refused(err) => {
                        io::Error::new(err.kind(), format!("创建知识文档失败 · {err}"))
                    }
                },
            )?;
        Ok(self.root().join(&page.path))
    }
}
