//! 受管工作树的文件系统证据、锁和原子步骤记录。不会导入任何旧树。

pub(crate) mod files;
pub(super) mod run;
use super::{LocalRegistry, read_json, read_regular, write_json};
use crate::{LocalVault, LocalWorkspace, VaultStatus, history::CheckoutOption, identity};
pub use files::SeedSyncReport;
use gitspace_application::{
    Catalog, Registry,
    documents::{Library, Page},
    policy::Fingerprint,
    trees::{
        ApprovedClaim, ApprovedObservedCleanup, ApprovedReattachBranch,
        ApprovedStaleBindingRelease, ApprovedTree, ClaimPort, Journal, ObservedCheckoutState,
        Receipt, RecoveryPort, RepoRecoveryInfo, RepoTreeHealth, ResultState, SeedCheck, Step,
        TreeData, TreePort, task_for,
    },
    work::{
        WorkStore,
        overview::{CicdLinkSummary, WorktreeLiveStatus},
    },
};
use gitspace_domain::{
    CheckoutIdentity, DirectoryIdentity, Head, WorkspaceKey,
    discovery::Evidence,
    history::{Oid, Side},
    trees::{Binding, Layout, Task, safe_relative},
};
use gitspace_git::trees as git;
use std::{
    collections::BTreeMap,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};
use uuid::Uuid;

/// 读取工作区生效策略中的 `delivery.validation`（缺省或读取失败回退 `"both"`）。
pub fn validation_policy_for_workspace(db: &LocalRegistry, key: WorkspaceKey) -> String {
    let Ok((_, policy)) = db.active_policy(key) else {
        return "both".into();
    };
    let global = db.load_global_policy_layer().ok();
    let Ok(effective) =
        policy.resolve_with_global(global.as_ref(), "", None, &Evidence::default(), &[])
    else {
        return "both".into();
    };
    effective
        .fields
        .get("delivery.validation")
        .and_then(|f| f.values.first())
        .map(String::as_str)
        .filter(|s| matches!(*s, "both" | "tests" | "human"))
        .unwrap_or("both")
        .to_owned()
}

/// `linked_identity` 物理指纹校验缓存项（5s TTL + 四重物理文件时间戳核验，零 Git 子进程命中）。
struct LinkedIdentityCacheEntry {
    checkout: CheckoutIdentity,
    oid: Oid,
    marker_stamp: (u64, i128),
    head_stamp: (u64, i128),
    commondir_stamp: (u64, i128),
    gitdir_stamp: (u64, i128),
    expires_at: std::time::Instant,
}

fn file_mtime_size(path: &Path) -> Option<(u64, i128)> {
    let m = path.symlink_metadata().ok()?;
    if !m.is_file() {
        return None;
    }
    let ns = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos() as i128;
    Some((m.len(), ns))
}

type LinkedIdentityCacheMap =
    std::collections::HashMap<(PathBuf, PathBuf, String), LinkedIdentityCacheEntry>;

fn linked_identity_cache() -> &'static std::sync::Mutex<LinkedIdentityCacheMap> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<LinkedIdentityCacheMap>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 主动失效全部或指定公共目录下的关联工作树身份校验缓存（工作树或分支变更后调用）。
pub(crate) fn invalidate_linked_identity_cache(common_dir: Option<&Path>) {
    if let Ok(mut cache) = linked_identity_cache().lock() {
        match common_dir {
            Some(dir) => cache.retain(|(_, c, _), _| c != dir),
            None => cache.clear(),
        }
    }
}

/// 管理目录须位于原仓的 worktrees 下，双向指针要与 Git 的解析一致（带 5s 物理指纹校验缓存）。
fn linked_identity(
    root: &Path,
    primary: &CheckoutIdentity,
    relative: &Path,
    branch: &str,
) -> io::Result<(CheckoutIdentity, Oid)> {
    if !relative.to_str().is_some_and(safe_relative) {
        return Err(io::Error::other("工作树路径越界"));
    }
    let location = root.join(relative);
    let common = &primary.repo.common;
    let cache_key = (location.clone(), common.path.clone(), branch.to_owned());
    let now = std::time::Instant::now();
    if let Ok(cache) = linked_identity_cache().lock()
        && let Some(hit) = cache.get(&cache_key)
        && hit.expires_at > now
        && file_mtime_size(&location.join(".git")) == Some(hit.marker_stamp)
        && file_mtime_size(&hit.checkout.git_dir.join("HEAD")) == Some(hit.head_stamp)
        && file_mtime_size(&hit.checkout.git_dir.join("commondir")) == Some(hit.commondir_stamp)
        && file_mtime_size(&hit.checkout.git_dir.join("gitdir")) == Some(hit.gitdir_stamp)
    {
        return Ok((hit.checkout.clone(), hit.oid.clone()));
    }
    if location.canonicalize()? != location {
        return Err(io::Error::other("工作树目录已重定向"));
    }
    let registration = gitspace_git::inspect(
        common
            .path
            .parent()
            .ok_or_else(|| io::Error::other("主仓位置不正确"))?,
    )?;
    if !registration.occupied.iter().any(|t| {
        t.path == location
            && !t.prunable
            && !t.locked
            && matches!(&t.head,Some(Head::Branch(n)) if n==branch)
    }) {
        return Err(io::Error::other(
            "工作树缺失、锁定、未注册或分支不符，请核对挂载卷和原分支",
        ));
    }
    let marker = location.join(".git");
    let bytes = read_regular(&marker, 8192)?;
    let pointer = std::str::from_utf8(&bytes)
        .map_err(io::Error::other)?
        .trim_end_matches(['\r', '\n'])
        .strip_prefix("gitdir: ")
        .ok_or_else(|| io::Error::other("工作树标记不符"))?;
    let control = location.join(pointer).canonicalize()?;
    if control.parent() != Some(common.path.join("worktrees").as_path()) {
        return Err(io::Error::other("工作树指向其他仓"));
    }
    let back = |name: &str| -> io::Result<PathBuf> {
        let data = read_regular(&control.join(name), 8192)?;
        control
            .join(
                std::str::from_utf8(&data)
                    .map_err(io::Error::other)?
                    .trim_end_matches(['\r', '\n']),
            )
            .canonicalize()
    };
    if back("gitdir")? != marker
        || back("commondir")? != common.path
        || identity(&common.path)? != *common
    {
        return Err(io::Error::other("工作树双向指针或公共目录不符"));
    }
    let (git_dir, actual, oid) = git::linked(&location, branch)?;
    if identity(&actual)? != *common || git_dir.canonicalize()? != control {
        return Err(io::Error::other("Git 回读管理目录不符"));
    }
    let checkout = CheckoutIdentity {
        repo: primary.repo.clone(),
        git_dir: control.clone(),
        relative_path: relative.into(),
    };
    if let (Some(ms), Some(hs), Some(cs), Some(gs)) = (
        file_mtime_size(&marker),
        file_mtime_size(&control.join("HEAD")),
        file_mtime_size(&control.join("commondir")),
        file_mtime_size(&control.join("gitdir")),
    ) && let Ok(mut cache) = linked_identity_cache().lock()
    {
        if cache.len() >= 128 {
            cache.retain(|_, v| v.expires_at > now);
            if cache.len() >= 128 {
                cache.clear();
            }
        }
        cache.insert(
            cache_key,
            LinkedIdentityCacheEntry {
                checkout: checkout.clone(),
                oid: oid.clone(),
                marker_stamp: ms,
                head_stamp: hs,
                commondir_stamp: cs,
                gitdir_stamp: gs,
                expires_at: now + std::time::Duration::from_secs(5),
            },
        );
    }
    Ok((checkout, oid))
}

