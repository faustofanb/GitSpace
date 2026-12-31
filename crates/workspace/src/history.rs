//! 在现有登记和物理身份上实现单仓查询。所有输入先核实工作区，再限定目录和版本。

use crate::{LocalWorkspace, identity};
use gitspace_application::{Registry, history::HistoryReader};
use gitspace_domain::{CheckoutIdentity, history::*};
use gitspace_git::history;
use std::{
    io,
    path::{Path, PathBuf},
};

/// 供 CI/CD 与运维命令选取的检出项（主检出或有效关联工作树）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckoutOption {
    /// 面向界面展示的简短标签。
    pub label: String,
    /// 检出目录绝对路径。
    pub path: PathBuf,
    /// 当前分支名或游离提交简称。
    pub branch: String,
    /// 是否为主检出目录。
    pub is_primary: bool,
    /// 是否为模板工作树（匹配 `.templates` 目录段或策略配置的 `template.path`）。
    pub is_template: bool,
}

/// 根据生效的 `checkout.default` 规则从检出列表选取默认索引（失效时安全回退主检出 `0`）。
pub fn pick_default_checkout(
    primary: &Path,
    ws_root: Option<&Path>,
    options: &[CheckoutOption],
    configured: Option<&str>,
) -> usize {
    let Some(rule) = configured.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    if rule == "primary" {
        return options.iter().position(|o| o.is_primary).unwrap_or(0);
    }
    if rule == "template" {
        return options
            .iter()
            .position(|o| o.is_template)
            .or_else(|| options.iter().position(|o| o.is_primary))
            .unwrap_or(0);
    }
    let norm_rule = rule.replace('\\', "/").trim_matches('/').to_owned();
    let expected_abs = ws_root
        .map(|wr| wr.join(&norm_rule))
        .unwrap_or_else(|| primary.join(&norm_rule));
    let expected_canon = expected_abs.canonicalize().ok();
    options
        .iter()
        .position(|o| {
            let rel = ws_root
                .and_then(|wr| o.path.strip_prefix(wr).ok())
                .map(|p| p.display().to_string().replace('\\', "/"));
            rel.as_deref() == Some(norm_rule.as_str())
                || o.path == expected_abs
                || (expected_canon.is_some() && o.path.canonicalize().ok() == expected_canon)
        })
        .unwrap_or(0)
}

/// 判断给定检出相对路径是否属于模板目录（兼容 `.templates` 段及策略显式配置的 `template.path`）。
fn is_template_worktree_path(
    wt_path: &Path,
    ws_root: Option<&Path>,
    configured_tpl_path: Option<&str>,
) -> bool {
    let rel_path = ws_root
        .and_then(|wr| wt_path.strip_prefix(wr).ok())
        .unwrap_or(wt_path);
    if rel_path.components().any(|c| c.as_os_str() == ".templates") {
        return true;
    }
    if let Some(tpl) = configured_tpl_path.map(str::trim).filter(|s| !s.is_empty()) {
        let norm_tpl = tpl.replace('\\', "/").trim_matches('/').to_owned();
        if rel_path.display().to_string().replace('\\', "/") == norm_tpl {
            return true;
        }
        if let Some(wr) = ws_root {
            let expected = wr.join(&norm_tpl);
            if wt_path == expected
                || expected
                    .canonicalize()
                    .ok()
                    .is_some_and(|c| wt_path.canonicalize().ok().as_ref() == Some(&c))
            {
                return true;
            }
        }
    }
    false
}

/// 读取普通小文本文件（拒绝符号链接且上限 8 KiB），用于安全校验 Git `gitdir` 双向指针。
fn read_small_regular_text(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 8192 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    String::from_utf8(bytes).ok()
}

/// 判断两路径是否指向同一目录（优先直接比较，回退 `canonicalize` 后比较）。
fn same_physical_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    matches!((a.canonicalize(), b.canonicalize()), (Ok(ac), Ok(bc)) if ac == bc)
}

/// 判断 `path` 是否位于 `dir` 之下（兼容直接前缀与 `canonicalize` 后前缀）。
fn path_starts_with_dir(path: &Path, dir: &Path) -> bool {
    if path.starts_with(dir) {
        return true;
    }
    matches!((path.canonicalize(), dir.canonicalize()), (Ok(pc), Ok(dc)) if pc.starts_with(&dc))
}

/// 将绝对目录转换为相对工作区根的规范路径（根本身规范化为 `.`）。
fn strip_workspace_relative(ws_root: &Path, abs_dir: &Path) -> PathBuf {
    let stripped = ws_root
        .canonicalize()
        .ok()
        .and_then(|canon| abs_dir.strip_prefix(&canon).ok().map(Path::to_path_buf))
        .or_else(|| abs_dir.strip_prefix(ws_root).ok().map(Path::to_path_buf));
    match stripped {
        Some(rel) if rel.as_os_str().is_empty() => PathBuf::from("."),
        Some(rel) => rel,
        None => abs_dir.to_path_buf(),
    }
}

