//! 原生编辑器的条件保存。本区已确认的普通工作文件与知识库分别持有原始版本。
use super::{read_json, review::working, write_json};
use crate::{LocalVault, LocalWorkspace};
use gitspace_application::{
    documents::{DocumentStore, Library, Page, SaveError},
    editor::{Archive, Drafts, EditorPort, File, Save, Scope},
    review::ReviewPort,
    trees::TreePort,
};
use gitspace_domain::{
    history::{Side, work_path},
    review::snapshot_allowed,
};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

impl LocalWorkspace {
    /// 只允许当前确认需求的受管树，固定模板、主目录及已冻结轮次不可经此入口编辑。
    fn edit_root(&self, scope: &Scope) -> io::Result<PathBuf> {
        self.verify_page(&scope.page)?;
        let task = scope
            .tree
            .owner
            .as_ref()
            .ok_or_else(|| io::Error::other("无应用任务归属"))?;
        if task.key != scope.page.document.key
            || scope.page.document.round != Some(task.round)
            || scope.page.document.state.as_deref() == Some("done")
            || !scope.page.document.project.as_ref().is_some_and(|p| {
                p.opened_by == task.opened
                    && p.delivery
                        .as_ref()
                        .and_then(|d| d.repos.get(&scope.repo))
                        .is_none_or(|l| l.finish.is_none())
            })
            || task.primary.relative_path != Path::new(&scope.repo)
            || self.journal(&task.primary)?.task(task)? != Some(&scope.tree)
        {
            return Err(io::Error::other("当前轮次或工作树已变化"));
        }
        self.bound_root(&task.primary, &scope.tree.checkout)
    }
}

impl EditorPort for LocalWorkspace {
    /// 仅展示 Git 可见路径，不把忽略的密钥、链接或其他检出当作编辑对象。
    fn paths(&self, scope: &Scope) -> io::Result<BTreeSet<PathBuf>> {
        let root = self.edit_root(scope)?;
        let mut paths = gitspace_git::review::files(&root)?;
        paths.retain(|p| p.to_str().is_some() && snapshot_allowed(p, &[], 1));
        Ok(paths)
    }

    /// 已暂存、存在合并操作或被审阅保护时，可读不可改。
    fn file(&self, scope: &Scope, path: &Path) -> io::Result<File> {
        let root = self.edit_root(scope)?;
        if !work_path(path)
            || !snapshot_allowed(path, &[], 1)
            || !gitspace_git::review::files(&root)?.contains(path)
        {
            return Err(io::Error::other("路径不属于当前可编辑文件集合"));
        }
        let (bytes, normal) = working(&root, path)?;
        if !normal || bytes.len() > 1024 * 1024 || bytes.contains(&0) {
            return Err(io::Error::other("仅支持 1 MiB 以内的普通文本文件"));
        }
        let task = scope
            .tree
            .owner
            .as_ref()
            .ok_or_else(|| io::Error::other("无任务归属"))?;
        let status = gitspace_git::history::read_status(&root, &scope.tree.checkout.git_dir)?;
        let locked = self.book(task)?.protected.contains(path)
            || status.changes.iter().any(|c| {
                c.side == Side::Index && (c.path == path || c.previous.as_deref() == Some(path))
            });
        let blocked = if locked {
            Some("文件受本轮暂存保护，请先在审阅中核对".into())
        } else {
            status.operation
        };
        let raw = String::from_utf8(bytes)
            .map_err(|_| io::Error::other("源码不是 UTF-8"))?
            .into();
        Ok(File {
            path: path.into(),
            raw,
            blocked,
        })
    }

    /// 人工编辑就地暂存，外部批准暂存于已核实的 Git 管理目录。跨卷时拒绝非原子替换。
    fn publish_source(&self, request: Save<'_>) -> Result<File, SaveError> {
        let (scope, original) = request.target();
        let _guard = self
            .registry
            .lock_workspace(scope.tree.checkout.repo.workspace)?;
        let _repo = self.repo_lock(&scope.tree.checkout)?;
        let local = request.check(self)?;
        let target = self.edit_root(scope)?.join(&original.path);
        let dir = target
            .parent()
            .ok_or_else(|| io::Error::other("文件位置无效"))?;
        let original_meta = target.symlink_metadata()?;
        let mut temp = tempfile::NamedTempFile::new_in(request.temp_parent(dir))?;
        temp.write_all(local.as_bytes())?;
        temp.as_file()
            .set_permissions(original_meta.permissions())?;
        temp.as_file().sync_all()?;
        request.check(self)?;
        if target.symlink_metadata()?.permissions() != original_meta.permissions() {
            return Err(io::Error::other("原权限已变化").into());
        }
        temp.persist(&target).map_err(|e| e.error)?;
        #[cfg(unix)]
        fs::File::open(dir)?.sync_all()?;
        let readback = self.file(scope, &original.path)?;
        if readback.raw.as_ref() != local {
            return Err(io::Error::other("写入后文件再次变化，请重新核对").into());
        }
        Ok(readback)
    }
}

impl LocalVault {
    /// 编辑器草稿和立项草稿独立，读取不触碰任何源码文件。
    pub fn editor_drafts(&self) -> io::Result<Drafts> {
        self.check()?;
        let drafts = match read_json::<Drafts>(&self.data().join("editor-drafts.json")) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Drafts::empty(self.workspace()),
            Err(e) => return Err(e),
        };
        drafts.check(self.workspace())?;
        Ok(drafts)
    }

    /// 同一窗口保留修订号，其他窗口写入后不允许静默替换（使用独立 `editor-drafts.lock`）。
    pub fn keep_editor(&self, mut drafts: Drafts) -> io::Result<Drafts> {
        let _guard = self.registry.lock_editor_drafts(self.workspace())?;
        drafts.check(self.workspace())?;
        if self.editor_drafts()?.revision != drafts.revision {
            return Err(io::Error::other(
                "编辑草稿已在其他窗口更新，请先保存本地内容",
            ));
        }
        if let Some(source) = &drafts.source {
            for tab in &source.tabs {
                if !snapshot_allowed(&tab.path, tab.opened.as_bytes(), 1024 * 1024)
                    || !snapshot_allowed(&tab.path, tab.local.as_bytes(), 1024 * 1024)
                {
                    return Err(io::Error::other(
                        "文件含敏感标记或超过上限，不能另存草稿，请先保存或关闭该标签",
                    ));
                }
            }
        }
        const MAX_EDITOR_DRAFTS_BYTES: usize = 4 * 1024 * 1024;
        drafts.revision = Some(Uuid::new_v4());
        let encoded_len = serde_json::to_vec(&drafts).map_err(io::Error::other)?.len();
        if encoded_len > MAX_EDITOR_DRAFTS_BYTES {
            return Err(io::Error::other(
                "编辑草稿总量超过 4 MiB 安全预算，请先保存或关闭部分未保存标签",
            ));
        }
        write_json(&self.data().join("editor-drafts.json"), &drafts, true)?;
        Ok(drafts)
    }

    /// 同一工作区锁内重新验证来源原文和 ID 唯一性，绝不覆盖已有知识文件。
    pub fn archive_knowledge(&self, plan: &Archive) -> Result<Arc<Page>, SaveError> {
        let _guard = self.registry.lock_workspace(self.workspace())?;
        let library = Library::assemble(self.workspace(), &self.collect(None, None)?);
        let write = plan.checked(&library)?;
        let proposed = write.proposed().clone();
        self.publish_locked(write)?;
        Ok(proposed)
    }
}
