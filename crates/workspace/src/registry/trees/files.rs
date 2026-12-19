//! 目标目录与逐文件初始化。不遍历旧树，也不把文件原文写入计划。

use super::*;
use gitspace_domain::{discovery::MANIFESTS, trees::folded};
use std::{fs, io::Write};

/// 每个父目录先验路径、同名异形项和嵌套仓，确认执行前绝不补目录。
pub(super) fn destination(root: &Path, relative: &Path, create: bool) -> io::Result<PathBuf> {
    if !relative.to_str().is_some_and(safe_relative) || root.canonicalize()? != root {
        return Err(io::Error::other("不安全的仓内路径"));
    }
    let result = root.join(relative);
    let mut here = root.to_path_buf();
    for part in relative.iter() {
        let name = part
            .to_str()
            .ok_or_else(|| io::Error::other("目标名称编码"))?;
        let key = folded(name);
        for item in fs::read_dir(&here)? {
            let actual = item?.file_name();
            if actual != part && actual.to_str().is_some_and(|n| folded(n) == key) {
                return Err(io::Error::other(
                    "路径与现有名称有大小写或 Unicode 归一化碰撞",
                ));
            }
        }
        here.push(part);
        let last = here == result;
        match here.symlink_metadata() {
            Ok(_) if last => return Err(io::Error::other("目标已存在，禁止覆盖")),
            Ok(m) if !m.is_dir() => return Err(io::Error::other("目标上级含链接或非目录")),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !create || last {
                    return Ok(result);
                }
                super::super::private_directory(&here)?;
            }
            Err(e) => return Err(e),
        }
        if here.canonicalize()? != here
            || !matches!(here.join(".git").symlink_metadata(),Err(e) if e.kind()==io::ErrorKind::NotFound)
        {
            return Err(io::Error::other("路径已重定向或经过其他仓"));
        }
    }
    Err(io::Error::other("缺少目标文件名"))
}

/// 来源必须是仓内单链接普通文件，中间目录不能越过嵌套仓。
fn read_seed(root: &Path, path: &Path) -> io::Result<Vec<u8>> {
    let file = root.join(path);
    if !path.to_str().is_some_and(safe_relative) || file.canonicalize()? != file {
        return Err(io::Error::other("白名单文件越过仓边界"));
    }
    for parent in file.ancestors().skip(1).take_while(|p| *p != root) {
        if !matches!(parent.join(".git").symlink_metadata(),Err(e) if e.kind()==io::ErrorKind::NotFound)
        {
            return Err(io::Error::other("白名单文件经过另一个 Git 仓"));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if file.symlink_metadata()?.nlink() != 1 {
            return Err(io::Error::other("白名单文件存在额外硬链接"));
        }
    }
    git::ignored(root, path)?;
    read_regular(&file, 4 * 1024 * 1024)
}

impl LocalWorkspace {
    /// 已复制文件按摘要比对，软链要求精确指向原文件，禁止把已有文件解释成初始化成功。
    pub(super) fn check_seed(
        &self,
        task: &Task,
        tree: Option<&Binding>,
        path: &Path,
        link: bool,
        done: bool,
    ) -> io::Result<(Fingerprint, Vec<u8>)> {
        let source = self.checkout_root(&task.primary)?;
        let bytes = read_seed(&source, path)?;
        if let Some(tree) = tree {
            let target = self.checkout_root(&tree.checkout)?;
            git::ignored(&target, path)?;
            if !done {
                destination(&target, path, false)?;
            } else if link {
                let file = target.join(path);
                let parent = file
                    .parent()
                    .ok_or_else(|| io::Error::other("缺少链接父目录"))?;
                if parent.canonicalize()? != parent || fs::read_link(file)? != source.join(path) {
                    return Err(io::Error::other("白名单软链目标已变化"));
                }
            } else if read_seed(&target, path)? != bytes {
                return Err(io::Error::other("已复制的文件发生变化，禁止覆盖"));
            }
        }
        Ok((Fingerprint::bytes(&bytes), bytes))
    }

    /// 复制原子发布且不覆盖。软链必须在独立的确认动作中明确列出。
    pub(super) fn copy_seed(
        &self,
        task: &Task,
        tree: &Binding,
        path: &Path,
        link: bool,
        digest: &Fingerprint,
    ) -> io::Result<()> {
        let (current, bytes) = self.check_seed(task, Some(tree), path, link, false)?;
        if current != *digest {
            return Err(io::Error::other("来源文件已变"));
        }
        let root = self.checkout_root(&tree.checkout)?;
        let file = destination(&root, path, true)?;
        if link {
            let source = self.checkout_root(&task.primary)?.join(path);
            #[cfg(unix)]
            std::os::unix::fs::symlink(source, &file)?;
            #[cfg(windows)]
            std::os::windows::fs::symlink_file(source, &file)?;
        } else {
            let dir = file.parent().ok_or_else(|| io::Error::other("缺少目录"))?;
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            temp.write_all(&bytes)?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(&file).map_err(|e| e.error)?;
        }
        if self.check_seed(task, Some(tree), path, link, true)?.0 != *digest {
            return Err(io::Error::other("白名单文件回读失败"));
        }
        Ok(())
    }
}

/// 初始化执行前核对工具清单、索引和全部 Git 可见变化的实际内容。
pub(super) fn command_input(root: &Path, git_dir: &Path) -> io::Result<Fingerprint> {
    let changes = gitspace_git::history::read_status(root, git_dir)?;
    let mut inputs = vec![];
    for name in MANIFESTS {
        let file = root.join(name);
        match file.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => {
                result?;
            }
        }
        inputs.push((
            PathBuf::from(name),
            Fingerprint::bytes(&read_regular(&file, 16 * 1024 * 1024)?),
        ));
    }
    let index = Fingerprint::bytes(&read_regular(&git_dir.join("index"), 64 * 1024 * 1024)?);
    for change in &changes.changes {
        let path = root.join(&change.path);
        if path.try_exists()? {
            if path.canonicalize()? != path {
                return Err(io::Error::other("变更经过链接，命令暂停"));
            }
            inputs.push((
                change.path.clone(),
                Fingerprint::bytes(&read_regular(&path, 16 * 1024 * 1024)?),
            ));
        }
    }
    Fingerprint::of(&(inputs, index, changes))
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 不创建任何 Git 工作树。仅在临时目录验证预览无写入、同名和父路径保护。
    #[test]
    fn target_does_not_follow_aliases() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let relative = Path::new("nested/task/repo");
        assert_eq!(destination(&root, relative, false)?, root.join(relative));
        assert!(!root.join("nested").exists());
        fs::create_dir(root.join("Nested"))?;
        assert!(destination(&root, relative, false).is_err());
        fs::create_dir(root.join("dir"))?;
        fs::write(root.join("dir/.git"), "marker")?;
        assert!(destination(&root, Path::new("dir/sub"), false).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&root, root.join("alias"))?;
            assert!(destination(&root, Path::new("alias/sub"), true).is_err());
            assert!(!root.join("sub").exists());
        }
        Ok(())
    }
}