/// 对不存在的离线路径做词法归一化（仅折叠 `.` 与可回退的 `..`）。
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 从关联工作树的 `<git_dir>/gitdir` 指针解析真实工作树目录及双向指针核验状态。
/// 返回 `Some((dir, true))` 表示目录在线且双向指针已核实；`Some((dir, false))` 表示指针解析成功但目录离线。
fn resolve_linked_worktree_dir_from_git_dir(
    checkout: &CheckoutIdentity,
) -> Option<(PathBuf, bool)> {
    let worktrees_dir = checkout.repo.common.path.join("worktrees");
    if !path_starts_with_dir(&checkout.git_dir, &worktrees_dir) {
        return None;
    }
    let raw = read_small_regular_text(&checkout.git_dir.join("gitdir"))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let dot_git = checkout.git_dir.join(trimmed);
    if dot_git.file_name() != Some(std::ffi::OsStr::new(".git")) {
        return None;
    }
    let wt_dir = dot_git.parent()?.to_path_buf();
    if wt_dir.is_dir() {
        let marker = read_small_regular_text(&wt_dir.join(".git"))?;
        let ptr = marker
            .trim_end_matches(['\r', '\n'])
            .strip_prefix("gitdir: ")?
            .trim();
        if ptr.is_empty() {
            return None;
        }
        let back = wt_dir.join(ptr);
        if same_physical_dir(&back, &checkout.git_dir) {
            return Some((wt_dir.canonicalize().unwrap_or(wt_dir), true));
        }
        return None;
    }
    Some((normalize_lexical(&wt_dir), false))
}

/// 解析检出对象的真实磁盘绝对目录（统一覆盖主仓、受管工作树、外部手动工作树及 `git worktree move` 迁移场景）。
///
/// 关联工作树优先从 `<git_dir>/gitdir` 双向指针核实真实位置，避免依赖可能陈旧或被误拼为
/// `<repo>/<worktree_rel>` 复合键的 `checkout.relative_path`。
pub fn resolve_checkout_dir(ws_root: &Path, checkout: &CheckoutIdentity) -> PathBuf {
    if checkout.git_dir == checkout.repo.common.path {
        if checkout.relative_path.as_os_str().is_empty() || checkout.relative_path == Path::new(".")
        {
            return ws_root.to_path_buf();
        }
        return ws_root.join(&checkout.relative_path);
    }
    let from_git_dir = resolve_linked_worktree_dir_from_git_dir(checkout);
    if let Some((dir, true)) = &from_git_dir {
        return dir.clone();
    }
    let direct = ws_root.join(&checkout.relative_path);
    if direct.is_dir() {
        return direct;
    }
    // 兼容历史或复合键 `<repo>/<worktree_rel>`：从主仓 common dir 推导主仓前缀并剥离后复核 `.git` 指针。
    if let Some(primary_dir) = checkout.repo.common.path.parent() {
        let primary_rel = strip_workspace_relative(ws_root, primary_dir);
        if !primary_rel.as_os_str().is_empty()
            && primary_rel != Path::new(".")
            && let Ok(stripped) = checkout.relative_path.strip_prefix(&primary_rel)
            && !stripped.as_os_str().is_empty()
        {
            let candidate = ws_root.join(stripped);
            if candidate.is_dir()
                && let Some(marker) = read_small_regular_text(&candidate.join(".git"))
                && let Some(ptr) = marker
                    .trim_end_matches(['\r', '\n'])
                    .strip_prefix("gitdir: ")
                    .map(str::trim)
                && !ptr.is_empty()
            {
                let ptr_path = candidate.join(ptr);
                let worktrees_dir = checkout.repo.common.path.join("worktrees");
                if same_physical_dir(&ptr_path, &checkout.git_dir)
                    || path_starts_with_dir(&ptr_path, &worktrees_dir)
                {
                    return candidate.canonicalize().unwrap_or(candidate);
                }
            }
        }
    }
    if let Some((offline_dir, false)) = from_git_dir {
        return offline_dir;
    }
    direct
}

/// 判断引用全名是否命中排除规则集合（精确匹配或以 `/` 结尾的目录前缀匹配）。
pub fn ref_matches_exclusion(
    ref_name: &str,
    excluded: &std::collections::BTreeSet<String>,
) -> bool {
    if excluded.contains(ref_name) {
        return true;
    }
    excluded
        .iter()
        .any(|rule| rule.ends_with('/') && ref_name.starts_with(rule.as_str()))
}

impl LocalWorkspace {
    /// 单仓原始比较与 Git 补丁共用未跟踪文件的读取上限和路径规则。
    pub(crate) fn check_preview_path(root: &Path, change: &Change) -> io::Result<()> {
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
        Ok(())
    }

    /// 核验目标工作区自身登记身份未变（无关工作区增删或激活变化不触发误报）。
    pub(crate) fn workspace_authorized(
        &self,
        key: gitspace_domain::WorkspaceKey,
    ) -> io::Result<bool> {
        let live = self.registry.load()?;
        if !live.same_workspace_entry(&self.catalog, key) {
            return Ok(false);
        }
        Ok(match &self.registry.pinned {
            Some(pinned) => {
                pinned.key == key && self.catalog.find(key).is_ok_and(|entry| entry == pinned)
            }
            None => self.catalog.active == Some(key),
        })
    }

