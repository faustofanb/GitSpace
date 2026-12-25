//! Git 与 Markdown 的两段核销。已回读的 Git 副作用不能随文档保存失败而自动重复。
use super::{
    read_json, read_regular,
    review::{work_stamp, working},
    write_json,
};
use crate::LocalWorkspace;
use gitspace_application::{
    Registry,
    delivery::{DeliveryPort, Observed, Plan, StartImplementationPreview, Update},
    documents::{Library, Page},
    policy::{Fingerprint, PolicyStore, Source},
    review::ReviewPort,
    trees::TreePort,
    work::WorkStore,
};
use gitspace_domain::{
    delivery::{Choice, Command},
    documents::{DocKey, Workflow},
    history::{Oid, Side},
    trees::{Binding, Task},
};
use gitspace_git::{delivery as git, history, review, trees};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

/// 独占操作号先落盘。已证实的更新和结果未知必须分开处理。
#[derive(Serialize, Deserialize)]
enum Receipt {
    /// 仅用于诊断，禁止使用陈旧提案自动执行。
    Started(Uuid, Fingerprint),
    /// Git 已回读，原文尚可补写。
    Landed(Box<Update>),
    /// 已明确报错，要求重读现场。
    Failed(Uuid),
}

/// 核对会实际执行的仓级钩子。钩子路径与内容变化均需重新批准。
pub(super) fn settings(common: &Path, hooks: &[PathBuf; 2]) -> io::Result<Fingerprint> {
    let mut inputs = BTreeMap::new();
    let names = [
        "pre-commit",
        "prepare-commit-msg",
        "commit-msg",
        "post-commit",
        "post-checkout",
        "reference-transaction",
        "post-index-change",
        "post-rewrite",
        "pre-rebase",
        "pre-merge-commit",
        "post-merge",
        "pre-push",
    ];
    for path in std::iter::once(common.join("config"))
        .chain(hooks.iter().flat_map(|dir| names.map(|n| dir.join(n))))
    {
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
            Ok(m) if m.is_file() => {
                inputs.insert(
                    path.clone(),
                    Fingerprint::bytes(&read_regular(&path, 4 * 1024 * 1024)?),
                );
            }
            _ => return Err(io::Error::other("钩子或仓配置不是普通文件，请人工核对")),
        }
    }
    Fingerprint::of(&inputs)
}

/// 区分交付失败发生在 Git 写入之前/期间，还是 Git 写入成功之后的后检阶段。
enum DeliveryErr {
    BeforeOrGitFailed(io::Error),
    AfterGitMutated(io::Error),
}

impl DeliveryErr {
    fn before(e: io::Error) -> Self {
        Self::BeforeOrGitFailed(e)
    }

    fn after(e: io::Error) -> Self {
        Self::AfterGitMutated(e)
    }
}

impl LocalWorkspace {
    /// 待补写收据独立于 SQLite，按工作区、需求、立项操作和轮次隔离。
    fn delivery_file(&self, page: &Page) -> io::Result<PathBuf> {
        let d = &page.document;
        let scope = Fingerprint::of(&(&d.key, d.round, d.project.as_ref().map(|p| p.opened_by)))?;
        Ok(self
            .registry
            .folder(d.key.workspace)
            .join(format!("delivery-{}.json", scope.0)))
    }

    /// 只返回仍待补写的同一操作。后续正文已变时停止自动合并。
    pub fn pending_delivery(&self, page: &Page) -> io::Result<Option<Uuid>> {
        self.verify_page(page)?;
        let path = self.delivery_file(page)?;
        match read_json::<Receipt>(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
            Ok(Receipt::Started(id, _)) => Err(io::Error::other(format!(
                "上次 Git 操作 {id} 结果未知，禁止自动重做，请人工对账"
            ))),
            Ok(Receipt::Landed(result))
                if page
                    .document
                    .project
                    .as_ref()
                    .is_some_and(|p| p.decision() != result.flow.operation) =>
            {
                if page.version != result.before {
                    return Err(io::Error::other("交付已执行但原文又有变化，请保留现场核对"));
                }
                Ok(Some(result.flow.operation))
            }
            Ok(_) => Ok(None),
        }
    }

    /// 补写入口不接收 Git 动作，也没有再次执行 Git 的路径。
    pub fn resume_delivery(&self, page: Arc<Page>, operation: Uuid) -> io::Result<Arc<Page>> {
        let _guard = self.registry.lock_workspace(page.document.key.workspace)?;
        if self.pending_delivery(&page)? != Some(operation) {
            return Err(io::Error::other("待补操作已变"));
        }
        let Receipt::Landed(update) = read_json(&self.delivery_file(&page)?)? else {
            return Err(io::Error::other("回读凭据缺失"));
        };
        if update.flow.operation != operation {
            return Err(io::Error::other("操作号不符"));
        }
        self.publish_delivery(page, &update)
    }

