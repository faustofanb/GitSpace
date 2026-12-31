//! 单仓动作预览、计划构建、受控执行与结果核验。

use super::*;

impl LocalWorkspace {
    /// 仅独立主目录可走单仓动作。模板、任务分工和未完成操作保留各自入口。
    pub fn prepare_action(
        &self,
        shown: std::sync::Arc<History>,
        start: Option<Oid>,
        limit: usize,
        intent: Intent,
    ) -> io::Result<ActionPlan> {
        self.prepare_action_tips(shown, start.into_iter().collect(), limit, intent)
    }
    /// 经过分支筛选时保存完整的拓扑起点，供确认时再次查询。
    pub fn prepare_action_tips(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        intent: Intent,
    ) -> io::Result<ActionPlan> {
        self.build_plan(
            shown,
            tips,
            limit,
            intent,
            None,
            ActionPlanOptions::default(),
        )
    }

    /// 经过分支筛选时保存完整拓扑起点，并显式绑定远端获取/拉取范围（拉取默认使用变基）。
    pub fn prepare_action_tips_with_scope(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        intent: Intent,
        fetch_scope: FetchScope,
    ) -> io::Result<ActionPlan> {
        self.prepare_action_tips_with_options(
            shown,
            tips,
            limit,
            intent,
            fetch_scope,
            PullStrategy::default(),
        )
    }

    /// 经过分支筛选时保存完整拓扑起点，并显式绑定远端获取/拉取范围与拉取整合策略。
    pub fn prepare_action_tips_with_options(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        intent: Intent,
        fetch_scope: FetchScope,
        pull_strategy: PullStrategy,
    ) -> io::Result<ActionPlan> {
        self.prepare_action_with(
            shown,
            tips,
            limit,
            intent,
            ActionPlanOptions {
                fetch_scope,
                pull_strategy,
                ..ActionPlanOptions::default()
            },
        )
    }

    /// 完整参数的动作预检入口，通过 `ActionPlanOptions` 传递同步、推送、储藏及变基说明覆盖选项。
    pub fn prepare_action_with(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        intent: Intent,
        options: ActionPlanOptions,
    ) -> io::Result<ActionPlan> {
        self.build_plan(shown, tips, limit, intent, None, options)
    }

    /// 从当前变更行发起，按已加载的两侧指纹重算候选内容，不信任陈旧的行号。
    pub fn prepare_index(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        change: &Change,
        selection: Selection,
        displayed: Fingerprint,
    ) -> io::Result<ActionPlan> {
        self.prepare_index_with_mode(shown, tips, limit, change, selection, displayed, false)
    }

    /// 从当前变更行发起索引变更预检，支持显式选择纯净 Git 模式。
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_index_with_mode(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        change: &Change,
        selection: Selection,
        displayed: Fingerprint,
        pure_git: bool,
    ) -> io::Result<ActionPlan> {
        if !shown.status.changes.contains(change) {
            return Err(io::Error::other("所选变更尚未刷新"));
        }
        let intent = Intent {
            action: if change.side == Side::Index {
                Unstage
            } else {
                Stage
            },
            parameter: change
                .path
                .to_str()
                .ok_or_else(|| io::Error::other("该路径无法安全显示"))?
                .into(),
            commit: None,
        };
        self.build_plan(
            shown,
            tips,
            limit,
            intent,
            Some((selection, displayed)),
            ActionPlanOptions {
                pure_git,
                ..ActionPlanOptions::default()
            },
        )
    }

