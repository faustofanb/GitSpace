//! 单检出轻量状态读取与索引级快捷操作（暂存、取消暂存、丢弃与选区操作）。

use super::*;

impl LocalWorkspace {
    /// 读取指定检出目录的最新工作区状态（仅执行轻量 `status`，不重载提交历史）。
    pub fn read_checkout_status(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
    ) -> io::Result<gitspace_domain::history::Status> {
        let root = self.checkout_root(co)?;
        let mut status = gitspace_git::history::read_status(&root, &co.git_dir)?;
        self.annotate_operation_ownership(co, &mut status);
        Ok(status)
    }

    /// 轻量快速路径执行整文件或全量暂存/取消暂存，仅核对权限/保护/锁并返回最新 `status`。
    pub fn quick_index_action(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        has_head: bool,
        op: QuickIndexOp,
    ) -> io::Result<QuickIndexResult> {
        self.quick_index_action_with_mode(co, has_head, op, false)
    }

    /// 轻量快速路径执行索引变更，支持显式开启纯净 Git 模式（跳过策略、人工验收保护与需求锁定）。
    pub fn quick_index_action_with_mode(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        has_head: bool,
        op: QuickIndexOp,
        pure_git: bool,
    ) -> io::Result<QuickIndexResult> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前区与仓库不符"));
        }
        let root = self.checkout_root(co)?;
        if !pure_git {
            if self.registry.manual(co.repo.workspace)? {
                return Err(io::Error::other("本区人工验收保护中"));
            }
            let entry = self.catalog.find(co.repo.workspace)?;
            let profile = self.registry.read(entry)?;
            let primary_co = profile
                .repositories
                .into_iter()
                .find(|r| r.repo == co.repo)
                .ok_or_else(|| io::Error::other("所选仓尚未在本区登记"))?;
            let primary_name = primary_co
                .relative_path
                .to_str()
                .ok_or_else(|| io::Error::other("仓名无法表示"))?;
            let policy_action = match &op {
                QuickIndexOp::StageFile(_)
                | QuickIndexOp::StagePaths(_)
                | QuickIndexOp::StageSelection { .. } => Stage,
                QuickIndexOp::UnstageFile(_)
                | QuickIndexOp::UnstagePaths(_)
                | QuickIndexOp::UnstageSelection { .. } => Unstage,
                QuickIndexOp::StageAll => StageAll,
                QuickIndexOp::UnstageAll => UnstageAll,
                QuickIndexOp::DiscardTrackedPaths(_)
                | QuickIndexOp::DeleteUntrackedPaths(_)
                | QuickIndexOp::DiscardSelection { .. } => DiscardFile,
                QuickIndexOp::IgnorePath(_) => Stage,
            };
            let inputs = self.registry.inputs(co.repo.workspace, Source::Active)?;
            inputs
                .active
                .allows_git_action_with_global(Some(&inputs.global), primary_name, policy_action)
                .map_err(io::Error::other)?;
            let journal = self.journal(&primary_co)?;
            if journal
                .steps
                .iter()
                .any(|s| s.state == gitspace_application::trees::ResultState::Started)
            {
                return Err(io::Error::other(
                    "当前或目标分支存在进行中任务或绑定，请核对后再操作",
                ));
            }
            // 受管需求任务树下，已纳入审阅确认锁定的文件不得经快速索引路径被绕过改写。
            let co_git_canon = canonical_git_dir(&co.git_dir);
            if let Some(binding) = journal
                .bindings
                .iter()
                .find(|b| canonical_git_dir(&b.checkout.git_dir) == co_git_canon)
                && let Some(task) = &binding.owner
            {
                let book = <Self as ReviewPort>::book(self, task)?;
                if !book.accepted.is_empty() {
                    let mut protected_paths: BTreeSet<&Path> = BTreeSet::new();
                    for c in &book.accepted {
                        protected_paths.insert(c.path.as_path());
                        if let Some(prev) = &c.previous {
                            protected_paths.insert(prev.as_path());
                        }
                    }
                    let blocked = match &op {
                        QuickIndexOp::StageAll | QuickIndexOp::UnstageAll => {
                            !protected_paths.is_empty()
                        }
                        QuickIndexOp::StageFile(c)
                        | QuickIndexOp::UnstageFile(c)
                        | QuickIndexOp::StageSelection { change: c, .. }
                        | QuickIndexOp::UnstageSelection { change: c, .. }
                        | QuickIndexOp::DiscardSelection { change: c, .. } => {
                            protected_paths.contains(c.path.as_path())
                                || c.previous
                                    .as_deref()
                                    .is_some_and(|p| protected_paths.contains(p))
                        }
                        QuickIndexOp::StagePaths(ps)
                        | QuickIndexOp::UnstagePaths(ps)
                        | QuickIndexOp::DiscardTrackedPaths(ps)
                        | QuickIndexOp::DeleteUntrackedPaths(ps) => {
                            ps.iter().any(|p| protected_paths.contains(p.as_path()))
                        }
                        QuickIndexOp::IgnorePath(_) => false,
                    };
                    if blocked {
                        return Err(io::Error::other(
                            "目标文件已纳入需求审阅锁定，请在需求审阅视图中核对变更",
                        ));
                    }
                }
            }
        }
        let _repo = self.repo_lock(co)?;
        if let Some(lock) = gitspace_git::history::detect_lock_info(&root, &co.git_dir)? {
            return Err(io::Error::other(format!(
                "仓库存在锁文件（{}），已阻止执行索引变更",
                lock.file_name
            )));
        }
        let active_kind = gitspace_git::history::active_operation_kind(&co.git_dir)?;
        if let Some(kind) = active_kind
            && !self.is_op_kind_owned_by_gitspace(co, kind)
        {
            return Err(io::Error::other(format!(
                "检测到未接管的外部 Git 操作（{}），请先确认接管后再执行索引变更",
                kind.label()
            )));
        }
        let active_op = active_kind.map(|k| k.label().to_owned());
        let is_partial = matches!(
            &op,
            QuickIndexOp::StageSelection { .. }
                | QuickIndexOp::UnstageSelection { .. }
                | QuickIndexOp::DiscardSelection { .. }
        );
        if is_partial {
            if let Some(op_name) = active_op.as_deref() {
                return Err(io::Error::other(format!(
                    "仓库正处于 {op_name} 中，暂不支持局部暂存、取消暂存或丢弃"
                )));
            }
            let target_change = match &op {
                QuickIndexOp::StageSelection { change, .. }
                | QuickIndexOp::UnstageSelection { change, .. }
                | QuickIndexOp::DiscardSelection { change, .. } => Some(change),
                _ => None,
            };
            if target_change.is_some_and(|c| c.side == Side::Conflict) {
                return Err(io::Error::other(
                    "存在未解决的代码冲突，请先使用冲突解决工具处理并标记已解决",
                ));
            }
        }
        let is_destructive = matches!(
            &op,
            QuickIndexOp::DiscardTrackedPaths(_)
                | QuickIndexOp::DeleteUntrackedPaths(_)
                | QuickIndexOp::DiscardSelection { .. }
        );
        let audit_info = if is_destructive {
            let status_before = gitspace_git::history::read_status(&root, &co.git_dir)?;
            let before_stamp = Stamp::capture_quick(&root, &co.git_dir, &status_before)?;
            let operation = Uuid::new_v4();
            let co_fp = Fingerprint::of(co)?;
            let file = self
                .registry
                .folder(co.repo.workspace)
                .join(format!("action-{}-{operation}.json", co_fp.0));
            let plan_fp = match &op {
                QuickIndexOp::DiscardTrackedPaths(ps) | QuickIndexOp::DeleteUntrackedPaths(ps) => {
                    Fingerprint::of(&(DiscardFile.key(), ps.as_slice()))?
                }
                QuickIndexOp::DiscardSelection {
                    change, selection, ..
                } => Fingerprint::of(&(DiscardFile.key(), &change.path, selection))?,
                _ => Fingerprint::of(&DiscardFile.key())?,
            };
            let receipt = Receipt {
                checkout: co_fp,
                operation,
                action: DiscardFile.key().into(),
                before: before_stamp,
                after: None,
                plan: plan_fp,
                target: None,
                started: SystemTime::now(),
                state: "started".into(),
            };
            write_json(&file, &receipt, false)?;
            Self::prune_action_receipts(
                &self.registry.folder(co.repo.workspace),
                &receipt.checkout,
                &file,
            );
            Some((file, receipt))
        } else {
            None
        };
        let op_result: io::Result<(gitspace_domain::history::Status, String)> = (|| match &op {
            QuickIndexOp::StageFile(c) => Ok((
                actions::quick_index(&root, &co.git_dir, has_head, Stage, Some(c))?,
                format!("已暂存 {}", c.path.display()),
            )),
            QuickIndexOp::UnstageFile(c) => Ok((
                actions::quick_index(&root, &co.git_dir, has_head, Unstage, Some(c))?,
                format!("已取消暂存 {}", c.path.display()),
            )),
            QuickIndexOp::StageAll => Ok((
                actions::quick_index(&root, &co.git_dir, has_head, StageAll, None)?,
                "已全部暂存".to_owned(),
            )),
            QuickIndexOp::UnstageAll => Ok((
                actions::quick_index(&root, &co.git_dir, has_head, UnstageAll, None)?,
                "已全部取消暂存".to_owned(),
            )),
            QuickIndexOp::StagePaths(paths) => Ok((
                actions::quick_index_paths(&root, &co.git_dir, has_head, Stage, paths)?,
                format!("已暂存 {} 个文件", paths.len()),
            )),
            QuickIndexOp::UnstagePaths(paths) => Ok((
                actions::quick_index_paths(&root, &co.git_dir, has_head, Unstage, paths)?,
                format!("已取消暂存 {} 个文件", paths.len()),
            )),
            QuickIndexOp::DiscardTrackedPaths(paths) => Ok((
                actions::quick_index_paths(&root, &co.git_dir, has_head, DiscardFile, paths)?,
                format!("已丢弃 {} 个文件的修改", paths.len()),
            )),
            QuickIndexOp::DeleteUntrackedPaths(paths) => Ok((
                actions::delete_untracked_paths(&root, &co.git_dir, paths)?,
                format!("已删除 {} 个未跟踪文件", paths.len()),
            )),
            QuickIndexOp::IgnorePath(path) => Ok((
                actions::append_gitignore(&root, &co.git_dir, path)?,
                format!("已添加到 .gitignore · {}", path.display()),
            )),
            QuickIndexOp::StageSelection {
                change,
                selection,
                evidence,
            } => {
                let sides = self.checkout_sides(co, None, change)?;
                if !gitspace_domain::review::can_stage_parts(change, sides.ordinary) {
                    return Err(io::Error::other("此变更仅允许整文件暂存"));
                }
                let cmp = Comparison::text(&sides.left, &sides.right)
                    .ok_or_else(|| io::Error::other("无法安全切分该文件的文本差异"))?;
                if sides.identity(Some(&cmp))? != *evidence {
                    return Err(io::Error::other("文件在查看后已变化，请刷新后再试"));
                }
                let bytes = cmp.stage(selection).map_err(io::Error::other)?;
                if bytes == sides.left {
                    return Err(io::Error::other("选区未形成有效暂存变化"));
                }
                self.publish_index(co, change, Some(&bytes), None, || {
                    if gitspace_git::history::active_operation(&co.git_dir)?.as_deref()
                        != Some("索引被锁定")
                    {
                        return Err(io::Error::other("索引锁已失效或存在未结束的 Git 操作"));
                    }
                    let cur_sides = self.checkout_sides(co, None, change)?;
                    let cur_cmp = Comparison::text(&cur_sides.left, &cur_sides.right)
                        .ok_or_else(|| io::Error::other("锁内无法安全切分该文件的文本差异"))?;
                    if cur_sides.identity(Some(&cur_cmp))? != *evidence {
                        return Err(io::Error::other(
                            "锁内核对发现文件已变化，原索引保留，请刷新后再试",
                        ));
                    }
                    Ok(())
                })?;
                let next = gitspace_git::history::read_status(&root, &co.git_dir)?;
                let msg = match selection {
                    Selection::Hunk(id) => format!("已暂存 {} · 块 {id}", change.path.display()),
                    Selection::Lines(rows) => {
                        format!("已暂存 {} · {} 行", change.path.display(), rows.len())
                    }
                    Selection::File => format!("已暂存 {}", change.path.display()),
                };
                Ok((next, msg))
            }
            QuickIndexOp::UnstageSelection {
                change,
                selection,
                evidence,
            } => {
                let head_oid = gitspace_git::inspect_checkout_brief(&root)?.0;
                let sides = self.checkout_sides(co, head_oid.as_ref(), change)?;
                if !gitspace_domain::review::can_unstage_parts(change, sides.ordinary) {
                    return Err(io::Error::other("此变更仅允许整文件取消暂存"));
                }
                let cmp = Comparison::text(&sides.left, &sides.right)
                    .ok_or_else(|| io::Error::other("无法安全切分该文件的文本差异"))?;
                if sides.identity(Some(&cmp))? != *evidence {
                    return Err(io::Error::other("文件在查看后已变化，请刷新后再试"));
                }
                let bytes = cmp.unstage(selection).map_err(io::Error::other)?;
                if bytes == sides.right {
                    return Err(io::Error::other("选区未形成有效取消暂存变化"));
                }
                self.publish_index_unstage_partial(co, change, &bytes, || {
                    if gitspace_git::history::active_operation(&co.git_dir)?.as_deref()
                        != Some("索引被锁定")
                    {
                        return Err(io::Error::other("索引锁已失效或存在未结束的 Git 操作"));
                    }
                    let cur_head = gitspace_git::inspect_checkout_brief(&root)?.0;
                    if cur_head != head_oid {
                        return Err(io::Error::other(
                            "锁内核对发现 HEAD 已变化，原索引保留，请刷新后再试",
                        ));
                    }
                    let cur_sides = self.checkout_sides(co, cur_head.as_ref(), change)?;
                    let cur_cmp = Comparison::text(&cur_sides.left, &cur_sides.right)
                        .ok_or_else(|| io::Error::other("锁内无法安全切分该文件的文本差异"))?;
                    if cur_sides.identity(Some(&cur_cmp))? != *evidence {
                        return Err(io::Error::other(
                            "锁内核对发现文件已变化，原索引保留，请刷新后再试",
                        ));
                    }
                    Ok(())
                })?;
                let next = gitspace_git::history::read_status(&root, &co.git_dir)?;
                let msg = match selection {
                    Selection::Hunk(id) => {
                        format!("已取消暂存 {} · 块 {id}", change.path.display())
                    }
                    Selection::Lines(rows) => {
                        format!("已取消暂存 {} · {} 行", change.path.display(), rows.len())
                    }
                    Selection::File => format!("已取消暂存 {}", change.path.display()),
                };
                Ok((next, msg))
            }
            QuickIndexOp::DiscardSelection {
                change,
                selection,
                evidence,
            } => {
                if !gitspace_domain::history::work_path(&change.path) {
                    return Err(io::Error::other("文件路径越过工作树"));
                }
                let sides = self.checkout_sides(co, None, change)?;
                if !gitspace_domain::review::can_discard_parts(change, sides.ordinary) {
                    return Err(io::Error::other("此变更仅允许整文件丢弃"));
                }
                let cmp = Comparison::text(&sides.left, &sides.right)
                    .ok_or_else(|| io::Error::other("无法安全切分该文件的文本差异"))?;
                if sides.identity(Some(&cmp))? != *evidence {
                    return Err(io::Error::other("文件在查看后已变化，请刷新后再试"));
                }
                let bytes = cmp.discard(selection).map_err(io::Error::other)?;
                if bytes == sides.right {
                    return Err(io::Error::other("选区未形成有效丢弃变化"));
                }
                let full = root.join(&change.path);
                let meta = std::fs::symlink_metadata(&full)?;
                if !meta.is_file() || full.canonicalize()? != full {
                    return Err(io::Error::other("目标不是安全的工作区普通文件"));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if meta.nlink() != 1 {
                        return Err(io::Error::other("拒绝覆盖存在硬链接的文件"));
                    }
                }
                let perms = meta.permissions();
                let parent = full
                    .parent()
                    .ok_or_else(|| io::Error::other("缺少目标父目录"))?;
                let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
                tmp.write_all(&bytes)?;
                tmp.as_file().set_permissions(perms)?;
                tmp.as_file().sync_all()?;
                if crate::registry::review::working(&root, &change.path)?.0 != sides.right {
                    return Err(io::Error::other("写盘前文件已被外部修改，已放弃丢弃"));
                }
                tmp.persist(&full).map_err(|e| e.error)?;
                #[cfg(unix)]
                std::fs::File::open(parent)?.sync_all()?;
                let next = gitspace_git::history::read_status(&root, &co.git_dir)?;
                let msg = match selection {
                    Selection::Hunk(id) => format!("已丢弃 {} · 块 {id}", change.path.display()),
                    Selection::Lines(rows) => {
                        format!("已丢弃 {} · {} 行", change.path.display(), rows.len())
                    }
                    Selection::File => format!("已丢弃 {}", change.path.display()),
                };
                Ok((next, msg))
            }
        })();
        let (mut status, message) = match op_result {
            Ok(ok) => ok,
            Err(err) => {
                if let Some((file, mut receipt)) = audit_info {
                    receipt.after = gitspace_git::history::read_status(&root, &co.git_dir)
                        .ok()
                        .and_then(|st| Stamp::capture_quick(&root, &co.git_dir, &st).ok());
                    receipt.state = "failed".into();
                    let _ = write_json(&file, &receipt, true);
                }
                return Err(err);
            }
        };
        if let Some((file, mut receipt)) = audit_info {
            let after_stamp = Stamp::capture_quick(&root, &co.git_dir, &status)?;
            receipt.after = Some(after_stamp);
            receipt.state = "verified".into();
            write_json(&file, &receipt, true)?;
        }
        self.annotate_operation_ownership(co, &mut status);
        Ok(QuickIndexResult { status, message })
    }
}
