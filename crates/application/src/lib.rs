//! 工作区预览、登记和切换命令。依赖只读扫描和原子发布端口，界面不实现业务决策。

pub mod checkpoints;
pub mod delivery;
pub mod documents;
pub mod editor;
pub mod handoff;
pub mod history;
pub mod jobs;
pub mod mcp;
pub mod policy;
pub mod remote;
pub mod review;
pub mod rounds;
pub mod services;
pub mod spec_versions;
pub mod trees;
pub mod validation;
pub mod work;

use gitspace_domain::discovery::{RULE_FILES, RuleSource};
use gitspace_domain::{
    CheckoutIdentity, DirectoryIdentity, Observation, Preview, RepoKey, RepositoryState,
    WorkspaceKey,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

/// 仅向已批准的预览请求提供本地纯文本。
pub trait RuleReader {
    /// 读取前后确认原工作区、仓身份及文件版本。
    fn read_rule(
        &self,
        root: &DirectoryIdentity,
        common: &DirectoryIdentity,
        source: &RuleSource,
    ) -> io::Result<String>;
}

/// 用户点击某仓的规则来源时才构造读取请求，禁止任意路径和跨仓引用。
pub fn preview_rule(
    reader: &impl RuleReader,
    preview: &Preview,
    row: usize,
    rule: usize,
) -> io::Result<(PathBuf, String)> {
    let item = preview
        .entries
        .get(row)
        .ok_or_else(|| invalid("仓库选择已失效"))?;
    let repo = item
        .repository()
        .ok_or_else(|| invalid("仅可查看已核实仓库的规则"))?;
    let source = repo
        .evidence
        .rules
        .get(rule)
        .ok_or_else(|| invalid("未找到对应规则，请重新扫描"))?;
    if !RULE_FILES
        .iter()
        .any(|file| source.path == Path::new(file) || source.path == item.relative_path.join(file))
    {
        return Err(invalid("规则来源不在当前仓或客户根的白名单中"));
    }
    let text = reader.read_rule(&preview.root, &repo.common, source)?;
    Ok((preview.root.path.join(&source.path), text))
}

/// 只读发现端口。适配器不能在扫描期间创建工作区或执行项目脚本。
pub trait WorkspaceReader {
    /// 返回当前根的候选和证据。
    fn inspect(&self, root: &Path) -> io::Result<Preview>;
    /// 仅探测指定相对路径的仓库集合（默认回退全量 `inspect`，避免无关兄弟仓拖慢单仓操作）。
    fn inspect_selected(&self, root: &Path, selected: &[PathBuf]) -> io::Result<Preview> {
        let _ = selected;
        self.inspect(root)
    }
    /// 没有本版创建记录的适配器不能把占用当作可复用模板。
    fn owns_template(
        &self,
        _primary: &CheckoutIdentity,
        _path: &Path,
        _branch: &str,
    ) -> io::Result<bool> {
        Ok(false)
    }
}

/// 对已获取的 `Preview` 执行稳定排序、工作树占用标记与重复仓检测。
fn finalize_preview(mut preview: Preview) -> Preview {
    preview
        .entries
        .sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    let occupied: BTreeMap<_, _> = preview
        .entries
        .iter()
        .filter_map(Observation::repository)
        .flat_map(|repo| repo.occupied.iter().map(|o| (o.path.clone(), o.clone())))
        .collect();
    let mut known = BTreeMap::new();
    for row in &mut preview.entries {
        if let Some(tree) = occupied.get(&preview.root.path.join(&row.relative_path)) {
            // 注册与目录不一致时同样不接管，不能根据一个分支名认领旧树。
            row.state = match row.state {
                RepositoryState::Indirect => RepositoryState::Linked(tree.clone()),
                _ => RepositoryState::Unavailable(
                    "Git 登记此路径已有工作树，现场标记不符，请核对占用".into(),
                ),
            };
        } else if let Some(repo) = row.repository() {
            let original = known
                .entry(repo.common.path.clone())
                .or_insert_with(|| row.relative_path.clone());
            if original != &row.relative_path {
                row.state = RepositoryState::Duplicate(original.clone());
            }
        }
    }
    preview
}

/// 获取预览。先稳定排序再核对占用，避免目录枚举顺序决定所有权。
pub fn preview_workspace(reader: &impl WorkspaceReader, root: &Path) -> io::Result<Preview> {
    if root.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "未指定工作区目录",
        ));
    }
    Ok(finalize_preview(reader.inspect(root)?))
}

