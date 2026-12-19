//! 本机新版登记。独立快照先落盘，只有成功替换索引才改变活动工作区。

pub(crate) mod actions;
mod delivery;
pub(crate) mod documents;
mod editor;
mod jobs;
pub mod mcp;
mod policy;
pub(crate) mod remote;
pub(crate) mod review;
mod rounds;
mod services;
pub(crate) mod trees;
mod validation;

use gitspace_application::{Catalog, Registration, Registry, WorkspaceRef};
use gitspace_domain::{WorkspaceKey, discovery::DiscoveryConfig};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

/// 系统用户数据目录下的独立命名空间，启动或预览不会创建文件。
#[derive(Clone, Debug)]
pub struct LocalRegistry {
    directory: PathBuf,
    /// 仅供服务端在用户选定范围内查询和返工，不改登记表的活动指针。
    pinned: Option<WorkspaceRef>,
}

/// 入口文件的格式标识，意外重名、未知字段及未来版本均不得覆写。
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    format: String,
    schema_version: u32,
    catalog: Catalog,
}

impl Index {
    /// 仅将切换需要的身份和版本写入索引。
    fn new(catalog: &Catalog) -> Self {
        Self {
            format: "gitspace-native".into(),
            schema_version: 1,
            catalog: catalog.clone(),
        }
    }
}

impl LocalRegistry {
    /// 与旧版配置、数据库及业务仓完全分开。路径不可用时不退回当前目录。
    pub fn for_user() -> io::Result<Self> {
        let base = dirs::data_local_dir()
            .filter(|p| p.is_absolute())
            .ok_or_else(|| io::Error::other("无法定位系统用户数据目录"))?;
        Ok(Self::at(base.join("GitSpace-Native-v1")))
    }

    /// 指定独占的新版目录，供装配和隔离测试使用。
    pub fn at(directory: PathBuf) -> Self {
        Self {
            directory,
            pinned: None,
        }
    }

    /// 向用户说明真实保存位置。
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// 每个工作区只读取自身的可选差量，不使用客户目录中的历史清单。
    pub fn settings_path(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("discovery.json")
    }

    /// 稳定身份决定目录，名称和仓路径都不能拼进用户数据路径。
    fn folder(&self, key: WorkspaceKey) -> PathBuf {
        self.directory.join(key.0.to_string())
    }

    /// 一个索引版本只指向一个不可变快照。
    fn snapshot_path(&self, entry: &WorkspaceRef) -> PathBuf {
        self.folder(entry.key)
            .join(format!("{}.json", entry.version))
    }

    /// 初次预览没有配置文件。已有区的错误应显式报告，不能静默改用默认值。
    pub(crate) fn discovery(&self, catalog: &Catalog, root: &Path) -> io::Result<DiscoveryConfig> {
        let Some(item) = catalog.workspaces.iter().find(|w| w.root.path == root) else {
            return Ok(DiscoveryConfig::default());
        };
        require_directory(&self.directory)?;
        require_directory(&self.folder(item.key))?;
        let path = self.settings_path(item.key);
        let config: DiscoveryConfig = match read_json(&path) {
            Ok(config) => config,
            Err(e) if e.kind() == io::ErrorKind::NotFound => DiscoveryConfig::default(),
            Err(e) => return Err(e),
        };
        config.validate().map_err(io::Error::other)?;
        Ok(config)
    }

    /// 切换、登记和策略启用共用同一锁。返回文件的生命周期覆盖比较与发布。
    fn lock_registry(&self) -> io::Result<File> {
        require_directory(&self.directory)?;
        let lock_path = self.directory.join("registry.lock");
        Self::exclusive(&lock_path)
    }

    /// 物理仓和资源门禁保留独立锁文件，不以文件存在与否推断进程存活。
    fn exclusive(lock_path: &Path) -> io::Result<File> {
        if let Ok(meta) = lock_path.symlink_metadata()
            && !meta.is_file()
        {
            return Err(io::Error::other("登记锁不是普通文件"));
        }
        let mut options = File::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let lock = options
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        lock.try_lock()
            .map_err(|_| io::Error::other("登记表正在写入，请稍后重试"))?;
        Ok(lock)
    }