/// 限制 `journal.steps` 历史体积：保留全部 `Started` 条目、活跃绑定引用的凭据以及最近 256 条记录。
fn prune_journal_steps(journal: &mut Journal) {
    const KEEP_RECENT: usize = 256;
    let active_receipts: std::collections::BTreeSet<Uuid> =
        journal.bindings.iter().map(|b| b.receipt).collect();
    let keep_from = journal.steps.len().saturating_sub(KEEP_RECENT);
    let mut kept = Vec::with_capacity(journal.steps.len().min(KEEP_RECENT + active_receipts.len()));
    for (idx, step) in journal.steps.drain(..).enumerate() {
        if idx >= keep_from
            || step.state == ResultState::Started
            || active_receipts.contains(&step.operation)
        {
            kept.push(step);
        }
    }
    journal.steps = kept;
}

impl LocalWorkspace {
    /// 受管映射独立于可重建的全文索引。
    pub(crate) fn tree_file(&self, primary: &CheckoutIdentity) -> io::Result<PathBuf> {
        let id = Fingerprint::of(&primary.repo)?;
        Ok(self
            .registry
            .folder(primary.repo.workspace)
            .join(format!("trees-{}.json", id.0)))
    }

    /// 根据任意检出（主仓或联动工作树）定位已登记的主仓检出身份。
    pub(crate) fn primary_for_checkout(
        &self,
        checkout: &CheckoutIdentity,
    ) -> Option<CheckoutIdentity> {
        let entry = self.catalog.find(checkout.repo.workspace).ok()?;
        let profile = self.registry.read(entry).ok()?;
        profile
            .repositories
            .into_iter()
            .find(|r| r.repo.common == checkout.repo.common)
    }

    /// 检查给定路径是否命中某仓受管绑定（仅匹配带任务归属 `owner.is_some()` 的绑定）。
    pub(crate) fn find_managed_binding_for_path(
        &self,
        checkout: &CheckoutIdentity,
        target_path: &Path,
    ) -> Option<(CheckoutIdentity, Binding)> {
        let primary = self.primary_for_checkout(checkout)?;
        let ws_root = self
            .catalog
            .find(primary.repo.workspace)
            .ok()
            .map(|e| e.root.path.clone())?;
        let ws_canon = ws_root.canonicalize().ok();
        let target_canon = target_path.canonicalize().ok().or_else(|| {
            let parent = target_path.parent()?.canonicalize().ok()?;
            Some(parent.join(target_path.file_name()?))
        });
        let journal = self.journal(&primary).ok()?;
        let matched = journal.bindings.into_iter().find(|b| {
            if b.owner.is_none() {
                return false;
            }
            let bp = ws_root.join(&b.checkout.relative_path);
            let bp_canon = bp
                .canonicalize()
                .ok()
                .or_else(|| ws_canon.as_ref().map(|c| c.join(&b.checkout.relative_path)));
            bp == target_path
                || b.location.path == target_path
                || (target_canon.is_some()
                    && (bp_canon == target_canon
                        || b.location.path.canonicalize().ok() == target_canon))
        })?;
        Some((primary, matched))
    }

    /// Git 视图执行 `WorktreeRemove` 成功后同步解除对应受管绑定（保留本地分支与历史收据）。
    pub(crate) fn release_managed_binding_for_removed_path(
        &self,
        checkout: &CheckoutIdentity,
        target_path: &Path,
        operation: Uuid,
        plan_digest: Fingerprint,
    ) -> io::Result<Option<String>> {
        let Some((primary, matched)) = self.find_managed_binding_for_path(checkout, target_path)
        else {
            return Ok(None);
        };
        let mut journal = self.journal(&primary)?;
        let Some(pos) = journal
            .bindings
            .iter()
            .position(|b| b.owner == matched.owner && b.receipt == matched.receipt)
        else {
            return Ok(None);
        };
        let removed = journal.bindings.remove(pos);
        let Some(task) = removed.owner else {
            return Ok(None);
        };
        let req_id = task.key.id.clone();
        let branch_head = self
            .checkout_root(&primary)
            .ok()
            .and_then(|root| git::resolve(&root, &removed.branch).ok());
        journal.steps.push(Receipt {
            operation,
            task: Fingerprint::of(&task)?,
            plan: plan_digest,
            step: "release_via_git_remove".into(),
            signature: Fingerprint::of(&(
                "release_via_git_remove",
                &removed.checkout.relative_path,
                &removed.branch,
                removed.receipt,
            ))?,
            state: ResultState::Verified,
            at: SystemTime::now(),
            after: branch_head,
        });
        write_json(&self.tree_file(&primary)?, &journal, true)?;
        let _ = self.registry.emit_refresh_signal_with_paths(
            primary.repo.workspace,
            &["work", "git"],
            primary.relative_path.to_str(),
            Some("release_via_git_remove"),
            &[],
        );
        Ok(Some(req_id))
    }

    /// 同物理仓的不同需求与所有入口共享写锁，不能按显示仓名加锁。
    pub(crate) fn repo_lock(&self, checkout: &CheckoutIdentity) -> io::Result<File> {
        let id = Fingerprint::of(&checkout.repo.common)?;
        LocalRegistry::exclusive(
            &self
                .registry
                .directory()
                .join(format!("repo-{}.lock", id.0)),
        )
    }

    /// 工作树读取入口由已登记主仓转发。创建凭据和物理身份缺一不可。
    pub(crate) fn bound_root(
        &self,
        primary: &CheckoutIdentity,
        checkout: &CheckoutIdentity,
    ) -> io::Result<PathBuf> {
        let journal = self.journal(primary)?;
        let b = journal
            .bindings
            .iter()
            .find(|b| b.checkout == *checkout)
            .ok_or_else(|| io::Error::other("工作树未由本区创建"))?;
        let root = &self.catalog.find(primary.repo.workspace)?.root.path;
        let path = root.join(&checkout.relative_path);
        if identity(&path)? != b.location
            || identity(&checkout.git_dir)? != b.control
            || linked_identity(root, primary, &checkout.relative_path, &b.branch)?.0 != *checkout
        {
            return Err(io::Error::other("原工作树身份已变化"));
        }
        Ok(path)
    }

    /// 只认本版固定树。失效或非本区挂载保持占用。
    pub(crate) fn fixed_template(
        &self,
        primary: &CheckoutIdentity,
        path: &Path,
        branch: &str,
    ) -> io::Result<bool> {
        let journal = self.journal(primary)?;
        let Some(b) = journal
            .bindings
            .iter()
            .find(|b| b.owner.is_none() && b.checkout.relative_path == path && b.branch == branch)
        else {
            return Ok(false);
        };
        Ok(self.bound_root(primary, &b.checkout).is_ok())
    }

    /// 读取已证实的本区任务树。离线树不作为可选检出，但不删除映射。
    pub fn managed(&self, primary: &CheckoutIdentity) -> io::Result<Vec<Binding>> {
        Ok(self
            .journal(primary)?
            .bindings
            .into_iter()
            .filter(|b| self.bound_root(primary, &b.checkout).is_ok())
            .collect())
    }

