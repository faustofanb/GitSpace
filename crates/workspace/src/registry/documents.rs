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
    documents::{DocumentStore, Library, Page, SaveError, Sources, WritePlan},
    policy::Fingerprint,
};
use gitspace_domain::{
    DirectoryIdentity, WorkspaceKey,
    documents::{
        Document, ExtraDocDir, Kind, Layout, PROJECT_PREFIX, is_extra_path, is_project_path,
        is_sensitive_doc_name, parse_extra_path, strip_project_prefix,
    },
};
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
const PROJECT_SKIP_DIRS: &[&str] = &[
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
        let _guard = self.lock_registry()?;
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
        let _guard = self.lock_registry()?;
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
            if check_path.starts_with(self.directory()) || self.directory().starts_with(&check_path)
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
            let folder = self.folder(other.key);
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
        let _guard = self.lock_registry()?;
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
            registry: self.clone(),
            entry: entry.clone(),
            binding,
        };
        vault.check()?;
        Ok(vault)
    }

    /// 只查本机绑定和根身份，自动识别空 `.gitspace-vault` 并平滑切换至含文档的 `<workspace>/knowledge`。
    pub fn inspect_vault(&self, entry: &WorkspaceRef) -> io::Result<VaultStatus> {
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
                    if let Ok(_guard) = self.lock_registry()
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
            if let Ok(_guard) = self.lock_registry()
                && let Ok(vault) =
                    self.bind_existing_vault_locked(entry, custom.clone(), &mut layout)
            {
                return Ok(VaultStatus::Ready(vault));
            }
        }
        if settings.root.is_none() && has_knowledge_md {
            let mut layout = settings.layout.clone();
            if let Ok(_guard) = self.lock_registry()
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
        let _guard = self.lock_registry()?;
        if !matches!(self.inspect_vault(&plan.workspace)?,VaultStatus::Proposed(current) if current==plan)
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
            if seen > 256 {
                return false;
            }
            if item.file_name().as_encoded_bytes().starts_with(b".") {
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

/// 文件元数据轻量指纹，用于在全量扫描时零读取复用未改动文档。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    size: u64,
    modified_ns: i128,
    inode: u64,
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

/// 文档读取结果，区分超大/二进制快跳与正常 UTF-8 原文。
enum RawRead {
    Text(Arc<str>),
    SkippedLargeOrBinary,
}

/// 不可变本区投影。缓存异常时原文仍可查看与搜索。
#[derive(Clone, Debug)]
pub struct Shelf {
    /// 本次核对后的有效文档、关系和异常。
    pub library: Library,
    /// 缓存未能发布的原因。原文保存与缓存更新分别报告。
    pub warning: Option<String>,
    /// 本次索引因超过 4 MiB 上限或包含二进制内容而快速跳过的文件数。
    pub skipped_large: usize,
    /// 本次刷新通过元数据指纹直接复用内存解析结果的文档数。
    pub reused_cached: usize,
    pub(crate) stamps: BTreeMap<PathBuf, FileStamp>,
    sources: Sources,
    revision: Fingerprint,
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
        if canon.starts_with(self.registry.directory())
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

    /// 安全校验文件路径与硬链接边界，并按需跳过超大/二进制文件（供大库按需索引复用）。
    fn raw_checked(
        &self,
        path: &Path,
        skip_large_or_binary: bool,
    ) -> io::Result<(RawRead, FileStamp)> {
        let file = self.location(path, false)?;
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
        if skip_large_or_binary && meta.len() > LIMIT {
            return Ok((RawRead::SkippedLargeOrBinary, stamp));
        }
        let mut reader = File::open(&file)?.take(LIMIT + 1);
        let mut head = [0u8; 8192];
        let mut head_len = 0usize;
        while head_len < head.len() {
            let n = reader.read(&mut head[head_len..])?;
            if n == 0 {
                break;
            }
            head_len += n;
        }
        if skip_large_or_binary && is_probably_binary(&head[..head_len]) {
            return Ok((RawRead::SkippedLargeOrBinary, stamp));
        }
        let mut bytes = Vec::with_capacity(head_len.min(meta.len() as usize));
        bytes.extend_from_slice(&head[..head_len]);
        reader.read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            if skip_large_or_binary {
                return Ok((RawRead::SkippedLargeOrBinary, stamp));
            }
            return Err(io::Error::other("文件超过 4 MiB 上限"));
        }
        let text = String::from_utf8(bytes)
            .map(Arc::from)
            .map_err(|_| io::Error::other("文档不是 UTF-8，请在外部核对原文"))?;
        Ok((RawRead::Text(text), stamp))
    }

    /// 原文读取不依赖缓存。拒绝跨目录硬链接和不可无损表示的文件。
    fn raw(&self, path: &Path) -> io::Result<Arc<str>> {
        match self.raw_checked(path, false)?.0 {
            RawRead::Text(text) => Ok(text),
            RawRead::SkippedLargeOrBinary => Err(io::Error::other("文件超过 4 MiB 上限")),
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
                        let skip = PROJECT_SKIP_DIRS
                            .iter()
                            .any(|s| s.eq_ignore_ascii_case(name))
                            || self.layout().is_excluded_path(&rel);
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

    /// 从文档库根目录遍历全部非隐藏 Markdown 与启用的脚本文档，并合并项目文档与额外目录。
    fn paths(&self) -> io::Result<BTreeSet<PathBuf>> {
        let mut dirs = vec![PathBuf::new()];
        let mut paths = BTreeSet::new();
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
                    return Err(io::Error::other("文档库内检测到符号链接，已停止索引"));
                }
                if ty.is_dir() {
                    let name = entry.file_name();
                    let excluded = name.to_str().is_some_and(|n| {
                        self.layout().is_excluded_path(&path)
                            || PROJECT_SKIP_DIRS.iter().any(|s| s.eq_ignore_ascii_case(n))
                    });
                    if !excluded && path.components().count() <= 32 {
                        dirs.push(path);
                    }
                } else if ty.is_file() && self.layout().kind(&path).is_some() {
                    paths.insert(path);
                }
            }
        }
        paths.extend(self.project_paths());
        paths.extend(self.extra_paths());
        Ok(paths)
    }

    /// 监听按路径合并。项目文档异常绝不污染 `sources` / `issues` 以免冻结文档库索引。
    pub(crate) fn collect(
        &self,
        previous: Option<&Shelf>,
        changed: Option<&BTreeSet<PathBuf>>,
    ) -> io::Result<Sources> {
        Ok(self
            .collect_cancellable(previous, changed, &CancelToken::new())?
            .0)
    }

    /// 可取消的文档收集：每 64 个文件检查取消令牌，基于文件元数据指纹零读取复用未改文档，并快速跳过超大或二进制文件。
    pub(crate) fn collect_cancellable(
        &self,
        previous: Option<&Shelf>,
        changed: Option<&BTreeSet<PathBuf>>,
        cancel: &CancelToken,
    ) -> io::Result<(Sources, BTreeMap<PathBuf, FileStamp>, usize, usize)> {
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
        }
        self.check()?;
        let mut sources = Sources::new();
        let mut stamps = BTreeMap::new();
        let mut skipped_large = 0usize;
        let mut reused_cached = 0usize;
        let paths = if let (Some(old), Some(paths)) = (previous, changed) {
            sources = old.sources.clone();
            stamps = old.stamps.clone();
            paths.clone()
        } else {
            self.paths()?
        };
        for (idx, path) in paths.into_iter().enumerate() {
            if idx.is_multiple_of(64) && cancel.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
            }
            let project = is_project_path(&path)
                || parse_extra_path(&path)
                    .and_then(|(id, _)| self.layout().extra_dir(id))
                    .is_some_and(|d| !d.writable);
            let located = self.location(&path, false);
            let meta = located.and_then(|f| f.symlink_metadata());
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
                            if project {
                                sources.remove(&path);
                                stamps.remove(&path);
                            } else {
                                sources.insert(
                                    path.clone(),
                                    Err("文档有额外硬链接，已停止读取".into()),
                                );
                                stamps.remove(&path);
                            }
                            continue;
                        }
                    }
                    FileStamp::from_meta(m)
                }
                Ok(_) => {
                    if project {
                        sources.remove(&path);
                    } else {
                        sources.insert(path.clone(), Err("目标不是普通文件".into()));
                    }
                    stamps.remove(&path);
                    continue;
                }
                Err(e) => {
                    sources.insert(path.clone(), Err(e.to_string()));
                    stamps.remove(&path);
                    continue;
                }
            };
            // 元数据未变且上一版已成功解析时，直接复用 Arc<Page>，零磁盘内容读取。
            if let Some(old) = previous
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
                sources.remove(&path);
                stamps.remove(&path);
                continue;
            }
            let (raw, actual_stamp) = match self.raw_checked(&path, true) {
                Ok((RawRead::SkippedLargeOrBinary, _)) => {
                    skipped_large += 1;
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
        Ok((sources, stamps, skipped_large, reused_cached))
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

    /// 可取消的文档扫描与索引发布实现。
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
        let _lock = self.registry.lock_registry()?;
        let (sources, stamps, skipped_large, reused_cached) =
            self.collect_cancellable(old, paths, cancel)?;
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
        }
        let library = Library::assemble(self.workspace(), &sources);
        let revision = library.fingerprint()?;
        let mut shelf = Shelf {
            library,
            sources,
            stamps,
            skipped_large,
            reused_cached,
            revision,
            warning: None,
        };
        if shelf.library.issues.is_empty() {
            if let Err(error) = self.project_cancellable(&shelf, rebuild, cancel) {
                if error.kind() == io::ErrorKind::Interrupted {
                    return Err(error);
                }
                shelf.warning = Some(format!("索引未更新，改用原文查询 · {error}"));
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
        let _lock = self.registry.lock_registry()?;
        self.publish_locked(plan)
    }
}
impl LocalVault {
    /// 交付时持有登记和仓锁，复用相同的条件写入，不二次获取不可重入的文件锁。
    pub(crate) fn publish_locked(&self, plan: WritePlan) -> Result<(), SaveError> {
        self.check()?;
        let page = plan.proposed();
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
        let before = self.collect(None, None)?;
        plan.validate(&before)?;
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
        Ok(())
    }
}