    /// 主记录只使用已有的受控发布和独立收据校验。
    fn publish_delivery(&self, page: Arc<Page>, update: &Update) -> io::Result<Arc<Page>> {
        let vault = self.review_vault(&page)?;
        let write = update.write(&vault, page)?;
        let result = write.proposed().clone();
        vault.publish_locked(write).map_err(|_| {
            io::Error::other("交付结果已保存，主记录待核对并补写，禁止重复 Git 动作")
        })?;
        Ok(result)
    }

    /// 实际操作前核对相对路径和原始检出。只有已归属的冲突文件可以选边。
    fn perform_delivery(&self, p: &Plan) -> Result<Update, DeliveryErr> {
        let Some(command) = p.command() else {
            return p.completed(None).map_err(DeliveryErr::before);
        };
        let row = p.row();
        let task = &row.task;
        let tree = &row.tree;
        let root = self
            .checkout_root(&task.primary)
            .map_err(DeliveryErr::before)?;
        let work = self
            .bound_root(&task.primary, &tree.checkout)
            .map_err(DeliveryErr::before)?;
        let mut targets = row.ledger.targets.keys().cloned().collect::<BTreeSet<_>>();
        match command {
            Command::Commit(..) | Command::Undo(..) => {
                git::on_task(&work, &tree.branch, &row.actual.head, command)
                    .map_err(DeliveryErr::before)?
            }
            Command::Create(name, base) => {
                git::create(&root, name, base).map_err(DeliveryErr::before)?;
                targets.insert(name.clone());
            }
            Command::Remove => {
                self.registry.idle(tree).map_err(DeliveryErr::before)?;
                git::remove(&root, &work, &tree.branch, &row.actual.head)
                    .map_err(DeliveryErr::before)?;
                return p.completed(None).map_err(DeliveryErr::after);
            }
            Command::Pick(name, _)
            | Command::Resolve(name, ..)
            | Command::Abort(name, _)
            | Command::Continue(name, _) => {
                if let Command::Resolve(_, _, path, choice) = command {
                    let (bytes, file) = working(&root, path).map_err(DeliveryErr::before)?;
                    let has_conflict = if *choice == Choice::Edited {
                        if !file || bytes.contains(&0) {
                            true
                        } else {
                            match std::str::from_utf8(&bytes) {
                                Ok(text) => gitspace_domain::review::has_any_conflict_marker(text),
                                Err(_) => true,
                            }
                        }
                    } else {
                        false
                    };
                    if has_conflict {
                        return Err(DeliveryErr::before(io::Error::other(
                            "编辑结果缺失、为二进制、非 UTF-8 或仍有冲突标记",
                        )));
                    }
                }
                let before = row
                    .actual
                    .destinations
                    .get(name)
                    .and_then(|d| d.tip.as_ref())
                    .ok_or_else(|| DeliveryErr::before(io::Error::other("缺少原目标")))?;
                let result = git::on_target(&root, command, before).map_err(DeliveryErr::before)?;
                if let Some(tip) = &result.tip
                    && tip != before
                {
                    let candidates =
                        git::candidates(&root, before, tip).map_err(DeliveryErr::after)?;
                    if candidates.len() != 1 || candidates[0].parent.as_ref() != Some(before) {
                        return Err(DeliveryErr::after(io::Error::other(
                            "目标没有形成唯一直接后继，须重新对账",
                        )));
                    }
                    let paths = &candidates[0].paths;
                    if let Command::Pick(_, id) | Command::Continue(_, id) = command
                        && !row
                            .actual
                            .sources
                            .iter()
                            .any(|s| s.oid == *id && !paths.is_empty() && paths.is_subset(&s.paths))
                    {
                        return Err(DeliveryErr::after(io::Error::other(
                            "实际目标变更范围超出批准，请人工复核",
                        )));
                    }
                }
            }
        }
        let now = self
            .observe(tree, &targets, false)
            .map_err(DeliveryErr::after)?;
        let update = p.completed(Some(&now)).map_err(DeliveryErr::after)?;
        if let Command::Commit(_, _, paths) = command {
            let policy = &row
                .review
                .as_ref()
                .ok_or_else(|| DeliveryErr::after(io::Error::other("缺少原审阅")))?
                .policy;
            let facts = self.facts(tree, policy).map_err(DeliveryErr::after)?;
            let idx_fp = review::entries(&work, None)
                .map(|v| Fingerprint::bytes(&v))
                .map_err(DeliveryErr::after)?;
            if facts.stamp.head != now.head
                || now.settings != row.actual.settings
                || facts.changes.iter().any(|c| {
                    c.side == Side::Index
                        && (paths.contains(&c.path)
                            || c.previous.as_ref().is_some_and(|v| paths.contains(v)))
                })
                || facts.operation.is_some()
                || facts
                    .changes
                    .iter()
                    .any(|c| matches!(c.side, Side::Working | Side::Conflict | Side::New))
                || idx_fp != row.actual.index
            {
                return Err(DeliveryErr::after(io::Error::other(
                    "提交后文件或索引有额外变化，请复审并核对实际提交",
                )));
            }
            // 仅经确认的分轨提交、准确的父节点与完全相同的语义索引允许沿用批准。
            let mut book = self.book(task).map_err(DeliveryErr::after)?;
            book.bind(&facts.stamp, &facts.changes);
            book.accepted = facts.changes;
            book.revision = Some(p.operation());
            write_json(
                &self.review_path(task).map_err(DeliveryErr::after)?,
                &book,
                true,
            )
            .map_err(DeliveryErr::after)?;
        }
        Ok(update)
    }
}