    /// 仅在第一次确认时建立私有目录。先前存在的未知目录不自动采纳。
    fn initialize(&self) -> io::Result<()> {
        if !self.directory.is_absolute() {
            return Err(io::Error::other("登记目录必须是绝对路径"));
        }
        if let Some(parent) = self.directory.parent() {
            fs::create_dir_all(parent)?;
        }
        match private_directory(&self.directory) {
            Ok(()) => write_json(
                &self.directory.join("index.json"),
                &Index::new(&Catalog::default()),
                false,
            ),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => self.load().map(|_| ()),
            Err(e) => Err(e),
        }
    }
}

impl Registry for LocalRegistry {
    /// 新用户只得到空列表。已有未知目录或失效活动指针保留现场。
    fn load(&self) -> io::Result<Catalog> {
        match require_directory(&self.directory) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Catalog::default()),
            result => result?,
        }
        let index: Index = read_json(&self.directory.join("index.json")).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "登记索引不可读，请检查 {} · {error}",
                    self.directory.display()
                ),
            )
        })?;
        if index.format != "gitspace-native" || index.schema_version != 1 {
            return Err(io::Error::other("登记格式或版本不受支持，已保留原文件"));
        }
        index.catalog.validate()?;
        let mut catalog = index.catalog;
        if let Some(entry) = &self.pinned {
            if catalog.find(entry.key)? != entry {
                return Err(io::Error::other("工作区已重新登记"));
            }
            catalog.active = Some(entry.key);
        }
        Ok(catalog)
    }

    /// 快照的工作区键、根、版本和仓身份都必须一致。
    fn read(&self, entry: &WorkspaceRef) -> io::Result<Registration> {
        if self.pinned.as_ref().is_some_and(|scope| scope != entry) {
            return Err(io::Error::other("超出授权工作区"));
        }
        require_directory(&self.directory)?;
        require_directory(&self.folder(entry.key))?;
        let profile: Registration = read_json(&self.snapshot_path(entry))?;
        profile.validate(entry)?;
        Ok(profile)
    }

    /// 跨窗口互斥。原有文件从不原位截断，失败留下的未引用版本不自动恢复或重放。
    fn publish(
        &self,
        before: &Catalog,
        after: &Catalog,
        change: Option<&Registration>,
    ) -> io::Result<()> {
        if self.pinned.is_some() {
            return Err(io::Error::other("外部会话不可变更登记"));
        }
        after.validate()?;
        let active = after.find(
            after
                .active
                .ok_or_else(|| io::Error::other("缺少切换目标"))?,
        )?;
        if let Some(profile) = change {
            profile.validate(active)?;
            if before.workspaces.is_empty() {
                self.initialize()?;
            }
        }
        let _lock = self.lock_registry()?;
        if &self.load()? != before {
            return Err(io::Error::other("另一窗口已更新登记，请重新加载后操作"));
        }
        if let Some(profile) = change {
            let dir = self.folder(active.key);
            if before.workspaces.iter().any(|w| w.key == active.key) {
                require_directory(&dir)?;
            } else {
                private_directory(&dir)?;
            }
            write_json(&self.snapshot_path(active), profile, false)?;
            if &self.read(active)? != profile {
                return Err(io::Error::other("登记快照回读不一致，未切换工作区"));
            }
        } else {
            if before.workspaces != after.workspaces {
                return Err(io::Error::other("切换不能改变登记内容"));
            }
            self.read(active)?;
        }
        if &self.load()? != before {
            return Err(io::Error::other("索引已变更，请重新加载"));
        }
        write_json(&self.directory.join("index.json"), &Index::new(after), true)?;
        if &self.load()? != after {
            return Err(io::Error::other("发布后索引不一致，请重新加载核对"));
        }
        Ok(())
    }
}

/// 子目录拒绝符号链接和特殊文件。
fn require_directory(path: &Path) -> io::Result<()> {
    if !path.symlink_metadata()?.is_dir() {
        return Err(io::Error::other(format!(
            "登记位置不是独立目录 · {}",
            path.display()
        )));
    }
    Ok(())
}