    /// 所有单仓变更共享同一权限、占用检查和失效策略（纯净 Git 模式跳过策略、任务与人工验收保护）。
    pub(super) fn build_plan(
        &self,
        shown: std::sync::Arc<History>,
        tips: Vec<Oid>,
        limit: usize,
        intent: Intent,
        request: Option<(Selection, Fingerprint)>,
        options: ActionPlanOptions,
    ) -> io::Result<ActionPlan> {
        let ActionPlanOptions {
            fetch_scope,
            pull_strategy,
            push_options,
            transfer,
            stash_options,
            rebase_messages,
            pure_git,
        } = options;
        let co = &shown.checkout;
        let root = self.checkout_root(co)?;
        let mut preview = if pure_git {
            preview_git_tips_pure(
                &self.registry,
                self,
                &self.catalog,
                &shown,
                &tips,
                limit,
                intent,
            )?
        } else {
            preview_git_tips(
                &self.registry,
                self,
                &self.catalog,
                &shown,
                &tips,
                limit,
                intent,
            )?
        };
        let action = preview.intent.action;
        if action == Pull
            && transfer.pull_autostash
            && pull_strategy == PullStrategy::Rebase
            && !shown
                .status
                .changes
                .iter()
                .any(|c| c.side == Side::Conflict)
        {
            preview
                .reasons
                .retain(|r| r != gitspace_domain::history::DIRTY_WORKTREE_REASON);
        }
        if action == SaveStash && stash_options.include_untracked {
            let has_untracked = shown.status.changes.iter().any(|c| c.side == Side::New);
            if has_untracked {
                preview.reasons.retain(|r| r != NO_TRACKED_STASH_REASON);
            }
        }
        if action == SaveStash {
            let msg = stash_options.message.trim();
            if msg.len() > 200 || msg.chars().any(char::is_control) {
                preview
                    .reasons
                    .push("储藏说明不能包含控制字符且最多 200 字节".into());
            }
        }
        let primary_co = self
            .catalog
            .find(co.repo.workspace)
            .ok()
            .and_then(|entry| self.registry.read(entry).ok())
            .and_then(|profile| profile.repositories.into_iter().find(|r| r.repo == co.repo))
            .unwrap_or_else(|| co.clone());
        let j = self.journal(&primary_co)?;
        // 四项硬不变量在纯净 Git 模式下同样强制生效：manual、进行中受管步骤、活跃绑定分支删除、审阅锁定路径。
        if j.steps
            .iter()
            .any(|s| s.state == gitspace_application::trees::ResultState::Started)
            || (action == DeleteBranch
                && j.bindings
                    .iter()
                    .any(|b| preview.intent.parameter == b.branch))
        {
            preview
                .reasons
                .push("当前或目标分支存在进行中任务或绑定，请核对后再操作".into());
        }
        if self.registry.manual(co.repo.workspace)? {
            preview.reasons.push("本区人工验收保护中".into());
        }
        if matches!(
            action,
            Stage
                | Unstage
                | StageAll
                | UnstageAll
                | DiscardFile
                | CommitIndex
                | ResetHard
                | ResetMixed
                | SaveStash
                | PopStash
                | ApplyStash
                | Switch
                | Pull
                | Merge
                | Rebase
                | Pick
                | Revert
                | AmendCommit
        ) {
            let target_owned = PathBuf::from(&preview.intent.parameter);
            let block_all = !matches!(action, Stage | Unstage | DiscardFile);
            let target_slice = if block_all {
                None
            } else {
                Some([target_owned.as_path()])
            };
            if let Err(err) = self.ensure_review_book_unlocked(
                &j,
                co,
                target_slice.as_ref().map(|s| s.as_slice()),
                block_all,
            ) {
                preview.reasons.push(err.to_string());
            }
        }
        let journal = if pure_git { None } else { Some(j) };
        let hooks = delivery::hooks_with_common(&root, &co.repo.common.path)?;
        let config = settings(&co.repo.common.path, &[hooks.clone(), hooks.clone()])?;
        let stamp = Stamp::capture_for_action(&root, &shown, action)?;
        let mut detail = vec![format!(
            "HEAD {} · 索引 {} · 工作区 {}",
            stamp.head.as_ref().map_or("未提交", Oid::as_str),
            stamp.index.0,
            stamp.work.0
        )];
        let mut index = None;
        if matches!(action, Stage | Unstage) {
            let request =
                request.ok_or_else(|| io::Error::other("请从当前文件差异确认索引变更"))?;
            let change = shown
                .status
                .changes
                .iter()
                .find(|c| {
                    c.path == Path::new(&preview.intent.parameter)
                        && (c.side == Side::Index) == (action == Unstage)
                })
                .ok_or_else(|| io::Error::other("变更已失效"))?;
            let sides = self.checkout_sides(co, shown.oid.as_ref(), change)?;
            let lines = if gitspace_domain::review::can_stage_parts(change, sides.ordinary)
                && sides.left != sides.right
            {
                Comparison::text(&sides.left, &sides.right)
            } else {
                None
            };
            if sides.identity(lines.as_ref())? != request.1 {
                return Err(io::Error::other("所选文件内容已变，请刷新后重新选择"));
            }
            let mut partial = None;
            if action == Stage {
                let mixed = shown
                    .status
                    .changes
                    .iter()
                    .any(|c| c.side == Side::Index && c.path == change.path);
                stage_allowed(change, mixed, sides.ordinary, &request.0)
                    .map_err(io::Error::other)?;
                if request.0 != Selection::File {
                    let lines = lines.ok_or_else(|| io::Error::other("此文件无法分块暂存"))?;
                    let bytes = lines.stage(&request.0).map_err(io::Error::other)?;
                    if bytes == sides.left {
                        return Err(io::Error::other("选中区间未产生索引变更"));
                    }
                    if let Selection::Hunk(id) = request.0 {
                        let mut added = 0;
                        let mut removed = 0;
                        for line in lines.0.iter().filter(|l| l.hunk == Some(id)) {
                            if line.new.is_some() {
                                added += 1;
                            } else {
                                removed += 1;
                            }
                        }
                        detail.insert(0, format!("变更块 {id}   +{added}   −{removed}"));
                    }
                    detail.push(format!("候选内容 {}", Fingerprint::bytes(&bytes).0));
                    partial = Some(bytes);
                }
            } else if request.0 != Selection::File {
                return Err(io::Error::other("请逐文件核对取消暂存"));
            }
            if let Some(old) = &change.previous {
                detail.push(format!("原路径 {}", old.display()));
            }
            index = Some(IndexPlan {
                change: change.clone(),
                request,
                partial,
            });
        }
        if matches!(action, StageAll | UnstageAll) {
            let list: Vec<_> = shown
                .status
                .changes
                .iter()
                .filter(|c| {
                    if action == StageAll {
                        matches!(c.side, Side::Working | Side::New)
                    } else {
                        c.side == Side::Index
                    }
                })
                .collect();
            for file in list.iter().take(20) {
                detail.push(format!(
                    "{}   {}{}",
                    file.code,
                    file.previous
                        .as_ref()
                        .map(|s| format!("{} → ", s.display()))
                        .unwrap_or_default(),
                    file.path.display()
                ));
            }
            if list.len() > 20 {
                detail.push(format!("… 其余 {} 个文件", list.len() - 20));
            }
        }
        if action == DiscardFile {
            detail.push(format!(
                "将丢弃工作区修改或移除未跟踪文件：{name}（不可恢复）",
                name = preview.intent.parameter
            ));
        }
        if matches!(action, CommitIndex | AmendCommit) {
            if action == AmendCommit {
                if let Some(head) = shown.oid.as_ref()
                    && delivery::known_shared(&root, head)?
                {
                    preview
                        .reasons
                        .push("末次提交已推送或被远端/标签引用，禁止修补".into());
                } else if preview.intent.parameter.trim().is_empty() {
                    detail.push("将沿用原提交说明并合入已暂存变更".into());
                } else {
                    detail.push("将更新末次提交说明并合入已暂存变更（若有）".into());
                }
            }
            for file in shown
                .status
                .changes
                .iter()
                .filter(|c| c.side == Side::Index)
            {
                detail.push(format!(
                    "{}   {}{}",
                    file.code,
                    file.previous
                        .as_ref()
                        .map(|s| format!("{} → ", s.display()))
                        .unwrap_or_default(),
                    file.path.display()
                ));
            }
        }
        let mut order = vec![];
        let mut address = None;
        let mut worktree_dirty = vec![];
        if action == WorktreeRemove && preview.reasons.is_empty() {
            let target_raw = preview.intent.parameter.trim();
            let wt_path = shown
                .occupied
                .iter()
                .find(|o| o.path.to_string_lossy() == target_raw)
                .map(|o| o.path.clone())
                .unwrap_or_else(|| std::path::PathBuf::from(target_raw));
            if wt_path.is_dir()
                && let Ok(wt_git_dir) = actions::resolve_git_dir(&wt_path)
                && let Ok(st) = gitspace_git::history::read_status(&wt_path, &wt_git_dir)
                && !st.changes.is_empty()
            {
                detail.push(format!(
                    "检测到 {} 项未提交或未跟踪变更；确认后将强制移除工作树并丢弃这些变更（保留分支）",
                    st.changes.len()
                ));
                worktree_dirty = st.changes;
            }
            if let Some((_, bound)) = self.find_managed_binding_for_path(co, &wt_path)
                && let Some(owner) = &bound.owner
            {
                detail.push(format!(
                    "该工作树绑定于受管需求 {}（第 {} 轮，分支 {}）；建议在「需求 → 4 交付与清理」收尾。若在此直接移除，将同步解除该仓受管绑定并保留本地分支，后续可在需求页重新挂载或外部交付结案。",
                    owner.key.id, owner.round, bound.branch
                ));
            }
        }
        if action == WorktreeAdd
            && !pure_git
            && self.should_auto_sync_init_files(co)
            && let Ok((_, entries)) = self.active_seed_entries(co)
            && !entries.is_empty()
        {
            let names: Vec<String> = entries
                .iter()
                .map(|(p, link)| {
                    if *link {
                        format!("{}（软链）", p.display())
                    } else {
                        p.display().to_string()
                    }
                })
                .collect();
            detail.push(format!(
                "建树后将自动同步初始化白名单（仅限主检出已忽略文件，不覆盖已有目标）：{}",
                names.join("、")
            ));
        }
        if matches!(
            action,
            Merge | Pick | Rebase | DropCommit | Revert | Pull | Push | CommitIndex | AmendCommit
        ) {
            detail.push(format!(
                "仅确认执行后才允许运行仓钩子 · {}",
                hooks.display()
            ));
        }
        if matches!(
            action,
            Switch | Merge | Pull | Revert | Rebase | DropCommit | ApplyStash | PopStash
        ) {
            detail.push("Git 将保留无关的本地忽略文件，遇到冲突时中止并保留现场".into());
        } else if action == Pick {
            if let Some(target_oid) = preview.target.as_ref() {
                let collisions = delivery::commit_collides_with_ignored(&root, target_oid)?;
                if !collisions.is_empty() {
                    let sample = collisions
                        .iter()
                        .take(5)
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join("、");
                    let more = if collisions.len() > 5 {
                        format!(" 等 {} 项", collisions.len())
                    } else {
                        String::new()
                    };
                    preview.reasons.push(format!(
                        "目标提交改动路径与本地忽略文件冲突：{sample}{more}，请先备份后再拣选"
                    ));
                } else {
                    detail.push("未发现与本地忽略文件的路径碰撞，无关忽略目录（如 target/node_modules）将原样保留".into());
                }
            }
            if !shown.status.changes.is_empty() && preview.reasons.is_empty() {
                detail.push(format!(
                    "当前工作区存在 {} 项未暂存或未跟踪变更；无路径重叠与冲突时将保留这些改动并完成拣选，如遇重叠或冲突将中止并保留现场",
                    shown.status.changes.len()
                ));
            }
        } else if action == ResetHard
            && let Some(target_oid) = preview.target.as_ref()
        {
            let collisions = delivery::reset_collides_with_ignored(&root, target_oid)?;
            if !collisions.is_empty() {
                let sample = collisions
                    .iter()
                    .take(5)
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join("、");
                let more = if collisions.len() > 5 {
                    format!(" 等 {} 项", collisions.len())
                } else {
                    String::new()
                };
                preview.reasons.push(format!(
                    "目标提交改动路径与本地忽略文件冲突：{sample}{more}，请先备份后再硬重置"
                ));
            } else {
                detail.push(
                    "未发现与本地忽略文件的路径碰撞，无关忽略目录（如 target/node_modules）将原样保留"
                        .into(),
                );
            }
        }
        if preview.reasons.is_empty() && matches!(action, Fetch | Pull | Push) {
            let url = actions::endpoint(&root, &preview.intent.parameter, action == Push)?;
            if action == Fetch && fetch_scope == FetchScope::AllRemoteBranches {
                detail.push(format!(
                    "{url} · 同步远端全部远程分支 (refs/heads/* → refs/remotes/{}/*)",
                    preview.intent.parameter
                ));
            } else if action == Pull && fetch_scope == FetchScope::AllRemoteBranches {
                let branch = actions::remote_branch(&shown, &preview.intent)?;
                detail.push(format!(
                    "{url} · 同步全部远端分支，按{}拉取整合 refs/heads/{branch}",
                    pull_strategy.label()
                ));
            } else if action == Pull {
                let branch = actions::remote_branch(&shown, &preview.intent)?;
                detail.push(format!(
                    "{url} · 仅同步当前分支 refs/heads/{branch}，采用{}拉取",
                    pull_strategy.label()
                ));
            } else if action == Fetch {
                let branch = actions::remote_branch(&shown, &preview.intent)?;
                detail.push(format!("{url} · 仅同步当前分支 refs/heads/{branch}"));
            } else {
                let branch = actions::remote_branch(&shown, &preview.intent)?;
                detail.push(format!("{url} · refs/heads/{branch}"));
                if push_options.set_upstream {
                    detail.push(format!(
                        "推送成功后将绑定上游跟踪分支 {}/{}",
                        preview.intent.parameter, branch
                    ));
                }
                if action == Pull
                    && transfer.pull_autostash
                    && pull_strategy == PullStrategy::Rebase
                {
                    detail.push("已开启变基拉取自动储藏（--autostash），将在拉取前暂存未提交修改并在结束后恢复".into());
                }
                if push_options.force_with_lease {
                    detail.push(
                        "高危提示：将启用 --force-with-lease 覆盖远端历史（若远端出现未获取的新提交将自动拒绝）"
                            .into(),
                    );
                }
            }
            if let Some((ahead, behind)) = shown.status.ahead_behind {
                if action == Pull && ahead > 0 && behind > 0 {
                    let msg = match pull_strategy {
                        PullStrategy::Rebase => format!(
                            "本地领先 {ahead} 笔且落后 {behind} 笔，分支已分叉，将把本地提交变基到远端最新提交之上；如遇冲突将中止并交由冲突解决器处理"
                        ),
                        PullStrategy::Merge => format!(
                            "本地领先 {ahead} 笔且落后 {behind} 笔，分支已分叉，将自动生成合并提交；如遇冲突将中止并交由冲突解决器处理"
                        ),
                    };
                    detail.push(msg);
                } else if action == Push && behind > 0 {
                    detail.push(format!(
                        "当前分支落后远端 {behind} 笔，建议先执行「拉取」合入上游变更后再推送"
                    ));
                }
            }
            address = Some(url);
        }
        if preview.reasons.is_empty()
            && action == DropCommit
            && let (Some(target_oid), Some(head_oid)) =
                (preview.target.as_ref(), shown.oid.as_ref())
        {
            if !gitspace_git::history::ancestor(&root, target_oid, head_oid)? {
                preview
                    .reasons
                    .push("目标提交不在当前分支历史上，无法删除".into());
            } else if delivery::known_shared(&root, target_oid)? {
                preview.reasons.push(
                    "该提交已推送或被远端/标签引用，禁止直接删除；如需撤销请使用「还原提交」"
                        .into(),
                );
            } else {
                let collisions = delivery::commit_collides_with_ignored(&root, target_oid)?;
                if !collisions.is_empty() {
                    let sample = collisions
                        .iter()
                        .take(5)
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join("、");
                    let more = if collisions.len() > 5 {
                        format!(" 等 {} 项", collisions.len())
                    } else {
                        String::new()
                    };
                    preview.reasons.push(format!(
                        "目标提交改动路径与本地忽略文件冲突：{sample}{more}，请先备份后再删除"
                    ));
                } else {
                    let subject = shown
                        .commits
                        .iter()
                        .find(|c| &c.oid == target_oid)
                        .map_or("", |c| c.subject.as_str());
                    detail.push(format!(
                        "将从当前本地分支移除提交 {}（{subject}）并重放其后续提交",
                        target_oid.short()
                    ));
                }
            }
        }
        if action == SaveStash {
            let mut flags = Vec::new();
            if stash_options.include_untracked {
                flags.push("含未跟踪文件 (-u)");
            }
            if stash_options.keep_index {
                flags.push("保留暂存区 (--keep-index)");
            } else {
                flags.push("一并储藏暂存区");
            }
            let msg = stash_options.message.trim();
            if msg.is_empty() {
                detail.push(format!("储藏选项：{}", flags.join(" · ")));
            } else {
                detail.push(format!("储藏选项：{} · 说明「{msg}」", flags.join(" · ")));
            }
        }
        if preview.reasons.is_empty() && action == Rebase {
            let old = || io::Error::other("请选取当前分支 1–32 笔本地线性提交之前的基线");
            let base = preview.target.as_ref().ok_or_else(old)?;
            let head = shown.oid.as_ref().ok_or_else(old)?;
            let mut ids = vec![];
            let mut parent = base.clone();
            for c in delivery::candidates(&root, base, head)? {
                if c.parent.as_ref() != Some(&parent)
                    || c.paths.is_empty()
                    || ids.len() >= 32
                    || delivery::known_shared(&root, &c.oid)?
                {
                    return Err(old());
                }
                parent = c.oid.clone();
                ids.push(c.oid);
            }
            detail.push(format!(
                "原序，从旧到新 · {}",
                ids.iter()
                    .enumerate()
                    .map(|(i, id)| format!("{} {}", i + 1, id.short()))
                    .collect::<Vec<_>>()
                    .join(" · ")
            ));
            match actions::parse_rebase_plan(&preview.intent.parameter, &ids) {
                Ok(plan) => {
                    for (oid, msg) in &rebase_messages {
                        if !ids.contains(oid) {
                            preview
                                .reasons
                                .push(format!("自定义说明引用了范围外提交 {}", oid.short()));
                        } else if msg.trim().is_empty()
                            || msg.len() > 4096
                            || msg.chars().any(|c| c.is_control() && c != '\n')
                        {
                            preview.reasons.push(format!(
                                "提交 {} 的自定义说明无效（须非空、最多 4096 字节且无控制字符）",
                                oid.short()
                            ));
                        }
                    }
                    let summary = plan
                        .iter()
                        .map(|(op, id)| {
                            let label = match op.as_str() {
                                "pick" => "保留",
                                "reword" => "改说明",
                                "squash" => "合并",
                                "fixup" => "压缩",
                                "drop" => "丢弃",
                                _ => op.as_str(),
                            };
                            format!("{label} {}", id.short())
                        })
                        .collect::<Vec<_>>()
                        .join(" → ");
                    detail.push(format!("确认这些提交从未共享。计划 · {summary}"));
                    order = plan.into_iter().map(|(_, id)| id).collect();
                }
                Err(e) => preview.reasons.push(if e.to_string().contains("变基计划") {
                    e.to_string()
                } else {
                    "输入全部原序编号，或使用可视化变基编辑器选择顺序与动作".into()
                }),
            }
        }
        preview.digest = Fingerprint::of(&(
            &preview.digest,
            &stamp,
            index.as_ref().map(|i| &i.request),
            &config,
            &address,
            &order,
            &journal,
            &detail,
            &worktree_dirty,
            &fetch_scope,
            &pull_strategy,
            &push_options,
            &transfer,
            &stash_options,
            &rebase_messages,
            pure_git,
        ))?;
        Ok(ActionPlan {
            index,
            preview,
            stamp,
            detail,
            worktree_dirty,
            order,
            address,
            fetch_scope,
            pull_strategy,
            push_options,
            transfer,
            stash_options,
            rebase_messages,
            pure_git,
            tips,
            limit,
            shown,
            operation: Uuid::new_v4(),
            issued: Instant::now(),
        })
    }