    /// 查询不得接受单纯的路径字符串、旧工作区的选择或被替换的 .git 目录。
    pub(crate) fn checkout_root(&self, checkout: &CheckoutIdentity) -> io::Result<PathBuf> {
        self.check_cancelled()?;
        let key = checkout.repo.workspace;
        if !self.workspace_authorized(key)? {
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
            if let Ok(root) = self.bound_root(primary, checkout) {
                return Ok(root);
            }
            return self.linked_worktree_root(primary, checkout);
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

    /// 列出指定仓库的主检出及全部有效工作树（模板工作树标记并紧随主检出排列）。
    pub fn repo_checkouts(&self, co: &CheckoutIdentity) -> io::Result<Vec<(String, PathBuf)>> {
        self.repo_checkouts_with_template(co, None)
    }

    /// 列出指定仓库检出列表，同时识别策略配置的自定义 `template.path`。
    pub fn repo_checkouts_with_template(
        &self,
        co: &CheckoutIdentity,
        template_path: Option<&str>,
    ) -> io::Result<Vec<(String, PathBuf)>> {
        let opts = self.repo_checkout_options_with_template(co, template_path)?;
        Ok(opts.into_iter().map(|o| (o.label, o.path)).collect())
    }

    /// 列出指定仓库的主检出及全部有效关联工作树（带分支名、主检出与模板标记；模板工作树紧随主检出）。
    pub fn repo_checkout_options(&self, co: &CheckoutIdentity) -> io::Result<Vec<CheckoutOption>> {
        self.repo_checkout_options_with_template(co, None)
    }

    /// 列出指定仓库检出选项，同时将匹配 `template_path` 的工作树标记为模板环境并过滤 `prunable` 异常工作树。
    pub fn repo_checkout_options_with_template(
        &self,
        co: &CheckoutIdentity,
        template_path: Option<&str>,
    ) -> io::Result<Vec<CheckoutOption>> {
        self.check_cancelled()?;
        let root = self.checkout_root(co)?;
        let ws_root = self
            .catalog
            .find(co.repo.workspace)
            .ok()
            .map(|w| w.root.path.clone());
        let branch_name = |h: &gitspace_domain::Head| match h {
            gitspace_domain::Head::Branch(name) => name.clone(),
            gitspace_domain::Head::Detached(oid) => format!("游离 {}", &oid[..oid.len().min(8)]),
        };
        let snap = match gitspace_git::list_worktrees_cancellable(&root, Some(&self.cancel)) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
            Err(_) => {
                return Ok(vec![CheckoutOption {
                    label: co.relative_path.display().to_string(),
                    path: root,
                    branch: "未知引用".into(),
                    is_primary: true,
                    is_template: false,
                }]);
            }
        };
        let primary_branch = branch_name(&snap.head);
        let mut out = vec![CheckoutOption {
            label: format!("主检出 · {primary_branch}"),
            path: snap.main,
            branch: primary_branch,
            is_primary: true,
            is_template: false,
        }];
        let mut templates = Vec::new();
        let mut others = Vec::new();
        for wt in snap.occupied {
            if wt.prunable {
                continue;
            }
            let br = wt
                .head
                .as_ref()
                .map(branch_name)
                .unwrap_or_else(|| "未知引用".into());
            let is_tpl = is_template_worktree_path(&wt.path, ws_root.as_deref(), template_path);
            let opt = CheckoutOption {
                label: if is_tpl {
                    format!("模板工作树 · {br}")
                } else {
                    format!("工作树 · {br}")
                },
                path: wt.path,
                branch: br,
                is_primary: false,
                is_template: is_tpl,
            };
            if is_tpl {
                templates.push(opt);
            } else {
                others.push(opt);
            }
        }
        out.extend(templates);
        out.extend(others);
        Ok(out)
    }

    /// 读取指定已登记仓库的本地分支清单（`refs/heads/*`）。
    pub fn repo_local_branches(&self, co: &CheckoutIdentity) -> io::Result<Vec<String>> {
        self.check_cancelled()?;
        let root = self.checkout_root(co)?;
        gitspace_git::local_branches_cancellable(&root, Some(&self.cancel))
    }

    /// 将保存的引用全名列表解析为当前最新的 `(引用全名, OID)` 列表（自动忽略已删除引用）。
    pub fn resolve_ref_anchors(
        &self,
        co: &CheckoutIdentity,
        names: &[String],
    ) -> io::Result<Vec<(String, Oid)>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        self.with_checkout(co, |root| {
            let map = history::current_ref_oids_cancellable(root, &co.git_dir, Some(&self.cancel))?;
            let mut out = Vec::new();
            let mut seen = std::collections::BTreeSet::new();
            for name in names {
                if seen.insert(name.clone())
                    && let Some(oid) = map.get(name)
                {
                    out.push((name.clone(), oid.clone()));
                }
            }
            Ok(out)
        })
    }

    /// 读取当前全部 `refs/*` 引用并排除黑名单规则（精确引用名或以 `/` 结尾的目录前缀），
    /// 返回 `(保留引用, 是否实际排除了至少一条现有引用)`。
    pub fn resolve_all_refs_excluding(
        &self,
        co: &CheckoutIdentity,
        excluded: &std::collections::BTreeSet<String>,
    ) -> io::Result<(Vec<(String, Oid)>, bool)> {
        self.with_checkout(co, |root| {
            let map = history::current_ref_oids_cancellable(root, &co.git_dir, Some(&self.cancel))?;
            let mut kept = Vec::new();
            let mut actually_excluded = false;
            for (name, oid) in map {
                if !name.starts_with("refs/") {
                    continue;
                }
                if ref_matches_exclusion(&name, excluded) {
                    actually_excluded = true;
                } else {
                    kept.push((name, oid));
                }
            }
            Ok((kept, actually_excluded))
        })
    }

    /// 按已载入的完整对象分批查询，避免超出命令行长度，切区和文件身份变化会使结果失效。
    pub fn search_history(
        &self,
        h: &History,
        mode: HistorySearch,
        term: &str,
    ) -> io::Result<std::collections::BTreeSet<Oid>> {
        self.with_checkout(&h.checkout, |root| {
            let mut matches = std::collections::BTreeSet::new();
            for batch in h.commits.chunks(200) {
                self.check_cancelled()?;
                matches.extend(history::search_loaded_cancellable(
                    root,
                    batch,
                    mode,
                    term,
                    Some(&self.cancel),
                )?);
            }
            Ok(matches)
        })
    }