/// 仅获取指定仓库集合的预览，并执行与全量预览一致的排序与占用整理。
pub(crate) fn preview_workspace_selected(
    reader: &impl WorkspaceReader,
    root: &Path,
    selected: &[PathBuf],
) -> io::Result<Preview> {
    if root.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "未指定工作区目录",
        ));
    }
    Ok(finalize_preview(reader.inspect_selected(root, selected)?))
}

/// 全局切换索引的一项，只存身份、位置和当前登记版本。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceRef {
    /// 客户隔离键。
    pub key: WorkspaceKey,
    /// 首次确认时的根位置。
    pub root: DirectoryIdentity,
    /// 指向不可变登记文件的版本。
    pub version: Uuid,
}

/// 切换用的全部信息，不持有跨区业务数据。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    /// 上次成功激活的工作区。
    pub active: Option<WorkspaceKey>,
    /// 已确认的目录。
    pub workspaces: Vec<WorkspaceRef>,
}

impl Catalog {
    /// 返回仅投影指定工作区为活动区的视图，用于多标签页隔离执行用例而不改变全局索引。
    pub fn scoped(&self, key: WorkspaceKey) -> io::Result<Self> {
        self.find(key)?;
        Ok(Self {
            active: Some(key),
            workspaces: self.workspaces.clone(),
        })
    }

    /// 判断指定工作区在两份登记索引中是否具有完全一致的身份（忽略其他无关工作区变更）。
    pub fn same_workspace_entry(&self, other: &Self, id: WorkspaceKey) -> bool {
        self.find(id)
            .ok()
            .is_some_and(|a| other.find(id).ok() == Some(a))
    }

    /// 按稳定 ID 查找，显示名不能用来切换。
    pub fn find(&self, id: WorkspaceKey) -> io::Result<&WorkspaceRef> {
        self.workspaces
            .iter()
            .find(|item| item.key == id)
            .ok_or_else(|| invalid("切换索引中没有此工作区，请重新加载"))
    }

    /// 目录身份和活动指针必须唯一，拒绝损坏索引。
    pub fn validate(&self) -> io::Result<()> {
        if let Some(id) = self.active {
            self.find(id)?;
        } else if !self.workspaces.is_empty() {
            return Err(invalid("工作区索引缺少活动身份"));
        }
        let mut roots = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for item in &self.workspaces {
            if !item.root.path.is_absolute()
                || !roots.insert(&item.root.path)
                || !keys.insert(item.key)
            {
                return Err(invalid("工作区目录或标识异常，请检查登记索引"));
            }
        }
        Ok(())
    }
}

/// 本区登记快照，脱离磁盘的预览和工具建议均不持久化。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    /// 完整工作区和版本。
    pub workspace: WorkspaceRef,
    /// 只含经用户选择并复核的 checkout。
    pub repositories: Vec<CheckoutIdentity>,
}

impl Registration {
    /// 恢复勾选时只使用本区相对路径。
    pub fn paths(&self) -> BTreeSet<PathBuf> {
        self.repositories
            .iter()
            .map(|r| r.relative_path.clone())
            .collect()
    }

    /// 读写共用身份约束。此阶段仅允许直接 .git 目录，不接管间接检出。
    pub fn validate(&self, expected: &WorkspaceRef) -> io::Result<()> {
        if &self.workspace != expected || self.repositories.is_empty() {
            return Err(invalid("登记为空或版本不匹配，请核对工作区文件"));
        }
        let mut seen = BTreeSet::new();
        for item in &self.repositories {
            let relative = &item.relative_path;
            let mut parts = relative.components();
            let safe = matches!(parts.next(), Some(Component::Normal(_) | Component::CurDir))
                && parts.next().is_none();
            if !safe
                || relative.to_str().is_none()
                || item.repo.workspace != expected.key
                || item.git_dir != expected.root.path.join(relative).join(".git")
                || item.repo.common.path != item.git_dir
                || !seen.insert(&item.repo.common.path)
            {
                return Err(invalid("仓身份、路径或归属不符，请重新扫描独立仓"));
            }
        }
        Ok(())
    }
}

/// 持久化端口。先写按区隔离的版本，再原子切换一个全局指针。
pub trait Registry {
    /// 只读加载，不存在时返回空目录。
    fn load(&self) -> io::Result<Catalog>;
    /// 精确读取指定区和版本，不回退到其他区。
    fn read(&self, entry: &WorkspaceRef) -> io::Result<Registration>;
    /// 锁内检查原索引。仅登记会提供新版本，切换只改活动指针。
    fn publish(
        &self,
        before: &Catalog,
        after: &Catalog,
        change: Option<&Registration>,
    ) -> io::Result<()>;
}