    /// 单次创建只在 Git 回读路径、分支与完整版本均正确后登记。
    fn mount(
        &self,
        data: &TreeData,
        operation: Uuid,
        relative: &Path,
        new: bool,
    ) -> io::Result<Binding> {
        let task = &data.task;
        let baseline = data
            .base
            .as_ref()
            .ok_or_else(|| io::Error::other("没有核实基线"))?;
        let branch = if new {
            &data.layout.branch
        } else {
            &baseline.name
        };
        let root = self.checkout_root(&task.primary)?;
        self.vacant(task, relative)?;
        let path = files::destination(&data.root, relative, true)?;
        if git::resolve(&root, &baseline.name)? != baseline.oid {
            return Err(io::Error::other("基线已移动"));
        }
        git::mount(&root, &path, branch, &baseline.oid, new)?;
        let (checkout, actual) = linked_identity(&data.root, &task.primary, relative, branch)?;
        if actual != baseline.oid {
            return Err(io::Error::other("新树基线与预览不符，需人工核对"));
        }
        Ok(Binding {
            owner: new.then(|| task.clone()),
            control: identity(&checkout.git_dir)?,
            checkout,
            location: identity(&path)?,
            branch: branch.clone(),
            base: actual,
            receipt: operation,
            claimed: false,
        })
    }

    /// 严格执行已经重新计算的单一步骤。错误保留 Git 现场，不自动反做。
    fn execute_step(
        &self,
        data: &TreeData,
        operation: Uuid,
        journal: &mut Journal,
    ) -> io::Result<Oid> {
        let root = self.checkout_root(&data.task.primary)?;
        let base = || {
            data.base
                .as_ref()
                .ok_or_else(|| io::Error::other("缺少预览基线"))
        };
        let task_tree = || {
            data.tree
                .as_ref()
                .ok_or_else(|| io::Error::other("缺少任务树"))
        };
        match &data.step {
            Step::Fixed(_) | Step::Create => {
                let fixed = if let Step::Fixed(path) = &data.step {
                    Some(path)
                } else {
                    None
                };
                let b = self.mount(
                    data,
                    operation,
                    fixed.unwrap_or(&data.layout.path),
                    fixed.is_none(),
                )?;
                let oid = b.base.clone();
                journal.bindings.push(b);
                Ok(oid)
            }
            Step::Fetch(track) => {
                let endpoint = git::endpoint(&root, &track.remote)?;
                if Fingerprint::bytes(endpoint.as_bytes()) != track.endpoint {
                    return Err(io::Error::other("远端地址已变"));
                }
                git::fetch(&root, &track.remote, &track.branch, &endpoint)
            }
            Step::Advance => {
                let b = base()?;
                git::advance(&root, &b.name, &b.oid, &b.source)?;
                let oid = git::resolve(&root, &b.name)?;
                if oid != b.source {
                    return Err(io::Error::other("模板引用回读不符"));
                }
                Ok(oid)
            }
            Step::Synchronize(checkout, method) => {
                let b = base()?;
                let location = self.checkout_root(checkout)?;
                git::synchronize(
                    &location,
                    &checkout.git_dir,
                    &b.name,
                    &b.oid,
                    &b.source,
                    *method,
                )?;
                git::resolve(&root, &b.name)
            }
            Step::Seed(path, link, digest) => {
                let tree = task_tree()?;
                self.copy_seed(&data.task, tree, path, *link, digest)?;
                git::resolve(&root, &tree.branch)
            }
            Step::Initialize(args) | Step::Install(args) => {
                let tree = task_tree()?;
                let cwd = self.checkout_root(&tree.checkout)?;
                let before = git::resolve(&root, &tree.branch)?;
                if self.registry.manual(data.task.key.workspace)? {
                    return Err(io::Error::other("人工验收中，初始化与安装已暂停"));
                }
                let _resource = self.registry.heavy()?;
                let ops_prefs = self
                    .registry
                    .load_app_prefs()
                    .map(|p| p.ops)
                    .unwrap_or_default();
                let (cmd_policy, extra_allowed) =
                    gitspace_application::policy::PolicyStore::inputs(
                        &self.registry,
                        data.task.key.workspace,
                        gitspace_application::policy::Source::Active,
                    )
                    .ok()
                    .and_then(|inputs| {
                        inputs
                            .active
                            .resolve_with_global(
                                Some(&inputs.global),
                                data.task.primary.relative_path.to_str().unwrap_or("."),
                                None,
                                &gitspace_domain::discovery::Evidence::default(),
                                gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
                            )
                            .ok()
                    })
                    .map(|eff| (eff.command_policy(), eff.extra_allowed_executables()))
                    .unwrap_or((gitspace_domain::jobs::CommandPolicy::Strict, Vec::new()));
                let result = run::execute_with_policy(
                    &cwd,
                    &data.root,
                    args,
                    self.cancel.flag(),
                    &ops_prefs,
                    cmd_policy,
                    &extra_allowed,
                )?;
                if !result.state.passed() {
                    return Err(io::Error::other(result.state.label()));
                }
                self.checkout_root(&tree.checkout)?;
                if git::resolve(&root, &tree.branch)? != before {
                    return Err(io::Error::other("命令修改了分支，暂停续作"));
                }
                Ok(before)
            }
            Step::Ready => Err(io::Error::other("无操作")),
        }
    }
}