    /// 在当前检出全仓范围内按条件只读检索历史提交（突破已加载分页窗口，支持取消与超时）。
    pub fn search_full_history(
        &self,
        co: &CheckoutIdentity,
        tips: &[Oid],
        mode: gitspace_domain::history::FullHistorySearch,
        term: &str,
        limit: usize,
    ) -> io::Result<(Vec<Commit>, bool)> {
        self.with_checkout(co, |root| {
            history::search_full_cancellable(root, tips, mode, term, limit, Some(&self.cancel))
        })
    }

    /// 读取已提交、工作区、冲突或暂存区文件的逐行来源（仅未跟踪文件无历史来源）。
    pub fn line_origins(&self, h: &History, file: &Change) -> io::Result<Vec<LineOrigin>> {
        match &file.side {
            Side::Commit { oid, .. } => {
                Self::check_version(h, oid)?;
                self.with_checkout(&h.checkout, |root| {
                    history::origins_cancellable(root, oid, &file.path, Some(&self.cancel))
                })
            }
            Side::Working | Side::Conflict => self.with_checkout(&h.checkout, |root| {
                history::origins_working_cancellable(root, &file.path, Some(&self.cancel))
            }),
            Side::Index => self.with_checkout(&h.checkout, |root| {
                history::origins_index_cancellable(root, &file.path, Some(&self.cancel))
            }),
            Side::New => Err(io::Error::other("未跟踪文件尚无 Git 历史来源")),
            Side::TreeToWorking { .. } => Err(io::Error::other("检查点差异暂不支持逐行历史来源")),
        }
    }

    /// 读取「仓库文件」视图中当前检出或指定提交下文件的逐行来源。
    pub fn file_origins(
        &self,
        checkout: &CheckoutIdentity,
        oid: Option<&Oid>,
        path: &Path,
    ) -> io::Result<Vec<LineOrigin>> {
        self.with_checkout(checkout, |root| match oid {
            Some(id) => history::origins_cancellable(root, id, path, Some(&self.cancel)),
            None => history::origins_working_cancellable(root, path, Some(&self.cancel)),
        })
    }

    /// 读取指定相对路径的完整文件提交历史（启用 `--follow` 追踪重命名）。
    pub fn file_history(
        &self,
        checkout: &CheckoutIdentity,
        path: &Path,
        limit: usize,
    ) -> io::Result<Vec<Commit>> {
        self.with_checkout(checkout, |root| {
            history::file_history_cancellable(root, path, limit, Some(&self.cancel))
        })
    }

    /// 读取任意已验证提交的变更文件列表（供文件提交历史查看窗口外的旧提交）。
    pub fn commit_files_for(
        &self,
        checkout: &CheckoutIdentity,
        commit: &Commit,
        parent: usize,
    ) -> io::Result<Vec<Change>> {
        self.with_checkout(checkout, |root| {
            history::changed_cancellable(root, commit, parent, Some(&self.cancel))
        })
    }

    /// 校验同一物理仓下已注册的外部关联工作树（只读浏览）。
    fn linked_worktree_root(
        &self,
        primary: &CheckoutIdentity,
        checkout: &CheckoutIdentity,
    ) -> io::Result<PathBuf> {
        let worktrees_dir = primary.repo.common.path.join("worktrees");
        if !path_starts_with_dir(&checkout.git_dir, &worktrees_dir) {
            return Err(io::Error::other("工作树控制目录不属于当前物理仓"));
        }
        let gitdir_file = checkout.git_dir.join("gitdir");
        let raw = read_small_regular_text(&gitdir_file)
            .ok_or_else(|| io::Error::other("无法读取工作树指向，请确认原目录是否在线"))?;
        let dot_git = checkout.git_dir.join(raw.trim());
        let root_candidate = dot_git
            .parent()
            .ok_or_else(|| io::Error::other("工作树路径无效"))?;
        let root = root_candidate
            .canonicalize()
            .map_err(|_| io::Error::other("工作树目录不存在或已离线"))?;
        let (common_dir, git_dir) =
            gitspace_git::inspect_linked_cancellable(&root, Some(&self.cancel))?;
        if identity(&common_dir)? != primary.repo.common
            || !same_physical_dir(&git_dir, &checkout.git_dir)
        {
            return Err(io::Error::other("工作树身份与原物理仓不符"));
        }
        Ok(root)
    }

    /// 核验检出真实物理目录，并返回 `relative_path` 已同步至最新位置的检出身份与绝对路径。
    pub fn refresh_checkout_identity(
        &self,
        checkout: &CheckoutIdentity,
    ) -> io::Result<(CheckoutIdentity, PathBuf)> {
        let root = self.checkout_root(checkout)?;
        let entry = self.catalog.find(checkout.repo.workspace)?;
        let mut updated = checkout.clone();
        if updated.git_dir != updated.repo.common.path {
            updated.relative_path = strip_workspace_relative(&entry.root.path, &root);
        }
        Ok((updated, root))
    }