impl DeliveryPort for LocalWorkspace {
    /// 仅认可注册主检出及已经证明归属的任务树。清理后的记录还需核对保留分支。
    fn observe(
        &self,
        tree: &Binding,
        targets: &BTreeSet<String>,
        removed: bool,
    ) -> io::Result<Observed> {
        let task = tree
            .owner
            .as_ref()
            .ok_or_else(|| io::Error::other("无任务归属"))?;
        let primary = self.checkout_root(&task.primary)?;
        let head = trees::resolve(&primary, &tree.branch)?;
        let sources = git::candidates(&primary, &tree.base, &head)?;
        let branch = git::hooks(&primary)?;
        let (index, ignored, task_hooks) = if removed {
            let path = self
                .catalog
                .find(task.key.workspace)?
                .root
                .path
                .join(&tree.checkout.relative_path);
            if path.try_exists()?
                || gitspace_git::inspect(&primary)?
                    .occupied
                    .iter()
                    .any(|o| o.path == path)
            {
                return Err(io::Error::other("已移除的任务路径重新占用，请人工确认"));
            }
            (Fingerprint::of(&tree.receipt)?, false, branch.clone())
        } else {
            let work = self.bound_root(&task.primary, &tree.checkout)?;
            (
                Fingerprint::bytes(&review::entries(&work, None)?),
                git::has_ignored(&work)?,
                git::hooks(&work)?,
            )
        };
        let mut destinations = BTreeMap::new();
        let mut stamps = vec![];
        for name in targets {
            let mut actual = git::destination(&primary, name, &sources)?;
            if actual.mounted {
                if let Some(oid) = &actual.picking {
                    actual.foreign = sources
                        .iter()
                        .find(|c| &c.oid == oid)
                        .is_none_or(|s| actual.changes.iter().any(|c| !s.paths.contains(&c.path)));
                }
                stamps.push((
                    name,
                    work_stamp(&primary, &actual.changes)?,
                    Fingerprint::bytes(&review::entries(&primary, None)?),
                ));
            }
            destinations.insert(name.clone(), actual);
        }
        let hooks = [branch, task_hooks];
        let settings = settings(&task.primary.git_dir, &hooks)?;
        let shared = git::known_shared(&primary, &head)?;
        if trees::resolve(&primary, &tree.branch)? != head {
            return Err(io::Error::other("任务分支读取期间发生变化"));
        }
        Ok(Observed {
            head,
            index,
            ignored,
            sources,
            destinations,
            shared,
            hooks,
            settings,
            primary: Fingerprint::of(&stamps)?,
        })
    }

    /// 新发布线起点只能沿已确认起点向前追溯。
    fn clean_base(&self, task: &Task, base: &Oid, tree: &Binding) -> io::Result<bool> {
        history::ancestor(&self.checkout_root(&task.primary)?, base, &tree.base)
    }

    /// Git 写入前记录意图，写入完成后先存可补写结果，最后才更新需求原文。
    fn deliver(&self, p: &Plan) -> io::Result<Arc<Page>> {
        let _lock = self
            .registry
            .lock_workspace(p.row().tree.checkout.repo.workspace)?;
        let _repo = self.repo_lock(&p.row().tree.checkout)?;
        let page = p.page().clone();
        if self.pending_delivery(&page)?.is_some() {
            return Err(io::Error::other("已有待补交付记录，不能再执行 Git"));
        }
        p.recheck(self)?;
        let file = self.delivery_file(&page)?;
        if p.command().is_some() {
            write_json(
                &file,
                &Receipt::Started(p.operation(), page.version.clone()),
                true,
            )?;
        }
        let update = match self.perform_delivery(p) {
            Ok(result) => result,
            Err(DeliveryErr::BeforeOrGitFailed(e)) => {
                if p.command().is_some() {
                    write_json(&file, &Receipt::Failed(p.operation()), true)?;
                }
                return Err(e);
            }
            Err(DeliveryErr::AfterGitMutated(e)) => {
                return Err(io::Error::other(format!(
                    "Git 写入已执行但后检失败，已保留进行中收据禁止自动重放：{e}"
                )));
            }
        };
        write_json(&file, &Receipt::Landed(Box::new(update.clone())), true)?;
        self.publish_delivery(page, &update)
    }
}

