//! Git 与 Markdown 的两段核销。已回读的 Git 副作用不能随文档保存失败而自动重复。
use super::{
    read_json, read_regular,
    review::{work_stamp, working},
    write_json,
};
use crate::LocalWorkspace;
use gitspace_application::{
    Registry,
    delivery::{
        DeliveryPort, ExternalSettleMode, ExternalSettlePreview, ExternalSettleRepoFact, Observed,
        Plan, StartImplementationPreview, Update,
    },
    documents::{Library, Page},
    policy::{Fingerprint, PolicyStore, Source},
    review::ReviewPort,
    trees::{Receipt as TreeReceipt, ResultState, TreePort, task_for},
    work::WorkStore,
};
use gitspace_domain::{
    delivery::{Choice, Command},
    documents::{DocKey, Workflow, matches_requirement_id},
    history::{Oid, Side},
    trees::{Binding, Layout, Task},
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

    /// 主记录只使用已有的受控发布和独立收据校验（调用方须已持有工作区锁）。
    fn publish_delivery(&self, page: Arc<Page>, update: &Update) -> io::Result<Arc<Page>> {
        let vault = self.review_vault_locked(&page)?;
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
        let is_git = p.command().is_some();
        let _lock = if is_git {
            write_json(
                &file,
                &Receipt::Started(p.operation(), page.version.clone()),
                true,
            )?;
            // 意图落盘后释放工作区锁，避免 Git 写入阻塞文档与其他仓库；物理仓锁 `_repo` 仍独占保护。
            drop(_lock);
            None
        } else {
            Some(_lock)
        };
        let update = match self.perform_delivery(p) {
            Ok(result) => result,
            Err(DeliveryErr::BeforeOrGitFailed(e)) => {
                if is_git {
                    // 严格遵守加锁顺序：先释放物理仓锁，再重获工作区锁写入失败收据，避免 AB-BA 死锁。
                    drop(_repo);
                    let _relock = self
                        .registry
                        .lock_workspace(p.row().tree.checkout.repo.workspace)?;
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
        if is_git {
            // 严格遵守加锁顺序：先释放物理仓锁，再重获工作区锁写入共享收据与需求原文。
            drop(_repo);
            let _relock = self
                .registry
                .lock_workspace(p.row().tree.checkout.repo.workspace)?;
            write_json(&file, &Receipt::Landed(Box::new(update.clone())), true)?;
            self.publish_delivery(page, &update)
        } else {
            write_json(&file, &Receipt::Landed(Box::new(update.clone())), true)?;
            let res = self.publish_delivery(page, &update);
            drop(_repo);
            drop(_lock);
            res
        }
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

    /// 只读预检受管研发需求是否允许执行人工外部交付结案或终止关闭。
    pub fn preview_external_settle(&self, page: &Arc<Page>) -> io::Result<ExternalSettlePreview> {
        let vault = self.review_vault(page)?;
        self.preview_external_settle_with_vault(&vault, page)
    }

    fn preview_external_settle_with_vault(
        &self,
        vault: &crate::LocalVault,
        page: &Arc<Page>,
    ) -> io::Result<ExternalSettlePreview> {
        let doc = &page.document;
        let project = doc
            .project
            .as_ref()
            .filter(|p| p.workflow == Workflow::Development)
            .ok_or_else(|| io::Error::other("仅受管研发需求支持外部交付结案或终止关闭"))?;
        if !vault.approved(page)? {
            return Err(io::Error::other("需求立项收据核验未通过，拒绝执行结案"));
        }
        let current_state = doc.state.as_deref().unwrap_or("new").to_owned();
        if current_state == "done" {
            return Err(io::Error::other("需求已处于已完成状态，无需重复结案"));
        }
        let mut repos = Vec::with_capacity(project.repositories.len());
        let mut blocked_reasons = Vec::new();
        for assignment in &project.repositories {
            let repo = assignment.repo.clone();
            let (task, policy) = task_for(self, page, &repo)?;
            let root = self.checkout_root(&task.primary)?;
            let journal = TreePort::journal(self, &task.primary)?;
            let binding = journal.task(&task)?.cloned();
            let expected_branch = if let Some(b) = &binding {
                b.branch.clone()
            } else {
                let row = &policy.repositories()[0];
                let now_secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64);
                Layout::resolve_with_slug_at(
                    &task,
                    doc.slug.as_deref(),
                    Some(doc.title.as_str()),
                    &row.proposed,
                    now_secs,
                )
                .map(|l| l.branch)
                .unwrap_or_default()
            };
            let valid_bound = binding
                .as_ref()
                .and_then(|b| self.bound_root(&task.primary, &b.checkout).ok());
            let has_stale_binding = binding.is_some() && valid_bound.is_none();

            let mut live_paths: Vec<PathBuf> = Vec::new();
            if let Some(p) = valid_bound {
                live_paths.push(p);
            }
            let primary_snap = gitspace_git::inspect(&root)?;
            let root_canon = root.canonicalize().ok();
            for occ in &primary_snap.occupied {
                if occ.prunable {
                    continue;
                }
                if occ.path == root
                    || (root_canon.is_some() && occ.path.canonicalize().ok() == root_canon)
                {
                    continue;
                }
                let occ_branch = match &occ.head {
                    Some(gitspace_domain::Head::Branch(name)) => name.as_str(),
                    _ => "",
                };
                let branch_hit = !expected_branch.is_empty() && occ_branch == expected_branch;
                let id_hit = matches_requirement_id(&doc.key.id, occ_branch, &occ.path);
                if (branch_hit || id_hit) && !live_paths.contains(&occ.path) {
                    live_paths.push(occ.path.clone());
                }
            }
            let has_live_worktree = !live_paths.is_empty();
            let mut live_blocked_reason: Option<String> = None;
            for lp in &live_paths {
                let wt_git_dir = match gitspace_git::inspect_linked(lp) {
                    Ok((_, gd)) => gd,
                    Err(e) => {
                        let msg = format!("读取活跃工作树 {} 失败：{e}", lp.display());
                        live_blocked_reason = Some(msg);
                        break;
                    }
                };
                match history::read_status(lp, &wt_git_dir) {
                    Ok(st) => {
                        if let Some(op) = st.operation {
                            live_blocked_reason =
                                Some(format!("活跃工作树存在未完成 Git 操作：{op}"));
                            break;
                        }
                        if !st.changes.is_empty() {
                            live_blocked_reason = Some(format!(
                                "活跃工作树仍有 {} 处未提交或未跟踪改动，请先处理后再结案",
                                st.changes.len()
                            ));
                            break;
                        }
                    }
                    Err(e) => {
                        live_blocked_reason =
                            Some(format!("检查活跃工作树 {} 状态失败：{e}", lp.display()));
                        break;
                    }
                }
            }
            if let Some(reason) = &live_blocked_reason {
                blocked_reasons.push(format!("{repo} · {reason}"));
            }
            let resolved_head = if !expected_branch.is_empty() {
                trees::resolve(&root, &expected_branch).ok()
            } else {
                None
            };
            let head =
                match resolved_head.or_else(|| primary_snap.oid.as_deref().and_then(Oid::parse)) {
                    Some(oid) => oid,
                    None => {
                        return Err(io::Error::other(format!(
                            "{repo} 无可用任务分支或主仓 HEAD 提交号"
                        )));
                    }
                };
            let branch_label = if expected_branch.is_empty() {
                match primary_snap.head {
                    gitspace_domain::Head::Branch(name) => name,
                    gitspace_domain::Head::Detached(_) => "HEAD".into(),
                }
            } else {
                expected_branch
            };
            repos.push(ExternalSettleRepoFact {
                repo,
                branch: branch_label,
                head,
                has_live_worktree,
                has_stale_binding,
                live_blocked_reason,
            });
        }
        let digest = Fingerprint::of(&("external_settle_preview", &page.version, &repos))?;
        Ok(ExternalSettlePreview {
            req_id: doc.key.id.clone(),
            current_state,
            repos,
            blocked_reasons,
            digest,
        })
    }

    /// 锁内复核并原子执行外部交付结案或终止关闭，随后清理已确认失效的受管绑定。
    /// 返回 `(发布后的新 Page, 同步解除的失效绑定数量)`。
    pub fn confirm_external_settle(
        &self,
        page: Arc<Page>,
        expected_digest: &Fingerprint,
        mode: ExternalSettleMode,
        evidence: &str,
        remaining: &str,
    ) -> io::Result<(Arc<Page>, usize)> {
        let key = page.document.key.clone();
        let _lock = self.registry.lock_workspace(key.workspace)?;
        let entry = self.catalog.find(key.workspace)?;
        let vault = match self.registry.inspect_vault_locked(entry)? {
            crate::VaultStatus::Ready(v) => v,
            _ => return Err(io::Error::other("文档库尚未就绪")),
        };
        let sources = vault.collect(None, None)?;
        let library = Library::assemble(key.workspace, &sources);
        let fresh_page = library.find(&key).cloned().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("未找到需求：{}", key.id))
        })?;
        let preview = self.preview_external_settle_with_vault(&vault, &fresh_page)?;
        if &preview.digest != expected_digest {
            return Err(io::Error::other(
                "需求原文或仓库工作树状态已变化，请重新预检",
            ));
        }
        if !preview.blocked_reasons.is_empty() {
            return Err(io::Error::other(format!(
                "存在未收尾阻因，已拒绝结案：{}",
                preview.blocked_reasons.join("；")
            )));
        }
        let policy_ver = self.registry.inputs(key.workspace, Source::Active)?.version;
        let write_plan = gitspace_application::delivery::build_external_settle_write_plan(
            &vault,
            fresh_page.clone(),
            entry.version,
            policy_ver,
            &preview.repos,
            mode,
            evidence,
            remaining,
            std::time::SystemTime::now(),
        )?;
        let after = write_plan.proposed().clone();
        vault
            .publish_locked(write_plan)
            .map_err(|e| io::Error::other(format!("发布结案记录失败 · {e:?}")))?;

        let mut released_stale = 0usize;
        let profile = self.registry.read(entry)?;
        let round = fresh_page.document.round.unwrap_or(1);
        let opened = fresh_page.document.project.as_ref().map(|p| p.opened_by);
        for fact in preview.repos.iter().filter(|f| f.has_stale_binding) {
            let (Some(opened_by), Some(primary)) = (
                opened,
                profile
                    .repositories
                    .iter()
                    .find(|co| co.relative_path.to_str() == Some(fact.repo.as_str())),
            ) else {
                continue;
            };
            let Ok(_repo_lock) = self.repo_lock(primary) else {
                continue;
            };
            let task = Task {
                key: key.clone(),
                opened: opened_by,
                round,
                primary: primary.clone(),
            };
            let Ok(mut journal) = TreePort::journal(self, primary) else {
                continue;
            };
            let Ok(Some(binding)) = journal.task(&task).map(|b| b.cloned()) else {
                continue;
            };
            if self.bound_root(primary, &binding.checkout).is_ok() {
                continue;
            }
            journal.bindings.retain(|b| b.owner.as_ref() != Some(&task));
            let Ok(task_fp) = Fingerprint::of(&task) else {
                continue;
            };
            let Ok(sig_fp) = Fingerprint::of(&(
                "release_stale",
                &binding.checkout.relative_path,
                &binding.branch,
                binding.receipt,
            )) else {
                continue;
            };
            journal.steps.push(TreeReceipt {
                operation: Uuid::new_v4(),
                task: task_fp,
                plan: preview.digest.clone(),
                step: "release_stale".into(),
                signature: sig_fp,
                state: ResultState::Verified,
                at: std::time::SystemTime::now(),
                after: Some(fact.head.clone()),
            });
            if write_json(&self.tree_file(primary)?, &journal, true).is_ok() {
                released_stale += 1;
            }
        }
        let _ = self.registry.emit_refresh_signal_with_paths(
            key.workspace,
            &["work", "documents", "git"],
            None,
            Some("external_settle"),
            &[],
        );
        Ok((after, released_stale))
    }
}