    /// 从持久化页签键（支持主仓相对路径、工作树相对路径及复合键 `<repo>/<worktree_rel>`）恢复真实检出身份。
    pub fn resolve_saved_git_tab(
        &self,
        primaries: &[CheckoutIdentity],
        ws_root: &Path,
        saved_tab: &str,
    ) -> Option<CheckoutIdentity> {
        if let Some(co) = primaries
            .iter()
            .find(|r| r.relative_path.to_str() == Some(saved_tab))
            .cloned()
        {
            return Some(co);
        }
        let saved_path = Path::new(saved_tab);
        let abs = ws_root.join(saved_path);
        if abs.exists() {
            for primary in primaries {
                if let Ok(co) = self.resolve_worktree(primary, &abs) {
                    return Some(co);
                }
            }
        }
        // 兼容历史或外部写入的 `<repo>/<worktree_rel>` 复合键：按主仓前缀剥离后重新核验物理归属。
        for primary in primaries {
            if primary.relative_path.as_os_str().is_empty()
                || primary.relative_path == Path::new(".")
            {
                continue;
            }
            if let Ok(stripped) = saved_path.strip_prefix(&primary.relative_path)
                && !stripped.as_os_str().is_empty()
            {
                let candidate = ws_root.join(stripped);
                if candidate.exists()
                    && let Ok(co) = self.resolve_worktree(primary, &candidate)
                {
                    return Some(co);
                }
            }
        }
        None
    }

    /// 将工作树实际磁盘路径解析并校验为同一物理仓下的只读检出身份。
    pub fn resolve_worktree(
        &self,
        primary: &CheckoutIdentity,
        worktree_path: &Path,
    ) -> io::Result<CheckoutIdentity> {
        self.check_cancelled()?;
        let key = primary.repo.workspace;
        if !self.workspace_authorized(key)? {
            return Err(io::Error::other("工作区已变化，请重新加载登记"));
        }
        let entry = self.catalog.find(key)?;
        let root = worktree_path
            .canonicalize()
            .map_err(|_| io::Error::other("工作树目录不存在或已离线"))?;
        let (common_dir, git_dir) =
            gitspace_git::inspect_linked_cancellable(&root, Some(&self.cancel))?;
        if identity(&common_dir)? != primary.repo.common {
            return Err(io::Error::other("该工作树不属于当前物理仓库"));
        }
        let relative_path = strip_workspace_relative(&entry.root.path, &root);
        Ok(CheckoutIdentity {
            repo: primary.repo.clone(),
            relative_path,
            git_dir,
        })
    }

    /// 列出指定提交或当前检出的全部仓内相对路径。
    pub fn repo_files(
        &self,
        checkout: &CheckoutIdentity,
        oid: Option<&Oid>,
    ) -> io::Result<Vec<PathBuf>> {
        self.with_checkout(checkout, |root| {
            history::list_files_cancellable(root, oid, Some(&self.cancel))
        })
    }

    /// 只读读取指定提交或工作区的单个仓内普通文件（上限 512 KiB）。
    pub fn read_repo_file(
        &self,
        checkout: &CheckoutIdentity,
        oid: Option<&Oid>,
        path: &Path,
    ) -> io::Result<gitspace_git::history::RepoFilePreview> {
        self.with_checkout(checkout, |root| {
            history::read_file_cancellable(root, oid, path, Some(&self.cancel))
        })
    }

    /// 只读读取指定提交或工作区的单个仓内普通文件原始字节（供图片预览安全复用）。
    pub fn read_repo_file_bytes(
        &self,
        checkout: &CheckoutIdentity,
        oid: Option<&Oid>,
        path: &Path,
        max_bytes: usize,
    ) -> io::Result<Vec<u8>> {
        self.with_checkout(checkout, |root| {
            history::read_file_bytes_cancellable(root, oid, path, max_bytes, Some(&self.cancel))
        })
    }

    /// 按 Git 对象规格（如 `HEAD:a.png`、`:a.png`、`<oid>^:old.png`）只读读取原始字节。
    pub fn read_repo_object_bytes(
        &self,
        checkout: &CheckoutIdentity,
        spec: &str,
        max_bytes: usize,
    ) -> io::Result<Vec<u8>> {
        self.with_checkout(checkout, |root| {
            history::read_object_bytes_cancellable(root, spec, max_bytes, Some(&self.cancel))
        })
    }

    /// 增量分页加载后续拓扑提交，不重读引用、状态或前序已载入记录。
    pub fn history_page(
        &self,
        h: &History,
        tips: &[Oid],
        skip: usize,
        limit: usize,
    ) -> io::Result<(Vec<Commit>, bool)> {
        self.with_checkout(&h.checkout, |root| {
            history::read_page_cancellable(
                root,
                &h.checkout,
                tips,
                h.oid.as_ref(),
                skip,
                limit,
                Some(&self.cancel),
            )
        })
    }

    /// 文件和提交图使用同一组可见的端点。
    fn check_version(h: &History, id: &Oid) -> io::Result<()> {
        if !h.commits.iter().any(|c| &c.oid == id)
            && !h.refs.iter().any(|r| r.commit.as_ref() == Some(id))
            && h.oid.as_ref() != Some(id)
        {
            return Err(io::Error::other("对象已不在当前快照"));
        }
        Ok(())
    }

    /// 两端只接受本次检出历史中可见的完整对象。允许无亲缘关系的跨分支对比。
    pub fn compare_commits(&self, h: &History, left: &Oid, right: &Oid) -> io::Result<Vec<Change>> {
        Self::check_version(h, left)?;
        Self::check_version(h, right)?;
        self.with_checkout(&h.checkout, |root| {
            history::range_cancellable(
                root,
                Side::Commit {
                    parent: Some(left.clone()),
                    oid: right.clone(),
                },
                Some(&self.cancel),
            )
        })
    }