impl LocalWorkspace {
    /// 只读预览受管研发需求是否满足进入实施中（`Event::Start`: `new → active`）条件。
    pub fn preview_managed_start(
        &self,
        page: &Arc<Page>,
    ) -> io::Result<StartImplementationPreview> {
        let vault = self.review_vault(page)?;
        self.preview_managed_start_with_vault(&vault, page)
    }

    fn preview_managed_start_with_vault(
        &self,
        vault: &crate::LocalVault,
        page: &Arc<Page>,
    ) -> io::Result<StartImplementationPreview> {
        let Some(project) = page.document.project.as_ref() else {
            return Ok(gitspace_application::delivery::evaluate_managed_start(
                page,
                false,
                vec![],
            ));
        };
        if project.workflow != Workflow::Development {
            return Ok(gitspace_application::delivery::evaluate_managed_start(
                page,
                false,
                vec![],
            ));
        }
        let approved = vault.approved(page)?;
        let entry = self.catalog.find(page.document.key.workspace)?;
        let profile = self.registry.read(entry)?;
        let mut ready_repos = Vec::new();
        let round = page.document.round.unwrap_or(1);
        for item in &project.repositories {
            let Some(primary) = profile
                .repositories
                .iter()
                .find(|co| co.relative_path.to_str() == Some(&item.repo))
            else {
                continue;
            };
            let task = Task {
                key: page.document.key.clone(),
                opened: project.opened_by,
                round,
                primary: primary.clone(),
            };
            if let Ok(journal) = TreePort::journal(self, primary)
                && let Ok(Some(binding)) = journal.task(&task)
                && self.bound_root(primary, &binding.checkout).is_ok()
            {
                ready_repos.push(item.repo.clone());
            }
        }
        Ok(gitspace_application::delivery::evaluate_managed_start(
            page,
            approved,
            ready_repos,
        ))
    }

    /// 供已持有 `lock_workspace` 的建树/认领/MCP 入口调用：满足条件时写入正式 `Event::Start` 收据推进 `new → active`。
    pub(crate) fn start_managed_implementation_locked(
        &self,
        key: DocKey,
    ) -> io::Result<(Arc<Page>, bool)> {
        let entry = self.catalog.find(key.workspace)?;
        let vault = match self.registry.inspect_vault_locked(entry)? {
            crate::VaultStatus::Ready(v) => v,
            _ => return Err(io::Error::other("文档库尚未就绪")),
        };
        let sources = vault.collect(None, None)?;
        let library = Library::assemble(key.workspace, &sources);
        let page = library.find(&key).cloned().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("未找到需求：{}", key.id))
        })?;
        let preview = self.preview_managed_start_with_vault(&vault, &page)?;
        if preview.already_active {
            return Ok((page, false));
        }
        if !preview.can_start {
            return Err(io::Error::other(
                preview
                    .reason
                    .unwrap_or_else(|| "不满足进入实施中条件".into()),
            ));
        }
        let policy_ver = self.registry.inputs(key.workspace, Source::Active)?.version;
        let write_plan = gitspace_application::delivery::build_start_write_plan(
            &vault,
            page,
            entry.version,
            policy_ver,
            &preview.managed_ready_repos,
            std::time::SystemTime::now(),
        )?;
        let after = write_plan.proposed().clone();
        vault
            .publish_locked(write_plan)
            .map_err(|e| io::Error::other(format!("推进实施中状态失败 · {e:?}")))?;
        Ok((after, true))
    }

    /// 获取工作区锁后执行受管研发 `new → active` 状态推进（幂等，可用于纠正历史异常需求）。
    pub fn start_managed_implementation(&self, key: DocKey) -> io::Result<(Arc<Page>, bool)> {
        let _lock = self.registry.lock_workspace(key.workspace)?;
        self.start_managed_implementation_locked(key)
    }

    /// 在受管工作树就绪后协调生命周期状态；返回 `(最新状态, 本次是否发生流转, 失败告警)`。
    pub(crate) fn try_sync_managed_start_locked(
        &self,
        key: DocKey,
    ) -> (Option<String>, bool, Option<String>) {
        match self.start_managed_implementation_locked(key) {
            Ok((page, transitioned)) => (page.document.state.clone(), transitioned, None),
            Err(err) => (None, false, Some(err.to_string())),
        }
    }
}
