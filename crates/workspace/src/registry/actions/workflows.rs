//! 复合工作流：丢弃并拉取、自动储藏拉取、变基提交说明与脏变更迁移工作树。

use super::*;

impl LocalWorkspace {
    /// 先安全丢弃全部未提交变更（保留 `.gitignore` 忽略目录），再复用完整审计链路执行拉取。
    pub fn discard_all_and_pull(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        remote: &str,
        tips: &[Oid],
        limit: usize,
    ) -> io::Result<String> {
        self.discard_all_and_pull_with_scope(co, remote, tips, limit, FetchScope::CurrentBranch)
    }

    /// 先安全丢弃全部未提交变更（保留 `.gitignore` 忽略目录），再按指定分支同步范围执行拉取（默认变基）。
    pub fn discard_all_and_pull_with_scope(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        remote: &str,
        tips: &[Oid],
        limit: usize,
        fetch_scope: FetchScope,
    ) -> io::Result<String> {
        self.discard_all_and_pull_with_options(
            co,
            remote,
            tips,
            limit,
            fetch_scope,
            PullStrategy::default(),
        )
    }

    /// 先安全丢弃全部未提交变更（保留 `.gitignore` 忽略目录），再按指定分支范围与拉取策略执行拉取。
    pub fn discard_all_and_pull_with_options(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        remote: &str,
        tips: &[Oid],
        limit: usize,
        fetch_scope: FetchScope,
        pull_strategy: PullStrategy,
    ) -> io::Result<String> {
        self.discard_all_and_pull_with_mode(
            co,
            remote,
            tips,
            limit,
            fetch_scope,
            pull_strategy,
            false,
        )
    }

