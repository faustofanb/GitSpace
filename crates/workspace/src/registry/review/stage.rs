//! 仅在 Git 自有索引锁下比较和交换文件，工作区与非选中条目保持原样。

use super::*;
use std::{fs::File, io::Write};

/// 锁只在持有者仍能证明文件身份时移除。
struct IndexLock {
    path: PathBuf,
    file: File,
    published: bool,
}

impl IndexLock {
    /// 与命令行 Git 使用同一个互斥文件，不重用遗留锁。
    fn acquire(dir: &Path) -> io::Result<Self> {
        let path = dir.join("index.lock");
        let mut options = File::options();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(&path)
            .map_err(|e| io::Error::new(e.kind(), "无法取得 Git 索引锁，请检查并发操作和权限"))?;
        Ok(Self {
            path,
            file,
            published: false,
        })
    }

    /// 不能把另一个工具重建的锁当作自己的临时文件。
    fn owns(&self) -> io::Result<bool> {
        let open = self.file.metadata()?;
        let disk = self.path.symlink_metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Ok(disk.is_file()
                && disk.dev() == open.dev()
                && disk.ino() == open.ino()
                && disk.nlink() == 1)
        }
        #[cfg(not(unix))]
        {
            Ok(disk.is_file() && open.created()? == disk.created()? && open.len() == disk.len())
        }
    }

    /// 使用已验证的候选索引在同目录原子发布。
    fn publish(mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        if !self.owns()? {
            return Err(io::Error::other("发布前索引锁已变化"));
        }
        self.file.write_all(bytes)?;
        self.file.sync_all()?;
        if !self.owns()? || read_regular(&self.path, 64 * 1024 * 1024)? != bytes {
            return Err(io::Error::other("新索引内容或锁不一致"));
        }
        fs::rename(&self.path, path)?;
        self.published = true;
        #[cfg(unix)]
        if let Some(dir) = path.parent() {
            File::open(dir)?.sync_all()?;
        }
        Ok(())
    }
}

impl Drop for IndexLock {
    /// 异常返回时只撤销本次新建的锁，外部锁不可触碰。
    fn drop(&mut self) {
        if !self.published && self.owns().unwrap_or(false) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl LocalWorkspace {
    /// 候选索引单独构造。比较原文件与批准版本两次，工作文件和原索引均不自动回滚。
    pub(super) fn stage_index(
        &self,
        tree: &Binding,
        stamp: &Stamp,
        changes: &[Change],
        selected: &Change,
        content: Option<&[u8]>,
    ) -> io::Result<Fingerprint> {
        self.publish_index(&tree.checkout, selected, content, None, || {
            let (now, files, op) = self.evidence(tree, &stamp.policy)?;
            if &now != stamp || files != changes || op.as_deref() != Some("索引被锁定") {
                return Err(io::Error::other(
                    "暂存前已有外部变化，原索引保留，请重新审阅",
                ));
            }
            Ok(())
        })
    }

    /// 主仓和任务树共用 Git 自身的索引锁与原子发布。调用方在锁内复验所属工作流的证据。
    pub(in crate::registry) fn publish_index(
        &self,
        checkout: &gitspace_domain::CheckoutIdentity,
        selected: &Change,
        content: Option<&[u8]>,
        restore: Option<Option<&Oid>>,
        check: impl Fn() -> io::Result<()>,
    ) -> io::Result<Fingerprint> {
        self.publish_index_with(checkout, check, |root, candidate| match restore {
            Some(head) => git::unstage(root, candidate, selected, head),
            None => git::stage(root, candidate, selected, content),
        })
    }

    /// 在 Git 索引锁下将已暂存修改文件替换为指定的部分取消暂存字节。
    pub(in crate::registry) fn publish_index_unstage_partial(
        &self,
        checkout: &gitspace_domain::CheckoutIdentity,
        selected: &Change,
        partial: &[u8],
        check: impl Fn() -> io::Result<()>,
    ) -> io::Result<Fingerprint> {
        self.publish_index_with(checkout, check, |root, candidate| {
            git::unstage_partial(root, candidate, selected, partial)
        })
    }

    /// 持锁复制当前索引到候选临时文件、应用变更并原子交换发布。
    fn publish_index_with(
        &self,
        checkout: &gitspace_domain::CheckoutIdentity,
        check: impl Fn() -> io::Result<()>,
        apply: impl FnOnce(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<Fingerprint> {
        let root = self.checkout_root(checkout)?;
        let dir = &checkout.git_dir;
        let original = dir.join("index");
        let lock = IndexLock::acquire(dir)?;
        let read_index = || match read_regular(&original, 64 * 1024 * 1024) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        };
        check()?;
        let before = read_index()?;
        let mut candidate = tempfile::NamedTempFile::new_in(dir)?;
        if let Some(bytes) = &before {
            candidate.write_all(bytes)?;
        } else {
            git::empty_index(&root, candidate.path())?;
        }
        // Git 原子替换的是候选路径。随后按路径重开，不能读回替换前的文件描述符。
        apply(&root, candidate.path())?;
        let proposed = read_regular(candidate.path(), 64 * 1024 * 1024)?;
        let entries = git::entries(&root, Some(candidate.path()))?;
        let expected =
            Fingerprint::of(&(Fingerprint::bytes(&proposed), Fingerprint::bytes(&entries)))?;
        check()?;
        if read_index()? != before || self.checkout_root(checkout)? != root {
            return Err(io::Error::other("暂存前索引或工作树身份已变"));
        }
        lock.publish(&original, &proposed)?;
        Ok(expected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 只操作独立临时文件，不接触 Git 仓。旧锁或中途被替换的锁一律保留。
    #[test]
    fn foreign_lock_survives_failed_publication() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("index.lock");
        let lock = IndexLock::acquire(tmp.path())?;
        assert!(IndexLock::acquire(tmp.path()).is_err());
        fs::remove_file(&path)?;
        fs::write(&path, b"foreign")?;
        assert!(
            lock.publish(&tmp.path().join("index"), b"candidate")
                .is_err()
        );
        assert_eq!(fs::read(path)?, b"foreign");
        Ok(())
    }

    /// 失败路径自动释放本次锁，成功时只替换同目录的目标。
    #[test]
    fn atomic_swap_releases_owned_lock() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let index = tmp.path().join("index");
        fs::write(&index, b"before")?;
        drop(IndexLock::acquire(tmp.path())?);
        assert_eq!(fs::read(&index)?, b"before");
        IndexLock::acquire(tmp.path())?.publish(&index, b"after")?;
        assert_eq!(fs::read(index)?, b"after");
        assert!(!tmp.path().join("index.lock").exists());
        Ok(())
    }
}
