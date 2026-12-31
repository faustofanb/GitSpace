//! 三方冲突读写、单侧解决、外部操作接管与操作控制。

use super::*;

impl LocalWorkspace {
    /// 读取独立主仓中某个未合并文件的当前工作区文本（用于手工冲突编辑）。
    pub fn read_conflict_file(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
    ) -> io::Result<String> {
        if !gitspace_domain::history::work_path(rel_path) {
            return Err(io::Error::other("冲突文件路径越界"));
        }
        let root = self.checkout_root(co)?;
        let full = root.join(rel_path);
        let meta = std::fs::symlink_metadata(&full)?;
        if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
            return Err(io::Error::other("冲突文件非普通文件或超过 2 MiB"));
        }
        std::fs::read_to_string(&full)
    }

    /// 读取未合并文件的三阶段快照（Base / Ours / Theirs）与工作区文本，区分缺失（已删除）与二进制/超限。
    pub fn read_conflict_three_way(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
    ) -> io::Result<ConflictThreeWay> {
        if !gitspace_domain::history::work_path(rel_path) {
            return Err(io::Error::other("冲突文件路径越界"));
        }
        let root = self.checkout_root(co)?;
        let stages = review::unmerged(&root, rel_path)?;
        let has_base = stages[0].is_some();
        let has_ours = stages[1].is_some();
        let has_theirs = stages[2].is_some();
        let mut oids = Vec::new();
        for b in stages.iter().flatten() {
            oids.push(&b.oid);
        }
        let max_bytes = 2 * 1024 * 1024;
        let fetched = if oids.is_empty() {
            Vec::new()
        } else {
            review::read_blobs_batch(&root, &oids, max_bytes, None)?
        };
        let mut iter = fetched.into_iter();
        let mut binary_or_oversize = false;
        let decode_stage = |present: bool, next: Option<Option<Vec<u8>>>, bin: &mut bool| {
            if !present {
                return None;
            }
            match next.flatten() {
                None => {
                    *bin = true;
                    None
                }
                Some(bytes) => {
                    if bytes.contains(&0) {
                        *bin = true;
                        return None;
                    }
                    match String::from_utf8(bytes) {
                        Ok(text) => Some(text),
                        Err(_) => {
                            *bin = true;
                            None
                        }
                    }
                }
            }
        };
        let base = decode_stage(
            has_base,
            has_base.then(|| iter.next()).flatten(),
            &mut binary_or_oversize,
        );
        let ours = decode_stage(
            has_ours,
            has_ours.then(|| iter.next()).flatten(),
            &mut binary_or_oversize,
        );
        let theirs = decode_stage(
            has_theirs,
            has_theirs.then(|| iter.next()).flatten(),
            &mut binary_or_oversize,
        );

        let full = root.join(rel_path);
        let working = match std::fs::symlink_metadata(&full) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
            Ok(meta) => {
                if !meta.is_file() || meta.len() > max_bytes {
                    binary_or_oversize = true;
                    None
                } else {
                    let bytes = std::fs::read(&full)?;
                    if bytes.contains(&0) {
                        binary_or_oversize = true;
                        None
                    } else {
                        match String::from_utf8(bytes) {
                            Ok(text) => Some(text),
                            Err(_) => {
                                binary_or_oversize = true;
                                None
                            }
                        }
                    }
                }
            }
        };
        Ok(ConflictThreeWay {
            working,
            base,
            ours,
            theirs,
            has_base,
            has_ours,
            has_theirs,
            binary_or_oversize,
        })
    }

    /// 写入手工编辑后的冲突文件（原子替换并校验策略/保护/归属），并可选校验无残留冲突标记后暂存标记为已解决。
    pub fn save_conflict_file(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
        content: &str,
        mark_resolved: bool,
    ) -> io::Result<()> {
        self.save_conflict_file_with_mode(co, rel_path, content, mark_resolved, false)
    }

    /// 写入手工编辑后的冲突文件，支持纯净 Git 模式跳过策略与人工验收保护。
    pub fn save_conflict_file_with_mode(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
        content: &str,
        mark_resolved: bool,
        pure_git: bool,
    ) -> io::Result<()> {
        if !gitspace_domain::history::work_path(rel_path) {
            return Err(io::Error::other("冲突文件路径越界"));
        }
        if content.len() > 2 * 1024 * 1024 {
            return Err(io::Error::other("内容超过 2 MiB 上限"));
        }
        self.check_conflict_write_policy_with_mode(co, pure_git)?;
        let root = self.checkout_root(co)?;
        let _repo = self.repo_lock(co)?;
        self.check_conflict_op_ownership(co)?;
        let stages = review::unmerged(&root, rel_path)?;
        if !stages.iter().any(Option::is_some) {
            return Err(io::Error::other("目标文件当前不是未合并冲突条目"));
        }
        let root_canon = root.canonicalize()?;
        let full = root.join(rel_path);
        let (target_path, perms) = match std::fs::symlink_metadata(&full) {
            Ok(meta) => {
                if !meta.is_file() || meta.file_type().is_symlink() {
                    return Err(io::Error::other("目标不是普通文件"));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if meta.nlink() != 1 {
                        return Err(io::Error::other("拒绝覆盖存在硬链接的冲突文件"));
                    }
                }
                let canon = full.canonicalize()?;
                if !canon.starts_with(&root_canon) {
                    return Err(io::Error::other("冲突文件路径逃逸出仓库边界"));
                }
                (canon, Some(meta.permissions()))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let parent = full
                    .parent()
                    .ok_or_else(|| io::Error::other("无法定位冲突文件父目录"))?;
                let mut cur = Some(parent);
                while let Some(dir) = cur {
                    if !dir.starts_with(&root) {
                        return Err(io::Error::other("冲突文件路径逃逸出仓库边界"));
                    }
                    if dir == root {
                        break;
                    }
                    match std::fs::symlink_metadata(dir) {
                        Ok(meta) => {
                            if meta.file_type().is_symlink() {
                                return Err(io::Error::other("冲突文件父目录包含符号链接"));
                            }
                            let canon = dir.canonicalize()?;
                            if !canon.starts_with(&root_canon) {
                                return Err(io::Error::other("冲突文件路径逃逸出仓库边界"));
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
                if !parent_canon.starts_with(&root_canon) {
                    return Err(io::Error::other("冲突文件路径逃逸出仓库边界"));
                }
                let name = full
                    .file_name()
                    .ok_or_else(|| io::Error::other("冲突文件名为空"))?;
                #[cfg(unix)]
                let new_perms = {
                    use std::os::unix::fs::PermissionsExt;
                    let stage_mode = stages[1]
                        .as_ref()
                        .or(stages[2].as_ref())
                        .map(|b| b.mode.as_str());
                    let mode = if stage_mode == Some("100755") {
                        0o755
                    } else {
                        0o644
                    };
                    Some(std::fs::Permissions::from_mode(mode))
                };
                #[cfg(not(unix))]
                let new_perms = None;
                (parent_canon.join(name), new_perms)
            }
            Err(e) => return Err(e),
        };
        let parent = target_path
            .parent()
            .ok_or_else(|| io::Error::other("无法定位冲突文件父目录"))?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(content.as_bytes())?;
        if let Some(p) = perms {
            tmp.as_file().set_permissions(p)?;
        }
        tmp.as_file().sync_all()?;
        tmp.persist(&target_path).map_err(|e| e.error)?;
        #[cfg(unix)]
        std::fs::File::open(parent)?.sync_all()?;
        if mark_resolved {
            actions::resolve_conflict(&root, rel_path, "mark")?;
        }
        Ok(())
    }

    /// 删除/修改冲突中一键删除文件并标记已解决（含策略/保护/归属守卫）。
    pub fn resolve_conflict_delete(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
    ) -> io::Result<()> {
        self.resolve_conflict_delete_with_mode(co, rel_path, false)
    }

    /// 删除/修改冲突中一键删除文件并标记已解决，支持纯净 Git 模式跳过策略与人工验收保护。
    pub fn resolve_conflict_delete_with_mode(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
        pure_git: bool,
    ) -> io::Result<()> {
        if !gitspace_domain::history::work_path(rel_path) {
            return Err(io::Error::other("冲突文件路径越界"));
        }
        self.check_conflict_write_policy_with_mode(co, pure_git)?;
        let root = self.checkout_root(co)?;
        let _repo = self.repo_lock(co)?;
        self.check_conflict_op_ownership(co)?;
        actions::resolve_conflict(&root, rel_path, "delete")
    }

    /// 采用冲突文件的当前侧或对方侧并暂存标记已解决（含策略/保护/归属守卫）。
    pub fn resolve_conflict_side(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
        side: &str,
    ) -> io::Result<()> {
        self.resolve_conflict_side_with_mode(co, rel_path, side, false)
    }

    /// 采用冲突文件的当前侧或对方侧并暂存标记已解决，支持纯净 Git 模式跳过策略与人工验收保护。
    pub fn resolve_conflict_side_with_mode(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        rel_path: &Path,
        side: &str,
        pure_git: bool,
    ) -> io::Result<()> {
        if !gitspace_domain::history::work_path(rel_path) {
            return Err(io::Error::other("冲突文件路径越界"));
        }
        self.check_conflict_write_policy_with_mode(co, pure_git)?;
        let root = self.checkout_root(co)?;
        let _repo = self.repo_lock(co)?;
        self.check_conflict_op_ownership(co)?;
        actions::resolve_conflict(&root, rel_path, side)
    }

    /// 用户确认后安全接管外部发起但无活跃锁的未完成 Git 操作（核对操作类型、HEAD、来源提交与锁状态）。
    pub fn takeover_git_operation(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        expected_kind: gitspace_domain::history::GitOperationKind,
        expected_head: Option<&Oid>,
        expected_source: Option<&Oid>,
    ) -> io::Result<gitspace_domain::history::Status> {
        self.takeover_git_operation_with_mode(
            co,
            expected_kind,
            expected_head,
            expected_source,
            false,
        )
    }

    /// 用户确认后安全接管外部未完成 Git 操作，支持纯净 Git 模式跳过策略与人工验收保护。
    pub fn takeover_git_operation_with_mode(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        expected_kind: gitspace_domain::history::GitOperationKind,
        expected_head: Option<&Oid>,
        expected_source: Option<&Oid>,
        pure_git: bool,
    ) -> io::Result<gitspace_domain::history::Status> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前工作区与目标仓库不符"));
        }
        if self.registry.manual(co.repo.workspace)? {
            return Err(io::Error::other(
                "当前工作区处于人工验收保护期，已阻止接管外部 Git 操作",
            ));
        }
        let policy_ctx = if pure_git {
            None
        } else {
            Some(self.checkout_policy_context(co)?)
        };
        let root = self.checkout_root(co)?;
        let _repo = self.repo_lock(co)?;
        if let Some(lock) = gitspace_git::history::detect_lock_info(&root, &co.git_dir)? {
            return Err(io::Error::other(format!(
                "检测到锁文件（{}），禁止自动删除或接管，请确认没有其他 Git 进程在运行后刷新",
                lock.file_name
            )));
        }
        let Some(actual_kind) = gitspace_git::history::active_operation_kind(&co.git_dir)? else {
            self.clear_op_provenance(co);
            let mut st = gitspace_git::history::read_status(&root, &co.git_dir)?;
            self.annotate_operation_ownership(co, &mut st);
            return Ok(st);
        };
        if !compatible_kind(expected_kind, actual_kind) {
            return Err(io::Error::other(format!(
                "外部操作类型已变化（当前为「{}」），请刷新后重新核对",
                actual_kind.label()
            )));
        }
        if let Some((primary_name, global_layer, active_policy)) = &policy_ctx {
            let mapped = operation_kind_to_git_action(&co.git_dir, actual_kind);
            active_policy
                .allows_git_action_with_global(Some(global_layer), primary_name, mapped)
                .map_err(io::Error::other)?;
        }
        let live_head = gitspace_git::head_status(&root)?
            .1
            .and_then(|s| Oid::parse(&s));
        if expected_head.is_some() && live_head.as_ref() != expected_head {
            return Err(io::Error::other(
                "仓库 HEAD 在预览后已发生变化，请刷新后重新核对接管",
            ));
        }
        let mut status = gitspace_git::history::read_status(&root, &co.git_dir)?;
        let live_source = status
            .operation_detail
            .as_ref()
            .and_then(|d| d.source_oid.as_ref());
        if let Some(exp_src) = expected_source
            && live_source != Some(exp_src)
        {
            return Err(io::Error::other(
                "待处理来源提交在预览后已发生变化，请刷新后重新核对接管",
            ));
        }
        self.record_op_provenance_entry(
            co,
            actual_kind.key(),
            Some(actual_kind),
            live_head.as_ref().map(Oid::as_str),
            live_source.map(Oid::as_str),
            true,
        )?;
        self.annotate_operation_ownership(co, &mut status);
        Ok(status)
    }

    /// 受控执行进行中 Git 操作的继续、保留空提交继续、跳过、放弃或保留修改并退出（强制锁检查与归属校验）。
    pub fn control_git_operation(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        action: actions::OperationAction,
        toolchain: Option<&crate::CicdToolchainConfig>,
    ) -> io::Result<String> {
        self.control_git_operation_with_mode(co, action, toolchain, false)
    }

    /// 受控执行进行中 Git 操作的控制动作，支持纯净 Git 模式跳过策略与人工验收保护。
    pub fn control_git_operation_with_mode(
        &self,
        co: &gitspace_domain::CheckoutIdentity,
        action: actions::OperationAction,
        toolchain: Option<&crate::CicdToolchainConfig>,
        pure_git: bool,
    ) -> io::Result<String> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前工作区与目标仓库不符"));
        }
        if self.registry.manual(co.repo.workspace)? {
            return Err(io::Error::other(
                "当前工作区处于人工验收保护期，已阻止变更仓库操作状态",
            ));
        }
        let policy_ctx = if pure_git {
            None
        } else {
            Some(self.checkout_policy_context(co)?)
        };
        let root = self.checkout_root(co)?;
        let _repo = self.repo_lock(co)?;
        if let Some(lock) = gitspace_git::history::detect_lock_info(&root, &co.git_dir)? {
            return Err(io::Error::other(format!(
                "仓库存在锁文件（{}），请确认没有其他 Git 进程在运行后再处理（GitSpace 不会自动删除锁文件）",
                lock.file_name
            )));
        }
        let Some(kind) = gitspace_git::history::active_operation_kind(&co.git_dir)? else {
            self.clear_op_provenance(co);
            return Ok("当前仓库已无进行中的 Git 操作".into());
        };
        if !self.is_op_kind_owned_by_gitspace(co, kind) {
            return Err(io::Error::other(format!(
                "检测到未接管的外部 Git 操作（{}），请先确认接管或在原外部工具中处理",
                kind.label()
            )));
        }
        if let Some((primary_name, global_layer, active_policy)) = &policy_ctx
            && matches!(
                action,
                actions::OperationAction::Continue
                    | actions::OperationAction::ContinueAllowEmpty
                    | actions::OperationAction::Skip
            )
        {
            let mapped = operation_kind_to_git_action(&co.git_dir, kind);
            active_policy
                .allows_git_action_with_global(Some(global_layer), primary_name, mapped)
                .map_err(io::Error::other)?;
        }
        let extra_path = if matches!(
            action,
            actions::OperationAction::Continue
                | actions::OperationAction::ContinueAllowEmpty
                | actions::OperationAction::Skip
        ) {
            let tc = toolchain.cloned().unwrap_or_default();
            let (effective_path, _) =
                crate::cicd::build_effective_toolchain_env_for_dir(&tc, &[], Some(&root));
            Some(effective_path)
        } else {
            None
        };
        let msg = actions::control_operation(&root, &co.git_dir, action, extra_path.as_deref())?;
        if gitspace_git::history::active_operation_kind(&co.git_dir)?.is_none() {
            self.clear_op_provenance(co);
        }
        Ok(msg)
    }
}
