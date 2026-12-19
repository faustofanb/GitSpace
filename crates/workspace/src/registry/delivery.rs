//! Git 与 Markdown 的两段核销。已回读的 Git 副作用不能随文档保存失败而自动重复。
use super::{
    read_json, read_regular,
    review::{work_stamp, working},
    write_json,
};
use crate::LocalWorkspace;
use gitspace_application::{
    delivery::{DeliveryPort, Observed, Plan, Update},
    documents::Page,
    policy::Fingerprint,
    review::ReviewPort,
    trees::TreePort,
};
use gitspace_domain::{
    delivery::{Choice, Command},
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
        let _guard = self.registry.lock_registry()?;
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
    fn perform_delivery(&self, p: &Plan) -> io::Result<Update> {
        let Some(command) = p.command() else {
            return p.completed(None);
        };
        let row = p.row();
        let task = &row.task;
        let tree = &row.tree;
        let root = self.checkout_root(&task.primary)?;
        let work = self.bound_root(&task.primary, &tree.checkout)?;
        let mut targets = row.ledger.targets.keys().cloned().collect::<BTreeSet<_>>();
        match command {
            Command::Commit(..) | Command::Undo(..) => {
                git::on_task(&work, &tree.branch, &row.actual.head, command)?
            }
            Command::Create(name, base) => {
                git::create(&root, name, base)?;
                targets.insert(name.clone());
            }
            Command::Remove => {
                self.registry.idle(tree)?;
                git::remove(&root, &work, &tree.branch, &row.actual.head)?;
                return p.completed(None);
            }
            Command::Pick(name, _)
            | Command::Resolve(name, ..)
            | Command::Abort(name, _)
            | Command::Continue(name, _) => {
                if let Command::Resolve(_, _, path, choice) = command {
                    let (bytes, file) = working(&root, path)?;
                    if *choice == Choice::Edited
                        && (!file
                            || bytes.contains(&0)
                            || bytes.split(|b| *b == b'\n').any(|s| {
                                s.starts_with(b"<<<<<<<")
                                    || s.starts_with(b">>>>>>>")
                                    || s.starts_with(b"=======")
                            }))
                    {
                        return Err(io::Error::other("编辑结果缺失、为二进制或仍有冲突标记"));
                    }
                }
                let before = row
                    .actual
                    .destinations
                    .get(name)
                    .and_then(|d| d.tip.as_ref())
                    .ok_or_else(|| io::Error::other("缺少原目标"))?;
                let result = git::on_target(&root, command, before)?;
                if let Some(tip) = &result.tip
                    && tip != before
                {
                    let candidates = git::candidates(&root, before, tip)?;
                    if candidates.len() != 1 || candidates[0].parent.as_ref() != Some(before) {
                        return Err(io::Error::other("目标没有形成唯一直接后继，须重新对账"));
                    }
                    let paths = &candidates[0].paths;
                    if let Command::Pick(_, id) | Command::Continue(_, id) = command
                        && !row
                            .actual
                            .sources
                            .iter()
                            .any(|s| s.oid == *id && !paths.is_empty() && paths.is_subset(&s.paths))
                    {
                        return Err(io::Error::other("实际目标变更范围超出批准，请人工复核"));
                    }
                }
            }
        }
        let now = self.observe(tree, &targets, false)?;
        let update = p.completed(Some(&now))?;
        if let Command::Commit(_, _, paths) = command {
            let facts = self.facts(
                tree,
                &row.review
                    .as_ref()
                    .ok_or_else(|| io::Error::other("缺少原审阅"))?
                    .policy,
            )?;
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
                || review::entries(&work, None).map(|v| Fingerprint::bytes(&v))? != row.actual.index
            {
                return Err(io::Error::other(
                    "提交后文件或索引有额外变化，请复审并核对实际提交",
                ));
            }
            // 仅经确认的分轨提交、准确的父节点与完全相同的语义索引允许沿用批准。
            let mut book = self.book(task)?;
            book.bind(&facts.stamp, &facts.changes);
            book.accepted = facts.changes;
            book.revision = Some(p.operation());
            write_json(&self.review_path(task)?, &book, true)?;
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
        let _lock = self.registry.lock_registry()?;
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
            Err(e) => {
                if p.command().is_some() {
                    write_json(&file, &Receipt::Failed(p.operation()), true)?;
                }
                return Err(e);
            }
        };
        write_json(&file, &Receipt::Landed(Box::new(update.clone())), true)?;
        self.publish_delivery(page, &update)
    }
}