    /// 从预览原样复建并持锁复核。命令即使失败也回读现场，不自动回滚用户操作。
    pub fn execute_action(&self, plan: &ActionPlan) -> io::Result<String> {
        let (msg, _) = self.execute_action_with_after(plan, |_, _| None)?;
        Ok(msg)
    }

    /// 共享执行内核：复核完成后立即释放 `workspace.lock`（保留物理仓锁），
    /// 仅对可能运行钩子或网络凭据助手的动作装配工具链 `PATH`。
    /// `load_after` 返回 `Some(res)` 时复用该后态快照，返回 `None` 时自动回退轻量 `history_after_action`。
    pub fn execute_action_with_after(
        &self,
        plan: &ActionPlan,
        load_after: impl FnOnce(&Self, bool) -> Option<io::Result<History>>,
    ) -> io::Result<(String, History)> {
        let co = &plan.shown.checkout;
        let ws_lock = self.registry.lock_workspace(co.repo.workspace)?;
        let _repo = self.repo_lock(co)?;
        let old = &plan.preview;
        let fresh = self.build_plan(
            plan.shown.clone(),
            plan.tips.clone(),
            plan.limit,
            old.intent.clone(),
            plan.index.as_ref().map(|i| i.request.clone()),
            ActionPlanOptions {
                fetch_scope: plan.fetch_scope,
                pull_strategy: plan.pull_strategy,
                push_options: plan.push_options,
                transfer: plan.transfer,
                stash_options: plan.stash_options.clone(),
                rebase_messages: plan.rebase_messages.clone(),
                pure_git: plan.pure_git,
            },
        )?;
        if plan.issued.elapsed() >= Duration::from_secs(300) {
            return Err(io::Error::other(
                "批准已超过 5 分钟有效期，请重新核对影响后再执行",
            ));
        }
        if !old.reasons.is_empty() {
            return Err(io::Error::other(format!(
                "操作存在阻断项，无法执行：{}",
                old.reasons.join("；")
            )));
        }
        if !fresh.preview.reasons.is_empty() {
            return Err(io::Error::other(format!(
                "执行前复核发现新阻断项：{}",
                fresh.preview.reasons.join("；")
            )));
        }
        if fresh.preview.digest != old.digest {
            return Err(io::Error::other(
                "仓库状态、分支或配置在预览后发生变化，请刷新并重新核对后再执行",
            ));
        }
        let root = self.checkout_root(co)?;
        let file = self.registry.folder(co.repo.workspace).join(format!(
            "action-{}-{}.json",
            Fingerprint::of(co)?.0,
            plan.operation
        ));
        let mut receipt = Receipt {
            checkout: Fingerprint::of(co)?,
            operation: plan.operation,
            action: old.intent.action.key().into(),
            before: plan.stamp.clone(),
            after: None,
            plan: old.digest.clone(),
            target: old.target.clone(),
            started: SystemTime::now(),
            state: "started".into(),
        };
        write_json(&file, &receipt, false)?;
        Self::prune_action_receipts(
            &self.registry.folder(co.repo.workspace),
            &receipt.checkout,
            &file,
        );
        let provenance_spec = match old.intent.action {
            Merge => Some((
                "merge",
                Some(gitspace_domain::history::GitOperationKind::Merge),
            )),
            Pull => Some(("pull", None)),
            Pick => Some((
                "cherry_pick",
                Some(gitspace_domain::history::GitOperationKind::CherryPick),
            )),
            Revert => Some((
                "revert",
                Some(gitspace_domain::history::GitOperationKind::Revert),
            )),
            Rebase | DropCommit => Some((
                "rebase",
                Some(gitspace_domain::history::GitOperationKind::Rebase),
            )),
            _ => None,
        };
        let tracks_provenance = provenance_spec.is_some();
        if let Some((op_key, op_kind)) = provenance_spec {
            self.record_op_provenance_entry(
                co,
                op_key,
                op_kind,
                plan.shown.oid.as_ref().map(Oid::as_str),
                old.target.as_ref().map(Oid::as_str),
                false,
            )?;
        }
        // 复核与意图落盘完成后释放工作区级锁，避免慢 Git/网络命令阻塞同工作区其他仓库或文档写入；
        // 整个执行与回读阶段仍由物理仓锁 `_repo` 独占保护。
        drop(ws_lock);
        let outcome = if let Some(i) = &fresh.index {
            let restore = (old.intent.action == Unstage).then_some(plan.shown.oid.as_ref());
            self.publish_index(co, &i.change, i.partial.as_deref(), restore, || {
                let inspected =
                    gitspace_git::inspect_checkout(&root, co.git_dir == co.repo.common.path)?;
                let mut status = gitspace_git::history::read_status(&root, &co.git_dir)?;
                if status.operation.as_deref() != Some("索引被锁定") {
                    return Err(io::Error::other("索引锁已失效或有其他未结束操作"));
                }
                status.operation = None;
                status.operation_kind = None;
                status.operation_detail = None;
                let mut now = (*plan.shown).clone();
                now.status = status;
                if inspected.head != plan.shown.head
                    || inspected.oid.as_deref() != plan.shown.oid.as_ref().map(Oid::as_str)
                    || now.status != plan.shown.status
                    || Fingerprint::of(&Stamp::capture_for_action(&root, &now, old.intent.action)?)?
                        != Fingerprint::of(&plan.stamp)?
                {
                    return Err(io::Error::other("索引锁内核对发现外部变化"));
                }
                Ok(())
            })
            .and_then(|expected| {
                let published = super::read_regular(&co.git_dir.join("index"), 64 * 1024 * 1024)?;
                let entries = review::entries(&root, None)?;
                if Fingerprint::of(&(Fingerprint::bytes(&published), Fingerprint::bytes(&entries)))?
                    != expected
                {
                    return Err(io::Error::other("索引发布后再次变化，请核对现场"));
                }
                Ok(())
            })
        } else {
            let needs_toolchain = matches!(
                old.intent.action,
                Merge
                    | Pick
                    | Revert
                    | Rebase
                    | DropCommit
                    | CommitIndex
                    | AmendCommit
                    | Fetch
                    | Pull
                    | Push
            );
            let effective_path = needs_toolchain.then(|| {
                let toolchain = self
                    .registry
                    .load_cicd_config_v2(co.repo.workspace)
                    .map(|cfg| crate::cicd::v2::migrate::toolchain_v2_to_v1(&cfg.runner.toolchain))
                    .unwrap_or_default();
                crate::cicd::build_effective_toolchain_env_for_dir(&toolchain, &[], Some(&root)).0
            });
            actions::execute_with(
                &root,
                &plan.shown,
                &old.intent,
                actions::ExecuteOptions {
                    address: fresh.address.as_deref(),
                    order: &fresh.order,
                    extra_path: effective_path.as_deref(),
                    force_worktree: !fresh.worktree_dirty.is_empty(),
                    fetch_scope: fresh.fetch_scope,
                    pull_strategy: fresh.pull_strategy,
                    push_options: fresh.push_options,
                    transfer: fresh.transfer,
                    stash_options: Some(&fresh.stash_options),
                    rebase_messages: Some(&fresh.rebase_messages),
                },
            )
        };
        let is_index_action = matches!(old.intent.action, Stage | Unstage | StageAll | UnstageAll);
        let h = if is_index_action {
            let inspected =
                gitspace_git::inspect_checkout(&root, co.git_dir == co.repo.common.path)?;
            let mut updated = (*plan.shown).clone();
            updated.head = inspected.head;
            updated.oid = inspected.oid.as_deref().and_then(Oid::parse);
            updated.status = gitspace_git::history::read_status(&root, &co.git_dir)?;
            self.annotate_operation_ownership(co, &mut updated.status);
            updated
        } else {
            match load_after(self, outcome.is_ok()) {
                Some(res) => res?,
                None => {
                    let need_head_commit = matches!(old.intent.action, CommitIndex | AmendCommit);
                    self.history_after_action(co, need_head_commit)?
                }
            }
        };
        if tracks_provenance
            && h.status.operation_kind.is_none()
            && h.status
                .operation_detail
                .as_ref()
                .and_then(|d| d.lock.as_ref())
                .is_none()
        {
            self.clear_op_provenance(co);
        }
        let after = Stamp::capture_for_action(&root, &h, old.intent.action)?;
        let allow_pull_autostash = old.intent.action == Pull
            && plan.transfer.pull_autostash
            && plan.pull_strategy == PullStrategy::Rebase;
        let verified = outcome.is_ok()
            && (old.intent.action != SaveStash
                || !plan.stash_options.keep_index
                || after.index == plan.stamp.index)
            && (!matches!(old.intent.action, Stage | Unstage | StageAll | UnstageAll)
                || after.index != plan.stamp.index)
            && !after.conflict
            && verify_after_with_autostash(
                &root,
                &plan.shown,
                &h,
                old,
                plan.pull_strategy,
                allow_pull_autostash,
            )?;
        let verify_reason = if after.conflict {
            "存在未解决的代码冲突"
        } else if after.dirty > 0
            && !allow_pull_autostash
            && matches!(
                old.intent.action,
                Switch | Pull | Merge | Revert | Rebase | DropCommit | ResetHard
            )
        {
            "工作区仍有未提交变更"
        } else {
            "分支或目标提交未按预期更新"
        };
        let result = format!(
            "{} · {} → {} · 变更 {} · 收据 {}",
            old.intent.action.label(),
            plan.stamp.head.as_ref().map_or("无", Oid::short),
            after.head.as_ref().map_or("无", Oid::short),
            after.dirty,
            plan.operation
        );
        receipt.after = Some(after);
        receipt.state = if verified {
            "verified".into()
        } else {
            "check_actual_state".into()
        };
        write_json(&file, &receipt, true)?;
        outcome?;
        if !verified {
            return Err(io::Error::other(format!(
                "后态待核（{verify_reason}），请先核对现场且勿自动重试 · {result}"
            )));
        }
        if old.intent.action == WorktreeAdd
            && !plan.pure_git
            && self.should_auto_sync_init_files(co)
            && let Some((rel_raw, _)) = old.intent.parameter.split_once('|')
        {
            let rel_clean: PathBuf = Path::new(rel_raw.trim()).components().collect();
            let target_wt = root.join(&rel_clean);
            if target_wt.is_dir() {
                match self.active_seed_entries(co) {
                    Ok((primary_co, entries)) if !entries.is_empty() => {
                        match self.checkout_root(&primary_co) {
                            Ok(primary_root) => {
                                let report = crate::registry::trees::files::sync_seeds_between(
                                    &primary_root,
                                    &target_wt,
                                    &entries,
                                );
                                if let Some(summary) = report.summary() {
                                    return Ok((format!("{result} · {summary}"), h));
                                }
                            }
                            Err(e) => {
                                return Ok((format!("{result} · 跳过初始化文件同步（{e}）"), h));
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        return Ok((format!("{result} · 跳过初始化文件同步（{e}）"), h));
                    }
                }
            }
        }
        if old.intent.action == WorktreeRemove {
            let target_wt = Path::new(old.intent.parameter.trim());
            match self.release_managed_binding_for_removed_path(
                co,
                target_wt,
                plan.operation,
                old.digest.clone(),
            ) {
                Ok(Some(req_id)) => {
                    return Ok((
                        format!(
                            "{result} · 已同步解除需求 {req_id} 的失效受管绑定（保留本地分支）"
                        ),
                        h,
                    ));
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("[gitspace] Git 移除工作树后同步解除受管绑定失败 · {e}");
                }
            }
        }
        Ok((result, h))
    }
}

/// 命令退出为零仍须核对目标引用、索引冲突与不应变化的当前分支。
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn verify_after(
    root: &Path,
    before: &History,
    h: &History,
    p: &GitPreview,
    pull_strategy: PullStrategy,
) -> io::Result<bool> {
    verify_after_with_autostash(root, before, h, p, pull_strategy, false)
}

/// 命令退出为零后的后态校验，变基拉取开启 `--autostash` 时允许恢复后的非冲突脏工作区。
pub(super) fn verify_after_with_autostash(
    root: &Path,
    before: &History,
    h: &History,
    p: &GitPreview,
    pull_strategy: PullStrategy,
    allow_pull_autostash: bool,
) -> io::Result<bool> {
    let name = &p.intent.parameter;
    let target = p.target.as_ref();
    let same = h.head == before.head && h.oid == before.oid;
    let find = |key: &str| {
        h.refs
            .iter()
            .find(|r| r.name == format!("refs/{key}/{name}"))
            .map(|r| &r.oid)
    };
    let stash = |v: &History| v.stashes.iter().filter(|s| Some(&s.oid) == target).count();
    let clean = h.status.changes.is_empty();
    Ok(match p.intent.action {
        Stage => {
            same && h
                .status
                .changes
                .iter()
                .any(|c| c.path == Path::new(name) && c.side == Side::Index)
        }
        Unstage => {
            same && !h
                .status
                .changes
                .iter()
                .any(|c| c.path == Path::new(name) && c.side == Side::Index)
        }
        StageAll => {
            same && !h
                .status
                .changes
                .iter()
                .any(|c| matches!(c.side, Side::Working | Side::New))
        }
        UnstageAll => same && !h.status.changes.iter().any(|c| c.side == Side::Index),
        DiscardFile => {
            same && !h
                .status
                .changes
                .iter()
                .any(|c| c.path == Path::new(name) && matches!(c.side, Side::Working | Side::New))
        }
        CommitIndex => {
            let head_commit = h
                .commits
                .iter()
                .find(|c| Some(&c.oid) == h.oid.as_ref())
                .cloned()
                .or_else(|| {
                    h.oid.as_ref().and_then(|id| {
                        gitspace_git::history::read_single_commit(root, id)
                            .ok()
                            .flatten()
                    })
                });
            // 允许 `commit-msg` 钩子规范化改写提交标题，以父链与干净暂存区作为强校验依据。
            h.head == before.head
                && h.oid != before.oid
                && !h.status.changes.iter().any(|c| c.side == Side::Index)
                && head_commit.is_some_and(|c| c.parents.as_slice() == before.oid.as_slice())
        }
        AmendCommit => {
            let old_commit = before
                .commits
                .iter()
                .find(|c| Some(&c.oid) == before.oid.as_ref())
                .cloned()
                .or_else(|| {
                    before.oid.as_ref().and_then(|id| {
                        gitspace_git::history::read_single_commit(root, id)
                            .ok()
                            .flatten()
                    })
                });
            let head_commit = h
                .commits
                .iter()
                .find(|c| Some(&c.oid) == h.oid.as_ref())
                .cloned()
                .or_else(|| {
                    h.oid.as_ref().and_then(|id| {
                        gitspace_git::history::read_single_commit(root, id)
                            .ok()
                            .flatten()
                    })
                });
            h.head == before.head
                && !h.status.changes.iter().any(|c| c.side == Side::Index)
                && head_commit
                    .is_some_and(|c| old_commit.is_some_and(|old| c.parents == old.parents))
        }
        NewBranch => same && find("heads") == target,
        DeleteBranch => same && find("heads").is_none(),
        CreateTag => same && find("tags") == target,
        DeleteTag => same && find("tags").is_none(),
        Switch => matches!(&h.head,Head::Branch(s) if s==name) && h.oid.as_ref() == target && clean,
        ResetSoft | ResetMixed | ResetHard => {
            h.head == before.head
                && h.oid.as_ref() == target
                && (p.intent.action != ResetHard || clean)
        }
        Pull => {
            if h.head != before.head || (!allow_pull_autostash && !clean) {
                false
            } else {
                let remote_oid = h
                    .status
                    .upstream
                    .as_deref()
                    .and_then(|up| {
                        h.refs
                            .iter()
                            .find(|r| r.name == format!("refs/remotes/{up}"))
                            .map(|r| &r.oid)
                    })
                    .or(target);
                let includes_remote = match (remote_oid, h.oid.as_ref()) {
                    (Some(rem), Some(tip)) => gitspace_git::history::ancestor(root, rem, tip)?,
                    _ => false,
                };
                let advanced_ok = if pull_strategy == PullStrategy::Rebase {
                    // 变基拉取会重放本地提交生成新 OID，不再要求旧本地 HEAD 是新 HEAD 的祖先。
                    true
                } else {
                    match (before.oid.as_ref(), h.oid.as_ref()) {
                        (Some(old_oid), Some(new_oid)) => {
                            gitspace_git::history::ancestor(root, old_oid, new_oid)?
                        }
                        _ => true,
                    }
                };
                includes_remote && advanced_ok
            }
        }
        Merge => {
            h.head == before.head
                && clean
                && match (target, h.oid.as_ref()) {
                    (Some(base), Some(tip)) => gitspace_git::history::ancestor(root, base, tip)?,
                    _ => false,
                }
        }
        Pick => {
            h.head == before.head
                && h.oid != before.oid
                && h.status.operation.is_none()
                && !h
                    .status
                    .changes
                    .iter()
                    .any(|c| matches!(c.side, Side::Index | Side::Conflict))
        }
        Revert | Rebase => h.head == before.head && h.oid != before.oid && clean,
        DropCommit => {
            h.head == before.head
                && h.oid != before.oid
                && clean
                && match (target, h.oid.as_ref()) {
                    (Some(dropped), Some(tip)) => {
                        !gitspace_git::history::ancestor(root, dropped, tip)?
                    }
                    _ => false,
                }
        }
        Fetch | Push => same,
        ApplyStash => same && h.stashes == before.stashes && !clean,
        PopStash | DropStash => same && stash(h) + 1 == stash(before),
        SaveStash => same && h.stashes.first() != before.stashes.first(),
        WorktreeAdd => same && h.occupied.len() >= before.occupied.len(),
        WorktreeRemove => {
            let target_path = Path::new(name.trim());
            let target_canon = target_path.canonicalize().ok();
            same && !h.occupied.iter().any(|o| {
                o.path == target_path
                    || o.path.to_string_lossy() == name.trim()
                    || (target_canon.is_some() && o.path.canonicalize().ok() == target_canon)
            })
        }
        WorktreePrune => same && h.occupied.len() <= before.occupied.len(),
    })
}
