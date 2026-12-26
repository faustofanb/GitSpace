//! 需求交接摘要、原始需求归档、附件安全写入、恢复副本清理与知识沉淀。

use super::*;

/// 滚动 `handoff.md` 的单行上限（防止交接文档随轮次无限膨胀）。
pub const MAX_HANDOFF_LINES: usize = 120;
/// 原始需求附件单张图片上限（16 MiB）。
pub(super) const MAX_ASSET_BYTES: u64 = 16 * 1024 * 1024;
/// 允许附着到 `assets/` 的图片扩展名白名单（小写）。
pub(super) const ALLOWED_IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif"];

/// 需求会话滚动交接摘要（覆盖式写入 `<req_dir>/handoff.md`，固定五段结构，硬上限 120 行）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffDigest {
    /// 所属需求 ID。
    pub req_id: String,
    /// 更新时间戳（ISO 或本地可读时间，留空时自动填入当前时间）。
    #[serde(default)]
    pub updated_at: String,
    /// 当前目标与范围（单段或简短要点）。
    pub goal: String,
    /// 已完成的关键变更或里程碑。
    #[serde(default)]
    pub completed: Vec<String>,
    /// 已敲定的关键设计/业务决策。
    #[serde(default)]
    pub decisions: Vec<String>,
    /// 当前阻塞项、未决风险或外部依赖。
    #[serde(default)]
    pub blockers_or_risks: Vec<String>,
    /// 下一轮立即可执行的动作。
    #[serde(default)]
    pub next_actions: Vec<String>,
    /// 关联证据引用（文件、提交、测试或日志路径）。
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

/// 需求目录三层产物快照（原始需求 / 滚动 Handoff / 图片资产 / 其他子文档）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequirementArtifacts {
    /// 所属需求 ID。
    pub req_id: String,
    /// 需求目录绝对路径。
    pub req_dir: PathBuf,
    /// 是否存在 `原始需求.md`。
    pub has_original: bool,
    /// 是否存在 `handoff.md`。
    pub has_handoff: bool,
    /// `handoff.md` 当前行数（不存在时为 `0`）。
    pub handoff_lines: usize,
    /// `assets/` 目录下的合法图片文件名清单（已排序）。
    pub assets: Vec<String>,
    /// 需求目录下除主档、`原始需求.md`、`handoff.md` 外的普通文档文件名清单（已排序）。
    pub extra_docs: Vec<String>,
}

/// 在已定位的需求目录内轻量检查三层产物（跳过符号链接与隐藏文件）。
pub fn inspect_requirement_dir_artifacts(req_id: &str, req_dir: &Path) -> RequirementArtifacts {
    let mut info = RequirementArtifacts {
        req_id: req_id.to_owned(),
        req_dir: req_dir.to_path_buf(),
        ..RequirementArtifacts::default()
    };
    let original_path = req_dir.join("原始需求.md");
    if original_path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        info.has_original = true;
    }
    let handoff_path = req_dir.join("handoff.md");
    if handoff_path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        info.has_handoff = true;
        if let Ok(raw) = read_regular(&handoff_path, 128 * 1024) {
            info.handoff_lines = String::from_utf8_lossy(&raw).lines().count();
        }
    }
    let assets_dir = req_dir.join("assets");
    if assets_dir.symlink_metadata().is_ok_and(|m| m.is_dir())
        && let Ok(rd) = fs::read_dir(&assets_dir)
    {
        for entry in rd.flatten() {
            let Ok(ty) = entry.file_type() else {
                continue;
            };
            if !ty.is_file() || ty.is_symlink() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if Path::new(&name)
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(is_allowed_image_ext)
            {
                info.assets.push(name);
            }
        }
        info.assets.sort();
    }
    if let Ok(rd) = fs::read_dir(req_dir) {
        for entry in rd.flatten() {
            let Ok(ty) = entry.file_type() else {
                continue;
            };
            if !ty.is_file() || ty.is_symlink() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.starts_with('.')
                || name == "需求.md"
                || name == "原始需求.md"
                || name == "handoff.md"
            {
                continue;
            }
            info.extra_docs.push(name);
        }
        info.extra_docs.sort();
    }
    info
}

