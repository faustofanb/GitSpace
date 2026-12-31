//! 文档库绑定、作用域校验、已有库识别与启用流程。

use super::*;

impl LocalRegistry {
    /// 用户可在启用前写入此处，文档目录不能隐式提供应用配置。
    pub fn document_settings(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("document-settings.json")
    }

    /// 当前区和物理目录必须一致。挂载卷缺失时禁止创建缺失根或重建空索引。
    pub(super) fn check_entry(&self, entry: &WorkspaceRef) -> io::Result<()> {
        self.check_scope(entry.key)?;
        let catalog = self.load()?;
        let active_ok = match &self.pinned {
            Some(scope) => scope == entry,
            None => catalog.active == Some(entry.key),
        };
        if !active_ok
            || catalog.find(entry.key)? != entry
            || identity(&entry.root.path)? != entry.root
        {
            return Err(io::Error::other("工作区、挂载卷或登记版本变化，请重新载入"));
        }
        require_directory(&self.folder(entry.key))
    }

    /// 带可选前像指纹校验（CAS）的文档设置保存入口；若本区已存在 `vault.json`，同步更新其 `layout` 并清理旧索引以便立即生效。
    pub(in crate::registry) fn apply_documents_settings_checked(
        &self,
        key: WorkspaceKey,
        raw: &str,
        expected: Option<&Fingerprint>,
    ) -> io::Result<()> {
        let _guard = self.lock_workspace(key)?;
        self.check_scope(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let settings_path = self.document_settings(key);
        super::super::check_optional_file_cas(&settings_path, expected)?;
        let settings: Settings = serde_json::from_str(raw.trim()).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("文档设置格式错误 · {e}"),
            )
        })?;
        if settings.schema_version != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "不支持的文档设置结构",
            ));
        }
        settings
            .layout
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let catalog = self.load()?;
        let entry = catalog.find(key)?;
        self.check_extra_dirs_scope(entry, &settings.layout.extra_dirs)?;
        let settings_path = self.document_settings(key);
        write_json(&settings_path, &settings, settings_path.exists())?;
        let vault_path = dir.join("vault.json");
        if vault_path.exists() {
            let mut binding: Binding = read_json(&vault_path)?;
            if binding.workspace == key && binding.schema_version == 1 {
                binding.layout = settings.layout;
                write_json(&vault_path, &binding, true)?;
                self.invalidate_vault_index(key)?;
            }
        }
        Ok(())
    }

    /// 原子修改本区文档库布局（供界面一键隐藏/恢复目录、一键加入目录复用），同步持久化至设置与绑定。
    pub fn mutate_document_layout(
        &self,
        key: WorkspaceKey,
        mutate: impl FnOnce(&mut Layout) -> Result<(), String>,
    ) -> io::Result<Layout> {
        let _guard = self.lock_workspace(key)?;
        self.check_scope(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let catalog = self.load()?;
        let entry = catalog.find(key)?;
        let (mut settings, _) = Settings::read(&self.document_settings(key))?;
        let vault_path = dir.join("vault.json");
        let existing_binding = if vault_path.exists() {
            let b: Binding = read_json(&vault_path)?;
            if b.workspace == key && b.schema_version == 1 {
                settings.layout = b.layout.clone();
                if settings.root.is_none() {
                    settings.root = Some(b.location.path.clone());
                }
                Some(b)
            } else {
                None
            }
        } else {
            None
        };
        mutate(&mut settings.layout).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        settings
            .layout
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        self.check_extra_dirs_scope(entry, &settings.layout.extra_dirs)?;
        let settings_path = self.document_settings(key);
        write_json(&settings_path, &settings, settings_path.exists())?;
        if let Some(mut binding) = existing_binding {
            binding.layout = settings.layout.clone();
            write_json(&vault_path, &binding, true)?;
            self.invalidate_vault_index(key)?;
        }
        Ok(settings.layout)
    }

    /// 持轻量索引锁逐出进程内缓存连接，并删除 SQLite 主索引及 WAL/SHM 伴生文件以强制干净重建。
    pub(super) fn invalidate_vault_index(&self, key: WorkspaceKey) -> io::Result<()> {
        let idx = self.folder(key).join("documents-index.sqlite3");
        let _idx_lock = self.lock_vault_index(key, &CancelToken::new())?;
        index::evict_workspace_index_conns(&idx);
        for candidate in [
            idx.clone(),
            PathBuf::from(format!("{}-wal", idx.display())),
            PathBuf::from(format!("{}-shm", idx.display())),
        ] {
            match fs::remove_file(&candidate) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// 校验额外加入目录不越界进入应用登记目录或其他工作区目录。
    pub(super) fn check_extra_dirs_scope(
        &self,
        entry: &WorkspaceRef,
        extra_dirs: &[ExtraDocDir],
    ) -> io::Result<()> {
        if extra_dirs.is_empty() {
            return Ok(());
        }
        let others = self.load()?.workspaces;
        for extra in extra_dirs {
            let raw = PathBuf::from(extra.path.trim());
            let candidate = if raw.is_absolute() {
                raw
            } else {
                entry.root.path.join(raw)
            };
            if candidate
                .components()
                .any(|c| matches!(c, Component::ParentDir))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("额外目录不得包含 .. ：{}", extra.path),
                ));
            }
            let check_path = candidate.canonicalize().unwrap_or(candidate);
            if check_path.starts_with(self.directory())
                || self.directory().starts_with(&check_path)
                || check_path.starts_with(entry.root.path.join(".gitspace-local"))
                || entry
                    .root
                    .path
                    .join(".gitspace-local")
                    .starts_with(&check_path)
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("额外目录不得指向或包含登记数据目录：{}", extra.label),
                ));
            }
            for other in &others {
                if other.key == entry.key {
                    continue;
                }
                if check_path.starts_with(&other.root.path)
                    || other.root.path.starts_with(&check_path)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("额外目录不得与其他工作区重叠：{}", extra.label),
                    ));
                }
            }
        }
        Ok(())
    }

    /// 只对照注册表中的目录预留信息，绝不遍历其他工作区的文档或挂载卷。
    pub(super) fn check_vault_scope(&self, entry: &WorkspaceRef, path: &Path) -> io::Result<()> {
        if !path.is_absolute()
            || path.starts_with(self.directory())
            || self.directory().starts_with(path)
            || path.starts_with(entry.root.path.join(".gitspace-local"))
            || entry.root.path.join(".gitspace-local").starts_with(path)
        {
            return Err(io::Error::other("文档根必须与登记数据目录分离"));
        }
        if path == entry.root.path {
            return Err(io::Error::other("文档根不能直接设为工作区根目录"));
        }
        for other in self.load()?.workspaces {
            if other.key == entry.key {
                // 允许当前工作区自身内的子目录（如 .gitspace-vault、knowledge 或自选子目录）。
                if other.root.path.starts_with(path) {
                    return Err(io::Error::other("文档根不能包含工作区根目录"));
                }
                continue;
            }
            if path.starts_with(&other.root.path) || other.root.path.starts_with(path) {
                return Err(io::Error::other("自选文档根不能与其他客户目录重叠"));
            }
            // 只核对登记表中已保留的文档根，外部受限句柄不能直接读取其他工作区配置。
            let folder = self.workspace_folder(&other, false)?;
            require_directory(&folder)?;
            let binding = match read_json::<Binding>(&folder.join("vault.json")) {
                Ok(binding) if binding.workspace == other.key && binding.schema_version == 1 => {
                    binding
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                _ => return Err(io::Error::other("无法核对已预留的文档根")),
            };
            if path.starts_with(&binding.location.path) || binding.location.path.starts_with(path) {
                return Err(io::Error::other("不同工作区的文档根不得相同或嵌套"));
            }
        }
        Ok(())
    }

    /// 绑定工作区内或自选位置上的已有文档目录（如 `knowledge/`），绝不改写其下任何文件。
    pub fn bind_existing_vault(
        &self,
        entry: &WorkspaceRef,
        path: PathBuf,
        mut layout: Layout,
    ) -> io::Result<LocalVault> {
        let _guard = self.lock_workspace(entry.key)?;
        self.bind_existing_vault_locked(entry, path, &mut layout)
    }

    /// 持有登记锁时执行的绑定实现。
    pub(super) fn bind_existing_vault_locked(
        &self,
        entry: &WorkspaceRef,
        path: PathBuf,
        layout: &mut Layout,
    ) -> io::Result<LocalVault> {
        self.check_entry(entry)?;
        require_directory(&path)?;
        if path.canonicalize()? != path {
            return Err(io::Error::other("文档根含软链或路径不规范，已拒绝绑定"));
        }
        self.check_vault_scope(entry, &path)?;
        if layout.id_prefix.is_empty() {
            layout.id_prefix = "REQ".into();
        }
        layout.validate().map_err(io::Error::other)?;
        let folder = self.folder(entry.key);
        let binding = Binding {
            schema_version: 1,
            workspace: entry.key,
            location: identity(&path)?,
            layout: layout.clone(),
        };
        if binding.location.path != path {
            return Err(io::Error::other("文档根实际路径已改变"));
        }
        let vault_path = folder.join("vault.json");
        let replace = vault_path.exists();
        write_json(&vault_path, &binding, replace)?;
        // 同步记录到 document-settings.json，方便设置页展示与编辑。
        let settings_path = self.document_settings(entry.key);
        let settings = Settings {
            schema_version: 1,
            root: Some(path),
            layout: layout.clone(),
        };
        let replace_settings = settings_path.exists();
        write_json(&settings_path, &settings, replace_settings)?;
        // 持有轻量索引锁后逐出进程内缓存连接并删除旧查询索引与 WAL 伴生文件以强制干净重建。
        self.invalidate_vault_index(entry.key)?;
        let vault = LocalVault {
            separate_intake: false,
            registry: self.clone(),
            entry: entry.clone(),
            binding,
        };
        vault.check()?;
        Ok(vault)
    }

    /// 只查本机绑定和根身份，自动识别空 `.gitspace-vault` 并平滑切换至含文档的 `<workspace>/knowledge`。
    pub fn inspect_vault(&self, entry: &WorkspaceRef) -> io::Result<VaultStatus> {
        self.inspect_vault_inner(entry, false)
    }

    /// 供已持有 `lock_workspace(entry.key)` 的调用方复用，避免不可重入文件锁同线程自阻塞。
    pub(crate) fn inspect_vault_locked(&self, entry: &WorkspaceRef) -> io::Result<VaultStatus> {
        self.inspect_vault_inner(entry, true)
    }

    pub(super) fn inspect_vault_inner(
        &self,
        entry: &WorkspaceRef,
        already_locked: bool,
    ) -> io::Result<VaultStatus> {
        self.check_entry(entry)?;
        let folder = self.folder(entry.key);
        let default_managed = entry.root.path.join(".gitspace-vault");
        let legacy_managed = entry.root.path.join(".gitspace-v2/vault");
        let knowledge_dir = entry.root.path.join("knowledge");
        let has_knowledge_md = dir_has_markdown(&knowledge_dir);

        match read_json::<Binding>(&folder.join("vault.json")) {
            Ok(binding) => {
                // 若当前绑定的是空的默认库（含 .gitspace-v2/vault）且工作区下存在含 Markdown 的 `knowledge/`，自动关联过去。
                let is_empty_managed = (binding.location.path == default_managed
                    || binding.location.path == legacy_managed)
                    && !dir_has_markdown(&binding.location.path);
                if is_empty_managed && has_knowledge_md {
                    let mut layout = binding.layout.clone();
                    let _guard = (!already_locked)
                        .then(|| self.try_lock_workspace(entry.key))
                        .transpose()
                        .ok()
                        .flatten();
                    if (already_locked || _guard.is_some())
                        && let Ok(vault) = self.bind_existing_vault_locked(
                            entry,
                            knowledge_dir.clone(),
                            &mut layout,
                        )
                    {
                        return Ok(VaultStatus::Ready(vault));
                    }
                }
                self.check_vault_scope(entry, &binding.location.path)?;
                let vault = LocalVault {
                    separate_intake: false,
                    registry: self.clone(),
                    entry: entry.clone(),
                    binding,
                };
                vault.check()?;
                return Ok(VaultStatus::Ready(vault));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let (settings, settings_version) = Settings::read(&self.document_settings(entry.key))?;
        if let Some(custom) = &settings.root
            && require_directory(custom).is_ok()
            && custom.canonicalize().is_ok_and(|c| c == *custom)
        {
            let mut layout = settings.layout.clone();
            let _guard = (!already_locked)
                .then(|| self.try_lock_workspace(entry.key))
                .transpose()
                .ok()
                .flatten();
            if (already_locked || _guard.is_some())
                && let Ok(vault) =
                    self.bind_existing_vault_locked(entry, custom.clone(), &mut layout)
            {
                return Ok(VaultStatus::Ready(vault));
            }
        }
        if settings.root.is_none() && has_knowledge_md {
            let mut layout = settings.layout.clone();
            let _guard = (!already_locked)
                .then(|| self.try_lock_workspace(entry.key))
                .transpose()
                .ok()
                .flatten();
            if (already_locked || _guard.is_some())
                && let Ok(vault) =
                    self.bind_existing_vault_locked(entry, knowledge_dir.clone(), &mut layout)
            {
                return Ok(VaultStatus::Ready(vault));
            }
        }
        let (path, parent) = if let Some(path) = &settings.root {
            let parent = path
                .parent()
                .ok_or_else(|| io::Error::other("文档根需要已存在的父目录"))?;
            if !path.is_absolute()
                || path.to_str().is_none()
                || parent.canonicalize()? != parent
                || path
                    .components()
                    .any(|part| matches!(part, Component::ParentDir))
            {
                return Err(io::Error::other("自选文档根路径无效"));
            }
            (path.clone(), identity(parent)?)
        } else {
            missing(&default_managed)?;
            (default_managed, entry.root.clone())
        };
        self.check_vault_scope(entry, &path)?;
        missing(&path)?;
        Ok(VaultStatus::Proposed(VaultPlan {
            workspace: entry.clone(),
            path,
            settings,
            settings_version,
            parent,
        }))
    }

    /// 新根只由明确确认创建。原目录、业务仓及第三方文件都不回收。
    pub fn enable_vault(&self, plan: VaultPlan) -> io::Result<LocalVault> {
        let _guard = self.lock_workspace(plan.workspace.key)?;
        if !matches!(self.inspect_vault_locked(&plan.workspace)?,VaultStatus::Proposed(current) if current==plan)
        {
            return Err(io::Error::other("文档根或配置已变化，请重新预览"));
        }
        private_directory(&plan.path)?;
        for name in [
            &plan.settings.layout.requirements,
            &plan.settings.layout.knowledge,
        ] {
            private_directory(&plan.path.join(name))?;
        }
        let binding = Binding {
            schema_version: 1,
            workspace: plan.workspace.key,
            location: identity(&plan.path)?,
            layout: plan.settings.layout,
        };
        if binding.location.path != plan.path {
            return Err(io::Error::other("文档根实际路径已改变"));
        }
        self.check_entry(&plan.workspace)?;
        write_json(
            &self.folder(plan.workspace.key).join("vault.json"),
            &binding,
            false,
        )?;
        let vault = LocalVault {
            separate_intake: false,
            registry: self.clone(),
            entry: plan.workspace,
            binding,
        };
        vault.check()?;
        Ok(vault)
    }
}

/// 有界探测目录（含子目录）是否至少包含一个非隐藏 Markdown 文件，跳过软链。
pub(super) fn dir_has_markdown(root: &Path) -> bool {
    if require_directory(root).is_err() || root.canonicalize().ok().as_deref() != Some(root) {
        return false;
    }
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for item in rd.flatten() {
            seen += 1;
            if seen > 2048 {
                return false;
            }
            let os_name = item.file_name();
            if os_name.as_encoded_bytes().starts_with(b".")
                || os_name
                    .to_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case("assets"))
            {
                continue;
            }
            let Ok(ty) = item.file_type() else {
                continue;
            };
            if ty.is_symlink() {
                continue;
            }
            let p = item.path();
            if ty.is_file() && p.extension().is_some_and(|ext| ext == "md") {
                return true;
            }
            if ty.is_dir() && p.components().count() <= 32 {
                stack.push(p);
            }
        }
    }
    false
}

/// symlink_metadata 也能发现断链。权限错误不等于空目录。
pub(super) fn missing(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::other(format!(
            "已有未绑定位置，未读取或覆盖 · {}",
            path.display()
        ))),
    }
}