/// UI 可持有的会话，始终至多携带一个区的仓。
#[derive(Clone, Debug, Default)]
pub struct Session {
    /// 供工作区选择器使用。
    pub catalog: Catalog,
    /// 当前区独有的登记。
    pub profile: Option<Registration>,
}

/// 重启仅加载登记，不调用 Git 或重放命令。
pub fn restore(db: &impl Registry) -> io::Result<Session> {
    let catalog = db.load()?;
    catalog.validate()?;
    let profile = catalog
        .active
        .map(|id| read_checked(db, catalog.find(id)?))
        .transpose()?;
    Ok(Session { catalog, profile })
}

/// 切换前先读取目标，失败时不改变原活动指针。
pub fn switch_workspace(
    db: &impl Registry,
    before: &Catalog,
    key: WorkspaceKey,
) -> io::Result<Session> {
    let profile = read_checked(db, before.find(key)?)?;
    let mut catalog = before.clone();
    catalog.active = Some(key);
    db.publish(before, &catalog, None)?;
    Ok(Session {
        catalog,
        profile: Some(profile),
    })
}

/// 隔离读取损坏或被替换的登记。
fn read_checked(db: &impl Registry, item: &WorkspaceRef) -> io::Result<Registration> {
    let profile = db.read(item)?;
    profile.validate(item)?;
    Ok(profile)
}

/// 待确认的不可变对象。准备阶段不写入，确认时消费整个计划。
pub struct RegistrationPlan {
    before: Catalog,
    snapshot: Preview,
    registration: Registration,
}

impl RegistrationPlan {
    /// 供确认对话框列出确切的写入对象。
    pub fn proposed(&self) -> &Registration {
        &self.registration
    }
}

/// 只为冲突检查映射原生公共目录，不向调用方暴露其他工作区的仓名或选择。
fn owners(
    db: &impl Registry,
    catalog: &Catalog,
) -> io::Result<BTreeMap<PathBuf, CheckoutIdentity>> {
    let mut known = BTreeMap::new();
    for item in &catalog.workspaces {
        for checkout in read_checked(db, item)?.repositories {
            if known
                .insert(checkout.repo.common.path.clone(), checkout)
                .is_some()
            {
                return Err(invalid("多个登记引用同一公共目录，请先核对登记文件"));
            }
        }
    }
    Ok(known)
}

/// 客户目录本身被替换时不按名称自动绑定。
fn matching_workspace<'a>(
    catalog: &'a Catalog,
    root: &DirectoryIdentity,
) -> io::Result<Option<&'a WorkspaceRef>> {
    let existing = catalog.workspaces.iter().find(|w| w.root.path == root.path);
    if existing.is_some_and(|w| &w.root != root) {
        return Err(invalid("同路径的目录身份已变化，禁止接管，请核对挂载卷"));
    }
    Ok(existing)
}

/// 将扫描与原登记对账，只返回本区原有选择。占用或换仓的行须在勾选前禁用。
pub fn reconcile_candidates(
    db: &impl Registry,
    catalog: &Catalog,
    preview: &mut Preview,
) -> io::Result<BTreeSet<PathBuf>> {
    let existing = matching_workspace(catalog, &preview.root)?.map(|w| w.key);
    let known = owners(db, catalog)?;
    for row in &mut preview.entries {
        let Some(repo) = row.repository() else {
            continue;
        };
        let Some(old) = known.get(&repo.common.path) else {
            continue;
        };
        let reason = if existing != Some(old.repo.workspace) {
            "公共目录已在其他工作区登记，请切换到原工作区"
        } else if old.repo.common != repo.common
            || old.git_dir != repo.git_dir
            || old.relative_path != row.relative_path
        {
            "同路径的仓库身份已改变，不能恢复勾选，请核对原仓"
        } else {
            continue;
        };
        row.state = RepositoryState::Unavailable(reason.into());
    }
    Ok(known
        .into_values()
        .filter(|item| Some(item.repo.workspace) == existing)
        .map(|item| item.relative_path)
        .collect())
}