    /// 读取单仓动作执行后的轻量状态快照（按需仅读 `HEAD` 单笔提交或完全跳过提交图）。
    pub(crate) fn history_after_action(
        &self,
        checkout: &CheckoutIdentity,
        need_head_commit: bool,
    ) -> io::Result<History> {
        let mut history = self.with_checkout(checkout, |root| {
            if need_head_commit {
                history::read_head_commit_only(root, checkout, Some(&self.cancel))
            } else {
                history::read_metadata_cancellable(root, checkout, &[], Some(&self.cancel))
            }
        })?;
        self.annotate_operation_ownership(checkout, &mut history.status);
        Ok(history)
    }

    /// 磁盘或登记在读取期间切换时不返回旧快照（尾部改用零子进程文件系统身份复核）。
    fn with_checkout<T>(
        &self,
        checkout: &CheckoutIdentity,
        read: impl FnOnce(&Path) -> io::Result<T>,
    ) -> io::Result<T> {
        let root = self.checkout_root(checkout)?;
        let before_git_dir = identity(&checkout.git_dir)?;
        let value = read(&root)?;
        if root.canonicalize()? != root || identity(&checkout.git_dir)? != before_git_dir {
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
        self.history_tips(checkout, start.map_or(&[], std::slice::from_ref), limit)
    }
    /// 沿用登记身份和目录前后复验，一次读取所有可见分支，并标注进行中操作归属。
    fn history_tips(
        &self,
        checkout: &CheckoutIdentity,
        tips: &[Oid],
        limit: usize,
    ) -> io::Result<History> {
        let mut history = self.with_checkout(checkout, |root| {
            history::read_tips_cancellable(root, checkout, tips, limit, Some(&self.cancel))
        })?;
        self.annotate_operation_ownership(checkout, &mut history.status);
        Ok(history)
    }
    /// 轻量核对检出状态、引用、储藏、引用日志与工作树相对 `shown` 未变化（跳过拓扑 `git log`）。
    fn verify_unchanged(&self, shown: &History, tips: &[Oid], limit: usize) -> io::Result<bool> {
        if shown.oid.is_some() && shown.commits.is_empty() && tips.is_empty() {
            return Ok(&self.history_tips(&shown.checkout, tips, limit)? == shown);
        }
        let mut meta = self.with_checkout(&shown.checkout, |root| {
            history::read_metadata_cancellable(root, &shown.checkout, tips, Some(&self.cancel))
        })?;
        self.annotate_operation_ownership(&shown.checkout, &mut meta.status);
        Ok(meta.head == shown.head
            && meta.oid == shown.oid
            && meta.remotes == shown.remotes
            && meta.occupied == shown.occupied
            && meta.refs == shown.refs
            && meta.stashes == shown.stashes
            && meta.reflog == shown.reflog
            && meta.status == shown.status)
    }
    /// 比较所选提交与其真实父节点。
    fn changed(
        &self,
        checkout: &CheckoutIdentity,
        commit: &Commit,
        parent: usize,
    ) -> io::Result<Vec<Change>> {
        self.with_checkout(checkout, |root| {
            history::changed_cancellable(root, commit, parent, Some(&self.cancel))
        })
    }
    /// 未跟踪文件只读本仓普通文件，禁止目录、链接、管道及跨路径别名。
    fn diff(&self, checkout: &CheckoutIdentity, change: &Change) -> io::Result<Vec<u8>> {
        self.with_checkout(checkout, |root| {
            Self::check_preview_path(root, change)?;
            history::diff_cancellable(root, change, Some(&self.cancel))
        })
    }
    /// 不把 Git 的失败解释为未合入。
    fn ancestor(&self, checkout: &CheckoutIdentity, base: &Oid, tip: &Oid) -> io::Result<bool> {
        self.with_checkout(checkout, |root| history::ancestor(root, base, tip))
    }
}

#[cfg(test)]
mod tests {
    use super::ref_matches_exclusion;
    use std::collections::BTreeSet;

    #[test]
    fn ref_matches_exclusion_handles_exact_and_prefix_rules() {
        let excluded = BTreeSet::from([
            "refs/heads/archive".to_owned(),
            "refs/heads/tmp/".to_owned(),
            "refs/remotes/origin/old/".to_owned(),
        ]);
        assert!(ref_matches_exclusion("refs/heads/archive", &excluded));
        assert!(!ref_matches_exclusion("refs/heads/archive-2", &excluded));
        assert!(ref_matches_exclusion("refs/heads/tmp/exp-1", &excluded));
        assert!(ref_matches_exclusion("refs/heads/tmp/nested/a", &excluded));
        assert!(!ref_matches_exclusion("refs/heads/tmp2/exp-1", &excluded));
        assert!(ref_matches_exclusion(
            "refs/remotes/origin/old/v1",
            &excluded
        ));
        assert!(!ref_matches_exclusion("refs/heads/main", &excluded));
    }