impl TreePort for LocalWorkspace {
    /// 沿用本次后台请求保存的切换索引。
    fn catalog(&self) -> &Catalog {
        &self.catalog
    }
    /// 策略和登记共享锁。
    fn policies(&self) -> &impl gitspace_application::policy::PolicyStore {
        &self.registry
    }
    /// 只读扫描正文，不构建缓存或再次取得登记锁。
    fn verify_page(&self, page: &Page) -> io::Result<()> {
        let key = page.document.key.workspace;
        if !self.workspace_authorized(key)? {
            return Err(io::Error::other("活动区已变"));
        }
        let VaultStatus::Ready(vault) = self.registry.inspect_vault(self.catalog.find(key)?)?
        else {
            return Err(io::Error::other("无已绑定文档库"));
        };
        let sources = vault.collect(None, None)?;
        let library = Library::assemble(key, &sources);
        if !library.find(&page.document.key).is_some_and(|current| {
            current.version == page.version
                && current.path == page.path
                && current.raw == page.raw
                && current.document == page.document
        }) || !vault.approved(page)?
        {
            return Err(io::Error::other("立项凭据、轮次或主记录已变化，请刷新"));
        }
        Ok(())
    }
    /// 每条绑定都要有当前仓自己的成功收据。
    fn journal(&self, primary: &CheckoutIdentity) -> io::Result<Journal> {
        if primary.git_dir != primary.repo.common.path {
            return Err(io::Error::other("需要登记主仓读取操作记录"));
        }
        self.checkout_root(primary)?;
        let journal: Journal = match read_json(&self.tree_file(primary)?) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Journal::default()),
            result => result?,
        };
        for b in &journal.bindings {
            if b.checkout.repo != primary.repo
                || b.owner.as_ref().is_some_and(|t| t.primary != *primary)
                || !journal.steps.iter().any(|r| {
                    r.operation == b.receipt
                        && r.state == ResultState::Verified
                        && r.after.as_ref() == Some(&b.base)
                        && r.step == if b.owner.is_some() { "create" } else { "fixed" }
                })
            {
                return Err(io::Error::other("绑定与本仓凭据不符，暂停操作"));
            }
        }
        Ok(journal)
    }
    /// 任何注册或管理目录均不允许交叠。
    fn vacant(&self, task: &Task, path: &Path) -> io::Result<()> {
        self.ensure_path_vacant(task.key.workspace, path)
    }
    /// 返回白名单文件核对结果（未落盘摘要或已存在且通过核验）。
    fn seed_input(
        &self,
        task: &Task,
        tree: Option<&Binding>,
        path: &Path,
        link: bool,
        done: bool,
    ) -> io::Result<SeedCheck> {
        self.check_seed(task, tree, path, link, done).map(|v| v.0)
    }
    /// 端点只在当前步骤内可见。
    fn endpoint(&self, primary: &CheckoutIdentity, remote: &str) -> io::Result<Fingerprint> {
        Ok(Fingerprint::bytes(
            git::endpoint(&self.checkout_root(primary)?, remote)?.as_bytes(),
        ))
    }
    /// 核对执行时的文件输入。
    fn command_input(&self, tree: &Binding) -> io::Result<Fingerprint> {
        files::command_input(&self.checkout_root(&tree.checkout)?, &tree.checkout.git_dir)
    }
    /// 确认前不持锁。锁内复核后先记开始记录，即使进程中断也不会自动重跑。
    fn apply_tree(&self, command: ApprovedTree<'_>) -> io::Result<Receipt> {
        let plan = command.plan();
        let data = plan.data();
        let primary = &data.task.primary;
        let _guard = self.registry.lock_workspace(primary.repo.workspace)?;
        let _repo = self.repo_lock(primary)?;
        let mut journal = self.journal(primary)?;
        if let Some(prior) = journal.replay(plan.operation(), plan.digest())? {
            return Ok(prior);
        }
        let mut receipt = command.recheck(self)?;
        let file = self.tree_file(primary)?;
        journal.steps.push(receipt.clone());
        prune_journal_steps(&mut journal);
        write_json(&file, &journal, true)?;
        // 意图落盘后释放工作区锁，避免慢 Git 建树阻塞同工作区其他操作；物理仓锁 `_repo` 仍独占。
        drop(_guard);
        let result = self.execute_step(data, receipt.operation, &mut journal);
        invalidate_linked_identity_cache(Some(&primary.repo.common.path));
        receipt.state = if result.is_ok() {
            ResultState::Verified
        } else {
            ResultState::Failed
        };
        receipt.after = result.as_ref().ok().cloned();
        self.checkout_root(primary)?;
        let last = journal
            .steps
            .last_mut()
            .ok_or_else(|| io::Error::other("未能读取开始凭据"))?;
        *last = receipt.clone();
        write_json(&file, &journal, true)
            .map_err(|_| io::Error::other("执行后凭据未落盘，请保留现场并核对，禁止重复执行"))?;
        drop(_repo);
        if result.is_ok() {
            let _guard = self.registry.lock_workspace(primary.repo.workspace)?;
            let (_, _, warn) = self.try_sync_managed_start_locked(data.task.key.clone());
            if let Some(msg) = warn {
                eprintln!("[gitspace] 建树后自动推进实施状态失败 · {msg}");
            }
        }
        result.map(|_| receipt)
    }
}

impl LocalWorkspace {
    /// 写前落盘意图：在调用 `git worktree add` 前先写入 `ResultState::Started` 记录。
    /// 调用方须已持有 `lock_workspace(primary.repo.workspace)` 与 `repo_lock(primary)`。
    pub(crate) fn begin_mcp_managed_step(
        &self,
        primary: &CheckoutIdentity,
        task: &Task,
        operation: Uuid,
        plan_digest: &Fingerprint,
    ) -> io::Result<()> {
        let mut journal = self.journal(primary)?;
        let scope = Fingerprint::of(task)?;
        if journal.task(task)?.is_some() {
            return Err(io::Error::other("当前需求在此仓已有受管绑定"));
        }
        if journal
            .steps
            .iter()
            .any(|s| s.task == scope && s.state == ResultState::Started)
        {
            return Err(io::Error::other("上次建树步骤中断未核实，请先核对现场"));
        }
        journal.steps.push(Receipt {
            operation,
            task: scope,
            plan: plan_digest.clone(),
            step: "create".into(),
            signature: Fingerprint::of(&Step::Create)?,
            state: ResultState::Started,
            at: SystemTime::now(),
            after: None,
        });
        let file = self.tree_file(primary)?;
        write_json(&file, &journal, true)
            .map_err(|_| io::Error::other("写入建树前意图记录失败，已中止操作"))
    }

    /// 建树尚未产生目录时，回滚刚写入的 `Started` 意图记录。
    /// 调用方须已持有 `lock_workspace(primary.repo.workspace)` 与 `repo_lock(primary)`。
    pub(crate) fn abort_mcp_managed_step(
        &self,
        primary: &CheckoutIdentity,
        operation: Uuid,
    ) -> io::Result<()> {
        let mut journal = self.journal(primary)?;
        let before = journal.steps.len();
        journal
            .steps
            .retain(|s| !(s.operation == operation && s.state == ResultState::Started));
        if journal.steps.len() != before {
            let file = self.tree_file(primary)?;
            write_json(&file, &journal, true)?;
        }
        Ok(())
    }