/// 将 `HandoffDigest` 渲染为固定五段结构的 Markdown，按段分配行预算以保证 `<= 120` 行且不截断「下一步」。
pub fn format_handoff_markdown(digest: &HandoffDigest) -> String {
    let ts = if digest.updated_at.trim().is_empty() {
        jiff::Zoned::now()
            .strftime("%Y-%m-%d %H:%M:%S %z")
            .to_string()
    } else {
        digest.updated_at.trim().to_owned()
    };
    let clean_inline = |s: &str| s.replace('\r', "").replace('\n', " ").trim().to_owned();
    let has_evidence = digest.evidence_refs.iter().any(|s| !s.trim().is_empty());

    // 固定框架行：标题(2)+说明(2)+目标(3)+四/五段标题与空行(15或18)。
    let section_count = if has_evidence { 5 } else { 4 };
    let header_lines = 4 + 3 + section_count * 2;
    let total_item_budget = MAX_HANDOFF_LINES
        .saturating_sub(header_lines)
        .max(section_count);

    let raw_sections: Vec<(&str, Vec<String>, usize)> = {
        let mut secs = vec![
            (
                "2. 已完成",
                digest
                    .completed
                    .iter()
                    .map(|s| clean_inline(s))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>(),
                18usize,
            ),
            (
                "3. 关键决策",
                digest
                    .decisions
                    .iter()
                    .map(|s| clean_inline(s))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>(),
                16usize,
            ),
            (
                "4. 阻塞与风险",
                digest
                    .blockers_or_risks
                    .iter()
                    .map(|s| clean_inline(s))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>(),
                14usize,
            ),
            (
                "5. 下一步",
                digest
                    .next_actions
                    .iter()
                    .map(|s| clean_inline(s))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>(),
                14usize,
            ),
        ];
        if has_evidence {
            secs.push((
                "证据引用",
                digest
                    .evidence_refs
                    .iter()
                    .map(|s| clean_inline(s))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>(),
                14usize,
            ));
        }
        secs
    };

    // 先为每段分配保底行（至少 1 行，且「下一步」优先保留至少 4 行或实际条数），再按需分配剩余预算。
    let mut allocs: Vec<usize> = raw_sections
        .iter()
        .map(|(title, items, cap)| {
            let need = items.len().clamp(1, *cap);
            if *title == "5. 下一步" {
                need.min(4)
            } else {
                need.min(2)
            }
        })
        .collect();
    let mut used: usize = allocs.iter().sum();
    if used < total_item_budget {
        let mut spare = total_item_budget - used;
        for (i, (_, items, cap)) in raw_sections.iter().enumerate() {
            let want = items.len().clamp(1, *cap);
            if want > allocs[i] && spare > 0 {
                let extra = (want - allocs[i]).min(spare);
                allocs[i] += extra;
                spare -= extra;
            }
        }
    } else if used > total_item_budget {
        for a in &mut allocs {
            if used <= total_item_budget {
                break;
            }
            if *a > 1 {
                *a -= 1;
                used -= 1;
            }
        }
    }

    let mut lines: Vec<String> = Vec::with_capacity(MAX_HANDOFF_LINES);
    lines.push(format!(
        "# {} · Handoff 交接摘要",
        clean_inline(&digest.req_id)
    ));
    lines.push(String::new());
    lines.push(format!(
        "> 更新时间：{ts}  |  覆盖式滚动摘要（上限 {MAX_HANDOFF_LINES} 行）"
    ));
    lines.push(String::new());
    lines.push("## 1. 目标".into());
    let goal = clean_inline(&digest.goal);
    lines.push(if goal.is_empty() {
        "（待补充）".into()
    } else {
        goal
    });
    lines.push(String::new());
    for (idx, (title, items, _)) in raw_sections.iter().enumerate() {
        lines.push(format!("## {title}"));
        let max_items = allocs[idx].max(1);
        if items.is_empty() {
            lines.push("- （暂无）".into());
        } else if items.len() <= max_items {
            for item in items {
                lines.push(format!("- {item}"));
            }
        } else {
            let show = max_items.saturating_sub(1);
            for item in items.iter().take(show) {
                lines.push(format!("- {item}"));
            }
            let omitted = items.len() - show;
            lines.push(format!("- …（已压缩省略 {omitted} 条旧条目）"));
        }
        lines.push(String::new());
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

pub(super) fn infer_image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

pub(super) fn ext_for_path(path: &Path) -> &str {
    path.extension()
        .and_then(|s| s.to_str())
        .filter(|s| gitspace_domain::documents::valid_extension(s))
        .unwrap_or("md")
}

/// 限制恢复副本目录总量（最多 128 个文件、总计 32 MiB，优先淘汰最旧文件）。
pub(super) fn prune_recovery_dir(history: &Path) {
    const MAX_RECOVERY_FILES: usize = 128;
    const MAX_RECOVERY_BYTES: u64 = 32 * 1024 * 1024;
    let Ok(entries) = fs::read_dir(history) else {
        return;
    };
    let mut items = Vec::new();
    let mut total_bytes = 0u64;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        total_bytes = total_bytes.saturating_add(len);
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        items.push((modified, len, entry.path()));
    }
    items.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut kept_bytes = 0u64;
    for (idx, (_, len, path)) in items.into_iter().enumerate() {
        if idx < MAX_RECOVERY_FILES && kept_bytes.saturating_add(len) <= MAX_RECOVERY_BYTES {
            kept_bytes = kept_bytes.saturating_add(len);
        } else {
            let _ = fs::remove_file(path);
        }
    }
    let _ = total_bytes;
}

pub(super) fn backup_recovery_copy(
    data_dir: &Path,
    doc_id: &str,
    ext: &str,
    old_bytes: &[u8],
) -> io::Result<()> {
    let history = data_dir.join("recovery");
    match private_directory(&history) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => require_directory(&history)?,
        Err(e) => return Err(e),
    }
    let name = format!("{doc_id}-{}.{ext}", Uuid::new_v4());
    let mut temp = tempfile::NamedTempFile::new_in(&history)?;
    temp.write_all(old_bytes)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(history.join(name))
        .map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(&history)?.sync_all()?;
    prune_recovery_dir(&history);
    Ok(())
}

