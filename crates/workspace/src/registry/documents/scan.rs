//! 文档库扫描、条件读取、图片粘贴解析与 SQLite 增量刷新调度。

use super::*;

impl LocalVault {
    /// 只向调用方暴露已确认的位置。
    pub fn root(&self) -> &Path {
        &self.binding.location.path
    }

    /// 返回当前文档库绑定的工作区根目录。
    pub fn workspace_root(&self) -> &Path {
        &self.entry.root.path
    }

    /// 返回文档在磁盘上的真实路径（兼容文档库文档、`@project/` 与 `@extra/<id>/`）。
    pub fn disk_path(&self, page: &Page) -> PathBuf {
        if let Some(rel) = strip_project_prefix(&page.path) {
            self.entry.root.path.join(rel)
        } else if let Some((extra_id, rel)) = parse_extra_path(&page.path)
            && let Ok((base, _)) = self.resolve_extra_dir(extra_id)
        {
            base.join(rel)
        } else {
            self.root().join(&page.path)
        }
    }

    /// 解析并核验额外加入目录的真实磁盘路径（拒绝软链、登记目录与跨工作区越界）。
    pub fn resolve_extra_dir(&self, id: &str) -> io::Result<(PathBuf, &ExtraDocDir)> {
        let cfg = self
            .layout()
            .extra_dir(id)
            .ok_or_else(|| io::Error::other(format!("未配置额外目录：{id}")))?;
        let raw = PathBuf::from(cfg.path.trim());
        let candidate = if raw.is_absolute() {
            raw
        } else {
            self.entry.root.path.join(raw)
        };
        if candidate
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(io::Error::other("额外目录路径包含越界组件"));
        }
        require_directory(&candidate)?;
        let canon = candidate.canonicalize()?;
        if canon != candidate {
            return Err(io::Error::other("额外目录含符号链接，已拒绝访问"));
        }
        if canon.starts_with(self.entry.root.path.join(".gitspace-local"))
            || self
                .entry
                .root
                .path
                .join(".gitspace-local")
                .starts_with(&canon)
            || canon.starts_with(self.registry.directory())
            || self.registry.directory().starts_with(&canon)
        {
            return Err(io::Error::other("额外目录不能与登记数据目录重叠"));
        }
        if canon.starts_with(self.root()) || self.root().starts_with(&canon) {
            return Err(io::Error::other("额外目录不能与文档库目录相同或嵌套"));
        }
        if let Ok(cat) = self.registry.load() {
            for other in cat.workspaces {
                if other.key == self.entry.key {
                    continue;
                }
                if canon.starts_with(&other.root.path) || other.root.path.starts_with(&canon) {
                    return Err(io::Error::other("额外目录不能与其他客户工作区重叠"));
                }
            }
        }
        Ok((canon, cfg))
    }

    /// 本地投影所在的独立命名空间。
    pub(in crate::registry) fn data(&self) -> PathBuf {
        self.registry.folder(self.entry.key)
    }

    /// 目录断开、被换成软链或绑定改变时，停止对账，保留旧投影。
    pub(in crate::registry) fn check(&self) -> io::Result<()> {
        self.registry.check_entry(&self.entry)?;
        let current: Binding = read_json(&self.data().join("vault.json"))?;
        if current != self.binding
            || current.schema_version != 1
            || current.workspace != self.entry.key
            || identity(self.root())? != self.binding.location
        {
            return Err(io::Error::other(
                "文档根离线、身份或布局已改变，已冻结原记录",
            ));
        }
        current.layout.validate().map_err(io::Error::other)?;
        Ok(())
    }

    /// 从受管根或工作区根逐段核对，绝不通过软链或父目录组件读写。
    pub(in crate::registry) fn location(
        &self,
        relative: &Path,
        create: bool,
    ) -> io::Result<PathBuf> {
        if let Some(repo_rel) = strip_project_prefix(relative) {
            if create {
                return Err(io::Error::other("项目文档为只读发现，不能经文档库写入"));
            }
            if self.layout().kind(relative) != Some(Kind::Project) {
                return Err(io::Error::other("项目文档路径不合法"));
            }
            let ws_root = &self.entry.root.path;
            let parent = repo_rel
                .parent()
                .ok_or_else(|| io::Error::other("无父目录"))?;
            let mut current = ws_root.to_path_buf();
            for part in parent.components() {
                let Component::Normal(name) = part else {
                    return Err(io::Error::other("项目文档路径越界"));
                };
                current.push(name);
                require_directory(&current)?;
            }
            let canonical = current.canonicalize()?;
            if canonical != current || !canonical.starts_with(ws_root) {
                return Err(io::Error::other("项目文档父目录已改变或越界"));
            }
            let full = ws_root.join(repo_rel);
            if full.starts_with(self.root()) {
                return Err(io::Error::other(
                    "文档库目录内的文件不应作为项目文档重复读取",
                ));
            }
            return Ok(full);
        }
        if let Some((extra_id, extra_rel)) = parse_extra_path(relative) {
            let (extra_root, cfg) = self.resolve_extra_dir(extra_id)?;
            if create && !cfg.writable {
                return Err(io::Error::other("该额外目录为只读挂载，禁止写入"));
            }
            if self.layout().kind(relative).is_none() || is_sensitive_doc_name(relative) {
                return Err(io::Error::other("额外目录文件路径不合法或为敏感文件"));
            }
            let parent = extra_rel
                .parent()
                .ok_or_else(|| io::Error::other("无父目录"))?;
            let mut current = extra_root.clone();
            for part in parent.components() {
                let Component::Normal(name) = part else {
                    return Err(io::Error::other("额外目录路径越界"));
                };
                current.push(name);
                match require_directory(&current) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound && create && cfg.writable => {
                        private_directory(&current)?
                    }
                    result => result?,
                }
            }
            let canonical = current.canonicalize()?;
            if canonical != current || !canonical.starts_with(&extra_root) {
                return Err(io::Error::other("额外目录父目录已改变或越界"));
            }
            return Ok(extra_root.join(extra_rel));
        }
        if self.layout().kind(relative).is_none() {
            return Err(io::Error::other("路径不属于文档布局"));
        }
        let parent = relative
            .parent()
            .ok_or_else(|| io::Error::other("无父目录"))?;
        let mut current = self.root().to_path_buf();
        for part in parent.components() {
            let Component::Normal(name) = part else {
                return Err(io::Error::other("文档路径越界"));
            };
            current.push(name);
            match require_directory(&current) {
                Err(e) if e.kind() == io::ErrorKind::NotFound && create => {
                    private_directory(&current)?
                }
                result => result?,
            }
        }
        if current.canonicalize()? != current {
            return Err(io::Error::other("文档父目录已改变"));
        }
        Ok(self.root().join(relative))
    }

    /// 安全校验文件路径与硬链接边界，并按需跳过超大/二进制/非 UTF-8 文件。
    pub(super) fn raw_checked(
        &self,
        path: &Path,
        skip_non_text: bool,
    ) -> io::Result<(RawRead, FileStamp)> {
        let file = self.location(path, false)?;
        self.raw_checked_at(&file, skip_non_text)
    }

    /// 对已完成父目录安全校验的文件路径执行读取，避免索引循环内重复 `canonicalize`。
    pub(super) fn raw_checked_at(
        &self,
        file: &Path,
        skip_non_text: bool,
    ) -> io::Result<(RawRead, FileStamp)> {
        let meta = file.symlink_metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 {
                return Err(io::Error::other("文档有额外硬链接，已停止读取"));
            }
        }
        if !meta.is_file() {
            return Err(io::Error::other("目标不是普通文件"));
        }
        let stamp = FileStamp::from_meta(&meta);
        if skip_non_text && meta.len() > LIMIT {
            return Ok((RawRead::SkippedLargeOrBinary, stamp));
        }
        let mut reader = File::open(file)?.take(LIMIT + 1);
        let mut head = [0u8; 8192];
        let mut head_len = 0usize;
        while head_len < head.len() {
            let n = reader.read(&mut head[head_len..])?;
            if n == 0 {
                break;
            }
            head_len += n;
        }
        if skip_non_text && is_probably_binary(&head[..head_len]) {
            return Ok((RawRead::SkippedLargeOrBinary, stamp));
        }
        let mut bytes = Vec::with_capacity(head_len.min(meta.len() as usize));
        bytes.extend_from_slice(&head[..head_len]);
        reader.read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            if skip_non_text {
                return Ok((RawRead::SkippedLargeOrBinary, stamp));
            }
            return Err(io::Error::other("文件超过 4 MiB 上限"));
        }
        let text = match String::from_utf8(bytes) {
            Ok(s) => Arc::from(s),
            Err(_) if skip_non_text => return Ok((RawRead::SkippedNonUtf8, stamp)),
            Err(_) => return Err(io::Error::other("文档不是 UTF-8，请在外部核对原文")),
        };
        Ok((RawRead::Text(text), stamp))
    }

    /// 原文读取不依赖缓存。拒绝跨目录硬链接和不可无损表示的文件。
    pub(super) fn raw(&self, path: &Path) -> io::Result<Arc<str>> {
        match self.raw_checked(path, false)?.0 {
            RawRead::Text(text) => Ok(text),
            RawRead::SkippedLargeOrBinary => Err(io::Error::other("文件超过 4 MiB 上限")),
            RawRead::SkippedNonUtf8 => Err(io::Error::other("文档不是 UTF-8，请在外部核对原文")),
        }
    }

    /// 诊断通道独立于索引和版本支持。无法确认归属时只提供路径，交由外部编辑器检查。
    pub fn read_original(&self, path: &Path) -> io::Result<Arc<str>> {
        self.check()?;
        let text = self.raw(path)?;
        if !Document::belongs_to(self.workspace(), self.layout(), &text) {
            return Err(io::Error::other(
                "无法唯一核对文档归属，请在外部编辑器检查文件",
            ));
        }
        self.check()?;
        Ok(text)
    }

    /// 自动发现工作区根及已登记仓库下的顶层 Markdown 与通用项目/架构文档目录（严格只读与有界）。
    pub(super) fn project_paths(&self) -> BTreeSet<PathBuf> {
        let mut paths = BTreeSet::new();
        if !self.layout().show_project_docs {
            return paths;
        }
        let ws_root = &self.entry.root.path;
        let vault_root = self.root();
        if require_directory(ws_root).is_err()
            || ws_root.canonicalize().ok().as_deref() != Some(ws_root.as_path())
        {
            return paths;
        }
        let mut bases = BTreeSet::new();
        bases.insert(PathBuf::new());
        if let Ok(profile) = self.registry.read(&self.entry) {
            for repo in profile.repositories {
                let rel = repo.relative_path;
                if rel != Path::new(".")
                    && !rel.as_os_str().is_empty()
                    && rel.components().all(|c| matches!(c, Component::Normal(_)))
                {
                    bases.insert(rel);
                }
            }
        }
        let skip_dir = |name: &str, full: &Path| {
            name.starts_with('.')
                || PROJECT_SKIP_DIRS
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(name))
                || full.starts_with(vault_root)
        };
        let mut stack: Vec<(PathBuf, usize)> = Vec::new();
        for base_rel in bases {
            let base_dir = if base_rel.as_os_str().is_empty() {
                ws_root.to_path_buf()
            } else {
                ws_root.join(&base_rel)
            };
            if require_directory(&base_dir).is_err()
                || base_dir.canonicalize().ok().as_deref() != Some(base_dir.as_path())
                || base_dir.starts_with(vault_root)
            {
                continue;
            }
            let Ok(rd) = fs::read_dir(&base_dir) else {
                continue;
            };
            for entry in rd.flatten() {
                if paths.len() >= MAX_PROJECT_DOCS {
                    return paths;
                }
                let os_name = entry.file_name();
                if os_name.as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                let Some(name) = os_name.to_str() else {
                    continue;
                };
                let Ok(ty) = entry.file_type() else {
                    continue;
                };
                if ty.is_symlink() {
                    continue;
                }
                let rel = if base_rel.as_os_str().is_empty() {
                    PathBuf::from(name)
                } else {
                    base_rel.join(name)
                };
                let full = ws_root.join(&rel);
                if full.starts_with(vault_root) {
                    continue;
                }
                if ty.is_file() {
                    let virt = PathBuf::from(PROJECT_PREFIX).join(&rel);
                    if self.layout().kind(&virt) == Some(Kind::Project) {
                        paths.insert(virt);
                    }
                } else if ty.is_dir()
                    && !skip_dir(name, &full)
                    && !self.layout().is_excluded_path(&rel)
                    && self.layout().is_project_doc_dir(name)
                {
                    stack.push((rel, 1));
                }
            }
        }
        while let Some((rel_dir, depth)) = stack.pop() {
            if depth > MAX_PROJECT_DEPTH || paths.len() >= MAX_PROJECT_DOCS {
                continue;
            }
            let full_dir = ws_root.join(&rel_dir);
            if require_directory(&full_dir).is_err()
                || full_dir.canonicalize().ok().as_deref() != Some(full_dir.as_path())
                || full_dir.starts_with(vault_root)
            {
                continue;
            }
            let Ok(rd) = fs::read_dir(&full_dir) else {
                continue;
            };
            for entry in rd.flatten() {
                if paths.len() >= MAX_PROJECT_DOCS {
                    return paths;
                }
                let os_name = entry.file_name();
                if os_name.as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                let Some(name) = os_name.to_str() else {
                    continue;
                };
                let Ok(ty) = entry.file_type() else {
                    continue;
                };
                if ty.is_symlink() {
                    continue;
                }
                let rel = rel_dir.join(name);
                let full = ws_root.join(&rel);
                if full.starts_with(vault_root) {
                    continue;
                }
                if ty.is_dir() {
                    if !skip_dir(name, &full)
                        && !self.layout().is_excluded_path(&rel)
                        && depth < MAX_PROJECT_DEPTH
                    {
                        stack.push((rel, depth + 1));
                    }
                } else if ty.is_file() {
                    let virt = PathBuf::from(PROJECT_PREFIX).join(&rel);
                    if self.layout().kind(&virt) == Some(Kind::Project) {
                        paths.insert(virt);
                    }
                }
            }
        }
        paths
    }

    /// 有界遍历所有 `visible` 的额外加入文档目录，跳过软链、隐藏项、排除目录与敏感文件。
    pub(super) fn extra_paths(&self) -> BTreeSet<PathBuf> {
        let mut paths = BTreeSet::new();
        for extra in &self.layout().extra_dirs {
            if !extra.visible {
                continue;
            }
            let Ok((extra_root, _)) = self.resolve_extra_dir(&extra.id) else {
                continue;
            };
            let mut stack = vec![(PathBuf::new(), 0usize)];
            while let Some((rel_dir, depth)) = stack.pop() {
                if depth > MAX_EXTRA_DEPTH || paths.len() >= MAX_EXTRA_DOCS {
                    break;
                }
                let full_dir = if rel_dir.as_os_str().is_empty() {
                    extra_root.clone()
                } else {
                    extra_root.join(&rel_dir)
                };
                if require_directory(&full_dir).is_err()
                    || full_dir.canonicalize().ok().as_deref() != Some(full_dir.as_path())
                {
                    continue;
                }
                let Ok(rd) = fs::read_dir(&full_dir) else {
                    continue;
                };
                for entry in rd.flatten() {
                    if paths.len() >= MAX_EXTRA_DOCS {
                        return paths;
                    }
                    let os_name = entry.file_name();
                    if os_name.as_encoded_bytes().starts_with(b".") {
                        continue;
                    }
                    let Some(name) = os_name.to_str() else {
                        continue;
                    };
                    let Ok(ty) = entry.file_type() else {
                        continue;
                    };
                    if ty.is_symlink() {
                        continue;
                    }
                    let rel = if rel_dir.as_os_str().is_empty() {
                        PathBuf::from(name)
                    } else {
                        rel_dir.join(name)
                    };
                    if ty.is_dir() {
                        let skip = self.layout().is_excluded_path(&rel);
                        if !skip && depth < MAX_EXTRA_DEPTH {
                            stack.push((rel, depth + 1));
                        }
                    } else if ty.is_file() {
                        let virt = PathBuf::from(gitspace_domain::documents::EXTRA_PREFIX)
                            .join(&extra.id)
                            .join(&rel);
                        if !is_sensitive_doc_name(&virt) && self.layout().kind(&virt).is_some() {
                            paths.insert(virt);
                        }
                    }
                }
            }
        }
        paths
    }

    /// 轻量探测单篇文档当前的磁盘 `FileStamp`（零全文读取，供编辑态实时检测外部修改）。
    pub fn check_file_stamp(&self, path: &Path) -> io::Result<FileStamp> {
        self.check()?;
        let full = self.location(path, false)?;
        let meta = full.symlink_metadata()?;
        if !meta.is_file() {
            return Err(io::Error::other("目标不是普通文件"));
        }
        Ok(FileStamp::from_meta(&meta))
    }

    /// 按决策 3A 安全落盘粘贴/拖入的本地图片：
    /// 需求目录内文档存入 `<需求目录>/assets/`；普通知识文档存入 `<文档所在目录>/assets/`。
    /// 返回 `(绝对路径, 相对文档的 Markdown 引用路径)`。
    pub fn save_pasted_image(
        &self,
        doc_path: &Path,
        filename_hint: &str,
        bytes: &[u8],
    ) -> io::Result<(PathBuf, String)> {
        self.check()?;
        if bytes.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "图片数据为空"));
        }
        if bytes.len() as u64 > MAX_ASSET_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "粘贴图片超过 16 MiB 上限",
            ));
        }
        let Some(inferred_ext) = infer_image_ext(bytes) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "数据不是受支持的图片格式（仅支持 png/jpg/jpeg/webp/gif）",
            ));
        };
        let _lock = self.registry.lock_workspace(self.workspace())?;
        self.check()?;
        let base_write = self.layout().write_policy(doc_path, None, None);
        if !base_write.is_writable() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                base_write.reason_text(),
            ));
        }
        let doc_abs = self.location(doc_path, false)?;
        let doc_meta = doc_abs.symlink_metadata()?;
        if !doc_meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "目标文档不是普通文件或为符号链接",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if doc_meta.nlink() != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "目标文档存在额外硬链接，拒绝写入附件",
                ));
            }
        }
        // fail-closed 复核磁盘最新文档（及所属需求全部主文档）写权限，防止向已完成/已结案的冻结需求写入附件。
        let raw = self.raw(doc_path)?;
        let parsed = Document::parse(self.workspace(), self.layout(), doc_path, &raw)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if !parsed.write_policy.is_writable() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                parsed.write_policy.reason_text(),
            ));
        }
        let vault_canon = self.root().canonicalize()?;
        if let Some(req_id) = self.layout().owner_requirement_id(doc_path) {
            let req_dir = self.resolve_requirement_dir(&req_id)?;
            for entry in fs::read_dir(&req_dir)? {
                let entry = entry?;
                let meta = entry.path().symlink_metadata()?;
                if !meta.file_type().is_file() {
                    continue;
                }
                let entry_canon = entry.path().canonicalize()?;
                let Ok(rel) = entry_canon.strip_prefix(&vault_canon) else {
                    continue;
                };
                if self.layout().kind(rel) == Some(Kind::Requirement) {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        if meta.nlink() != 1 {
                            return Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "需求主文档存在额外硬链接，拒绝写入附件",
                            ));
                        }
                    }
                    let req_raw = self.raw(rel)?;
                    let req_doc = Document::parse(self.workspace(), self.layout(), rel, &req_raw)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    if !req_doc.write_policy.is_writable() {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            req_doc.write_policy.reason_text(),
                        ));
                    }
                }
            }
        }
        let doc_parent = doc_abs
            .parent()
            .ok_or_else(|| io::Error::other("无法定位文档所在目录"))?;
        let anchor_root = if let Some((extra_id, _)) = parse_extra_path(doc_path) {
            self.resolve_extra_dir(extra_id)?.0
        } else {
            self.root().canonicalize()?
        };
        let base_dir = if let Some(req_id) = self.layout().owner_requirement_id(doc_path) {
            self.resolve_requirement_dir(&req_id)
                .unwrap_or_else(|_| doc_parent.to_path_buf())
        } else {
            doc_parent.to_path_buf()
        };
        let base_canon = base_dir.canonicalize()?;
        if !base_canon.starts_with(&anchor_root) {
            return Err(io::Error::other("目标目录越出允许边界"));
        }
        let assets_dir = base_canon.join("assets");
        match assets_dir.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&assets_dir)?,
            Err(e) => return Err(e),
            Ok(m) if !m.is_dir() => {
                return Err(io::Error::other("assets 不是普通目录或为符号链接"));
            }
            Ok(_) => {}
        }
        let assets_canon = assets_dir.canonicalize()?;
        if !assets_canon.starts_with(&anchor_root) {
            return Err(io::Error::other("assets 目录越出允许边界"));
        }
        // 始终以真实魔数扩展名为准，清洗仅针对 stem，避免纯中文名丢失 `.png`/`.jpg`。
        let stem_hint = Path::new(filename_hint)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("image");
        let safe_name = sanitize_asset_filename(&format!("{stem_hint}.{inferred_ext}"));
        let ts_slug = jiff::Zoned::now().strftime("%Y%m%d-%H%M%S").to_string();
        let mut fname = format!("{ts_slug}-{safe_name}");
        let mut dest = assets_canon.join(&fname);
        let mut seq = 1usize;
        while dest.symlink_metadata().is_ok() {
            fname = format!("{ts_slug}-{seq}-{safe_name}");
            dest = assets_canon.join(&fname);
            seq += 1;
        }
        let mut temp = tempfile::NamedTempFile::new_in(&assets_canon)?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&dest).map_err(|e| e.error)?;
        #[cfg(unix)]
        File::open(&assets_canon)?.sync_all()?;
        // 计算相对于文档所在目录的 Markdown 路径（如需求子目录 `notes/a.md` 返回 `../assets/...`）。
        let doc_parent_canon = doc_parent.canonicalize()?;
        let rel_md = if let Ok(sub) = assets_canon.strip_prefix(&doc_parent_canon) {
            format!("{}/{fname}", sub.display().to_string().replace('\\', "/"))
        } else if let Ok(up) = doc_parent_canon.strip_prefix(&base_canon) {
            let prefix = "../".repeat(up.components().count());
            format!("{prefix}assets/{fname}")
        } else {
            format!("assets/{fname}")
        };
        Ok((dest, rel_md))
    }

    /// 安全解析文档正文引用的本地相对图片路径（先百分号解码，允许边界内 `..`，拦截符号链接、硬链接与超限文件）。
    pub fn resolve_local_image(&self, doc_path: &Path, raw_rel: &str) -> Option<PathBuf> {
        let trimmed = raw_rel.trim();
        if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains('\\') {
            return None;
        }
        let raw_clean = trimmed.split(['#', '?']).next()?.trim();
        let decoded = decode_percent_utf8_ws(raw_clean)?;
        if decoded.is_empty()
            || decoded.starts_with('/')
            || decoded.contains('\\')
            || decoded.chars().any(char::is_control)
        {
            return None;
        }
        let rel = Path::new(&decoded);
        let ext_ok = rel.extension().and_then(|s| s.to_str()).is_some_and(|e| {
            let lower = e.to_ascii_lowercase();
            gitspace_domain::documents::IMAGE_EXTENSIONS.contains(&lower.as_str())
        });
        if !ext_ok {
            return None;
        }
        let (anchor_root, doc_abs) = if let Some(proj_rel) = strip_project_prefix(doc_path) {
            (
                self.workspace_root().canonicalize().ok()?,
                self.workspace_root().join(proj_rel),
            )
        } else if let Some((extra_id, extra_rel)) = parse_extra_path(doc_path) {
            let (base, _) = self.resolve_extra_dir(extra_id).ok()?;
            (base.clone(), base.join(extra_rel))
        } else {
            (self.root().canonicalize().ok()?, self.root().join(doc_path))
        };
        let parent = doc_abs.parent()?.canonicalize().ok()?;
        let mut normalized = parent.clone();
        for comp in rel.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => normalized.push(seg),
                Component::ParentDir => {
                    if !normalized.pop() || !normalized.starts_with(&anchor_root) {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        // 兼容 Obsidian 简写 `![[diagram.svg]]`：单段文件名同级未找到时回退探测同级 `assets/` 目录。
        let is_single_segment = rel
            .components()
            .filter(|c| !matches!(c, Component::CurDir))
            .count()
            == 1
            && rel
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
        if !normalized.exists()
            && is_single_segment
            && let Some(fname) = rel.file_name()
        {
            let fallback = parent.join("assets").join(fname);
            if fallback.exists() {
                normalized = fallback;
            }
        }
        let meta = normalized.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > MAX_ASSET_BYTES {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 {
                return None;
            }
        }
        let canon = normalized.canonicalize().ok()?;
        if !canon.starts_with(&anchor_root) {
            return None;
        }
        Some(canon)
    }

    /// 从文档库根目录遍历全部非隐藏 Markdown 与启用的脚本文档，并合并项目文档与额外目录。
    /// 遇孤立符号链接文件安全跳过并记入 `skipped_symlinks`；若已有索引目录被替换为符号链接则报错阻断。
    pub(super) fn paths(&self, previous: Option<&Shelf>) -> io::Result<ScannedPaths> {
        let mut dirs = vec![PathBuf::new()];
        let mut paths = BTreeSet::new();
        let mut skipped_symlinks = Vec::new();
        let mut truncated = false;
        let mut skipped_count = 0usize;
        while let Some(relative) = dirs.pop() {
            let dir = if relative.as_os_str().is_empty() {
                self.root().to_path_buf()
            } else {
                self.root().join(&relative)
            };
            if require_directory(&dir).is_err()
                || dir.canonicalize().ok().as_deref() != Some(dir.as_path())
            {
                return Err(io::Error::other(
                    "文档库内目录已改变或存在符号链接，已停止索引",
                ));
            }
            let Ok(rd) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in rd {
                let Ok(entry) = entry else {
                    continue;
                };
                if entry.file_name().as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                let path = if relative.as_os_str().is_empty() {
                    PathBuf::from(entry.file_name())
                } else {
                    relative.join(entry.file_name())
                };
                if is_project_path(&path) || is_extra_path(&path) {
                    continue;
                }
                let Ok(ty) = entry.file_type() else {
                    continue;
                };
                if ty.is_symlink() {
                    // 已有被索引文档的目录被替换为软链时仍硬拦截，防止整批误判为删除。
                    let had_children = previous
                        .is_some_and(|old| old.sources.keys().any(|k| k.starts_with(&path)));
                    if had_children {
                        return Err(io::Error::other(format!(
                            "文档库内已有目录被替换为符号链接（{}），请恢复原目录后重试",
                            path.display()
                        )));
                    }
                    skipped_symlinks.push(path);
                    continue;
                }
                if ty.is_dir() {
                    let excluded = self.layout().is_excluded_path(&path);
                    if !excluded && path.components().count() <= 32 {
                        dirs.push(path);
                    }
                } else if ty.is_file() && self.layout().kind(&path).is_some() {
                    if paths.len() >= MAX_VAULT_SCAN_FILES {
                        truncated = true;
                        skipped_count += 1;
                        continue;
                    }
                    paths.insert(path);
                }
            }
        }
        for p in self.project_paths() {
            if paths.len() >= MAX_VAULT_SCAN_FILES {
                truncated = true;
                skipped_count += 1;
            } else {
                paths.insert(p);
            }
        }
        for p in self.extra_paths() {
            if paths.len() >= MAX_VAULT_SCAN_FILES {
                truncated = true;
                skipped_count += 1;
            } else {
                paths.insert(p);
            }
        }
        Ok(ScannedPaths {
            paths,
            skipped_symlinks,
            truncated,
            skipped_count,
        })
    }

    /// 监听按路径合并。项目文档异常绝不污染 `sources` / `issues` 以免冻结文档库索引。
    pub(crate) fn collect(
        &self,
        previous: Option<&Shelf>,
        changed: Option<&BTreeSet<PathBuf>>,
    ) -> io::Result<Sources> {
        Ok(self
            .collect_cancellable(previous, changed, &CancelToken::new())?
            .sources)
    }

    /// 可取消的文档收集：每 64 个文件检查取消令牌，基于文件元数据指纹零读取复用未改文档，
    /// 对已完成父目录校验的普通文档避免重复 `canonicalize`，并将硬链接/非 UTF-8/超大/二进制记入跳过统计。
    pub(crate) fn collect_cancellable(
        &self,
        previous: Option<&Shelf>,
        changed: Option<&BTreeSet<PathBuf>>,
        cancel: &CancelToken,
    ) -> io::Result<CollectedSources> {
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
        }
        self.check()?;
        let mut sources = Sources::new();
        let mut stamps = BTreeMap::new();
        let mut skipped_large = 0usize;
        let mut skipped_count = 0usize;
        let mut skipped_samples = Vec::new();
        let mut reused_cached = 0usize;
        let mut truncated = false;
        let (paths, skipped_symlinks) = if let (Some(old), Some(paths)) = (previous, changed) {
            sources = old.sources.clone();
            stamps = old.stamps.clone();
            (paths.clone(), old.skipped_symlinks.clone())
        } else {
            let scanned = self.paths(previous)?;
            truncated = scanned.truncated;
            skipped_count = scanned.skipped_count;
            (scanned.paths, scanned.skipped_symlinks)
        };
        for (idx, path) in paths.into_iter().enumerate() {
            if idx.is_multiple_of(64) && cancel.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
            }
            let is_proj = is_project_path(&path);
            let is_ext = is_extra_path(&path);
            let project = is_proj
                || parse_extra_path(&path)
                    .and_then(|(id, _)| self.layout().extra_dir(id))
                    .is_some_and(|d| !d.writable);
            // 全量扫描时 `paths()` 已逐级核验文档库父目录与软链，直接 `join` 免去每文件两次 `canonicalize`。
            let file_path = if changed.is_none() && !is_proj && !is_ext {
                Ok(self.root().join(&path))
            } else {
                self.location(&path, false)
            };
            let file = match file_path {
                Ok(f) => f,
                Err(_) if project => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound && changed.is_some() => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Err(e) => {
                    sources.insert(path.clone(), Err(e.to_string()));
                    stamps.remove(&path);
                    continue;
                }
            };
            let meta = file.symlink_metadata();
            let stamp = match meta {
                Err(_) if project => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound && changed.is_some() => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Ok(ref m) if m.is_file() => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        if m.nlink() != 1 {
                            sources.remove(&path);
                            stamps.remove(&path);
                            if !project {
                                record_skip_sample(
                                    &mut skipped_samples,
                                    &mut skipped_count,
                                    &path,
                                    "硬链接",
                                );
                            }
                            continue;
                        }
                    }
                    FileStamp::from_meta(m)
                }
                Ok(_) => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    if !project {
                        record_skip_sample(
                            &mut skipped_samples,
                            &mut skipped_count,
                            &path,
                            "非普通文件",
                        );
                    }
                    continue;
                }
                Err(e) => {
                    sources.insert(path.clone(), Err(e.to_string()));
                    stamps.remove(&path);
                    continue;
                }
            };
            // 仅在全量扫描（非监听显式标记变更路径）时复用元数据未变的缓存页，避免粗粒度 mtime 漏读同秒等长修改。
            if changed.is_none()
                && let Some(old) = previous
                && old.stamps.get(&path) == Some(&stamp)
                && let Some(Ok(page)) = old.sources.get(&path)
            {
                sources.insert(path.clone(), Ok(page.clone()));
                stamps.insert(path, stamp);
                reused_cached += 1;
                continue;
            }
            // 纯图片文档跳过文本/UTF-8 读取，仅按元数据建档并限制在 `MAX_ASSET_BYTES` 以内。
            if self
                .layout()
                .doc_format(&path)
                .is_some_and(|f| f.is_image())
            {
                if stamp.size > MAX_ASSET_BYTES {
                    skipped_large += 1;
                    record_skip_sample(
                        &mut skipped_samples,
                        &mut skipped_count,
                        &path,
                        "超过 16 MiB",
                    );
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                let parsed = Page::parse_image(
                    self.workspace(),
                    self.layout(),
                    path.clone(),
                    stamp.size,
                    stamp.modified_ns,
                )
                .map(Arc::new);
                if project && parsed.is_err() {
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                stamps.insert(path.clone(), stamp);
                sources.insert(path, parsed);
                continue;
            }
            if stamp.size > LIMIT {
                skipped_large += 1;
                record_skip_sample(
                    &mut skipped_samples,
                    &mut skipped_count,
                    &path,
                    "超过 4 MiB",
                );
                sources.remove(&path);
                stamps.remove(&path);
                continue;
            }
            let (raw, actual_stamp) = match self.raw_checked_at(&file, true) {
                Ok((RawRead::SkippedLargeOrBinary, _)) => {
                    skipped_large += 1;
                    record_skip_sample(
                        &mut skipped_samples,
                        &mut skipped_count,
                        &path,
                        "超大或二进制",
                    );
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Ok((RawRead::SkippedNonUtf8, _)) => {
                    record_skip_sample(
                        &mut skipped_samples,
                        &mut skipped_count,
                        &path,
                        "非 UTF-8 编码",
                    );
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Ok((RawRead::Text(text), s)) => (text, s),
                Err(_) if project => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound && changed.is_some() => {
                    sources.remove(&path);
                    stamps.remove(&path);
                    continue;
                }
                Err(e) => {
                    sources.insert(path.clone(), Err(e.to_string()));
                    stamps.remove(&path);
                    continue;
                }
            };
            let parsed = match previous.and_then(|old| old.sources.get(&path)) {
                Some(Ok(page)) if raw == page.raw => {
                    reused_cached += 1;
                    Ok(page.clone())
                }
                _ => Page::parse(self.workspace(), self.layout(), path.clone(), raw).map(Arc::new),
            };
            if project && parsed.is_err() {
                sources.remove(&path);
                stamps.remove(&path);
                continue;
            }
            stamps.insert(path.clone(), actual_stamp);
            sources.insert(path, parsed);
        }
        self.check()?;
        Ok(CollectedSources {
            sources,
            stamps,
            skipped_large,
            skipped_count,
            truncated,
            skipped_samples,
            reused_cached,
            skipped_symlinks,
        })
    }

    /// 核对全部文件。强制重建只替换验证通过的临时索引。
    pub fn refresh(&self, old: Option<&Shelf>, rebuild: bool) -> io::Result<Shelf> {
        self.update_cancellable(old, None, rebuild, &CancelToken::new())
    }

    /// 可取消的全量文档核对，支持超大/二进制快跳与元数据指纹复用。
    pub fn refresh_cancellable(
        &self,
        old: Option<&Shelf>,
        rebuild: bool,
        cancel: &CancelToken,
    ) -> io::Result<Shelf> {
        self.update_cancellable(old, None, rebuild, cancel)
    }

    /// 可取消的文档扫描与索引发布实现（无全局锁；仅在 SQLite 投影阶段持有轻量 `vault-index.lock`）。
    pub(super) fn update_cancellable(
        &self,
        old: Option<&Shelf>,
        paths: Option<&BTreeSet<PathBuf>>,
        rebuild: bool,
        cancel: &CancelToken,
    ) -> io::Result<Shelf> {
        if old.is_some_and(|s| s.library.workspace != self.workspace()) {
            return Err(io::Error::other("不允许跨区增量更新"));
        }
        self.update_cancellable_locked(old, paths, rebuild, cancel)
    }

    /// 扫描文档并仅在 SQLite 索引投影阶段短时获取 `vault-index.lock`（锁忙时保留内存快照不失败）。
    pub(super) fn update_cancellable_locked(
        &self,
        old: Option<&Shelf>,
        paths: Option<&BTreeSet<PathBuf>>,
        rebuild: bool,
        cancel: &CancelToken,
    ) -> io::Result<Shelf> {
        let collected = self.collect_cancellable(old, paths, cancel)?;
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "文档索引已取消"));
        }
        let library = Arc::new(Library::assemble(self.workspace(), &collected.sources));
        let revision = library.fingerprint()?;
        let mut shelf = Shelf {
            library,
            sources: collected.sources,
            stamps: collected.stamps,
            skipped_large: collected.skipped_large,
            skipped_count: collected.skipped_count,
            truncated: collected.truncated,
            skipped_samples: collected.skipped_samples,
            skipped_symlinks: collected.skipped_symlinks,
            reused_cached: collected.reused_cached,
            revision,
            warning: None,
        };
        let has_identity_conflict = shelf.library.issues.values().any(|msg| {
            msg.contains("重复 ID")
                || msg.contains("工作区或路径不符")
                || msg.contains("工作区不匹配")
                || msg.contains("不支持此文档版本")
                || msg.contains("schema_version")
        });
        if !has_identity_conflict {
            match self.registry.lock_vault_index(self.workspace(), cancel) {
                Ok(_idx_lock) => {
                    if let Err(error) = self.project_cancellable(&shelf, rebuild, cancel) {
                        if error.kind() == io::ErrorKind::Interrupted {
                            return Err(error);
                        }
                        shelf.warning = Some(format!("索引未更新，改用原文查询 · {error}"));
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => return Err(err),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    shelf.warning = Some("索引正由其他任务更新，本次先行展示最新原文".into());
                }
                Err(err) => {
                    shelf.warning = Some(format!("索引暂不可用，改用原文查询 · {err}"));
                }
            }
            if !shelf.library.issues.is_empty() && shelf.warning.is_none() {
                shelf.warning = Some(format!(
                    "有 {} 篇文档未通过解析校验，已索引其余有效文档",
                    shelf.library.issues.len()
                ));
            }
        } else {
            shelf.warning = Some("有文档未通过校验，保留上次有效索引".into());
        }
        self.check()?;
        Ok(shelf)
    }
}