    /// 供 MCP 在 `mount` 成功后将 `Started` 收据升级为 `Verified` 并登记受管 `Binding`（`claimed = false`）。
    /// 使用与 `bound_root` 一致的 `entry.root.path` 计算物理身份，避免软链工作区根误报身份变化。
    /// 调用方须已持有 `lock_workspace(primary.repo.workspace)` 与 `repo_lock(primary)`。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn finish_mcp_managed_binding(
        &self,
        primary: &CheckoutIdentity,
        task: Task,
        relative: &Path,
        branch: &str,
        expected_base: &Oid,
        operation: Uuid,
        plan_digest: Fingerprint,
    ) -> io::Result<Binding> {
        let mut journal = self.journal(primary)?;
        if journal.task(&task)?.is_some() {
            return Err(io::Error::other("当前需求在此仓已有受管绑定"));
        }
        let raw_ws_root = &self.catalog.find(primary.repo.workspace)?.root.path;
        let ws_canon = raw_ws_root.canonicalize()?;
        let (checkout, actual) = linked_identity(raw_ws_root, primary, relative, branch)?;
        if actual != *expected_base {
            return Err(io::Error::other(
                "新工作树基线提交与预期不符，未写入受管绑定",
            ));
        }
        let wt_path = raw_ws_root.join(relative);
        if !wt_path.canonicalize()?.starts_with(&ws_canon) {
            return Err(io::Error::other("新工作树越出工作区边界"));
        }
        let location = identity(&wt_path)?;
        let control = identity(&checkout.git_dir)?;
        let binding = Binding {
            owner: Some(task.clone()),
            checkout,
            location,
            control,
            branch: branch.to_owned(),
            base: actual.clone(),
            receipt: operation,
            claimed: false,
        };
        let verified = Receipt {
            operation,
            task: Fingerprint::of(&task)?,
            plan: plan_digest,
            step: "create".into(),
            signature: Fingerprint::of(&Step::Create)?,
            state: ResultState::Verified,
            at: SystemTime::now(),
            after: Some(actual),
        };
        if let Some(slot) = journal
            .steps
            .iter_mut()
            .find(|s| s.operation == operation && s.step == "create")
        {
            *slot = verified;
        } else {
            journal.steps.push(verified);
        }
        journal.bindings.push(binding.clone());
        let file = self.tree_file(primary)?;
        write_json(&file, &journal, true)
            .map_err(|_| io::Error::other("写入受管工作树凭据失败，请核对现场"))?;
        invalidate_linked_identity_cache(Some(&primary.repo.common.path));
        Ok(binding)
    }

    /// 校验工作区内目标相对路径未与任何登记仓、受管目录、文档库或历史绑定重叠。
    pub(super) fn ensure_path_vacant(
        &self,
        ws: gitspace_domain::WorkspaceKey,
        path: &Path,
    ) -> io::Result<()> {
        self.ensure_path_vacant_except_inner(ws, path, None, false)
    }

    /// 调用方已持有 `workspace.lock` 时的路径占用校验（避免同线程重复尝试加锁）。
    pub(super) fn ensure_path_vacant_locked(
        &self,
        ws: gitspace_domain::WorkspaceKey,
        path: &Path,
    ) -> io::Result<()> {
        self.ensure_path_vacant_except_inner(ws, path, None, true)
    }

    /// 校验挂载路径可用；当 `replacing` 为待替换的失效受管绑定时，仅允许与该绑定自身原路径重合。
    fn ensure_path_vacant_except(
        &self,
        ws: gitspace_domain::WorkspaceKey,
        path: &Path,
        replacing: Option<&Binding>,
    ) -> io::Result<()> {
        self.ensure_path_vacant_except_inner(ws, path, replacing, false)
    }

    fn ensure_path_vacant_except_inner(
        &self,
        ws: gitspace_domain::WorkspaceKey,
        path: &Path,
        replacing: Option<&Binding>,
        locked: bool,
    ) -> io::Result<()> {
        let entry = self.catalog.find(ws)?;
        let absolute = files::destination(&entry.root.path, path, false)?;
        let overlaps = |p: &Path| absolute.starts_with(p) || p.starts_with(&absolute);
        if self
            .catalog
            .workspaces
            .iter()
            .any(|e| e.key != entry.key && overlaps(&e.root.path))
            || overlaps(self.registry.directory())
        {
            return Err(io::Error::other("目录与其他工作区或受管数据重叠"));
        }
        let vault_status = if locked {
            self.registry.inspect_vault_locked(entry)?
        } else {
            self.registry.inspect_vault(entry)?
        };
        if let VaultStatus::Ready(v) = vault_status
            && overlaps(v.root())
        {
            return Err(io::Error::other("目录与文档库重叠"));
        }
        for primary in self.registry.read(entry)?.repositories {
            let root = self.checkout_root(&primary)?;
            if root != entry.root.path && overlaps(&root) {
                return Err(io::Error::other("目标和登记仓重叠"));
            }
            let actual = gitspace_git::inspect(&root)?;
            if let Some(occ) = actual.occupied.iter().find(|r| overlaps(&r.path)) {
                if replacing.is_some() && occ.prunable {
                    return Err(io::Error::other(
                        "Git 仍保留该路径的失效工作树登记，请先在 Git 视图执行「修剪工作树」后再重新挂载",
                    ));
                }
                return Err(io::Error::other("挂载路径已有注册或历史绑定"));
            }
            if self.journal(&primary)?.bindings.iter().any(|b| {
                let is_same_stale =
                    replacing.is_some_and(|rep| b.owner == rep.owner && b.receipt == rep.receipt);
                !is_same_stale && overlaps(&b.location.path)
            }) {
                return Err(io::Error::other("挂载路径已有注册或历史绑定"));
            }
        }
        Ok(())
    }

    /// 单树只读实况采集（容错，不因单棵离线或异常工作树拖垮整份列表）。
    pub fn inspect_worktree_live_status(
        &self,
        primary: &CheckoutIdentity,
        opt: &CheckoutOption,
        journal: &Journal,
    ) -> WorktreeLiveStatus {
        self.inspect_worktree_live_status_with_branch(primary, opt, journal, None)
    }

    /// 采集工作树实时状态，并支持复用调用方已采集的主仓分支避免重复 `gitspace_git::inspect`。
    pub fn inspect_worktree_live_status_with_branch(
        &self,
        primary: &CheckoutIdentity,
        opt: &CheckoutOption,
        journal: &Journal,
        primary_branch: Option<&str>,
    ) -> WorktreeLiveStatus {
        let repo = primary.relative_path.display().to_string();
        let path_str = opt.path.display().to_string();
        let ws_root = self
            .catalog
            .find(primary.repo.workspace)
            .ok()
            .and_then(|e| e.root.path.canonicalize().ok());
        let opt_canon = opt.path.canonicalize().ok();
        let matched = journal.bindings.iter().find(|b| {
            ws_root.as_ref().is_some_and(|wr| {
                let bp = wr.join(&b.checkout.relative_path);
                bp == opt.path
                    || opt_canon
                        .as_ref()
                        .is_some_and(|c| bp.canonicalize().ok().as_ref() == Some(c))
            }) || b.location.path == opt.path
        });
        let is_managed = matched.is_some();
        let owner_req_id = matched.and_then(|b| b.owner.as_ref().map(|t| t.key.id.clone()));
        let is_claimed = matched.is_some_and(|b| b.claimed);
        let expected_branch = matched.map(|b| b.branch.clone());

        let mut status = WorktreeLiveStatus {
            repo,
            branch: opt.branch.clone(),
            expected_branch,
            path: path_str,
            is_managed,
            owner_req_id,
            is_claimed,
            ..WorktreeLiveStatus::default()
        };

        let (_, git_dir) = match gitspace_git::inspect_linked(&opt.path) {
            Ok(pair) => pair,
            Err(e) => {
                status.error = Some(format!("定位工作树管理目录失败：{e}"));
                return status;
            }
        };
        let git_status = match gitspace_git::history::read_status(&opt.path, &git_dir) {
            Ok(s) => s,
            Err(e) => {
                status.error = Some(format!("读取工作树状态失败：{e}"));
                return status;
            }
        };
        let mut dirty_count = 0usize;
        let mut untracked_count = 0usize;
        for c in &git_status.changes {
            if c.side == Side::New {
                untracked_count += 1;
            } else {
                dirty_count += 1;
            }
        }
        status.dirty_count = dirty_count;
        status.untracked_count = untracked_count;

        // 始终相对绑定基线或主仓当前引用比较提交差；禁止用上游跟踪差（推送后归零）判定闲置。
        let counts = if let Some(b) = matched {
            git::rev_list_counts(&opt.path, b.base.as_str()).ok()
        } else {
            let owned_branch = if primary_branch.is_none() {
                self.checkout_root(primary).ok().and_then(|p_root| {
                    gitspace_git::inspect(&p_root)
                        .ok()
                        .and_then(|snap| match snap.head {
                            Head::Branch(name) => Some(name),
                            Head::Detached(oid) => oid.into(),
                        })
                })
            } else {
                None
            };
            let base_ref = primary_branch.or(owned_branch.as_deref());
            base_ref.and_then(|r| git::rev_list_counts(&opt.path, r).ok())
        };
        let ahead_known = counts.is_some();
        let (ahead, behind) = counts.unwrap_or((0, 0));
        status.ahead = ahead;
        status.behind = behind;

        if let Ok(commits) = gitspace_git::cicd::list_recent_commits(&opt.path, "HEAD", 1)
            && let Some(latest) = commits.into_iter().next()
        {
            let short = if latest.oid.len() >= 8 {
                latest.oid[..8].to_owned()
            } else {
                latest.oid
            };
            status.latest_commit_short = Some(short);
            status.latest_commit_subject = Some(latest.subject);
        }
        status.is_idle_zero_diff = ahead_known
            && ahead == 0
            && dirty_count == 0
            && untracked_count == 0
            && status.error.is_none();
        status
    }
}

