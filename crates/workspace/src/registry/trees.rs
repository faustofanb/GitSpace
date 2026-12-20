//! 受管工作树的文件系统证据、锁和原子步骤记录。不会导入任何旧树。

mod files;
pub(super) mod run;
use super::{LocalRegistry, read_json, read_regular, write_json};
use crate::{LocalWorkspace, VaultStatus, identity};
use gitspace_application::{
    Catalog, Registry,
    documents::{Library, Page},
    policy::Fingerprint,
    trees::{ApprovedTree, Journal, Receipt, ResultState, Step, TreeData, TreePort},
    work::WorkStore,
};
use gitspace_domain::{
    CheckoutIdentity, Head,
    history::Oid,
    trees::{Binding, Task, safe_relative},
};
use gitspace_git::trees as git;
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// 管理目录须位于原仓的 worktrees 下，双向指针要与 Git 的解析一致。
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
    if location.canonicalize()? != location {
        return Err(io::Error::other("工作树目录已重定向"));
    }
    let common = &primary.repo.common;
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
    Ok((
        CheckoutIdentity {
            repo: primary.repo.clone(),
            git_dir: control,
            relative_path: relative.into(),
        },
        oid,
    ))
}

impl LocalWorkspace {
    /// 受管映射独立于可重建的全文索引。
    fn tree_file(&self, primary: &CheckoutIdentity) -> io::Result<PathBuf> {
        let id = Fingerprint::of(&primary.repo)?;
        Ok(self
            .registry
            .folder(primary.repo.workspace)
            .join(format!("trees-{}.json", id.0)))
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
                let result = run::execute(&cwd, &data.root, args, self.cancel.flag())?;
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
        if self.catalog.active != Some(key) || self.registry.load()? != self.catalog {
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
        let entry = self.catalog.find(task.key.workspace)?;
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
        if let VaultStatus::Ready(v) = self.registry.inspect_vault(entry)?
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
            if actual.occupied.iter().any(|r| overlaps(&r.path))
                || self
                    .journal(&primary)?
                    .bindings
                    .iter()
                    .any(|b| overlaps(&b.location.path))
            {
                return Err(io::Error::other("挂载路径已有注册或历史绑定"));
            }
        }
        Ok(())
    }
    /// 只返回内容摘要。
    fn seed_input(
        &self,
        task: &Task,
        tree: Option<&Binding>,
        path: &Path,
        link: bool,
        done: bool,
    ) -> io::Result<Fingerprint> {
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
        let _guard = self.registry.lock_registry()?;
        let _repo = self.repo_lock(primary)?;
        let mut journal = self.journal(primary)?;
        if let Some(prior) = journal.replay(plan.operation(), plan.digest())? {
            return Ok(prior);
        }
        let mut receipt = command.recheck(self)?;
        let file = self.tree_file(primary)?;
        journal.steps.push(receipt.clone());
        write_json(&file, &journal, true)?;
        let result = self.execute_step(data, receipt.operation, &mut journal);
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
        result.map(|_| receipt)
    }
}