    /// 先安全丢弃全部未提交变更并拉取，支持显式开启纯净 Git 模式。
    #[allow(clippy::too_many_arguments)]
    pub fn discard_all_and_pull_with_mode(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        remote: &str,
        tips: &[Oid],
        limit: usize,
        fetch_scope: FetchScope,
        pull_strategy: PullStrategy,
        pure_git: bool,
    ) -> io::Result<String> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前工作区与目标仓库不符"));
        }
        let root = self.checkout_root(co)?;
        {
            let _lock = self.registry.lock_workspace(co.repo.workspace)?;
            let _repo = self.repo_lock(co)?;
            if self.registry.manual(co.repo.workspace)? {
                return Err(io::Error::other(
                    "当前工作区处于人工验收保护期，已阻止丢弃变更并拉取",
                ));
            }
            let entry = self.catalog.find(co.repo.workspace)?;
            let profile = self.registry.read(entry)?;
            let primary_co = profile
                .repositories
                .into_iter()
                .find(|r| r.repo == co.repo)
                .ok_or_else(|| io::Error::other("目标仓库尚未在当前工作区登记"))?;
            if !pure_git {
                let primary_name = primary_co
                    .relative_path
                    .to_str()
                    .ok_or_else(|| io::Error::other("仓库路径无法表示为 UTF-8"))?;
                let inputs = self.registry.inputs(co.repo.workspace, Source::Active)?;
                inputs
                    .active
                    .allows_git_action_with_global(Some(&inputs.global), primary_name, DiscardFile)
                    .map_err(|e| io::Error::other(format!("策略不允许丢弃变更：{e}")))?;
                inputs
                    .active
                    .allows_git_action_with_global(Some(&inputs.global), primary_name, Pull)
                    .map_err(|e| io::Error::other(format!("策略不允许拉取：{e}")))?;
            }
            let journal = self.journal(&primary_co)?;
            if journal
                .steps
                .iter()
                .any(|s| s.state == gitspace_application::trees::ResultState::Started)
            {
                return Err(io::Error::other(
                    "当前仓库存在进行中的任务步骤，请先核对后再丢弃变更并拉取",
                ));
            }
            self.ensure_review_book_unlocked(&journal, co, None, true)?;
            if let Some(lock) = gitspace_git::history::detect_lock_info(&root, &co.git_dir)? {
                return Err(io::Error::other(format!(
                    "仓库存在锁文件（{}），已阻止丢弃变更并拉取",
                    lock.file_name
                )));
            }
            if let Some(kind) = gitspace_git::history::active_operation_kind(&co.git_dir)?
                && !self.is_op_kind_owned_by_gitspace(co, kind)
            {
                return Err(io::Error::other(format!(
                    "检测到未接管的外部 Git 操作（{}），请先确认接管后再丢弃变更并拉取",
                    kind.label()
                )));
            }
        }
        // 在丢弃任何本地文件之前，先校验除「未提交变更」之外的所有拉取前置条件（游离 HEAD、远程不存在、策略限制、冲突等）。
        let pre_history = std::sync::Arc::new(self.history_tips(co, tips, limit)?);
        let pre_plan = self.prepare_action_with(
            pre_history,
            tips.to_vec(),
            limit,
            Intent {
                action: Pull,
                parameter: remote.to_owned(),
                commit: None,
            },
            ActionPlanOptions {
                fetch_scope,
                pull_strategy,
                pure_git,
                ..ActionPlanOptions::default()
            },
        )?;
        let other_reasons: Vec<String> = pre_plan
            .preview()
            .reasons
            .iter()
            .filter(|r| r.as_str() != gitspace_domain::history::DIRTY_WORKTREE_REASON)
            .cloned()
            .collect();
        if !other_reasons.is_empty() {
            return Err(io::Error::other(other_reasons.join("；")));
        }
        if !gitspace_git::inspect_checkout(&root, co.git_dir == co.repo.common.path)?
            .remotes
            .iter()
            .any(|r| r == remote)
        {
            return Err(io::Error::other(format!(
                "远端「{remote}」未登记或不存在，已取消丢弃与拉取"
            )));
        }
        let discarded_count = {
            let _lock = self.registry.lock_workspace(co.repo.workspace)?;
            let _repo = self.repo_lock(co)?;
            if self.registry.manual(co.repo.workspace)? {
                return Err(io::Error::other(
                    "当前工作区处于人工验收保护期，已阻止丢弃变更并拉取",
                ));
            }
            let entry = self.catalog.find(co.repo.workspace)?;
            let profile = self.registry.read(entry)?;
            let primary_co = profile
                .repositories
                .into_iter()
                .find(|r| r.repo == co.repo)
                .ok_or_else(|| io::Error::other("目标仓库尚未在当前工作区登记"))?;
            if !pure_git {
                let primary_name = primary_co
                    .relative_path
                    .to_str()
                    .ok_or_else(|| io::Error::other("仓库路径无法表示为 UTF-8"))?;
                let inputs = self.registry.inputs(co.repo.workspace, Source::Active)?;
                inputs
                    .active
                    .allows_git_action_with_global(Some(&inputs.global), primary_name, DiscardFile)
                    .map_err(|e| io::Error::other(format!("策略不允许丢弃变更：{e}")))?;
                inputs
                    .active
                    .allows_git_action_with_global(Some(&inputs.global), primary_name, Pull)
                    .map_err(|e| io::Error::other(format!("策略不允许拉取：{e}")))?;
            }
            let journal = self.journal(&primary_co)?;
            if journal
                .steps
                .iter()
                .any(|s| s.state == gitspace_application::trees::ResultState::Started)
            {
                return Err(io::Error::other(
                    "当前仓库存在进行中的任务步骤，请先核对后再丢弃变更并拉取",
                ));
            }
            self.ensure_review_book_unlocked(&journal, co, None, true)?;
            if let Some(lock) = gitspace_git::history::detect_lock_info(&root, &co.git_dir)? {
                return Err(io::Error::other(format!(
                    "仓库存在锁文件（{}），已阻止丢弃变更并拉取",
                    lock.file_name
                )));
            }
            if let Some(kind) = gitspace_git::history::active_operation_kind(&co.git_dir)?
                && !self.is_op_kind_owned_by_gitspace(co, kind)
            {
                return Err(io::Error::other(format!(
                    "检测到未接管的外部 Git 操作（{}），请先确认接管后再丢弃变更并拉取",
                    kind.label()
                )));
            }
            let status_before = gitspace_git::history::read_status(&root, &co.git_dir)?;
            if let Some(op) = &status_before.operation {
                return Err(io::Error::other(format!(
                    "仓库正处于 {op} 中，拒绝自动丢弃变更，请先处理当前操作"
                )));
            }
            if status_before
                .changes
                .iter()
                .any(|c| c.side == Side::Conflict)
            {
                return Err(io::Error::other(
                    "仓库存在未解决冲突，拒绝自动丢弃变更，请前往「工作区变更」解决冲突",
                ));
            }
            let plan_fp = Fingerprint::of(&("discard_all_and_pull", remote, pure_git))?;
            let (file, mut receipt) = self.begin_workflow_receipt(
                co,
                &root,
                "discard_all_and_pull",
                &status_before,
                plan_fp,
            )?;
            let count = status_before.changes.len();
            let inspected =
                match gitspace_git::inspect_checkout(&root, co.git_dir == co.repo.common.path) {
                    Ok(i) => i,
                    Err(e) => {
                        Self::finish_workflow_receipt(&file, &mut receipt, &root, co, "failed");
                        return Err(e);
                    }
                };
            let after =
                match actions::discard_all_uncommitted(&root, &co.git_dir, inspected.oid.is_some())
                {
                    Ok(a) => a,
                    Err(e) => {
                        Self::finish_workflow_receipt(&file, &mut receipt, &root, co, "failed");
                        return Err(e);
                    }
                };
            if !after.changes.is_empty() {
                Self::finish_workflow_receipt(&file, &mut receipt, &root, co, "failed");
                return Err(io::Error::other(format!(
                    "丢弃后仍有 {} 项未提交变更，已取消拉取，请前往「工作区变更」核对",
                    after.changes.len()
                )));
            }
            Self::finish_workflow_receipt(&file, &mut receipt, &root, co, "verified");
            count
        };
        let fresh_history = std::sync::Arc::new(self.history_tips(co, tips, limit)?);
        let plan = self.prepare_action_with(
            fresh_history,
            tips.to_vec(),
            limit,
            Intent {
                action: Pull,
                parameter: remote.to_owned(),
                commit: None,
            },
            ActionPlanOptions {
                fetch_scope,
                pull_strategy,
                pure_git,
                ..ActionPlanOptions::default()
            },
        )?;
        let pull_msg = self.execute_action(&plan)?;
        Ok(format!(
            "已丢弃 {discarded_count} 项未提交变更并完成拉取 · {pull_msg}"
        ))
    }

    /// 自动储藏当前工作区（含未跟踪文件），执行审计拉取，并在成功后尝试弹出储藏（冲突时安全保留储藏）。
    pub fn auto_stash_and_pull_with_options(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        remote: &str,
        tips: &[Oid],
        limit: usize,
        fetch_scope: FetchScope,
        pull_strategy: PullStrategy,
    ) -> io::Result<String> {
        self.auto_stash_and_pull_with_mode(
            co,
            remote,
            tips,
            limit,
            fetch_scope,
            pull_strategy,
            false,
        )
    }

    /// 自动储藏当前工作区并拉取，支持显式开启纯净 Git 模式。
    #[allow(clippy::too_many_arguments)]
    pub fn auto_stash_and_pull_with_mode(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        remote: &str,
        tips: &[Oid],
        limit: usize,
        fetch_scope: FetchScope,
        pull_strategy: PullStrategy,
        pure_git: bool,
    ) -> io::Result<String> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前工作区与目标仓库不符"));
        }
        let root = self.checkout_root(co)?;
        {
            let _lock = self.registry.lock_workspace(co.repo.workspace)?;
            let _repo = self.repo_lock(co)?;
            if self.registry.manual(co.repo.workspace)? {
                return Err(io::Error::other(
                    "当前工作区处于人工验收保护期，已阻止自动储藏并拉取",
                ));
            }
            if !pure_git {
                let (primary_name, global_layer, active_policy) =
                    self.checkout_policy_context(co)?;
                active_policy
                    .allows_git_action_with_global(Some(&global_layer), &primary_name, SaveStash)
                    .map_err(|e| io::Error::other(format!("策略不允许创建储藏：{e}")))?;
                active_policy
                    .allows_git_action_with_global(Some(&global_layer), &primary_name, PopStash)
                    .map_err(|e| io::Error::other(format!("策略不允许弹出储藏：{e}")))?;
                active_policy
                    .allows_git_action_with_global(Some(&global_layer), &primary_name, Pull)
                    .map_err(|e| io::Error::other(format!("策略不允许拉取：{e}")))?;
            }
            let entry = self.catalog.find(co.repo.workspace)?;
            let profile = self.registry.read(entry)?;
            let primary_co = profile
                .repositories
                .into_iter()
                .find(|r| r.repo == co.repo)
                .ok_or_else(|| io::Error::other("目标仓库尚未在当前工作区登记"))?;
            let journal = self.journal(&primary_co)?;
            if journal
                .steps
                .iter()
                .any(|s| s.state == gitspace_application::trees::ResultState::Started)
            {
                return Err(io::Error::other(
                    "当前仓库存在进行中的任务步骤，请先核对后再自动储藏并拉取",
                ));
            }
            self.ensure_review_book_unlocked(&journal, co, None, true)?;
            if let Some(lock) = gitspace_git::history::detect_lock_info(&root, &co.git_dir)? {
                return Err(io::Error::other(format!(
                    "仓库存在锁文件（{}），已阻止自动储藏拉取",
                    lock.file_name
                )));
            }
            if let Some(kind) = gitspace_git::history::active_operation_kind(&co.git_dir)?
                && !self.is_op_kind_owned_by_gitspace(co, kind)
            {
                return Err(io::Error::other(format!(
                    "检测到未接管的外部 Git 操作（{}），请先确认接管后再自动储藏拉取",
                    kind.label()
                )));
            }
        }
        let pre_history = std::sync::Arc::new(self.history_tips(co, tips, limit)?);
        let pre_plan = self.prepare_action_with(
            pre_history,
            tips.to_vec(),
            limit,
            Intent {
                action: Pull,
                parameter: remote.to_owned(),
                commit: None,
            },
            ActionPlanOptions {
                fetch_scope,
                pull_strategy,
                pure_git,
                ..ActionPlanOptions::default()
            },
        )?;
        let other_reasons: Vec<String> = pre_plan
            .preview()
            .reasons
            .iter()
            .filter(|r| r.as_str() != gitspace_domain::history::DIRTY_WORKTREE_REASON)
            .cloned()
            .collect();
        if !other_reasons.is_empty() {
            return Err(io::Error::other(other_reasons.join("；")));
        }
        let stash_oid = {
            let _lock = self.registry.lock_workspace(co.repo.workspace)?;
            let _repo = self.repo_lock(co)?;
            if self.registry.manual(co.repo.workspace)? {
                return Err(io::Error::other(
                    "当前工作区处于人工验收保护期，已阻止自动储藏并拉取",
                ));
            }
            let entry = self.catalog.find(co.repo.workspace)?;
            let profile = self.registry.read(entry)?;
            let primary_co = profile
                .repositories
                .into_iter()
                .find(|r| r.repo == co.repo)
                .ok_or_else(|| io::Error::other("目标仓库尚未在当前工作区登记"))?;
            let journal = self.journal(&primary_co)?;
            if journal
                .steps
                .iter()
                .any(|s| s.state == gitspace_application::trees::ResultState::Started)
            {
                return Err(io::Error::other(
                    "当前仓库存在进行中的任务步骤，请先核对后再自动储藏并拉取",
                ));
            }
            self.ensure_review_book_unlocked(&journal, co, None, true)?;
            if let Some(lock) = gitspace_git::history::detect_lock_info(&root, &co.git_dir)? {
                return Err(io::Error::other(format!(
                    "仓库存在锁文件（{}），已阻止自动储藏拉取",
                    lock.file_name
                )));
            }
            if let Some(kind) = gitspace_git::history::active_operation_kind(&co.git_dir)?
                && !self.is_op_kind_owned_by_gitspace(co, kind)
            {
                return Err(io::Error::other(format!(
                    "检测到未接管的外部 Git 操作（{}），请先确认接管后再自动储藏拉取",
                    kind.label()
                )));
            }
            let status_before = gitspace_git::history::read_status(&root, &co.git_dir)?;
            if let Some(op) = &status_before.operation {
                return Err(io::Error::other(format!(
                    "仓库正处于 {op} 中，拒绝自动储藏拉取"
                )));
            }
            if status_before
                .changes
                .iter()
                .any(|c| c.side == Side::Conflict)
            {
                return Err(io::Error::other(
                    "仓库存在未解决冲突，请先前往「工作区变更」解决冲突",
                ));
            }
            let plan_fp = Fingerprint::of(&("auto_stash_and_pull", remote, pure_git))?;
            let (file, mut receipt) = self.begin_workflow_receipt(
                co,
                &root,
                "auto_stash_and_pull",
                &status_before,
                plan_fp,
            )?;
            let created =
                match actions::stash_push_with_oid(&root, "gitspace-autostash", true, false) {
                    Ok(c) => c,
                    Err(e) => {
                        Self::finish_workflow_receipt(&file, &mut receipt, &root, co, "failed");
                        return Err(e);
                    }
                };
            let after = match gitspace_git::history::read_status(&root, &co.git_dir) {
                Ok(a) => a,
                Err(e) => {
                    Self::finish_workflow_receipt(&file, &mut receipt, &root, co, "failed");
                    return Err(e);
                }
            };
            if !after.changes.is_empty() {
                Self::finish_workflow_receipt(&file, &mut receipt, &root, co, "failed");
                return Err(io::Error::other(format!(
                    "自动储藏后仍有 {} 项未提交变更，已取消拉取",
                    after.changes.len()
                )));
            }
            Self::finish_workflow_receipt(&file, &mut receipt, &root, co, "verified");
            created
        };
        let restore_hint = |err: io::Error| -> io::Error {
            if let Some(oid) = &stash_oid {
                let popped = self
                    .repo_lock(co)
                    .and_then(|_r| actions::stash_pop_by_oid(&root, oid));
                if popped.is_ok() {
                    return io::Error::other(format!("{err}（已自动恢复暂存的本地改动）"));
                }
                return io::Error::other(format!(
                    "{err}（原改动已安全保留在储藏 {} 中）",
                    oid.short()
                ));
            }
            err
        };
        let fresh_history =
            std::sync::Arc::new(self.history_tips(co, tips, limit).map_err(restore_hint)?);
        let plan = self
            .prepare_action_with(
                fresh_history,
                tips.to_vec(),
                limit,
                Intent {
                    action: Pull,
                    parameter: remote.to_owned(),
                    commit: None,
                },
                ActionPlanOptions {
                    fetch_scope,
                    pull_strategy,
                    pure_git,
                    ..ActionPlanOptions::default()
                },
            )
            .map_err(restore_hint)?;
        let pull_msg = match self.execute_action(&plan) {
            Ok(msg) => msg,
            Err(err) => {
                let keep_hint = match &stash_oid {
                    Some(oid) => format!("（原改动已安全保留在储藏 {} 中）", oid.short()),
                    None => String::new(),
                };
                return Err(io::Error::other(format!("{err}{keep_hint}")));
            }
        };
        if let Some(oid) = stash_oid {
            let _repo = self.repo_lock(co)?;
            match actions::stash_pop_by_oid(&root, &oid) {
                Ok(()) => Ok(format!("已自动储藏、完成拉取并恢复本地改动 · {pull_msg}")),
                Err(e) => Ok(format!(
                    "拉取已完成，但恢复储藏 {} 时发生冲突或异常（储藏已安全保留）：{e}",
                    oid.short()
                )),
            }
        } else {
            Ok(pull_msg)
        }
    }

    /// 按严格线性单父链列出 `base..HEAD` 可用于交互式变基编排的提交（从旧到新，附是否已共享标记）。
    pub fn first_parent_rebase_commits(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        base: &Oid,
    ) -> io::Result<Vec<(Oid, String, bool)>> {
        let root = self.checkout_root(co)?;
        let head = gitspace_git::head_status(&root)?
            .1
            .and_then(|s| Oid::parse(&s))
            .ok_or_else(|| io::Error::other("当前分支尚无提交记录"))?;
        let mut out = Vec::new();
        let mut parent = base.clone();
        for c in delivery::candidates(&root, base, &head)? {
            if c.parent.as_ref() != Some(&parent) || c.paths.is_empty() {
                return Err(io::Error::other(
                    "所选范围包含合并提交、空提交或非严格线性历史，无法用于交互式变基编排",
                ));
            }
            if out.len() >= 32 {
                return Err(io::Error::other("线性提交超过 32 笔，请缩小变基基线范围"));
            }
            let shared = delivery::known_shared(&root, &c.oid)?;
            let subject = c.message.lines().next().unwrap_or("").trim().to_owned();
            parent = c.oid.clone();
            out.push((c.oid, subject, shared));
        }
        Ok(out)
    }

    /// 读取已暂存索引版本中指定文件的 1-based 目标行及其前后相邻行（供 AI 风险条目转批注锚定使用）。
    #[allow(clippy::type_complexity)]
    pub fn read_staged_line_context(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
        line_1based: usize,
    ) -> io::Result<Option<(String, Option<String>, Option<String>)>> {
        if line_1based == 0 || !gitspace_domain::history::work_path(rel_path) {
            return Ok(None);
        }
        let root = self.checkout_root(co)?;
        let Some(blob) = review::blob(&root, rel_path, None)? else {
            return Ok(None);
        };
        let fetched = review::read_blobs_batch(&root, &[&blob.oid], 2 * 1024 * 1024, None)?;
        let Some(bytes) = fetched.into_iter().next().flatten() else {
            return Ok(None);
        };
        if bytes.contains(&0) {
            return Ok(None);
        }
        let Ok(text) = String::from_utf8(bytes) else {
            return Ok(None);
        };
        let lines: Vec<&str> = text.lines().collect();
        let idx = line_1based - 1;
        let Some(target) = lines.get(idx) else {
            return Ok(None);
        };
        let before = idx
            .checked_sub(1)
            .and_then(|i| lines.get(i))
            .map(|s| (*s).to_owned());
        let after = lines.get(idx + 1).map(|s| (*s).to_owned());
        Ok(Some(((*target).to_owned(), before, after)))
    }

    /// 只读预览指定储藏（`stash@{N}`）包含的文件变更列表。
    pub fn preview_stash(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        selector: &str,
    ) -> io::Result<Vec<Change>> {
        let root = self.checkout_root(co)?;
        gitspace_git::history::stash_show_stat(&root, selector)
    }

    /// 将主检出的未提交变更一键迁移至新隔离工作树（Stash → Worktree Add → Pop，失败安全回滚）。
    pub fn migrate_dirty_to_worktree(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        branch: &str,
        target_rel: &Path,
    ) -> io::Result<MigrateWorktreeResult> {
        self.migrate_dirty_to_worktree_with_mode(co, branch, target_rel, false)
    }

    /// 将主检出的未提交变更一键迁移至新隔离工作树，支持纯净 Git 模式跳过策略与人工验收保护。
    pub fn migrate_dirty_to_worktree_with_mode(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        branch: &str,
        target_rel: &Path,
        pure_git: bool,
    ) -> io::Result<MigrateWorktreeResult> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前工作区与目标仓库不符"));
        }
        if co.git_dir != co.repo.common.path {
            return Err(io::Error::other(
                "当前已位于工作树中，仅支持从主检出迁移变更",
            ));
        }
        let branch = branch.trim();
        if !gitspace_domain::policy::branch_name(branch) {
            return Err(io::Error::other("新分支名称无效"));
        }
        let raw_rel = target_rel.to_string_lossy();
        if raw_rel.ends_with('/')
            || raw_rel.ends_with("/.")
            || !gitspace_domain::history::work_path(target_rel)
        {
            return Err(io::Error::other("工作树目标相对路径无效或越界"));
        }
        let target_clean: PathBuf = target_rel.components().collect();
        if !gitspace_domain::history::work_path(&target_clean) {
            return Err(io::Error::other("工作树目标相对路径无效或越界"));
        }
        let entry = self.catalog.find(co.repo.workspace)?;
        let ws_root = entry.root.path.clone();
        let target_abs = ws_root.join(&target_clean);
        let parent = target_abs
            .parent()
            .ok_or_else(|| io::Error::other("无法定位工作树父目录"))?;
        let root = self.checkout_root(co)?;
        let _lock = self.registry.lock_workspace(co.repo.workspace)?;
        let _repo = self.repo_lock(co)?;
        if self.registry.manual(co.repo.workspace)? {
            return Err(io::Error::other(
                "当前工作区处于人工验收保护期，已阻止迁移未提交变更",
            ));
        }
        if !pure_git {
            let (primary_name, global_layer, active_policy) = self.checkout_policy_context(co)?;
            active_policy
                .allows_git_action_with_global(Some(&global_layer), &primary_name, SaveStash)
                .map_err(|e| io::Error::other(format!("策略不允许创建储藏：{e}")))?;
            active_policy
                .allows_git_action_with_global(Some(&global_layer), &primary_name, PopStash)
                .map_err(|e| io::Error::other(format!("策略不允许弹出储藏：{e}")))?;
            active_policy
                .allows_git_action_with_global(Some(&global_layer), &primary_name, WorktreeAdd)
                .map_err(|e| io::Error::other(format!("策略不允许创建工作树：{e}")))?;
        }
        let profile = self.registry.read(entry)?;
        let primary_co = profile
            .repositories
            .into_iter()
            .find(|r| r.repo == co.repo)
            .ok_or_else(|| io::Error::other("目标仓库尚未在当前工作区登记"))?;
        let journal = self.journal(&primary_co)?;
        if journal
            .steps
            .iter()
            .any(|s| s.state == gitspace_application::trees::ResultState::Started)
        {
            return Err(io::Error::other(
                "当前仓库存在进行中的任务步骤，请先核对后再迁移变更",
            ));
        }
        self.ensure_review_book_unlocked(&journal, co, None, true)?;
        if let Some(lock) = gitspace_git::history::detect_lock_info(&root, &co.git_dir)? {
            return Err(io::Error::other(format!(
                "仓库存在锁文件（{}），已阻止迁移未提交变更",
                lock.file_name
            )));
        }
        if let Some(kind) = gitspace_git::history::active_operation_kind(&co.git_dir)?
            && !self.is_op_kind_owned_by_gitspace(co, kind)
        {
            return Err(io::Error::other(format!(
                "检测到未接管的外部 Git 操作（{}），请先确认接管后再迁移变更",
                kind.label()
            )));
        }
        let inspected = gitspace_git::inspect_checkout(&root, true)?;
        if inspected.oid.is_none() {
            return Err(io::Error::other("主检出尚无初始提交，无法创建关联工作树"));
        }
        let status = gitspace_git::history::read_status(&root, &co.git_dir)?;
        if let Some(op) = &status.operation {
            return Err(io::Error::other(format!(
                "仓库正处于 {op} 中，请先处理后再迁移变更"
            )));
        }
        if status.changes.iter().any(|c| c.side == Side::Conflict) {
            return Err(io::Error::other("存在未解决冲突，请先解决后再迁移变更"));
        }
        if status.changes.is_empty() {
            return Err(io::Error::other("主检出当前没有需要迁移的未提交变更"));
        }
        let refs = gitspace_git::history::current_ref_oids(&root, &co.git_dir)?;
        if refs.contains_key(&format!("refs/heads/{branch}")) {
            return Err(io::Error::other(format!(
                "本地分支 {branch} 已存在，请更换分支名"
            )));
        }
        if target_abs.exists() || std::fs::symlink_metadata(&target_abs).is_ok() {
            return Err(io::Error::other(format!(
                "目标工作树目录已存在：{}",
                target_rel.display()
            )));
        }
        self.ensure_path_vacant_locked(co.repo.workspace, &target_clean)?;
        let plan_fp =
            Fingerprint::of(&("migrate_dirty_to_worktree", branch, &target_clean, pure_git))?;
        drop(_lock);
        let ws_canon = ws_root.canonicalize()?;
        let mut cur = Some(parent);
        while let Some(dir) = cur {
            if !dir.starts_with(&ws_root) {
                return Err(io::Error::other("目标工作树路径超出当前工作区根目录"));
            }
            if dir == ws_root {
                break;
            }
            match std::fs::symlink_metadata(dir) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(io::Error::other("目标工作树父目录包含符号链接，已拒绝迁移"));
                    }
                    let canon = dir.canonicalize()?;
                    if !canon.starts_with(&ws_canon) {
                        return Err(io::Error::other("目标工作树路径超出当前工作区根目录"));
                    }
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    cur = dir.parent();
                }
                Err(err) => return Err(err),
            }
        }
        std::fs::create_dir_all(parent)?;
        let parent_canon = parent.canonicalize()?;
        if !parent_canon.starts_with(&ws_canon) {
            return Err(io::Error::other("目标工作树路径超出当前工作区根目录"));
        }
        // 在所有只读前置校验与父目录创建完成后才落盘 `started` 收据，避免前置错误残留孤立收据。
        let (receipt_file, mut receipt) =
            self.begin_workflow_receipt(co, &root, "migrate_dirty_to_worktree", &status, plan_fp)?;
        let raw_stash_msg = format!("gitspace-migrate:{branch}");
        let mut msg_end = raw_stash_msg.len().min(200);
        while !raw_stash_msg.is_char_boundary(msg_end) {
            msg_end -= 1;
        }
        let stash_msg = &raw_stash_msg[..msg_end];
        let stash_oid = match actions::stash_push_with_oid(&root, stash_msg, true, false) {
            Ok(Some(oid)) => oid,
            Ok(None) => {
                Self::finish_workflow_receipt(&receipt_file, &mut receipt, &root, co, "failed");
                return Err(io::Error::other("未生成待迁移的储藏快照，请刷新后重试"));
            }
            Err(e) => {
                Self::finish_workflow_receipt(&receipt_file, &mut receipt, &root, co, "failed");
                return Err(e);
            }
        };
        if let Err(err) = actions::worktree_add_abs(&root, branch, &target_abs) {
            let _ = actions::stash_pop_by_oid(&root, &stash_oid);
            Self::finish_workflow_receipt(&receipt_file, &mut receipt, &root, co, "failed");
            return Err(io::Error::other(format!(
                "创建新工作树失败（已尝试恢复原改动）：{err}"
            )));
        }
        let wt_git_dir = match actions::resolve_git_dir(&target_abs) {
            Ok(gd) => gd,
            Err(err) => {
                Self::finish_workflow_receipt(&receipt_file, &mut receipt, &root, co, "failed");
                return Err(err);
            }
        };
        let new_co = CheckoutIdentity {
            repo: co.repo.clone(),
            relative_path: target_clean.clone(),
            git_dir: wt_git_dir,
        };
        let (popped_cleanly, mut message) = match actions::stash_pop_by_oid(&target_abs, &stash_oid)
        {
            Ok(()) => {
                Self::finish_workflow_receipt(&receipt_file, &mut receipt, &root, co, "verified");
                (
                    true,
                    format!(
                        "已将未提交变更迁移至新工作树 {}（分支 {branch}）",
                        target_clean.display()
                    ),
                )
            }
            Err(e) => {
                Self::finish_workflow_receipt(&receipt_file, &mut receipt, &root, co, "verified");
                (
                    false,
                    format!(
                        "已创建新工作树 {}（分支 {branch}），但恢复储藏 {} 时有冲突或异常（储藏已保留）：{e}",
                        target_clean.display(),
                        stash_oid.short()
                    ),
                )
            }
        };
        if !pure_git && self.should_auto_sync_init_files(co) {
            match self.active_seed_entries(co) {
                Ok((_, entries)) if !entries.is_empty() => {
                    let report = crate::registry::trees::files::sync_seeds_between(
                        &root,
                        &target_abs,
                        &entries,
                    );
                    if let Some(summary) = report.summary() {
                        message.push_str(&format!("；{summary}"));
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    message.push_str(&format!("；跳过初始化文件同步（{e}）"));
                }
            }
        }
        Ok(MigrateWorktreeResult {
            checkout: new_co,
            popped_cleanly,
            message,
        })
    }
}