impl ClaimPort for LocalWorkspace {
    fn inspect_observed(
        &self,
        primary: &CheckoutIdentity,
        relative: &Path,
        branch: &str,
    ) -> io::Result<(CheckoutIdentity, DirectoryIdentity, DirectoryIdentity, Oid)> {
        let raw_ws_root = &self.catalog.find(primary.repo.workspace)?.root.path;
        let ws_canon = raw_ws_root.canonicalize()?;
        let (checkout, head_oid) = linked_identity(raw_ws_root, primary, relative, branch)?;
        let abs = raw_ws_root.join(relative);
        if !abs.canonicalize()?.starts_with(&ws_canon) {
            return Err(io::Error::other("工作树路径越出工作区边界"));
        }
        let base_oid = self
            .checkout_root(primary)
            .ok()
            .and_then(|p_root| {
                gitspace_git::inspect(&p_root)
                    .ok()
                    .and_then(|snap| match snap.head {
                        Head::Branch(name) => Some(name),
                        Head::Detached(oid) => oid.into(),
                    })
            })
            .and_then(|base_ref| git::merge_base(&abs, &base_ref, head_oid.as_str()).ok())
            .unwrap_or(head_oid);
        Ok((
            checkout.clone(),
            identity(&abs)?,
            identity(&checkout.git_dir)?,
            base_oid,
        ))
    }

    fn apply_claim(&self, command: ApprovedClaim<'_>) -> io::Result<Receipt> {
        let plan = command.plan();
        let primary = &plan.task().primary;
        let _guard = self.registry.lock_workspace(primary.repo.workspace)?;
        let _repo = self.repo_lock(primary)?;
        let mut journal = self.journal(primary)?;
        if let Some(prior) = journal.replay(plan.operation(), plan.digest())? {
            return Ok(prior);
        }
        let mut receipt = command.recheck(self)?;
        let file = self.tree_file(primary)?;
        journal.steps.push(receipt.clone());
        prune_journal_steps(&mut journal);
        write_json(&file, &journal, true)?;

        let verify = self
            .inspect_observed(primary, plan.relative_path(), plan.branch())
            .and_then(|(checkout, loc, ctrl, oid)| {
                if oid != *plan.base()
                    || loc != plan.binding().location
                    || ctrl != plan.binding().control
                    || checkout != plan.binding().checkout
                {
                    return Err(io::Error::other("认领核验期间工作树身份已变化，已中止认领"));
                }
                Ok(oid)
            });
        receipt.state = if verify.is_ok() {
            journal.bindings.push(plan.binding());
            ResultState::Verified
        } else {
            ResultState::Failed
        };
        receipt.after = verify.as_ref().ok().cloned();
        if let Some(last) = journal.steps.last_mut() {
            *last = receipt.clone();
        }
        write_json(&file, &journal, true)
            .map_err(|_| io::Error::other("认领后凭据未落盘，请保留现场并核对"))?;
        if verify.is_ok() {
            let (_, _, warn) = self.try_sync_managed_start_locked(plan.task().key.clone());
            if let Some(msg) = warn {
                eprintln!("[gitspace] 认领工作树后自动推进实施状态失败 · {msg}");
            }
        }
        verify.map(|_| receipt)
    }

    fn inspect_cleanup(
        &self,
        primary: &CheckoutIdentity,
        relative: &Path,
        branch: &str,
    ) -> io::Result<ObservedCheckoutState> {
        let ws_root = self
            .catalog
            .find(primary.repo.workspace)?
            .root
            .path
            .canonicalize()?;
        let (checkout, head) = linked_identity(&ws_root, primary, relative, branch)?;
        let abs = ws_root.join(relative);
        let status = gitspace_git::history::read_status(&abs, &checkout.git_dir)?;
        let mut dirty_count = 0usize;
        let mut untracked_count = 0usize;
        for c in &status.changes {
            if c.side == Side::New {
                untracked_count += 1;
            } else {
                dirty_count += 1;
            }
        }
        let has_ignored = gitspace_git::delivery::has_ignored(&abs)?;
        let is_managed = self
            .journal(primary)?
            .bindings
            .iter()
            .any(|b| b.checkout.relative_path == relative);
        Ok(ObservedCheckoutState {
            relative_path: relative.to_path_buf(),
            branch: branch.to_owned(),
            head,
            dirty_count,
            untracked_count,
            has_ignored,
            has_operation: status.operation.is_some(),
            is_managed,
        })
    }

    fn apply_observed_cleanup(&self, command: ApprovedObservedCleanup<'_>) -> io::Result<()> {
        let plan = command.plan();
        let primary = plan.primary();
        let _guard = self.registry.lock_workspace(primary.repo.workspace)?;
        let _repo = self.repo_lock(primary)?;
        if self.registry.manual(primary.repo.workspace)? {
            return Err(io::Error::other("人工验收保护期，已阻止清理工作树"));
        }
        let state = command.recheck(self)?;
        let primary_root = self.checkout_root(primary)?;
        let ws_root = self
            .catalog
            .find(primary.repo.workspace)?
            .root
            .path
            .canonicalize()?;
        let wt_abs = ws_root.join(&state.relative_path);
        // 核验完成后释放工作区锁，仅持有物理仓锁执行 `git worktree remove`。
        drop(_guard);
        let res =
            gitspace_git::delivery::remove(&primary_root, &wt_abs, &state.branch, &state.head);
        invalidate_linked_identity_cache(Some(&primary.repo.common.path));
        res
    }
}

impl LocalWorkspace {
    /// 批量采集工作区全部已登记主仓的当前分支名，供多个活跃需求恢复诊断复用。
    pub fn collect_primary_branches(
        &self,
        workspace: WorkspaceKey,
    ) -> BTreeMap<String, Option<String>> {
        let mut out = BTreeMap::new();
        let Ok(entry) = self.catalog.find(workspace) else {
            return out;
        };
        let Ok(prof) = self.registry.read(entry) else {
            return out;
        };
        for primary in &prof.repositories {
            let rel = primary.relative_path.display().to_string();
            let br = self
                .checkout_root(primary)
                .ok()
                .and_then(|root| gitspace_git::inspect(&root).ok())
                .and_then(|s| match s.head {
                    Head::Branch(name) => Some(name),
                    Head::Detached(_) => None,
                });
            out.insert(rel, br);
        }
        out
    }

    /// 只读诊断受管研发需求全部责任仓的工作树健康态与恢复选项（绝不修改磁盘或 Git）。
    pub fn inspect_requirement_recovery(&self, page: &Arc<Page>) -> Vec<RepoRecoveryInfo> {
        self.inspect_requirement_recovery_inner(page, None, None, None)
    }

