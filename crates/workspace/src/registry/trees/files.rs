//! 目标目录与逐文件初始化。不遍历旧树，也不把文件原文写入计划。

use super::*;
use gitspace_application::policy::{PolicyStore, Source};
use gitspace_domain::{
    discovery::{Evidence, MANIFESTS},
    trees::{folded, seed_entries},
};
use serde::Serialize;
use std::{fs, io::Write};

/// 工作树初始化白名单文件（`init.copy` / `init.link`）的同步结果摘要。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct SeedSyncReport {
    /// 已从主检出复制至目标工作树的相对路径列表。
    pub copied: Vec<String>,
    /// 已在目标工作树创建并指向主检出的相对路径列表。
    pub linked: Vec<String>,
    /// 因目标工作树已存在而安全跳过（未覆盖）的相对路径列表。
    pub skipped_existing: Vec<String>,
    /// 单项未同步的告警说明（不阻断其余文件或已创建的工作树）。
    pub warnings: Vec<String>,
}

impl SeedSyncReport {
    /// 是否未产生任何同步操作、跳过或告警记录。
    pub fn is_empty(&self) -> bool {
        self.copied.is_empty()
            && self.linked.is_empty()
            && self.skipped_existing.is_empty()
            && self.warnings.is_empty()
    }

    /// 生成面向用户与操作回执的简洁中文摘要；全空时返回 `None`。
    pub fn summary(&self) -> Option<String> {
        let mut parts = Vec::new();
        if !self.copied.is_empty() {
            parts.push(format!(
                "已复制 {} 项（{}）",
                self.copied.len(),
                self.copied.join("、")
            ));
        }
        if !self.linked.is_empty() {
            parts.push(format!(
                "已软链 {} 项（{}）",
                self.linked.len(),
                self.linked.join("、")
            ));
        }
        if !self.skipped_existing.is_empty() {
            parts.push(format!(
                "已跳过已存在 {} 项（{}）",
                self.skipped_existing.len(),
                self.skipped_existing.join("、")
            ));
        }
        if !self.warnings.is_empty() {
            parts.push(format!(
                "未同步 {} 项（{}）",
                self.warnings.len(),
                self.warnings.join("；")
            ));
        }
        (!parts.is_empty()).then(|| parts.join("；"))
    }
}

/// 将主检出内符合安全与忽略校验的白名单文件同步至目标工作树，单项失败仅记录告警不中断其余项。
pub(crate) fn sync_seeds_between(
    source_root: &Path,
    target_root: &Path,
    entries: &[(PathBuf, bool)],
) -> SeedSyncReport {
    let mut report = SeedSyncReport::default();
    if entries.is_empty() {
        return report;
    }
    let source = match source_root.canonicalize() {
        Ok(p) => p,
        Err(e) => {
            report
                .warnings
                .push(format!("主检出目录解析失败，已跳过初始化文件同步：{e}"));
            return report;
        }
    };
    let target = match target_root.canonicalize() {
        Ok(p) => p,
        Err(e) => {
            report
                .warnings
                .push(format!("目标工作树目录解析失败，已跳过初始化文件同步：{e}"));
            return report;
        }
    };
    if source == target {
        return report;
    }
    for (rel, link) in entries {
        let label = rel.display().to_string();
        let src_path = source.join(rel);
        match src_path.symlink_metadata() {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                report
                    .warnings
                    .push(format!("{label}：主检出中不存在该文件，已跳过"));
                continue;
            }
            Err(e) => {
                report
                    .warnings
                    .push(format!("{label}：读取来源失败（{e}）"));
                continue;
            }
        }
        let bytes = match read_seed(&source, rel) {
            Ok(data) => data,
            Err(e) => {
                report.warnings.push(format!("{label}：{e}"));
                continue;
            }
        };
        if let Err(e) = git::ignored(&target, rel) {
            report
                .warnings
                .push(format!("{label}：目标工作树校验未通过（{e}）"));
            continue;
        }
        match inspect_destination(&target, rel, false) {
            Ok((_, true)) => {
                report.skipped_existing.push(label);
                continue;
            }
            Ok((_, false)) => {}
            Err(e) => {
                report
                    .warnings
                    .push(format!("{label}：目标路径检查未通过（{e}）"));
                continue;
            }
        }
        let file = match destination(&target, rel, true) {
            Ok(p) => p,
            Err(e) => {
                report
                    .warnings
                    .push(format!("{label}：创建目标目录失败（{e}）"));
                continue;
            }
        };
        if *link {
            let link_res = (|| -> io::Result<()> {
                #[cfg(unix)]
                std::os::unix::fs::symlink(&src_path, &file)?;
                #[cfg(windows)]
                std::os::windows::fs::symlink_file(&src_path, &file)?;
                if fs::read_link(&file)? != src_path {
                    return Err(io::Error::other("软链回读目标不一致"));
                }
                Ok(())
            })();
            match link_res {
                Ok(()) => report.linked.push(label),
                Err(e) => report
                    .warnings
                    .push(format!("{label}：创建软链失败（{e}）")),
            }
        } else {
            let copy_res = (|| -> io::Result<()> {
                let dir = file.parent().ok_or_else(|| io::Error::other("缺少目录"))?;
                let mut temp = tempfile::NamedTempFile::new_in(dir)?;
                temp.write_all(&bytes)?;
                temp.as_file().sync_all()?;
                temp.persist_noclobber(&file).map_err(|e| e.error)?;
                #[cfg(unix)]
                std::fs::File::open(dir)?.sync_all()?;
                Ok(())
            })();
            match copy_res {
                Ok(()) => report.copied.push(label),
                Err(e) => report.warnings.push(format!("{label}：复制失败（{e}）")),
            }
        }
    }
    report
}