    #[test]
    fn pick_default_checkout_handles_primary_template_relative_and_fallback() {
        use super::{CheckoutOption, pick_default_checkout};
        use std::path::Path;

        let ws = Path::new("/tmp/ws");
        let primary = Path::new("/tmp/ws/demo-app");
        let opts = vec![
            CheckoutOption {
                label: "主检出".into(),
                path: primary.to_path_buf(),
                branch: "main".into(),
                is_primary: true,
                is_template: false,
            },
            CheckoutOption {
                label: "模板".into(),
                path: Path::new("/tmp/ws/.worktrees/.templates/demo-app").to_path_buf(),
                branch: "dev".into(),
                is_primary: false,
                is_template: true,
            },
            CheckoutOption {
                label: "任务".into(),
                path: Path::new("/tmp/ws/.worktrees/feat/demo-app").to_path_buf(),
                branch: "feat/demo".into(),
                is_primary: false,
                is_template: false,
            },
        ];
        assert_eq!(pick_default_checkout(primary, Some(ws), &opts, None), 0);
        assert_eq!(
            pick_default_checkout(primary, Some(ws), &opts, Some("primary")),
            0
        );
        assert_eq!(
            pick_default_checkout(primary, Some(ws), &opts, Some("template")),
            1
        );
        assert_eq!(
            pick_default_checkout(primary, Some(ws), &opts, Some(".worktrees/feat/demo-app")),
            2
        );
        assert_eq!(
            pick_default_checkout(primary, Some(ws), &opts, Some("missing/path")),
            0
        );
    }

    /// 回归测试：主仓、受管工作树、外部手动工作树（含复合键 `<repo>/<worktree_rel>` 污染）、
    /// `git worktree move` 迁移及相对 `gitdir` 指针均须解析到真实工作树目录。
    #[test]
    fn resolve_checkout_dir_and_saved_tab_cover_primary_managed_external_and_moved_worktrees()
    -> std::io::Result<()> {
        use super::{LocalWorkspace, resolve_checkout_dir};
        use crate::{ExternalApp, ExternalAppKind, LocalRegistry, identity, launch_external_app};
        use gitspace_application::{Catalog, Registration, Registry, WorkspaceRef};
        use gitspace_domain::{CheckoutIdentity, RepoKey, WorkspaceKey};
        use std::{fs, path::PathBuf, process::Command};
        use uuid::Uuid;

        let temp = tempfile::tempdir()?;
        let ws_raw = temp.path().join("ws");
        let repo_raw = ws_raw.join("backend");
        fs::create_dir_all(&repo_raw)?;
        let ws_root = ws_raw.canonicalize()?;
        let backend_dir = repo_raw.canonicalize()?;

        let run_git = |cwd: &std::path::Path, args: &[&str]| -> std::io::Result<()> {
            let status = Command::new("git")
                .current_dir(cwd)
                .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
                .args(args)
                .env("GIT_AUTHOR_NAME", "tester")
                .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
                .env("GIT_COMMITTER_NAME", "tester")
                .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
                .status()?;
            if !status.success() {
                return Err(std::io::Error::other(format!("git {args:?} failed")));
            }
            Ok(())
        };

        run_git(&backend_dir, &["init", "-b", "main"])?;
        fs::write(backend_dir.join("README.md"), "hello\n")?;
        run_git(&backend_dir, &["add", "README.md"])?;
        run_git(&backend_dir, &["commit", "-m", "init"])?;

        // 创建受管路径工作树与外部手动工作树（二者均位于 `<ws>/.worktrees/.../backend`）。
        let managed_wt = ws_root.join(".worktrees/REQ-1/backend");
        let manual_wt = ws_root.join(".worktrees/manual/backend");
        let moved_wt = ws_root.join(".worktrees/moved/backend");
        fs::create_dir_all(ws_root.join(".worktrees/REQ-1"))?;
        fs::create_dir_all(ws_root.join(".worktrees/manual"))?;
        fs::create_dir_all(ws_root.join(".worktrees/moved"))?;
        let managed_str = managed_wt
            .to_str()
            .ok_or_else(|| std::io::Error::other("non-utf8 managed path"))?;
        let manual_str = manual_wt
            .to_str()
            .ok_or_else(|| std::io::Error::other("non-utf8 manual path"))?;
        let moved_str = moved_wt
            .to_str()
            .ok_or_else(|| std::io::Error::other("non-utf8 moved path"))?;
        run_git(
            &backend_dir,
            &["worktree", "add", "-b", "feat/req-1", managed_str],
        )?;
        run_git(
            &backend_dir,
            &["worktree", "add", "-b", "feat/manual", manual_str],
        )?;

        // 登记多仓工作区（同时准备主仓 backend 与根目录单仓校验样本）。
        let db = LocalRegistry::at(temp.path().join("data"));
        let key = WorkspaceKey::fresh();
        let entry = WorkspaceRef {
            key,
            root: identity(&ws_root)?,
            version: Uuid::new_v4(),
        };
        let common = identity(&backend_dir.join(".git"))?;
        let primary = CheckoutIdentity {
            repo: RepoKey {
                workspace: key,
                common: common.clone(),
            },
            git_dir: backend_dir.join(".git"),
            relative_path: PathBuf::from("backend"),
        };
        let profile = Registration {
            workspace: entry.clone(),
            repositories: vec![primary.clone()],
        };
        let mut catalog = Catalog::default();
        catalog.workspaces.push(entry.clone());
        catalog.active = Some(key);
        db.publish(&Catalog::default(), &catalog, Some(&profile))?;
        let reader = LocalWorkspace::new(db.clone(), catalog);

        // 1. 主仓标签页（子仓 `backend` 与根仓 `.`）。
        assert_eq!(resolve_checkout_dir(&ws_root, &primary), backend_dir);
        let root_primary = CheckoutIdentity {
            repo: RepoKey {
                workspace: key,
                common: identity(&ws_root)?,
            },
            git_dir: ws_root.clone(),
            relative_path: PathBuf::from("."),
        };
        assert_eq!(resolve_checkout_dir(&ws_root, &root_primary), ws_root);

        // 2. 受管工作树：按 `reader.tree_file` 写入 `trees-<fp>.json` 绑定与已核验凭据，校验受管分支与打开路径。
        let managed_co = reader.resolve_worktree(&primary, &managed_wt)?;
        let base_oid =
            gitspace_domain::history::Oid::parse("1111111111111111111111111111111111111111")
                .ok_or_else(|| std::io::Error::other("bad oid"))?;
        let receipt_id = Uuid::new_v4();
        let fp = gitspace_application::policy::Fingerprint::bytes(b"test-managed-binding");
        let journal = gitspace_application::trees::Journal {
            bindings: vec![gitspace_domain::trees::Binding {
                owner: None,
                checkout: managed_co.clone(),
                location: identity(&managed_wt)?,
                control: identity(&managed_co.git_dir)?,
                branch: "feat/req-1".into(),
                base: base_oid.clone(),
                receipt: receipt_id,
                claimed: false,
            }],
            steps: vec![gitspace_application::trees::Receipt {
                operation: receipt_id,
                task: fp.clone(),
                plan: fp.clone(),
                step: "fixed".into(),
                signature: fp,
                state: gitspace_application::trees::ResultState::Verified,
                at: std::time::SystemTime::now(),
                after: Some(base_oid),
            }],
        };
        let journal_path = reader.tree_file(&primary)?;
        crate::registry::write_json(&journal_path, &journal, false)?;
        assert_eq!(
            reader.bound_root(&primary, &managed_co)?,
            managed_wt.canonicalize()?
        );
        let resolved_managed_dir = resolve_checkout_dir(&ws_root, &managed_co);
        assert_eq!(resolved_managed_dir, managed_wt.canonicalize()?);
        assert!(resolved_managed_dir.is_dir());

        // 3. 外部手动工作树（确认不在绑定表中）+ 复合键 `<repo>/<worktree_rel>` 污染。
        let manual_real = reader.resolve_worktree(&primary, &manual_wt)?;
        assert!(reader.bound_root(&primary, &manual_real).is_err());
        assert_eq!(
            manual_real.relative_path,
            PathBuf::from(".worktrees/manual/backend")
        );
        let mut polluted_manual = manual_real.clone();
        polluted_manual.relative_path = PathBuf::from("backend/.worktrees/manual/backend");

        let wrong_dir = ws_root.join(&polluted_manual.relative_path);
        assert!(!wrong_dir.exists());
        let dummy_app = ExternalApp {
            id: "dummy".into(),
            name: "Dummy".into(),
            kind: ExternalAppKind::Terminal,
            target: "/usr/bin/true".into(),
            args: Vec::new(),
            custom: true,
        };
        let err = launch_external_app(&dummy_app, &wrong_dir, "backend", None)
            .err()
            .ok_or_else(|| std::io::Error::other("expected NotFound for polluted path"))?;
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);

