//! 文档发布、受控写盘与批量状态更新。

use super::*;

impl DocumentStore for LocalVault {
    /// 文档命名空间来自登记版本。
    fn workspace(&self) -> WorkspaceKey {
        self.entry.key
    }
    /// 本区独立布局。
    fn layout(&self) -> &Layout {
        &self.binding.layout
    }
    /// 日期仅用于第一次建目录。
    fn year(&self) -> i16 {
        jiff::Zoned::now().year()
    }
    /// 月份仅在启用 `group_by_month` 时用于首次创建需求目录。
    fn month(&self) -> u8 {
        jiff::Zoned::now().month() as u8
    }

    /// 同卷临时写，保存旧版后再次对账。编辑冲突交回用户，不执行自动覆盖。
    fn publish_document(&self, plan: WritePlan) -> Result<(), SaveError> {
        let _lock = self.registry.lock_workspace(self.workspace())?;
        self.publish_locked(plan)
    }
}

impl LocalVault {
    /// 交付时持有登记和仓锁，复用相同的条件写入，不二次获取不可重入的文件锁。
    pub(crate) fn publish_locked(&self, plan: WritePlan) -> Result<(), SaveError> {
        self.check()?;
        let page = plan.proposed();
        // 追加接口单独持锁。回写路径复核领域判定，禁止旧缓存绕过受保护原件。
        if matches!(
            page.document.write_policy,
            gitspace_domain::documents::WritePolicy::ReadOnly(
                gitspace_domain::documents::ReadOnlyReason::OriginalArchive
            )
        ) {
            return Err(io::Error::other(page.document.write_policy.reason_text()).into());
        }
        if page.document.kind == Kind::Project {
            return Err(io::Error::other("项目文档为只读发现，不能经文档库保存").into());
        }
        if page.document.key.workspace != self.workspace() || page.raw.len() as u64 > LIMIT {
            return Err(io::Error::other("文档归属不符或超过 4 MiB").into());
        }
        let compare = || -> Result<(), SaveError> {
            let disk = match self.raw(&page.path) {
                Ok(raw) if !Document::belongs_to(self.workspace(), self.layout(), &raw) => {
                    return Err(io::Error::other(
                        "磁盘版归属不符或无法确认，禁止覆盖或回显，请在外部检查",
                    )
                    .into());
                }
                Ok(raw) => Some(raw),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            plan.compare(disk)
        };
        compare()?;
        // 优先借助 v2/v3/v4 SQLite 索引的 FileStamp 快速校验 ID 唯一性；若索引不可用或存在任何变动则回退全量核对。
        let fast_ok = if let Some(idx_entries) = self.load_index_entries() {
            let root_canon = self.root().canonicalize().ok();
            let current_paths = self.paths(None)?.paths;
            let all_match = root_canon.is_some_and(|rc| {
                current_paths.len() == idx_entries.len()
                    && current_paths.iter().all(|p| {
                        let Some(disk_path) = self.resolve_indexed_disk_path(&rc, p) else {
                            return false;
                        };
                        idx_entries.get(p).is_some_and(|(_, _, stamp)| {
                            disk_path.symlink_metadata().is_ok_and(|m| {
                                #[cfg(unix)]
                                let single_link = {
                                    use std::os::unix::fs::MetadataExt;
                                    m.nlink() == 1
                                };
                                #[cfg(not(unix))]
                                let single_link = true;
                                m.is_file() && single_link && FileStamp::from_meta(&m) == *stamp
                            })
                        })
                    })
            });
            if all_match {
                let target_id = &page.document.key.id;
                for (p, (id, _, _)) in &idx_entries {
                    if p != &page.path && id == target_id {
                        return Err(io::Error::other(format!(
                            "{} · 重复 ID · {target_id}",
                            p.display()
                        ))
                        .into());
                    }
                }
                // 新文档或变更引用时仍走严格环路与关系检查，避免漏检依赖环。
                let has_strict_rels = page
                    .document
                    .references
                    .iter()
                    .any(|r| r.kind != gitspace_domain::documents::Relation::Wiki);
                !has_strict_rels
            } else {
                false
            }
        } else {
            false
        };
        if !fast_ok {
            let before = self.collect(None, None)?;
            plan.validate(&before)?;
        }
        let dest = self.location(&page.path, plan.original().is_none())?;
        let dir = dest
            .parent()
            .ok_or_else(|| io::Error::other("缺少文档父目录"))?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(page.raw.as_bytes())?;
        temp.as_file().sync_all()?;
        if let Some(old) = plan.original() {
            // 恢复前像不能随查询缓存重建而消失。
            let history = self.data().join("recovery");
            match private_directory(&history) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => require_directory(&history)?,
                result => result?,
            }
            let ext = old
                .path
                .extension()
                .and_then(|s| s.to_str())
                .filter(|s| gitspace_domain::documents::valid_extension(s))
                .unwrap_or("md");
            let name = format!("{}-{}.{ext}", old.document.key.id, Uuid::new_v4());
            let mut backup = tempfile::NamedTempFile::new_in(&history)?;
            backup.write_all(old.raw.as_bytes())?;
            backup.as_file().sync_all()?;
            backup
                .persist_noclobber(history.join(name))
                .map_err(|e| e.error)?;
            super::handoff_ops::prune_recovery_dir(&history);
            #[cfg(unix)]
            File::open(&history)?.sync_all()?;
        }
        self.check()?;
        compare()?;
        if let Some(decision) = plan.decision() {
            // 独立收据必须先落盘。只有目标文档反向引用该操作且作用域一致才生效。
            self.record_decision(decision, page)?;
            self.check()?;
            compare()?;
        }
        if plan.original().is_some() {
            temp.persist(&dest)
        } else {
            temp.persist_noclobber(&dest)
        }
        .map_err(|e| e.error)?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        self.check()?;
        if self.raw(&page.path)? != page.raw {
            return Err(io::Error::other("保存后原文发生变化，请核对磁盘与恢复前像").into());
        }
        // 仅首次写入规范目录化需求时存档，不在编辑、立项或状态变更时重写首版。
        if !self.separate_intake
            && plan.original().is_none()
            && page.document.kind == Kind::Requirement
            && dir
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|name| name.starts_with(&format!("{}__", page.document.key.id)))
        {
            let snapshot = format!("> 首版正文快照（未单独提供用户原话）\n\n{}", page.body());
            self.append_original_locked(&page.document.key.id, Some(&snapshot), &[], true)
                .map_err(|e| {
                    io::Error::other(format!("需求已创建，首版归档失败，请追加原文 · {e}"))
                })?;
        }
        Ok(())
    }

    /// 一次性批量更新多个轻量需求的状态（单次持锁、跳过受管需求、保留恢复前像、末尾仅执行一次增量刷新）。
    pub fn batch_set_requirement_state(
        &self,
        ids: &[String],
        state: &str,
    ) -> io::Result<(Shelf, BatchStateSummary)> {
        self.check()?;
        let target = state.trim();
        if !matches!(target, "new" | "active" | "review" | "done") {
            return Err(io::Error::other(format!("不支持的需求状态 · {target}")));
        }
        let _lock = self.registry.lock_workspace(self.workspace())?;
        let shelf = self.update_cancellable_locked(None, None, false, &CancelToken::new())?;
        let mut summary = BatchStateSummary::default();
        let mut changed_paths = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for raw_id in ids {
            let id = raw_id.trim();
            if id.is_empty() || !seen.insert(id.to_owned()) {
                continue;
            }
            let Some(page) = shelf.library.pages.get(id) else {
                summary
                    .failed
                    .push((id.to_owned(), "未找到需求文档".into()));
                continue;
            };
            if page.document.kind != Kind::Requirement {
                summary
                    .failed
                    .push((id.to_owned(), "目标不是需求文档".into()));
                continue;
            }
            if page.document.project.is_some() {
                summary.skipped_managed.push(id.to_owned());
                continue;
            }
            if page.document.state.as_deref() == Some(target) {
                summary.unchanged.push(id.to_owned());
                continue;
            }
            let updated_raw = match Document::upsert_state(&page.raw, self.layout(), target) {
                Ok(s) => s,
                Err(e) => {
                    summary.failed.push((id.to_owned(), e));
                    continue;
                }
            };
            if let Err(e) = Page::parse(
                self.workspace(),
                self.layout(),
                page.path.clone(),
                Arc::from(updated_raw.as_str()),
            ) {
                summary.failed.push((id.to_owned(), e));
                continue;
            }
            let write_res = (|| -> io::Result<()> {
                let dest = self.location(&page.path, false)?;
                let live_bytes = read_regular(&dest, 4 * 1024 * 1024)?;
                if live_bytes != page.raw.as_bytes() {
                    return Err(io::Error::other("文件已被外部修改，已跳过覆盖"));
                }
                let dir = dest
                    .parent()
                    .ok_or_else(|| io::Error::other("缺少文档父目录"))?;
                let mut temp = tempfile::NamedTempFile::new_in(dir)?;
                temp.write_all(updated_raw.as_bytes())?;
                temp.as_file().sync_all()?;
                backup_recovery_copy(
                    &self.data(),
                    &page.document.key.id,
                    ext_for_path(&page.path),
                    &live_bytes,
                )?;
                temp.persist(&dest).map_err(|e| e.error)?;
                #[cfg(unix)]
                File::open(dir)?.sync_all()?;
                Ok(())
            })();
            match write_res {
                Ok(()) => {
                    changed_paths.insert(page.path.clone());
                    summary.updated.push(id.to_owned());
                }
                Err(e) => {
                    summary.failed.push((id.to_owned(), e.to_string()));
                }
            }
        }
        let next = if changed_paths.is_empty() {
            shelf
        } else {
            self.update_cancellable_locked(
                Some(&shelf),
                Some(&changed_paths),
                false,
                &CancelToken::new(),
            )?
        };
        Ok((next, summary))
    }
}
