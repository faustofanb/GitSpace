//! 在现有登记和物理身份上实现单仓查询。所有输入先核实工作区，再限定目录和版本。

use crate::{LocalWorkspace, identity};
use gitspace_application::{Registry, history::HistoryReader};
use gitspace_domain::{CheckoutIdentity, history::*};
use gitspace_git::history;
use std::{
    io,
    path::{Path, PathBuf},
};

impl LocalWorkspace {
    /// 查询不得接受单纯的路径字符串、旧工作区的选择或被替换的 .git 目录。
    pub(crate) fn checkout_root(&self, checkout: &CheckoutIdentity) -> io::Result<PathBuf> {
        self.check_cancelled()?;
        let key = checkout.repo.workspace;
        if self.catalog.active != Some(key) || self.registry.load()? != self.catalog {
            return Err(io::Error::other("工作区已变化，请重新加载登记"));
        }
        let entry = self.catalog.find(key)?;
        let profile = self.registry.read(entry)?;
        if identity(&entry.root.path)? != entry.root {
            return Err(io::Error::other("当前检出位置未在本区登记"));
        }
        if !profile.repositories.contains(checkout) {
            let primary = profile
                .repositories
                .iter()
                .find(|r| r.repo == checkout.repo)
                .ok_or_else(|| io::Error::other("当前检出位置未在本区登记"))?;
            return self.bound_root(primary, checkout);
        }
        let path = entry.root.path.join(&checkout.relative_path);
        let root = path.canonicalize()?;
        if path != root
            || !root.starts_with(&entry.root.path)
            || root.join(".git") != checkout.git_dir
            || checkout
                .git_dir
                .symlink_metadata()?
                .file_type()
                .is_symlink()
            || identity(&checkout.git_dir)? != checkout.repo.common
            || checkout.git_dir.join("commondir").try_exists()?
        {
            return Err(io::Error::other("仓或公共目录身份不符，请核对原位置"));
        }
        Ok(root)
    }

    /// 磁盘或登记在读取期间切换时不返回旧快照。
    fn with_checkout<T>(
        &self,
        checkout: &CheckoutIdentity,
        read: impl FnOnce(&Path) -> io::Result<T>,
    ) -> io::Result<T> {
        let root = self.checkout_root(checkout)?;
        let value = read(&root)?;
        if self.checkout_root(checkout)? != root {
            return Err(io::Error::other("仓库位置已变化"));
        }
        Ok(value)
    }
}

impl HistoryReader for LocalWorkspace {
    /// 由固定的系统 Git 查询适配器读取。
    fn history(
        &self,
        checkout: &CheckoutIdentity,
        start: Option<&Oid>,
        limit: usize,
    ) -> io::Result<History> {
        self.with_checkout(checkout, |root| history::read(root, checkout, start, limit))
    }
    /// 比较所选提交与其真实父节点。
    fn changed(
        &self,
        checkout: &CheckoutIdentity,
        commit: &Commit,
        parent: usize,
    ) -> io::Result<Vec<Change>> {
        self.with_checkout(checkout, |root| history::changed(root, commit, parent))
    }
    /// 未跟踪文件只读本仓普通文件，禁止目录、链接、管道及跨路径别名。
    fn diff(&self, checkout: &CheckoutIdentity, change: &Change) -> io::Result<Vec<u8>> {
        self.with_checkout(checkout, |root| {
            if change.side == Side::New {
                if !work_path(&change.path) {
                    return Err(io::Error::other("文件路径越界"));
                }
                let file = root.join(&change.path);
                let meta = file.symlink_metadata()?;
                if !meta.is_file() || file.canonicalize()? != file || meta.len() > 8 * 1024 * 1024 {
                    return Err(io::Error::other("未跟踪文件超出 8 MiB 或不是仓内普通文件"));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if meta.nlink() != 1 {
                        return Err(io::Error::other("文件有其他硬链接"));
                    }
                }
            }
            history::diff(root, change)
        })
    }
    /// 不把 Git 的失败解释为未合入。
    fn ancestor(&self, checkout: &CheckoutIdentity, base: &Oid, tip: &Oid) -> io::Result<bool> {
        self.with_checkout(checkout, |root| history::ancestor(root, base, tip))
    }
}