        let fixed_manual_dir = resolve_checkout_dir(&ws_root, &polluted_manual);
        assert_eq!(fixed_manual_dir, manual_wt.canonicalize()?);
        assert!(fixed_manual_dir.is_dir());

        let (healed_manual, healed_dir) = reader.refresh_checkout_identity(&polluted_manual)?;
        assert_eq!(
            healed_manual.relative_path,
            PathBuf::from(".worktrees/manual/backend")
        );
        assert_eq!(healed_dir, manual_wt.canonicalize()?);

        let restored_from_composite = reader
            .resolve_saved_git_tab(
                std::slice::from_ref(&primary),
                &ws_root,
                "backend/.worktrees/manual/backend",
            )
            .ok_or_else(|| std::io::Error::other("expected composite saved tab to resolve"))?;
        assert_eq!(
            restored_from_composite.relative_path,
            PathBuf::from(".worktrees/manual/backend")
        );
        assert_eq!(
            restored_from_composite.git_dir.canonicalize()?,
            manual_real.git_dir.canonicalize()?
        );

        // 4. 外部 `git worktree move` 迁移后，持旧 CheckoutIdentity 仍可准确解析并自愈。
        run_git(&backend_dir, &["worktree", "move", manual_str, moved_str])?;
        assert!(!manual_wt.exists());
        let moved_dir = resolve_checkout_dir(&ws_root, &manual_real);
        assert_eq!(moved_dir, moved_wt.canonicalize()?);
        let (healed_moved, healed_moved_dir) = reader.refresh_checkout_identity(&manual_real)?;
        assert_eq!(
            healed_moved.relative_path,
            PathBuf::from(".worktrees/moved/backend")
        );
        assert_eq!(healed_moved_dir, moved_wt.canonicalize()?);

        // 5. 相对路径 `gitdir` 指针文件（兼容 `worktree.useRelativePaths`）同样可准确解析。
        let gitdir_file = manual_real.git_dir.join("gitdir");
        fs::write(&gitdir_file, "../../../../.worktrees/moved/backend/.git\n")?;
        let rel_resolved = resolve_checkout_dir(&ws_root, &polluted_manual);
        assert_eq!(rel_resolved, moved_wt.canonicalize()?);
        let (rel_healed, _) = reader.refresh_checkout_identity(&polluted_manual)?;
        assert_eq!(
            rel_healed.relative_path,
            PathBuf::from(".worktrees/moved/backend")
        );
        Ok(())
    }
}