pub(super) fn is_allowed_image_ext(ext: &str) -> bool {
    let lower = ext.trim().to_ascii_lowercase();
    ALLOWED_IMAGE_EXTS.iter().any(|e| *e == lower)
}

/// 安全 URL 百分号解码（仅返回合法 UTF-8）。
pub(super) fn decode_percent_utf8_ws(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Ok(hi), Ok(lo)) = (
                std::str::from_utf8(&bytes[i + 1..i + 2]),
                std::str::from_utf8(&bytes[i + 2..i + 3]),
            )
            && let (Ok(h), Ok(l)) = (u8::from_str_radix(hi, 16), u8::from_str_radix(lo, 16))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

pub(super) fn sanitize_asset_filename(name: &str) -> String {
    let path = Path::new(name.trim());
    let raw_stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let raw_ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()));
    let stem_clean: String = raw_stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem_trimmed = stem_clean.trim_matches(|c| c == '.' || c == '_' || c == '-');
    let mut stem = if stem_trimmed.is_empty() {
        "image".to_owned()
    } else {
        stem_trimmed.to_owned()
    };
    if stem.len() > 70 {
        stem.truncate(70);
    }
    match raw_ext {
        Some(ext) => format!("{stem}.{ext}"),
        None => format!("{stem}.png"),
    }
}

pub(super) fn atomic_write_regular(path: &Path, content: &[u8]) -> io::Result<()> {
    if let Ok(meta) = path.symlink_metadata()
        && !meta.is_file()
    {
        return Err(io::Error::other(format!(
            "目标不是普通文件或为符号链接，拒绝写入：{}",
            path.display()
        )));
    }
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("目标文件缺少父目录"))?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(content)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