/// 不复用已有目录。Unix 限定为本人访问。
fn private_directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// 有界读取受管普通文件。JSON 诊断不显示原始配置内容。
fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let bytes = read_regular(path, 8 * 1024 * 1024)?;
    serde_json::from_slice(&bytes).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} 格式异常 · 第 {} 行 {} 列",
                path.display(),
                e.line(),
                e.column()
            ),
        )
    })
}

/// 拒绝链接、设备和过大文件。读取中增长也不能绕过大小限制。
pub(crate) fn read_regular(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() > limit {
        return Err(io::Error::other("文件过大或不是普通文件"));
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // 路径检查和打开之间即使被替换也不能跟随末端链接或阻塞在管道上。
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() {
        return Err(io::Error::other("文件已被替换"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (meta.dev(), meta.ino()) != (opened.dev(), opened.ino()) {
            return Err(io::Error::other("文件身份已变化"));
        }
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("文件在读取时超限"));
    }
    Ok(bytes)
}

/// 文件和临时文件同卷。先同步版本，再更新目录项，保留所有先前引用的版本。
fn write_json<T: Serialize>(path: &Path, value: &T, replace: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("登记目录无效"))?;
    let mut pending = tempfile::NamedTempFile::new_in(parent)?;
    let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(io::Error::other("登记超过大小限制，未写入"));
    }
    pending.write_all(&bytes)?;
    pending.as_file().sync_all()?;
    if replace {
        pending.persist(path)
    } else {
        pending.persist_noclobber(path)
    }
    .map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitspace_application::{
        WorkspaceReader,
        policy::{PolicyStore, Source, confirm_policy, preview_policy},
    };
    use gitspace_domain::{CheckoutIdentity, DirectoryIdentity, RepoKey};
    use gitspace_domain::{Head, Observation, Preview, Repository, RepositoryState, policy::Pack};
    use uuid::Uuid;

    /// 不创建业务仓，仅构造可序列化的登记记录。
    pub(super) fn synthetic(root: &Path) -> Registration {
        let key = WorkspaceKey(Uuid::new_v4());
        let dir = |path| DirectoryIdentity {
            path,
            inode: 3,
            created: None,
        };
        let workspace = WorkspaceRef {
            key,
            root: dir(root.into()),
            version: Uuid::new_v4(),
        };
        let git_dir = root.join("backend/.git");
        Registration {
            workspace,
            repositories: vec![CheckoutIdentity {
                repo: RepoKey {
                    workspace: key,
                    common: dir(git_dir.clone()),
                },
                relative_path: "backend".into(),
                git_dir,
            }],
        }
    }

    /// 仅提交内存中已有的登记证据，适配器单测不调用 Git。
    pub(super) struct EvidenceReader(pub(super) Registration);

    impl WorkspaceReader for EvidenceReader {
        /// 确保每次复核都请求同一区的根。
        fn inspect(&self, root: &Path) -> io::Result<Preview> {
            let item = &self.0.repositories[0];
            assert_eq!(self.0.workspace.root.path, root);
            let repo = Repository {
                common: item.repo.common.clone(),
                git_dir: item.git_dir.clone(),
                head: Head::Branch("示例分支".into()),
                oid: None,
                remotes: vec![],
                occupied: vec![],
                evidence: Default::default(),
            };
            Ok(Preview {
                root: self.0.workspace.root.clone(),
                config: Default::default(),
                entries: vec![Observation {
                    relative_path: item.relative_path.clone(),
                    state: RepositoryState::Independent(Box::new(repo)),
                }],
            })
        }
    }

    /// 两个同名仓分别注册，检查版本、审计、重开和回退都不改动另一区。
    #[test]
    fn policies_roundtrip_and_rollback_without_touching_the_draft() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("native"));
        let a = synthetic(&temp.path().join("甲"));
        let b = synthetic(&temp.path().join("乙"));
        let mut catalog = Catalog::default();
        for profile in [&b, &a] {
            let before = catalog.clone();
            catalog.active = Some(profile.workspace.key);
            catalog.workspaces.push(profile.workspace.clone());
            db.publish(&before, &catalog, Some(profile))?;
        }
        let key = a.workspace.key;
        let reader = EvidenceReader(a);
        let draft = db.policy_path(key);
        let raw = r#"{"schema_version":1,"pack":"fixed","repositories":{"backend":{"role.template":{"set":["示例分支"]}}}}"#;
        fs::write(&draft, raw)?;
        let preview = preview_policy(&db, &reader, &catalog, Source::Draft)?;
        assert!(!db.folder(key).join("policy-head.json").exists());
        let first = confirm_policy(&db, &reader, preview)?;
        let audit = fs::read_to_string(
            db.folder(key)
                .join(format!("audit-{}.json", first.operation)),
        )?;
        for private in ["示例分支", "backend", "甲", "role.template", "fixed"] {
            assert!(!audit.contains(private));
        }
        let reopened = LocalRegistry::at(db.directory().to_owned());
        assert_eq!(
            reopened.inputs(key, Source::Active)?.active.pack,
            Pack::Fixed
        );
        assert_eq!(
            reopened
                .inputs(b.workspace.key, Source::Active)?
                .active
                .pack,
            Pack::General
        );
        assert_eq!(fs::read_to_string(&draft)?, raw);
        fs::write(&draft, "broken")?;
        assert!(reopened.inputs(key, Source::Draft).is_err());
        let previous = preview_policy(&reopened, &reader, &catalog, Source::Previous)?;
        assert_eq!(previous.pack(), Pack::General);
        let receipt = confirm_policy(&reopened, &reader, previous)?;
        assert_eq!(receipt.previous, Some(first.operation));
        assert_eq!(
            reopened.inputs(key, Source::Previous)?.candidate.pack,
            Pack::Fixed
        );
        assert_eq!(
            reopened.inputs(key, Source::Active)?.active.pack,
            Pack::General
        );
        assert_eq!(fs::read_to_string(&draft)?, "broken");
        Ok(())
    }

    /// 锁、草稿原文漂移、另一窗口的启用和非法配置不得覆盖有效版本。
    #[test]
    fn stale_or_conflicting_policy_cannot_replace_active_version() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("native"));
        let a = synthetic(&temp.path().join("甲"));
        let key = a.workspace.key;
        let catalog = Catalog {
            active: Some(key),
            workspaces: vec![a.workspace.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&a))?;
        let reader = EvidenceReader(a);
        let draft = db.policy_path(key);
        let raw = r#"{"schema_version":1,"pack":"fixed"}"#;
        fs::write(&draft, raw)?;
        let preview = || preview_policy(&db, &reader, &catalog, Source::Draft);
        let stale = preview()?;
        fs::write(&draft, format!("{raw}\n"))?;
        assert!(confirm_policy(&db, &reader, stale).is_err());
        let lock = db.lock_registry()?;
        assert!(confirm_policy(&db, &reader, preview()?).is_err());
        drop(lock);
        assert_eq!(db.inputs(key, Source::Active)?.version, None);
        let concurrent = preview()?;
        let valid = confirm_policy(&db, &reader, preview()?)?;
        assert!(confirm_policy(&db, &reader, concurrent).is_err());
        fs::write(
            &draft,
            r#"{"schema_version":1,"workspace":{"base.upstream":{"set":["template"]}}}"#,
        )?;
        let blocked = preview()?;
        assert!(!blocked.can_apply());
        assert!(confirm_policy(&db, &reader, blocked).is_err());
        assert_eq!(
            db.inputs(key, Source::Active)?.version,
            Some(valid.operation)
        );
        fs::write(
            db.folder(key)
                .join(format!("policy-{}.json", valid.operation)),
            r#"{"schema_version":1}"#,
        )?;
        assert!(db.inputs(key, Source::Active).is_err());
        Ok(())
    }

    /// 仅在临时目录单测文件适配器，核对分区、重新打开、失败不覆盖。
    #[test]
    fn commits_only_confirmed_versions_and_roundtrips() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("new");
        let db = LocalRegistry::at(path.clone());
        let empty = db.load()?;
        assert!(!path.exists());
        let mut previous = empty.clone();
        for name in ["甲", "乙"] {
            let profile = synthetic(&temp.path().join(name));
            let mut after = previous.clone();
            after.active = Some(profile.workspace.key);
            after.workspaces.push(profile.workspace.clone());
            db.publish(&previous, &after, Some(&profile))?;
            let reopened = LocalRegistry::at(path.clone());
            assert_eq!(reopened.load()?, after);
            assert_eq!(reopened.read(&profile.workspace)?, profile);
            previous = after;
        }
        let mut switched = previous.clone();
        switched.active = Some(previous.workspaces[0].key);
        db.publish(&previous, &switched, None)?;
        assert!(db.publish(&previous, &previous, None).is_err());
        assert_eq!(db.load()?, switched);
        assert_ne!(
            db.snapshot_path(&switched.workspaces[0]),
            db.snapshot_path(&switched.workspaces[1])
        );
        Ok(())
    }

    /// 拒绝拿未知目录、未来 schema 或损坏文件当作首次使用。
    #[test]
    fn protects_unknown_data() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().into());
        assert!(db.initialize().is_err());
        for content in [
            "broken",
            r#"{"format":"gitspace-native","schema_version":22,"catalog":{"active":null,"workspaces":[]}}"#,
        ] {
            let path = temp.path().join("index.json");
            fs::write(&path, content)?;
            assert!(db.load().is_err());
            assert_eq!(fs::read_to_string(path)?, content);
        }
        Ok(())
    }

    /// 同名仓的配置互不传播。读取文件的实际字段决定工具及排除行为。
    #[test]
    fn config_is_local_validated_and_optional() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("native"));
        let a = synthetic(&temp.path().join("甲"));
        let b = synthetic(&temp.path().join("乙"));
        let mut catalog = Catalog::default();
        for profile in [&a, &b] {
            let mut next = catalog.clone();
            next.workspaces.push(profile.workspace.clone());
            next.active = Some(profile.workspace.key);
            db.publish(&catalog, &next, Some(profile))?;
            catalog = next;
        }
        let path = db.settings_path(a.workspace.key);
        fs::write(
            &path,
            r#"{
            "schema_version":1,
            "providers":[{"id":"custom","field":"tool.rust","requires":["Cargo.toml"],"values":["custom"]}],
            "workspace":{"scan.exclude":{"set":["cache"]}},
            "repositories":{"backend":{"tool.node":"disable"}}
        }"#,
        )?;
        let facts = ["Cargo.toml".into(), "package.json".into()].into();
        let local = db.discovery(&catalog, &a.workspace.root.path)?;
        assert_eq!(local.exclusions().values, ["cache"]);
        let first = local.tools("backend", None, &facts);
        assert_eq!(first["tool.rust"].values, ["custom"]);
        assert!(first["tool.node"].disabled);
        let other = db
            .discovery(&catalog, &b.workspace.root.path)?
            .tools("backend", None, &facts);
        assert_eq!(other["tool.rust"].values, ["Cargo"]);
        assert!(!other["tool.node"].disabled);
        fs::write(
            &path,
            r#"{"schema_version":1,"workspace":{"permissions":"disable"}}"#,
        )?;
        assert!(db.discovery(&catalog, &a.workspace.root.path).is_err());
        Ok(())
    }

    /// 锁冲突只拒绝当前发布，释放后沿原版本继续，不可提前更改指针。
    #[test]
    fn locked_catalog_stays_unchanged() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let db = LocalRegistry::at(temp.path().join("native"));
        db.initialize()?;
        let profile = synthetic(&temp.path().join("甲"));
        let before = Catalog::default();
        let next = Catalog {
            active: Some(profile.workspace.key),
            workspaces: vec![profile.workspace.clone()],
        };
        let lock = File::create(db.directory().join("registry.lock"))?;
        lock.try_lock().map_err(io::Error::other)?;
        assert!(db.publish(&before, &next, Some(&profile)).is_err());
        assert_eq!(db.load()?, before);
        drop(lock);
        db.publish(&before, &next, Some(&profile))?;
        assert_eq!(db.load()?, next);
        Ok(())
    }
}