    /// 复用已加载的 `Library`/`LocalVault` 与主仓分支缓存诊断需求工作树健康态，消除 O(R·K·N) 重复冷扫。
    pub fn inspect_requirement_recovery_fast(
        &self,
        page: &Arc<Page>,
        library: &Library,
        vault: &LocalVault,
        primary_branches: &BTreeMap<String, Option<String>>,
    ) -> Vec<RepoRecoveryInfo> {
        self.inspect_requirement_recovery_inner(
            page,
            Some(library),
            Some(vault),
            Some(primary_branches),
        )
    }

    fn inspect_requirement_recovery_inner(
        &self,
        page: &Arc<Page>,
        preloaded_lib: Option<&Library>,
        preloaded_vault: Option<&LocalVault>,
        primary_branches: Option<&BTreeMap<String, Option<String>>>,
    ) -> Vec<RepoRecoveryInfo> {
        let doc = &page.document;
        let Some(project) = doc.project.as_ref() else {
            return Vec::new();
        };
        if project.workflow != gitspace_domain::documents::Workflow::Development
            || project.closure.is_some()
        {
            return Vec::new();
        }
        let page_verified = if let (Some(lib), Some(vault)) = (preloaded_lib, preloaded_vault) {
            lib.find(&page.document.key).is_some_and(|current| {
                current.version == page.version
                    && current.path == page.path
                    && current.raw == page.raw
                    && current.document == page.document
            }) && vault.approved(page).unwrap_or(false)
        } else {
            false
        };
        let is_done = doc.state.as_deref() == Some("done");
        let mut out = Vec::with_capacity(project.repositories.len());
        for assignment in &project.repositories {
            let repo = assignment.repo.clone();
            let item = assignment.item.clone();
            if let Some(fin) = project
                .delivery
                .as_ref()
                .and_then(|d| d.repos.get(&repo))
                .and_then(|l| l.finish.as_ref())
            {
                out.push(RepoRecoveryInfo {
                    repo,
                    item,
                    health: RepoTreeHealth::Finished {
                        branch: fin.branch.clone(),
                        removed: fin.removed,
                        head: fin.head.clone(),
                    },
                    primary_branch: None,
                });
                continue;
            }
            if is_done {
                continue;
            }
            let task_res = if page_verified {
                gitspace_application::trees::task_for_verified(self, page, &repo)
            } else {
                task_for(self, page, &repo)
            };
            let (task, policy) = match task_res {
                Ok(pair) => pair,
                Err(e) => {
                    out.push(RepoRecoveryInfo {
                        repo,
                        item,
                        health: RepoTreeHealth::Error(e.to_string()),
                        primary_branch: None,
                    });
                    continue;
                }
            };
            let root = match self.checkout_root(&task.primary) {
                Ok(p) => p,
                Err(e) => {
                    out.push(RepoRecoveryInfo {
                        repo,
                        item,
                        health: RepoTreeHealth::Error(e.to_string()),
                        primary_branch: None,
                    });
                    continue;
                }
            };
            let primary_branch = if let Some(cached) = primary_branches.and_then(|m| m.get(&repo)) {
                cached.clone()
            } else {
                gitspace_git::inspect(&root)
                    .ok()
                    .and_then(|s| match s.head {
                        Head::Branch(name) => Some(name),
                        Head::Detached(_) => None,
                    })
            };
            let journal = match self.journal(&task.primary) {
                Ok(j) => j,
                Err(e) => {
                    out.push(RepoRecoveryInfo {
                        repo,
                        item,
                        health: RepoTreeHealth::Error(e.to_string()),
                        primary_branch,
                    });
                    continue;
                }
            };
            let health = match journal.task(&task) {
                Err(e) => RepoTreeHealth::Error(e.to_string()),
                Ok(Some(binding)) => match self.bound_root(&task.primary, &binding.checkout) {
                    Ok(wt_path) => {
                        let head = git::linked(&wt_path, &binding.branch)
                            .map(|(_, _, oid)| oid)
                            .or_else(|_| git::resolve(&root, &binding.branch));
                        match head {
                            Ok(head) => RepoTreeHealth::ManagedReady {
                                branch: binding.branch.clone(),
                                relative_path: binding.checkout.relative_path.clone(),
                                head,
                            },
                            Err(e) => RepoTreeHealth::Error(format!("读取受管树提交失败：{e}")),
                        }
                    }
                    Err(e) => {
                        let (branch_exists, branch_head, has_eq) =
                            match git::resolve(&root, &binding.branch) {
                                Ok(oid) => {
                                    let eq = git::has_equivalent_in_head(&root, &binding.branch)
                                        .unwrap_or(false);
                                    (true, Some(oid), eq)
                                }
                                Err(_) => (false, None, false),
                            };
                        RepoTreeHealth::StaleBinding {
                            branch: binding.branch.clone(),
                            relative_path: binding.checkout.relative_path.clone(),
                            branch_exists,
                            branch_head,
                            has_equivalent_in_primary: has_eq,
                            reason: e.to_string(),
                        }
                    }
                },
                Ok(None) => {
                    let row = &policy.repositories()[0];
                    let now_secs = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs() as i64);
                    match Layout::resolve_with_slug_at(
                        &task,
                        doc.slug.as_deref(),
                        Some(doc.title.as_str()),
                        &row.proposed,
                        now_secs,
                    ) {
                        Ok(layout) => match git::resolve(&root, &layout.branch) {
                            Ok(oid) => {
                                let has_eq = git::has_equivalent_in_head(&root, &layout.branch)
                                    .unwrap_or(false);
                                RepoTreeHealth::ExistingBranchNoBinding {
                                    branch: layout.branch,
                                    branch_head: oid,
                                    has_equivalent_in_primary: has_eq,
                                    expected_path: layout.path,
                                }
                            }
                            Err(_) => RepoTreeHealth::Unprepared {
                                expected_branch: layout.branch,
                                expected_path: layout.path,
                            },
                        },
                        Err(e) => RepoTreeHealth::Error(e),
                    }
                }
            };
            out.push(RepoRecoveryInfo {
                repo,
                item,
                health,
                primary_branch,
            });
        }
        out
    }
}

impl RecoveryPort for LocalWorkspace {
    fn binding_is_stale(
        &self,
        primary: &CheckoutIdentity,
        binding: &Binding,
    ) -> io::Result<Option<String>> {
        match self.bound_root(primary, &binding.checkout) {
            Ok(_) => Ok(None),
            Err(e) => Ok(Some(e.to_string())),
        }
    }