pub(super) fn validate_req_id_token(req_id: &str) -> io::Result<&str> {
    let id = req_id.trim();
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") || id.len() > 128
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("需求 ID 非法：{id}"),
        ));
    }
    Ok(id)
}

impl LocalVault {
    /// 安全定位指定需求 ID 对应的目录（拒绝符号链接与目录越界）。
    pub fn resolve_requirement_dir(&self, req_id: &str) -> io::Result<PathBuf> {
        self.check()?;
        let id = validate_req_id_token(req_id)?;
        let req_root = self.root().join(&self.binding.layout.requirements);
        if require_directory(&req_root).is_err() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("文档库中未找到需求目录：{}", req_root.display()),
            ));
        }
        let vault_canon = self.root().canonicalize()?;
        let prefix = format!("{id}__");
        let mut stack = vec![(req_root, 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 4 {
                continue;
            }
            if dir.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
                continue;
            }
            let Ok(rd) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in rd.flatten() {
                let Ok(ty) = entry.file_type() else {
                    continue;
                };
                if ty.is_symlink() || !ty.is_dir() {
                    continue;
                }
                let os_name = entry.file_name();
                let Some(name) = os_name.to_str() else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                let full = entry.path();
                if name == id || name.starts_with(&prefix) {
                    let canon = full.canonicalize()?;
                    if !canon.starts_with(&vault_canon) {
                        return Err(io::Error::other(format!(
                            "需求目录越出文档库边界：{}",
                            full.display()
                        )));
                    }
                    return Ok(canon);
                }
                stack.push((full, depth + 1));
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("未找到需求 {id} 的目录，请确认需求已建档"),
        ))
    }

    /// 将索引中的相对路径（含库内、`@project/` 与 `@extra/<id>/`）安全映射为真实磁盘路径。
    pub(super) fn resolve_indexed_disk_path(
        &self,
        vault_root_canon: &Path,
        rel: &Path,
    ) -> Option<PathBuf> {
        if let Some(sub) = strip_project_prefix(rel) {
            if !sub.components().all(|c| matches!(c, Component::Normal(_))) {
                return None;
            }
            return Some(self.entry.root.path.join(sub));
        }
        if let Some((extra_id, sub)) = parse_extra_path(rel) {
            if !sub.components().all(|c| matches!(c, Component::Normal(_))) {
                return None;
            }
            let (base, _) = self.resolve_extra_dir(extra_id).ok()?;
            return Some(base.join(sub));
        }
        if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            return None;
        }
        Some(vault_root_canon.join(rel))
    }

    /// 检查指定需求的三层产物存在状态与附件清单。
    pub fn inspect_requirement_artifacts(&self, req_id: &str) -> io::Result<RequirementArtifacts> {
        let dir = self.resolve_requirement_dir(req_id)?;
        Ok(inspect_requirement_dir_artifacts(req_id.trim(), &dir))
    }

    /// 直接按已知相对需求目录路径检查产物（避免重复遍历整棵 `knowledge/需求/`）。
    pub fn inspect_requirement_dir_artifacts_at(
        &self,
        req_id: &str,
        req_dir_rel: &Path,
    ) -> io::Result<RequirementArtifacts> {
        if !req_dir_rel
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            return self.inspect_requirement_artifacts(req_id);
        }
        let candidate = self.root().join(req_dir_rel);
        if candidate.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            Ok(inspect_requirement_dir_artifacts(req_id.trim(), &candidate))
        } else {
            self.inspect_requirement_artifacts(req_id)
        }
    }

    /// 直接按已知相对需求目录路径读取 `handoff.md`（不存在返回 `Ok(None)`，避免全树遍历）。
    pub fn read_requirement_handoff_at(
        &self,
        req_id: &str,
        req_dir_rel: &Path,
    ) -> io::Result<Option<String>> {
        if !req_dir_rel
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            return self.read_requirement_handoff(req_id);
        }
        let dir = self.root().join(req_dir_rel);
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return self.read_requirement_handoff(req_id);
        }
        let path = dir.join("handoff.md");
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
            Ok(meta) if !meta.is_file() => Err(io::Error::other(format!(
                "handoff.md 不是普通文件或为符号链接：{}",
                path.display()
            ))),
            Ok(_) => {
                let bytes = read_regular(&path, 128 * 1024)?;
                String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
            }
        }
    }

    /// 读取指定需求的 `handoff.md` 内容（不存在时返回 `Ok(None)`）。
    pub fn read_requirement_handoff(&self, req_id: &str) -> io::Result<Option<String>> {
        let dir = self.resolve_requirement_dir(req_id)?;
        let path = dir.join("handoff.md");
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
            Ok(meta) if !meta.is_file() => Err(io::Error::other(format!(
                "handoff.md 不是普通文件或为符号链接：{}",
                path.display()
            ))),
            Ok(_) => {
                let bytes = read_regular(&path, 128 * 1024)?;
                String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
            }
        }
    }

    /// 从需求文档路径或编号中提取 4 位年份（供桌面端与 MCP 共用）。
    pub fn extract_req_year(path: Option<&Path>, id: &str) -> Option<String> {
        if let Some(p) = path {
            for comp in p.components() {
                if let Some(s) = comp.as_os_str().to_str()
                    && s.len() == 4
                    && s.bytes().all(|b| b.is_ascii_digit())
                    && (s.starts_with("20") || s.starts_with("19"))
                {
                    return Some(s.to_owned());
                }
            }
        }
        let rest = id.strip_prefix("REQ-").unwrap_or(id);
        let prefix = rest.get(..4)?;
        (prefix.bytes().all(|b| b.is_ascii_digit())
            && (prefix.starts_with("20") || prefix.starts_with("19")))
        .then(|| prefix.to_owned())
    }

    /// 在已持有登记锁的前提下写入 `handoff.md`。
    pub(in crate::registry) fn compact_requirement_handoff_locked(
        &self,
        id: &str,
        digest: &HandoffDigest,
    ) -> io::Result<PathBuf> {
        let dir = self.resolve_requirement_dir(id)?;
        let mut normalized = digest.clone();
        normalized.req_id = id.to_owned();
        let content = format_handoff_markdown(&normalized);
        let dest = dir.join("handoff.md");
        if let Ok(prev) = read_regular(&dest, 128 * 1024) {
            backup_recovery_copy(&self.data(), id, "md", &prev)?;
        }
        atomic_write_regular(&dest, content.as_bytes())?;
        Ok(dest)
    }

    /// 将 `HandoffDigest` 覆盖压缩写入 `<req_dir>/handoff.md`（固定五段结构，硬上限 120 行，持登记锁并备份前像）。
    pub fn compact_requirement_handoff(
        &self,
        req_id: &str,
        digest: &HandoffDigest,
    ) -> io::Result<PathBuf> {
        let _lock = self.registry.lock_workspace(self.workspace())?;
        let id = validate_req_id_token(req_id)?;
        self.compact_requirement_handoff_locked(id, digest)
    }

    /// 带乐观冲突保护的五段 `handoff.md` 覆盖压缩写入（供桌面端内联编辑使用）。
    /// 在持有登记锁期间比对 `expected_before` 并写回，避免 TOCTOU 竞态。
    pub fn compact_requirement_handoff_checked(
        &self,
        req_id: &str,
        digest: &HandoffDigest,
        expected_before: Option<&str>,
    ) -> io::Result<PathBuf> {
        let _lock = self.registry.lock_workspace(self.workspace())?;
        let id = validate_req_id_token(req_id)?;
        let current = self.read_requirement_handoff(id)?;
        if current.as_deref() != expected_before {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "handoff.md 已被外部修改，请先刷新核对后再保存",
            ));
        }
        self.compact_requirement_handoff_locked(id, digest)
    }

    /// 追加用户提交的原始需求文本与图片附件至 `<req_dir>/原始需求.md` 与 `<req_dir>/assets/`（持登记锁并备份前像）。
    pub fn append_original_requirement(
        &self,
        req_id: &str,
        text: Option<&str>,
        image_sources: &[PathBuf],
    ) -> io::Result<(PathBuf, Vec<String>)> {
        let _lock = self.registry.lock_workspace(self.workspace())?;
        let id = validate_req_id_token(req_id)?;
        self.append_original_locked(id, text, image_sources, false)
    }

    /// 受限工作区边界版本的原始需求归档（供 MCP 调用：强制限制 `image_sources` 位于工作区或文档库内）。
    pub fn append_original_requirement_scoped(
        &self,
        req_id: &str,
        text: Option<&str>,
        image_sources: &[PathBuf],
    ) -> io::Result<(PathBuf, Vec<String>)> {
        let _lock = self.registry.lock_workspace(self.workspace())?;
        let id = validate_req_id_token(req_id)?;
        self.append_original_locked(id, text, image_sources, true)
    }

    /// 新建和后续追加共用一条持锁写入路径，保留用户给出的空格和换行。
    pub(super) fn append_original_locked(
        &self,
        id: &str,
        text: Option<&str>,
        image_sources: &[PathBuf],
        restrict_to_workspace: bool,
    ) -> io::Result<(PathBuf, Vec<String>)> {
        let trimmed_text = text.filter(|s| !s.trim().is_empty());
        if trimmed_text.is_none() && image_sources.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "请至少填写原始需求文本或附带一张图片",
            ));
        }
        let dir = self.resolve_requirement_dir(id)?;
        let ws_canon = self.entry.root.path.canonicalize()?;
        let vault_canon = self.root().canonicalize()?;
        let ts_slug = jiff::Zoned::now().strftime("%Y%m%d-%H%M%S").to_string();
        let ts_human = jiff::Zoned::now()
            .strftime("%Y-%m-%d %H:%M:%S %z")
            .to_string();

        // 先完整校验所有图片，避免半写入。
        let mut validated: Vec<(PathBuf, String)> = Vec::with_capacity(image_sources.len());
        for src in image_sources {
            let meta = src.symlink_metadata().map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("无法访问附件文件（{}）：{e}", src.display()),
                )
            })?;
            if !meta.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("附件必须为普通文件且禁止符号链接：{}", src.display()),
                ));
            }
            if restrict_to_workspace {
                let src_canon = src.canonicalize()?;
                if !src_canon.starts_with(&ws_canon) && !src_canon.starts_with(&vault_canon) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "MCP 附件图片路径超出当前工作区或文档库边界：{}",
                            src.display()
                        ),
                    ));
                }
            }
            if meta.len() > MAX_ASSET_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("附件图片超过 16 MiB 上限：{}", src.display()),
                ));
            }
            let ext_ok = src
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(is_allowed_image_ext);
            if !ext_ok {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "不支持的图片扩展名（仅支持 png/jpg/jpeg/webp/gif）：{}",
                        src.display()
                    ),
                ));
            }
            let base = src
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("image.png");
            validated.push((src.clone(), sanitize_asset_filename(base)));
        }

        let mut saved_names: Vec<String> = Vec::with_capacity(validated.len());
        if !validated.is_empty() {
            let assets_dir = dir.join("assets");
            match assets_dir.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir(&assets_dir)?;
                }
                Err(e) => return Err(e),
                Ok(m) if !m.is_dir() => {
                    return Err(io::Error::other(format!(
                        "assets 目录异常或为符号链接：{}",
                        assets_dir.display()
                    )));
                }
                Ok(_) => {}
            }
            let assets_canon = assets_dir.canonicalize()?;
            if !assets_canon.starts_with(&vault_canon) {
                return Err(io::Error::other("assets 目录越出文档库边界"));
            }
            for (idx, (src, clean_name)) in validated.into_iter().enumerate() {
                // 同秒同名截图不覆盖前次附件，文件增长也不能绕过读取上限。
                let candidate = format!("{ts_slug}-{idx}-{}-{clean_name}", Uuid::new_v4().simple());
                let dest = assets_canon.join(&candidate);
                let bytes = read_regular(&src, MAX_ASSET_BYTES)?;
                if infer_image_ext(&bytes).is_none() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "附件文件内容魔数不符合支持的图片格式（png/jpg/webp/gif）：{}",
                            src.display()
                        ),
                    ));
                }
                let mut tmp = tempfile::NamedTempFile::new_in(&assets_canon)?;
                tmp.write_all(&bytes)?;
                tmp.as_file().sync_all()?;
                tmp.persist_noclobber(&dest).map_err(|e| e.error)?;
                saved_names.push(candidate);
            }
        }

        let original_path = dir.join("原始需求.md");
        let existing = match original_path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                format!("# {id} · 原始需求存档\n\n> 只追加保留用户提交的原始文本与截图附件。\n")
            }
            Err(e) => return Err(e),
            Ok(m) if !m.is_file() => {
                return Err(io::Error::other(format!(
                    "原始需求.md 不是普通文件或为符号链接：{}",
                    original_path.display()
                )));
            }
            Ok(_) => {
                let bytes = read_regular(&original_path, LIMIT)?;
                backup_recovery_copy(&self.data(), id, "md", &bytes)?;
                String::from_utf8(bytes)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
            }
        };

        let mut next = existing;
        if !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(&format!("\n## 追加记录 · {ts_human}\n\n"));
        if let Some(txt) = trimmed_text {
            next.push_str(txt);
            next.push('\n');
            if !saved_names.is_empty() {
                next.push('\n');
            }
        }
        for name in &saved_names {
            next.push_str(&format!("![{name}](assets/{name})\n"));
        }
        if next.len() as u64 > LIMIT {
            return Err(io::Error::other("原始需求归档将超过 4 MiB，保留已有记录"));
        }
        atomic_write_regular(&original_path, next.as_bytes())?;
        Ok((original_path, saved_names))
    }

    /// 将需求中沉淀出的长期结论晋升为 `knowledge/知识/` 下的正式知识文档（保留 Obsidian 双链）。
    pub fn promote_requirement_knowledge(
        &self,
        req_id: &str,
        title: &str,
        slug: &str,
        body: &str,
    ) -> io::Result<PathBuf> {
        let id = validate_req_id_token(req_id)?;
        let title_clean = title.trim();
        if title_clean.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "知识文档标题不能为空",
            ));
        }
        let body_clean = body.trim();
        if body_clean.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "知识文档正文不能为空",
            ));
        }
        let know_id = format!(
            "KNOW-{}-{}",
            jiff::Zoned::now().strftime("%Y%m%d"),
            Uuid::new_v4().simple().to_string()[..6].to_ascii_uppercase()
        );
        let stripped_body = body_clean
            .lines()
            .filter(|l| !l.trim_start().starts_with("# "))
            .collect::<Vec<_>>()
            .join("\n");
        let full_body = format!(
            "# {title_clean}\n\n> 来源需求：[[{id}]]\n\n{}\n",
            stripped_body.trim()
        );
        let draft = gitspace_domain::documents::Draft {
            id: know_id,
            kind: Kind::Knowledge,
            title: title_clean.to_owned(),
            slug: (!slug.trim().is_empty()).then(|| slug.trim().to_owned()),
            tags: Vec::new(),
            body: full_body,
        };
        let page =
            gitspace_application::documents::create_document(self, &draft).map_err(
                |e| match e {
                    SaveError::Conflict(_) => io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "创建知识文档失败 · 目标文件已存在或发生并发冲突",
                    ),
                    SaveError::Refused(err) => {
                        io::Error::new(err.kind(), format!("创建知识文档失败 · {err}"))
                    }
                },
            )?;
        Ok(self.root().join(&page.path))
    }
}
