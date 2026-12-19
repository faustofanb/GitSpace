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
use crate::identity;
use gitspace_application::{
    documents::{DocumentStore, Library, Page, SaveError, Sources, WritePlan},
    policy::Fingerprint,
};
use gitspace_domain::{
    DirectoryIdentity, WorkspaceKey,
    documents::{Document, Layout},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;
pub use watch::DocumentWatch;

/// 单文件输入上限。超出时保留原文和上次可用索引。
const LIMIT: u64 = 4 * 1024 * 1024;

/// 初始化前可选的本区命名和新根位置。现有目录不予接管。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    schema_version: u32,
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
        let catalog = self.load()?;
        if catalog.active != Some(entry.key)
            || catalog.find(entry.key)? != entry
            || identity(&entry.root.path)? != entry.root
        {
            return Err(io::Error::other("工作区、挂载卷或登记版本变化，请重新载入"));
        }
        require_directory(&self.folder(entry.key))
    }

    /// 只对照注册表中的目录预留信息，绝不遍历其他工作区的文档或挂载卷。
    fn check_vault_scope(&self, entry: &WorkspaceRef, path: &Path) -> io::Result<()> {
        let managed = entry.root.path.join(".gitspace-v2/vault");
        if !path.is_absolute()
            || path.starts_with(self.directory())
            || self.directory().starts_with(path)
        {
            return Err(io::Error::other("文档根必须与登记数据目录分离"));
        }
        for other in self.load()?.workspaces {
            if (path != managed && path.starts_with(&other.root.path))
                || other.root.path.starts_with(path)
            {
                return Err(io::Error::other("自选文档根不能与客户目录重叠"));
            }
            if other.key == entry.key {
                continue;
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

    /// 只查本机绑定和根身份，不读取既有未知位置的任何原文。
    pub fn inspect_vault(&self, entry: &WorkspaceRef) -> io::Result<VaultStatus> {
        self.check_entry(entry)?;
        let folder = self.folder(entry.key);
        match read_json::<Binding>(&folder.join("vault.json")) {
            Ok(binding) => {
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
                || path.starts_with(&entry.root.path)
            {
                return Err(io::Error::other(
                    "自选文档根必须是工作区与数据目录之外的独立新位置",
                ));
            }
            (path.clone(), identity(parent)?)
        } else {
            let managed = entry.root.path.join(".gitspace-v2");
            missing(&managed)?;
            (managed.join("vault"), entry.root.clone())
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
        if plan.settings.root.is_none() {
            private_directory(&plan.workspace.root.path.join(".gitspace-v2"))?;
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

/// 不可变本区投影。缓存异常时原文仍可查看与搜索。
#[derive(Clone, Debug)]
pub struct Shelf {
    /// 本次核对后的有效文档、关系和异常。
    pub library: Library,
    /// 缓存未能发布的原因。原文保存与缓存更新分别报告。
    pub warning: Option<String>,
    sources: Sources,
    revision: Fingerprint,
}

impl LocalVault {
    /// 只向调用方暴露已确认的位置。
    pub fn root(&self) -> &Path {
        &self.binding.location.path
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
        for name in [&current.layout.requirements, &current.layout.knowledge] {
            require_directory(&self.root().join(name))?;
        }
        Ok(())
    }

    /// 从受管根逐段核对，绝不通过软链或父目录组件读写。
    pub(super) fn location(&self, relative: &Path, create: bool) -> io::Result<PathBuf> {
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

    /// 原文读取不依赖缓存。拒绝跨目录硬链接和不可无损表示的文件。
    fn raw(&self, path: &Path) -> io::Result<Arc<str>> {
        let file = self.location(path, false)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if file.symlink_metadata()?.nlink() != 1 {
                return Err(io::Error::other("文档有额外硬链接，已停止读取"));
            }
        }
        let bytes = read_regular(&file, LIMIT)?;
        String::from_utf8(bytes)
            .map(Arc::from)
            .map_err(|_| io::Error::other("文档不是 UTF-8，请在外部核对原文"))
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

    /// 只枚举布局声明的目录。任何不可读子树均禁止作为批量删除依据。
    fn paths(&self) -> io::Result<BTreeSet<PathBuf>> {
        let mut dirs = vec![
            PathBuf::from(&self.layout().requirements),
            PathBuf::from(&self.layout().knowledge),
        ];
        let mut paths = BTreeSet::new();
        while let Some(relative) = dirs.pop() {
            let dir = self.root().join(&relative);
            require_directory(&dir)?;
            if dir.canonicalize()? != dir {
                return Err(io::Error::other("文档目录越界"));
            }
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                if entry.file_name().as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                let path = relative.join(entry.file_name());
                let ty = entry.file_type()?;
                if ty.is_symlink() {
                    return Err(io::Error::other("文档目录含软链，已保留上次有效索引"));
                }
                if ty.is_dir() {
                    if path.components().count() > 32 {
                        return Err(io::Error::other("文档嵌套超过 32 层，保留已有索引"));
                    }
                    dirs.push(path);
                } else if self.layout().kind(&path).is_some() {
                    if !ty.is_file() {
                        return Err(io::Error::other("文档位置是链接或特殊文件"));
                    }
                    paths.insert(path);
                }
            }
        }
        Ok(paths)
    }

    /// 监听按路径合并。确认写入、首次打开、溢出与手动重建时核对全体原文。
    pub(super) fn collect(
        &self,
        previous: Option<&Shelf>,
        changed: Option<&BTreeSet<PathBuf>>,
    ) -> io::Result<Sources> {
        self.check()?;
        let mut sources = Sources::new();
        let paths = if let (Some(old), Some(paths)) = (previous, changed) {
            sources = old.sources.clone();
            paths.clone()
        } else {
            self.paths()?
        };
        for path in paths {
            let raw = match self.raw(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound && changed.is_some() => {
                    sources.remove(&path);
                    continue;
                }
                result => result?,
            };
            let parsed = match previous.and_then(|old| old.sources.get(&path)) {
                Some(Ok(page)) if raw == page.raw => Ok(page.clone()),
                _ => Page::parse(self.workspace(), self.layout(), path.clone(), raw).map(Arc::new),
            };
            sources.insert(path, parsed);
        }
        self.check()?;
        Ok(sources)
    }

    /// 核对全部文件。强制重建只替换验证通过的临时索引。
    pub fn refresh(&self, old: Option<&Shelf>, rebuild: bool) -> io::Result<Shelf> {
        self.update(old, None, rebuild)
    }

    /// 扫描和索引发布共用工作区锁。离线或登记漂移直接失败，调用方保留旧界面。
    fn update(
        &self,
        old: Option<&Shelf>,
        paths: Option<&BTreeSet<PathBuf>>,
        rebuild: bool,
    ) -> io::Result<Shelf> {
        if old.is_some_and(|s| s.library.workspace != self.workspace()) {
            return Err(io::Error::other("不允许跨区增量更新"));
        }
        let _lock = self.registry.lock_registry()?;
        let sources = self.collect(old, paths)?;
        let library = Library::assemble(self.workspace(), &sources);
        let revision = library.fingerprint()?;
        let mut shelf = Shelf {
            library,
            sources,
            revision,
            warning: None,
        };
        if shelf.library.issues.is_empty() {
            if let Err(error) = self.project(&shelf, rebuild) {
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
            let name = format!("{}-{}.md", old.document.key.id, Uuid::new_v4());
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