    fn inspect_local_branch(
        &self,
        primary: &CheckoutIdentity,
        branch: &str,
    ) -> io::Result<Option<(Oid, Oid, bool)>> {
        if !gitspace_domain::policy::branch_name(branch) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "分支名无效"));
        }
        let root = self.checkout_root(primary)?;
        let snapshot = gitspace_git::inspect(&root)?;
        let head = match git::resolve(&root, branch) {
            Ok(oid) => oid,
            Err(_) => return Ok(None),
        };
        let occupied = snapshot
            .occupied
            .iter()
            .any(|o| !o.prunable && matches!(&o.head, Some(Head::Branch(b)) if b == branch));
        let base = git::merge_base(&root, "HEAD", head.as_str()).unwrap_or_else(|_| head.clone());
        Ok(Some((head, base, occupied)))
    }

    fn check_reattach_path(
        &self,
        task: &Task,
        relative: &Path,
        replacing: Option<&Binding>,
    ) -> io::Result<()> {
        self.ensure_path_vacant_except(task.key.workspace, relative, replacing)
    }

    fn apply_release_stale_binding(
        &self,
        command: ApprovedStaleBindingRelease<'_>,
    ) -> io::Result<Receipt> {
        let plan = command.plan();
        let primary = &plan.task().primary;
        let _guard = self.registry.lock_workspace(primary.repo.workspace)?;
        let _repo = self.repo_lock(primary)?;
        let mut journal = self.journal(primary)?;
        if let Some(prior) = journal.replay(plan.operation(), plan.digest())? {
            return Ok(prior);
        }
        let mut receipt = command.recheck(self)?;
        let file = self.tree_file(primary)?;
        journal.steps.push(receipt.clone());
        prune_journal_steps(&mut journal);
        write_json(&file, &journal, true)?;

        let still_stale = self.binding_is_stale(primary, plan.binding())?;
        let verify = if still_stale.is_some() {
            let before_len = journal.bindings.len();
            journal
                .bindings
                .retain(|b| b.owner.as_ref() != Some(plan.task()));
            if journal.bindings.len() == before_len {
                Err(io::Error::other("目标失效绑定已不存在，请刷新"))
            } else {
                Ok(())
            }
        } else {
            Err(io::Error::other("工作树绑定已恢复有效，已取消解除绑定"))
        };
        receipt.state = if verify.is_ok() {
            ResultState::Verified
        } else {
            ResultState::Failed
        };
        if let Some(last) = journal.steps.last_mut() {
            *last = receipt.clone();
        }
        write_json(&file, &journal, true)
            .map_err(|_| io::Error::other("解除绑定后凭据未落盘，请保留现场并核对"))?;
        if verify.is_ok() {
            let _ = self.registry.emit_refresh_signal_with_paths(
                primary.repo.workspace,
                &["work", "git"],
                primary.relative_path.to_str(),
                Some("release_stale_binding"),
                &[],
            );
        }
        verify.map(|()| receipt)
    }

    fn apply_reattach_branch(&self, command: ApprovedReattachBranch<'_>) -> io::Result<Receipt> {
        let plan = command.plan();
        let primary = &plan.task().primary;
        let _guard = self.registry.lock_workspace(primary.repo.workspace)?;
        let _repo = self.repo_lock(primary)?;
        let mut journal = self.journal(primary)?;
        if let Some(prior) = journal.replay(plan.operation(), plan.digest())? {
            return Ok(prior);
        }
        let mut receipt = command.recheck(self)?;
        let file = self.tree_file(primary)?;
        journal.steps.push(receipt.clone());
        prune_journal_steps(&mut journal);
        write_json(&file, &journal, true)?;
        // 意图落盘后释放工作区锁，避免慢 Git 挂载阻塞其他操作；物理仓锁 `_repo` 仍独占。
        drop(_guard);

        let ws_root = self.catalog.find(primary.repo.workspace)?.root.path.clone();
        let primary_root = self.checkout_root(primary)?;
        let verify = (|| -> io::Result<Binding> {
            let abs_path = files::destination(&ws_root, plan.relative_path(), true)?;
            git::mount(&primary_root, &abs_path, plan.branch(), plan.head(), false)?;
            let (checkout, actual_head) =
                linked_identity(&ws_root, primary, plan.relative_path(), plan.branch())?;
            if actual_head != *plan.head() {
                return Err(io::Error::other("重挂后分支尖端与预览不符，请人工核对"));
            }
            Ok(Binding {
                owner: Some(plan.task().clone()),
                control: identity(&checkout.git_dir)?,
                checkout,
                location: identity(&abs_path)?,
                branch: plan.branch().to_owned(),
                base: plan.base().clone(),
                receipt: plan.operation(),
                claimed: true,
            })
        })();
        invalidate_linked_identity_cache(Some(&primary.repo.common.path));
        match &verify {
            Ok(binding) => {
                if plan.replaces_stale() {
                    journal
                        .bindings
                        .retain(|b| b.owner.as_ref() != Some(plan.task()));
                }
                journal.bindings.push(binding.clone());
                receipt.state = ResultState::Verified;
                // `journal()` 要求 create 收据的 `after` 与 `binding.base` 严格一致。
                receipt.after = Some(binding.base.clone());
            }
            Err(_) => {
                receipt.state = ResultState::Failed;
                receipt.after = None;
            }
        }
        if let Some(last) = journal.steps.last_mut() {
            *last = receipt.clone();
        }
        write_json(&file, &journal, true)
            .map_err(|_| io::Error::other("重新挂载后凭据未落盘，请保留现场并核对"))?;
        drop(_repo);
        if verify.is_ok() {
            let _guard = self.registry.lock_workspace(primary.repo.workspace)?;
            let (_, _, warn) = self.try_sync_managed_start_locked(plan.task().key.clone());
            if let Some(msg) = warn {
                eprintln!("[gitspace] 重挂工作树后自动推进实施状态失败 · {msg}");
            }
            let _ = self.registry.emit_refresh_signal_with_paths(
                primary.repo.workspace,
                &["work", "documents", "git"],
                primary.relative_path.to_str(),
                Some("reattach_branch"),
                &[],
            );
        }
        verify.map(|_| receipt)
    }
}

impl LocalRegistry {
    /// 在内存中按仓库相对路径与分支/提交号筛选最近的 CI/CD 目标运行摘要（避免循环中重复读取运行台账）。
    pub fn cicd_links_from_runs(
        runs: &[crate::cicd::CicdRunRecord],
        repo_rel: &str,
        branch: &str,
        commit_oid: Option<&str>,
        limit: usize,
    ) -> Vec<CicdLinkSummary> {
        let mut out = Vec::new();
        if limit == 0 {
            return out;
        }
        for run in runs {
            for t in &run.targets {
                if t.repo_rel != repo_rel {
                    continue;
                }
                let branch_hit = !branch.is_empty() && t.branch == branch;
                let oid_hit = commit_oid.is_some_and(|oid| {
                    !oid.is_empty() && !t.commit_oid.is_empty() && t.commit_oid == oid
                });
                if !branch_hit && !oid_hit {
                    continue;
                }
                let passed = !run.cancelled
                    && t.error.is_none()
                    && t.failed_stage.is_none()
                    && t.stage == crate::cicd::TargetStage::Passed;
                out.push(CicdLinkSummary {
                    run_id: run.run_id.clone(),
                    env_id: run.env_id.clone(),
                    env_name: run.env_name.clone(),
                    repo_rel: t.repo_rel.clone(),
                    branch: t.branch.clone(),
                    commit_oid: t.commit_oid.clone(),
                    passed,
                    cancelled: run.cancelled,
                    failed_stage: t.failed_stage.map(|s| format!("{s:?}")),
                    started_at: run.started_at.clone(),
                });
                if out.len() >= limit {
                    return out;
                }
            }
        }
        out
    }

    /// 按仓库相对路径与分支/提交号匹配最近的 CI/CD 目标运行记录（只读、零凭据）。
    pub fn cicd_links_for_repo(
        &self,
        key: WorkspaceKey,
        repo_rel: &str,
        branch: &str,
        commit_oid: Option<&str>,
        limit: usize,
    ) -> Vec<CicdLinkSummary> {
        if limit == 0 {
            return Vec::new();
        }
        let Ok(runs) = self.load_cicd_runs(key) else {
            return Vec::new();
        };
        Self::cicd_links_from_runs(&runs, repo_rel, branch, commit_oid, limit)
    }
}