/// 校验根、勾选、共同目录和跨区冲突。未勾选项不会隐式成为登记。
pub fn prepare_registration(
    db: &impl Registry,
    catalog: &Catalog,
    preview: &Preview,
    selection: &BTreeSet<PathBuf>,
) -> io::Result<RegistrationPlan> {
    if selection.is_empty() {
        return Err(invalid("请至少勾选一个独立仓库"));
    }
    if preview.root.path.to_str().is_none() {
        return Err(invalid("目录名无法按 UTF-8 无损保存，请更换目录"));
    }
    catalog.validate()?;
    let existing = matching_workspace(catalog, &preview.root)?;
    let key = existing
        .map(|w| w.key)
        .unwrap_or_else(|| WorkspaceKey(Uuid::new_v4()));
    let workspace = WorkspaceRef {
        key,
        root: preview.root.clone(),
        version: Uuid::new_v4(),
    };
    let repositories = selection
        .iter()
        .map(|path| {
            let repo = preview
                .entries
                .iter()
                .find(|row| &row.relative_path == path)
                .and_then(Observation::repository)
                .ok_or_else(|| invalid(format!("{} 未核实为独立仓，请重新选择", path.display())))?;
            Ok(CheckoutIdentity {
                repo: RepoKey {
                    workspace: key,
                    common: repo.common.clone(),
                },
                git_dir: repo.git_dir.clone(),
                relative_path: path.clone(),
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let registration = Registration {
        workspace,
        repositories,
    };
    registration.validate(&registration.workspace)?;
    // 计划入口独立校验，不能信任客户端是否先执行了可选行对账。
    let known = owners(db, catalog)?;
    for next in &registration.repositories {
        if known
            .get(&next.repo.common.path)
            .is_some_and(|old| old != next)
        {
            return Err(invalid(format!(
                "{} 已属其他工作区或目录身份已变化，禁止重复登记",
                next.relative_path.display()
            )));
        }
    }
    Ok(RegistrationPlan {
        before: catalog.clone(),
        snapshot: preview.clone(),
        registration,
    })
}

/// 由确认动作调用。选中项或规则版本变化后必须回到预览，未选项变化不扩大登记范围。
pub fn confirm_registration(
    db: &impl Registry,
    reader: &impl WorkspaceReader,
    plan: RegistrationPlan,
) -> io::Result<Session> {
    let RegistrationPlan {
        before,
        snapshot,
        registration,
    } = plan;
    if db.load()? != before {
        return Err(invalid("登记版本已变化，请重新加载后核对"));
    }
    let current = preview_workspace(reader, &snapshot.root.path)?;
    if snapshot.root != current.root
        || snapshot.config != current.config
        || registration.repositories.iter().any(|item| {
            let path = &item.relative_path;
            snapshot.entries.iter().find(|r| &r.relative_path == path)
                != current.entries.iter().find(|r| &r.relative_path == path)
        })
    {
        return Err(invalid("目录、仓身份、分支或配置已变化，请重新扫描并确认"));
    }
    let mut catalog = before.clone();
    let key = registration.workspace.key;
    if let Some(entry) = catalog.workspaces.iter_mut().find(|w| w.key == key) {
        *entry = registration.workspace.clone();
    } else {
        catalog.workspaces.push(registration.workspace.clone());
    }
    catalog.active = Some(key);
    catalog.validate()?;
    db.publish(&before, &catalog, Some(&registration))?;
    Ok(Session {
        catalog,
        profile: Some(registration),
    })
}

/// 不可执行的用户选择或失效计划，不隐式重试。
fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

/// 零 I/O 的流式 SHA256 哈希工具，供本地制品校验与构建指纹缓存复用。
pub struct Sha256Hasher(sha2::Sha256);

impl Sha256Hasher {
    /// 创建空的 SHA256 摘要计算器。
    pub fn new() -> Self {
        use sha2::Digest;
        Self(sha2::Sha256::new())
    }

    /// 追加一段待摘要字节。
    pub fn update(&mut self, data: &[u8]) {
        use sha2::Digest;
        self.0.update(data);
    }

    /// 结束计算并返回小写十六进制摘要。
    pub fn finalize_hex(self) -> String {
        use sha2::Digest;
        let digest = self.0.finalize();
        let mut out = String::with_capacity(digest.len() * 2);
        for byte in digest {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }
}

impl Default for Sha256Hasher {
    /// 创建空的 SHA256 摘要计算器。
    fn default() -> Self {
        Self::new()
    }
}

/// 计算字节切片的小写十六进制 SHA256 摘要。
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256Hasher::new();
    hasher.update(bytes);
    hasher.finalize_hex()
}

#[cfg(test)]
mod tests;