/// 每个父目录先验路径、同名异形项和嵌套仓，确认执行前绝不补目录。
/// 返回 `(目标绝对路径, 目标末级路径是否已存在)`。
fn inspect_destination(root: &Path, relative: &Path, create: bool) -> io::Result<(PathBuf, bool)> {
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
            Ok(_) if last => return Ok((result, true)),
            Ok(m) if !m.is_dir() => return Err(io::Error::other("目标上级含链接或非目录")),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !create || last {
                    return Ok((result, false));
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

/// 每个父目录先验路径、同名异形项和嵌套仓；若目标已存在则拒绝覆盖。
pub(super) fn destination(root: &Path, relative: &Path, create: bool) -> io::Result<PathBuf> {
    let (path, exists) = inspect_destination(root, relative, create)?;
    if exists {
        return Err(io::Error::other(format!(
            "目标已存在，禁止覆盖（{}）",
            relative.display()
        )));
    }
    Ok(path)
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
    /// 从当前工作区已激活策略（叠加全局默认层）读取指定仓库的 `init.copy` / `init.link` 白名单。
    pub(crate) fn active_seed_entries(
        &self,
        co: &CheckoutIdentity,
    ) -> io::Result<(CheckoutIdentity, Vec<(PathBuf, bool)>)> {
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
        let inputs = self.registry.inputs(co.repo.workspace, Source::Active)?;
        let effective = inputs
            .active
            .resolve_with_global(
                Some(&inputs.global),
                primary_name,
                None,
                &Evidence::default(),
                &[],
            )
            .map_err(io::Error::other)?;
        let entries = seed_entries(&effective).map_err(io::Error::other)?;
        Ok((primary_co, entries))
    }

    /// 判断新建或迁移工作树时是否应自动同步 `init.copy` / `init.link` 白名单文件：
    /// 优先读取已激活策略 `worktree.auto_sync_init_files`，未配置时回退全局偏好 `app-prefs.json`。
    pub(crate) fn should_auto_sync_init_files(&self, co: &CheckoutIdentity) -> bool {
        if let Ok(entry) = self.catalog.find(co.repo.workspace)
            && let Ok(profile) = self.registry.read(entry)
            && let Some(primary_co) = profile.repositories.iter().find(|r| r.repo == co.repo)
            && let Some(primary_name) = primary_co.relative_path.to_str()
            && let Ok(inputs) = self.registry.inputs(co.repo.workspace, Source::Active)
            && let Ok(eff) = inputs.active.resolve_with_global(
                Some(&inputs.global),
                primary_name,
                None,
                &Evidence::default(),
                &[],
            )
            && let Some(explicit) = eff.auto_sync_init_files()
        {
            return explicit;
        }
        self.registry
            .load_app_prefs()
            .map(|p| p.git.auto_sync_init_files)
            .unwrap_or(true)
    }

    /// 为已有工作树安全补齐缺失的 `init.copy` / `init.link` 初始化文件（不覆盖已有目标）。
    pub fn sync_worktree_init_files(&self, co: &CheckoutIdentity) -> io::Result<SeedSyncReport> {
        if Some(co.repo.workspace) != self.catalog.active {
            return Err(io::Error::other("当前工作区与目标仓库不符"));
        }
        if co.git_dir == co.repo.common.path {
            return Err(io::Error::other("当前为主检出目录，无需同步初始化配置文件"));
        }
        let _repo = self.repo_lock(co)?;
        if self.registry.manual(co.repo.workspace)? {
            return Err(io::Error::other("本区人工验收保护中，已阻止同步初始化文件"));
        }
        let (primary_co, entries) = self.active_seed_entries(co)?;
        if entries.is_empty() {
            return Ok(SeedSyncReport::default());
        }
        let primary_root = self.checkout_root(&primary_co)?;
        let target_root = self.checkout_root(co)?;
        Ok(sync_seeds_between(&primary_root, &target_root, &entries))
    }

    /// 核对白名单初始化文件。
    /// - `done == true`：要求与主仓原文件一致或软链仍指向原文件，否则阻断。
    /// - `done == false`：目标不存在时返回 `Pending`；目标已存在且通过安全/忽略校验时返回 `Satisfied`（不覆盖）。
    pub(super) fn check_seed(
        &self,
        task: &Task,
        tree: Option<&Binding>,
        path: &Path,
        link: bool,
        done: bool,
    ) -> io::Result<(SeedCheck, Vec<u8>)> {
        let source = self.checkout_root(&task.primary)?;
        let bytes = read_seed(&source, path)?;
        let source_digest = Fingerprint::bytes(&bytes);
        let Some(tree) = tree else {
            return Ok((SeedCheck::Pending(source_digest), bytes));
        };
        let target = self.checkout_root(&tree.checkout)?;
        git::ignored(&target, path)?;
        if done {
            if link {
                let file = target.join(path);
                let parent = file
                    .parent()
                    .ok_or_else(|| io::Error::other("缺少链接父目录"))?;
                if parent.canonicalize()? != parent || fs::read_link(&file)? != source.join(path) {
                    return Err(io::Error::other(format!(
                        "白名单软链目标 {} 已变化",
                        path.display()
                    )));
                }
            } else if read_seed(&target, path)? != bytes {
                return Err(io::Error::other(format!(
                    "已复制的文件发生变化，禁止覆盖（{}）",
                    path.display()
                )));
            }
            return Ok((SeedCheck::Satisfied(source_digest), bytes));
        }
        let (file, exists) = inspect_destination(&target, path, false)?;
        if !exists {
            return Ok((SeedCheck::Pending(source_digest), bytes));
        }
        if link {
            let meta = file.symlink_metadata()?;
            if !meta.file_type().is_symlink() || fs::read_link(&file)? != source.join(path) {
                return Err(io::Error::other(format!(
                    "白名单软链目标 {} 已存在且未指向主仓原文件，禁止覆盖",
                    path.display()
                )));
            }
            Ok((SeedCheck::Satisfied(source_digest), bytes))
        } else {
            let existing = read_seed(&target, path).map_err(|e| {
                io::Error::other(format!(
                    "白名单目标 {} 已存在且不可复用，禁止覆盖：{e}",
                    path.display()
                ))
            })?;
            Ok((
                SeedCheck::Satisfied(Fingerprint::bytes(&existing)),
                existing,
            ))
        }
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
        let (check, bytes) = self.check_seed(task, Some(tree), path, link, false)?;
        let current = match check {
            SeedCheck::Pending(fp) => fp,
            SeedCheck::Satisfied(_) => {
                return Err(io::Error::other(format!(
                    "目标已存在，禁止覆盖（{}）",
                    path.display()
                )));
            }
        };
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
            #[cfg(unix)]
            std::fs::File::open(dir)?.sync_all()?;
        }
        if !matches!(
            self.check_seed(task, Some(tree), path, link, true)?.0,
            SeedCheck::Satisfied(ref fp) if fp == digest
        ) {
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
        // 已存在目标：`inspect_destination` 返回 exists=true，`destination` 拒绝覆盖并携带文件名。
        let existing_rel = Path::new("existing.local");
        fs::write(root.join(existing_rel), "keep-me")?;
        let (path, exists) = inspect_destination(&root, existing_rel, false)?;
        assert_eq!(path, root.join(existing_rel));
        assert!(exists);
        let err = destination(&root, existing_rel, false)
            .err()
            .ok_or_else(|| io::Error::other("预期已存在目标报错"))?;
        assert!(err.to_string().contains("目标已存在，禁止覆盖"));
        assert!(err.to_string().contains("existing.local"));
        assert_eq!(fs::read_to_string(root.join(existing_rel))?, "keep-me");
        Ok(())
    }

    /// 验证 `check_seed` 与 `copy_seed` 在无收据（`done=false`）时安全复用已存在的忽略文件/预期软链，
    /// 严格拒绝非法/未忽略/错误软链，且 `copy_seed` 绝不覆盖已有目标。
    #[test]
    fn check_seed_reuses_valid_existing_ignored_files_and_refuses_overwrite() -> io::Result<()> {
        use crate::{LocalRegistry, identity};
        use gitspace_application::{Catalog, Registration, WorkspaceRef};
        use gitspace_domain::{CheckoutIdentity, RepoKey, WorkspaceKey};
        use std::process::Command;

        let tmp = tempfile::tempdir()?;
        let ws_root = tmp.path().join("ws");
        let repo = ws_root.join("app");
        let wt = ws_root.join(".worktrees/task/app");
        fs::create_dir_all(&repo)?;
        fs::create_dir_all(wt.parent().ok_or_else(|| io::Error::other("no parent"))?)?;
        let git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
            let out = Command::new("git")
                .current_dir(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .output()?;
            if !out.status.success() {
                return Err(io::Error::other(format!(
                    "git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                )));
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };
        let _ = git(&repo, &["init", "-b", "main"])?;
        fs::write(
            repo.join(".gitignore"),
            ".env.local\n.link.local\n.badlink.local\n.dir.local\n",
        )?;
        fs::write(repo.join("README.md"), "ok\n")?;
        let _ = git(&repo, &["add", "."])?;
        let _ = git(&repo, &["commit", "-m", "init"])?;
        let base_oid = gitspace_domain::history::Oid::parse(&git(&repo, &["rev-parse", "HEAD"])?)
            .ok_or_else(|| io::Error::other("bad oid"))?;
        let _ = git(
            &repo,
            &[
                "worktree",
                "add",
                "--no-track",
                "-b",
                "task/seed-test",
                wt.to_str().ok_or_else(|| io::Error::other("non-utf8"))?,
                base_oid.as_str(),
            ],
        )?;

        fs::write(repo.join(".env.local"), "SRC=1\n")?;
        fs::write(repo.join(".link.local"), "LINK=1\n")?;
        fs::write(repo.join(".badlink.local"), "BADLINK=1\n")?;
        fs::write(repo.join(".dir.local"), "DIR=1\n")?;
        fs::write(repo.join("tracked.txt"), "TRACKED=1\n")?;
        let _ = git(&repo, &["add", "tracked.txt"])?;
        let _ = git(&repo, &["commit", "-m", "track"])?;

        let db = LocalRegistry::at(tmp.path().join("data"));
        db.initialize()?;
        let ws_id = identity(&ws_root)?;
        let common_id = identity(&repo.join(".git"))?;
        let ws_key = WorkspaceKey(Uuid::new_v4());
        let primary = CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: common_id.clone(),
            },
            relative_path: PathBuf::from("app"),
            git_dir: common_id.path,
        };
        let entry = WorkspaceRef {
            key: ws_key,
            root: ws_id,
            version: Uuid::new_v4(),
        };
        let catalog = Catalog {
            active: Some(ws_key),
            workspaces: vec![entry.clone()],
        };
        let profile = Registration {
            workspace: entry,
            repositories: vec![primary.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;

        let wt_canon = wt.canonicalize()?;
        let (_, wt_git_dir) = gitspace_git::inspect_linked(&wt_canon)?;
        let wt_co = CheckoutIdentity {
            repo: primary.repo.clone(),
            git_dir: wt_git_dir.clone(),
            relative_path: PathBuf::from(".worktrees/task/app"),
        };
        let task = Task {
            key: gitspace_domain::documents::DocKey {
                workspace: ws_key,
                id: "REQ-SEED".into(),
            },
            opened: Uuid::new_v4(),
            round: 1,
            primary: primary.clone(),
        };
        let receipt_id = Uuid::new_v4();
        let binding = Binding {
            owner: Some(task.clone()),
            checkout: wt_co,
            location: identity(&wt_canon)?,
            control: identity(&wt_git_dir)?,
            branch: "task/seed-test".into(),
            base: base_oid.clone(),
            receipt: receipt_id,
            claimed: false,
        };
        let lw = LocalWorkspace::new(db.clone(), catalog);
        let journal = gitspace_application::trees::Journal {
            bindings: vec![binding.clone()],
            steps: vec![gitspace_application::trees::Receipt {
                operation: receipt_id,
                task: Fingerprint::of(&task)?,
                plan: Fingerprint::bytes(b"p"),
                step: "create".into(),
                signature: Fingerprint::of(&gitspace_application::trees::Step::Create)?,
                state: gitspace_application::trees::ResultState::Verified,
                at: std::time::SystemTime::now(),
                after: Some(base_oid),
            }],
        };
        let tree_file = db
            .folder(ws_key)
            .join(format!("trees-{}.json", Fingerprint::of(&primary.repo)?.0));
        super::super::write_json(&tree_file, &journal, true)?;

        // 1. 目标已存在自定义忽略文件 → 返回 Satisfied 且内容不被覆盖；copy_seed 拒绝覆盖。
        fs::write(wt_canon.join(".env.local"), "CUSTOM=2\n")?;
        let (check, _) =
            lw.check_seed(&task, Some(&binding), Path::new(".env.local"), false, false)?;
        assert_eq!(
            check,
            SeedCheck::Satisfied(Fingerprint::bytes(b"CUSTOM=2\n"))
        );
        assert!(
            lw.copy_seed(
                &task,
                &binding,
                Path::new(".env.local"),
                false,
                &Fingerprint::bytes(b"SRC=1\n"),
            )
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(wt_canon.join(".env.local"))?,
            "CUSTOM=2\n"
        );

        // 2. init.copy 下目标是目录、软链或已跟踪文件均拒绝。
        fs::create_dir(wt_canon.join(".dir.local"))?;
        assert!(
            lw.check_seed(&task, Some(&binding), Path::new(".dir.local"), false, false)
                .is_err()
        );
        assert!(
            lw.check_seed(
                &task,
                Some(&binding),
                Path::new("tracked.txt"),
                false,
                false
            )
            .is_err()
        );
        #[cfg(unix)]
        {
            let repo_canon = repo.canonicalize()?;
            std::os::unix::fs::symlink(
                repo_canon.join(".link.local"),
                wt_canon.join(".link.local"),
            )?;
            let (link_ok, _) =
                lw.check_seed(&task, Some(&binding), Path::new(".link.local"), true, false)?;
            assert_eq!(
                link_ok,
                SeedCheck::Satisfied(Fingerprint::bytes(b"LINK=1\n"))
            );
            // init.copy 不接受软链
            assert!(
                lw.check_seed(
                    &task,
                    Some(&binding),
                    Path::new(".link.local"),
                    false,
                    false
                )
                .is_err()
            );
            // init.link 下指向错误目标的软链拒绝
            let other = tmp.path().join("other");
            fs::write(&other, "OTHER=1\n")?;
            std::os::unix::fs::symlink(&other, wt_canon.join(".badlink.local"))?;
            assert!(
                lw.check_seed(
                    &task,
                    Some(&binding),
                    Path::new(".badlink.local"),
                    true,
                    false,
                )
                .is_err()
            );
        }
        Ok(())
    }

    /// 验证 `sync_seeds_between` 与 `sync_worktree_init_files` 支持嵌套目录复制、软链、
    /// 已存在文件跳过不覆盖、异常项仅告警不阻断其余项，并拒绝在主检出执行补齐。
    #[test]
    fn sync_seeds_between_copies_links_skips_existing_and_warns_safely() -> io::Result<()> {
        use crate::{LocalRegistry, identity};
        use gitspace_application::{Catalog, Registration, WorkspaceRef};
        use gitspace_domain::{CheckoutIdentity, RepoKey, WorkspaceKey};
        use std::process::Command;

        let tmp = tempfile::tempdir()?;
        let ws_root = tmp.path().join("ws");
        let repo = ws_root.join("web");
        let wt = ws_root.join(".worktrees/task/web");
        fs::create_dir_all(repo.join("apps/web"))?;
        fs::create_dir_all(wt.parent().ok_or_else(|| io::Error::other("no parent"))?)?;
        let git = |cwd: &Path, args: &[&str]| -> io::Result<String> {
            let out = Command::new("git")
                .current_dir(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .output()?;
            if !out.status.success() {
                return Err(io::Error::other(format!(
                    "git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                )));
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };
        let _ = git(&repo, &["init", "-b", "main"])?;
        fs::write(
            repo.join(".gitignore"),
            "apps/web/.env.development\n.existing.local\n.link.local\n.missing.local\n.srclink.local\n",
        )?;
        fs::write(repo.join("tracked.txt"), "TRACKED=1\n")?;
        let _ = git(&repo, &["add", "."])?;
        let _ = git(&repo, &["commit", "-m", "init"])?;
        let base_oid = git(&repo, &["rev-parse", "HEAD"])?;
        let _ = git(
            &repo,
            &[
                "worktree",
                "add",
                "--no-track",
                "-b",
                "task/sync-seed-test",
                wt.to_str().ok_or_else(|| io::Error::other("non-utf8"))?,
                &base_oid,
            ],
        )?;

        fs::write(repo.join("apps/web/.env.development"), "API=main\n")?;
        fs::write(repo.join(".existing.local"), "SRC=1\n")?;
        fs::write(repo.join(".link.local"), "LINK=1\n")?;
        fs::write(wt.join(".existing.local"), "KEEP=2\n")?;
        #[cfg(unix)]
        {
            let outside = tmp.path().join("outside.env");
            fs::write(&outside, "OUT=1\n")?;
            std::os::unix::fs::symlink(&outside, repo.join(".srclink.local"))?;
        }

        let mut entries = vec![
            (PathBuf::from("apps/web/.env.development"), false),
            (PathBuf::from(".existing.local"), false),
            (PathBuf::from(".missing.local"), false),
            (PathBuf::from("tracked.txt"), false),
        ];
        #[cfg(unix)]
        {
            entries.push((PathBuf::from(".link.local"), true));
            entries.push((PathBuf::from(".srclink.local"), false));
        }
        let report = sync_seeds_between(&repo, &wt, &entries);
        assert_eq!(report.copied, vec!["apps/web/.env.development"]);
        assert_eq!(report.skipped_existing, vec![".existing.local"]);
        assert_eq!(
            fs::read_to_string(wt.join("apps/web/.env.development"))?,
            "API=main\n"
        );
        assert_eq!(fs::read_to_string(wt.join(".existing.local"))?, "KEEP=2\n");
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains(".missing.local") && w.contains("不存在"))
        );
        assert!(report.warnings.iter().any(|w| w.contains("tracked.txt")));
        #[cfg(unix)]
        {
            assert_eq!(report.linked, vec![".link.local"]);
            assert_eq!(
                fs::read_link(wt.join(".link.local"))?,
                repo.canonicalize()?.join(".link.local")
            );
            assert!(report.warnings.iter().any(|w| w.contains(".srclink.local")));
        }
        assert!(report.summary().is_some());

        // 通过 `sync_worktree_init_files` 补齐已有工作树，并拒绝主检出调用。
        let db = LocalRegistry::at(tmp.path().join("data"));
        db.initialize()?;
        let ws_id = identity(&ws_root)?;
        let common_id = identity(&repo.join(".git"))?;
        let ws_key = WorkspaceKey(Uuid::new_v4());
        let primary = CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: common_id.clone(),
            },
            relative_path: PathBuf::from("web"),
            git_dir: common_id.path,
        };
        let entry = WorkspaceRef {
            key: ws_key,
            root: ws_id,
            version: Uuid::new_v4(),
        };
        let catalog = Catalog {
            active: Some(ws_key),
            workspaces: vec![entry.clone()],
        };
        let profile = Registration {
            workspace: entry,
            repositories: vec![primary.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;
        fs::write(
            db.folder(ws_key).join("policy.json"),
            r#"{"schema_version":1,"repositories":{"web":{"init.copy":{"set":["apps/web/.env.development"]}}}}"#,
        )?;
        let lw = LocalWorkspace::new(db.clone(), catalog);
        let pol_plan = gitspace_application::policy::preview_policy(
            &db,
            &lw,
            &db.load()?,
            gitspace_application::policy::Source::Draft,
        )?;
        gitspace_application::policy::confirm_policy(&db, &lw, pol_plan)?;
        assert!(lw.sync_worktree_init_files(&primary).is_err());

        fs::remove_file(wt.join("apps/web/.env.development"))?;
        let wt_canon = wt.canonicalize()?;
        let (_, wt_git_dir) = gitspace_git::inspect_linked(&wt_canon)?;
        let wt_co = CheckoutIdentity {
            repo: primary.repo.clone(),
            relative_path: PathBuf::from(".worktrees/task/web"),
            git_dir: wt_git_dir,
        };
        let synced = lw.sync_worktree_init_files(&wt_co)?;
        assert_eq!(synced.copied, vec!["apps/web/.env.development"]);
        assert_eq!(
            fs::read_to_string(wt_canon.join("apps/web/.env.development"))?,
            "API=main\n"
        );
        Ok(())
    }

    /// 验证迁移未提交变更至新工作树时：普通模式自动复制 `init.copy` 文件，
    /// 纯净 Git 模式跳过策略不复制初始化白名单文件。
    #[test]
    fn migrate_dirty_to_worktree_syncs_init_files_only_outside_pure_git() -> io::Result<()> {
        use crate::{LocalRegistry, identity};
        use gitspace_application::{Catalog, Registration, WorkspaceRef};
        use gitspace_domain::{CheckoutIdentity, RepoKey, WorkspaceKey};
        use std::process::Command;

        let tmp = tempfile::tempdir()?;
        let ws_root = tmp.path().join("ws");
        let repo = ws_root.join("web");
        fs::create_dir_all(repo.join("apps/web"))?;
        let git = |cwd: &Path, args: &[&str]| -> io::Result<()> {
            let out = Command::new("git")
                .current_dir(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .output()?;
            if !out.status.success() {
                return Err(io::Error::other(format!(
                    "git {args:?} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                )));
            }
            Ok(())
        };
        git(&repo, &["init", "-b", "main"])?;
        fs::write(repo.join(".gitignore"), "apps/web/.env.development\n")?;
        fs::write(repo.join("README.md"), "base\n")?;
        git(&repo, &["add", "."])?;
        git(&repo, &["commit", "-m", "init"])?;
        fs::write(repo.join("apps/web/.env.development"), "API=migrate\n")?;

        let db = LocalRegistry::at(tmp.path().join("data"));
        db.initialize()?;
        let ws_id = identity(&ws_root)?;
        let common_id = identity(&repo.join(".git"))?;
        let ws_key = WorkspaceKey(Uuid::new_v4());
        let primary = CheckoutIdentity {
            repo: RepoKey {
                workspace: ws_key,
                common: common_id.clone(),
            },
            relative_path: PathBuf::from("web"),
            git_dir: common_id.path,
        };
        let entry = WorkspaceRef {
            key: ws_key,
            root: ws_id,
            version: Uuid::new_v4(),
        };
        let catalog = Catalog {
            active: Some(ws_key),
            workspaces: vec![entry.clone()],
        };
        let profile = Registration {
            workspace: entry,
            repositories: vec![primary.clone()],
        };
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;
        fs::write(
            db.folder(ws_key).join("policy.json"),
            r#"{"schema_version":1,"repositories":{"web":{"init.copy":{"set":["apps/web/.env.development"]}}}}"#,
        )?;
        let lw = LocalWorkspace::new(db.clone(), catalog);
        let pol_plan = gitspace_application::policy::preview_policy(
            &db,
            &lw,
            &db.load()?,
            gitspace_application::policy::Source::Draft,
        )?;
        gitspace_application::policy::confirm_policy(&db, &lw, pol_plan)?;

        // 1. 普通模式迁移：应自动复制 init.copy 白名单文件。
        fs::write(repo.join("README.md"), "dirty-normal\n")?;
        let normal_rel = Path::new(".worktrees/mig-normal/web");
        let normal =
            lw.migrate_dirty_to_worktree_with_mode(&primary, "feat/mig-normal", normal_rel, false)?;
        assert!(normal.popped_cleanly);
        assert!(normal.message.contains("apps/web/.env.development"));
        assert_eq!(
            fs::read_to_string(ws_root.join(normal_rel).join("apps/web/.env.development"))?,
            "API=migrate\n"
        );

        // 2. 纯净 Git 模式迁移：跳过策略，不自动复制 init.copy 文件。
        fs::write(repo.join("README.md"), "dirty-pure\n")?;
        let pure_rel = Path::new(".worktrees/mig-pure/web");
        let pure =
            lw.migrate_dirty_to_worktree_with_mode(&primary, "feat/mig-pure", pure_rel, true)?;
        assert!(pure.popped_cleanly);
        assert!(
            !ws_root
                .join(pure_rel)
                .join("apps/web/.env.development")
                .exists()
        );
        Ok(())
    }
}
