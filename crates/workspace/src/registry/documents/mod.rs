//! 独立文档根与同目录条件写。缓存、版本前像和工作区索引均留在用户数据区。

mod handoff_ops;
mod index;
mod publish;
mod scan;
#[cfg(test)]
mod tests;
mod vault_init;
mod watch;
mod work;

use super::{
    LocalRegistry, Registry, WorkspaceRef, private_directory, read_json, read_regular,
    require_directory, write_json,
};
use crate::{CancelToken, identity};
use gitspace_application::{
    documents::{BatchStateSummary, DocumentStore, Library, Page, SaveError, Sources, WritePlan},
    policy::Fingerprint,
};
use gitspace_domain::{
    DirectoryIdentity, WorkspaceKey,
    documents::{
        Document, ExtraDocDir, Kind, Layout, MAX_VAULT_SCAN_FILES, PROJECT_PREFIX, is_extra_path,
        is_project_path, is_sensitive_doc_name, parse_extra_path, strip_project_prefix,
    },
};
use handoff_ops::{
    ALLOWED_IMAGE_EXTS, MAX_ASSET_BYTES, backup_recovery_copy, decode_percent_utf8_ws,
    ext_for_path, infer_image_ext, sanitize_asset_filename,
};
pub use handoff_ops::{
    HandoffDigest, MAX_HANDOFF_LINES, RequirementArtifacts, format_handoff_markdown,
    inspect_requirement_dir_artifacts,
};
pub use index::IndexStats;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};
use uuid::Uuid;
pub use watch::DocumentWatch;

/// 单文件输入上限。超出时保留原文和上次可用索引。
pub(super) const LIMIT: u64 = 4 * 1024 * 1024;

/// 项目/架构文档与额外目录自动识别上限与跳过目录，防止误扫超大构建产物。
pub(super) const MAX_PROJECT_DOCS: usize = 512;
pub(super) const MAX_PROJECT_DEPTH: usize = 10;
pub(super) const MAX_EXTRA_DOCS: usize = 2048;
pub(super) const MAX_EXTRA_DEPTH: usize = 12;
pub(super) const PROJECT_SKIP_DIRS: &[&str] = &[
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    "vendor",
    "Pods",
    "coverage",
    "__pycache__",
];

/// 初始化前可选的本区命名和新根位置。现有目录不予接管。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    pub(super) schema_version: u32,
    root: Option<PathBuf>,
    #[serde(default)]
    layout: Layout,
}

impl Settings {
    /// 一次读取得到候选和原文字节版本。缺少设置时才使用内置预设。
    pub(super) fn read(path: &Path) -> io::Result<(Self, Option<Fingerprint>)> {
        let bytes = match read_regular(path, 128 * 1024) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok((
                    Self {
                        schema_version: 1,
                        root: None,
                        layout: Layout::default(),
                    },
                    None,
                ));
            }
            Err(e) => return Err(e),
        };
        let settings: Self = serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} 格式异常 · 第 {} 行 {} 列",
                    path.display(),
                    e.line(),
                    e.column()
                ),
            )
        })?;
        if settings.schema_version != 1 {
            return Err(io::Error::other("文档设置版本不受支持，请保留原文核对"));
        }
        settings.layout.validate().map_err(io::Error::other)?;
        Ok((settings, Some(Fingerprint::bytes(&bytes))))
    }
}

/// 经用户确认的目录身份固定，重启不能自动采纳被替换的目录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    schema_version: u32,
    workspace: WorkspaceKey,
    location: DirectoryIdentity,
    layout: Layout,
}

/// 首次使用时的初始化预览，消费前必须在锁内复核。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultPlan {
    workspace: WorkspaceRef,
    path: PathBuf,
    settings: Settings,
    settings_version: Option<Fingerprint>,
    parent: DirectoryIdentity,
}

impl VaultPlan {
    /// 本次将创建的精确目录。
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// 将生效的目录及属性映射。
    pub fn layout(&self) -> &Layout {
        &self.settings.layout
    }

    /// 返回真正改变内置预设的工作区差量，属性映射逐项展示。
    pub fn overrides(&self) -> Vec<&'static str> {
        let default = Layout::default();
        let layout = self.layout();
        [
            (self.settings.root.is_some(), "文档根"),
            (layout.requirements != default.requirements, "需求目录"),
            (layout.primary != default.primary, "主文件名"),
            (layout.review != default.review, "批注文件名"),
            (layout.knowledge != default.knowledge, "知识目录"),
            (!layout.fields.is_empty(), "属性映射"),
        ]
        .into_iter()
        .filter_map(|(different, label)| different.then_some(label))
        .collect()
    }
}

/// 已绑定时只恢复既有文档根，未绑定时只返回待确认计划。
pub enum VaultStatus {
    /// 等待用户明确创建。
    Proposed(VaultPlan),
    /// 既有且身份有效的文档根。
    Ready(LocalVault),
}

/// 每次访问都核对当前登记、卷和文档目录身份。
#[derive(Clone, Debug)]
pub struct LocalVault {
    pub(super) registry: LocalRegistry,
    entry: WorkspaceRef,
    binding: Binding,
    // 仅 requirement_create 单次创建句柄自行处理原话和附件，避免再写一份整理稿。
    pub(crate) separate_intake: bool,
}

/// 文件元数据轻量指纹，用于在全量扫描与编辑态监测时零全文读取检测变更。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    /// 文件字节大小。
    pub size: u64,
    /// 修改时间（Unix 纳秒）。
    pub modified_ns: i128,
    /// Unix inode 号（非 Unix 平台为 `0`）。
    pub inode: u64,
}

impl FileStamp {
    /// 从普通文件元数据提取字节数、修改时间戳与 Unix inode。
    pub(super) fn from_meta(meta: &fs::Metadata) -> Self {
        let modified_ns = meta
            .modified()
            .ok()
            .map(|t| match t.duration_since(UNIX_EPOCH) {
                Ok(d) => d.as_nanos() as i128,
                Err(e) => -(e.duration().as_nanos() as i128),
            })
            .unwrap_or(0);
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            meta.ino()
        };
        #[cfg(not(unix))]
        let inode = 0;
        Self {
            size: meta.len(),
            modified_ns,
            inode,
        }
    }
}

/// 读取首部最多 8 KiB 检测是否含 NUL 字节，快速跳过伪装为 `.md` 的二进制文件。
pub(super) fn is_probably_binary(head: &[u8]) -> bool {
    head.contains(&0)
}

/// 文档读取结果，区分超大/二进制、非 UTF-8 快跳与正常 UTF-8 原文。
pub(super) enum RawRead {
    Text(Arc<str>),
    SkippedLargeOrBinary,
    SkippedNonUtf8,
}

/// 不可变本区投影。缓存异常时原文仍可查看与搜索。
#[derive(Clone, Debug)]
pub struct Shelf {
    /// 本次核对后的有效文档、关系和异常（使用 `Arc` 避免桌面端渲染每帧深拷贝）。
    pub library: Arc<Library>,
    /// 缓存未能发布的原因。原文保存与缓存更新分别报告。
    pub warning: Option<String>,
    /// 本次索引因超过 4 MiB 上限或包含二进制内容而快速跳过的文件数。
    pub skipped_large: usize,
    /// 本次扫描跳过的文件总数（含超大、二进制、非 UTF-8、硬链接、非普通文件与超上限项）。
    pub skipped_count: usize,
    /// 是否触发单次扫描上限 `MAX_VAULT_SCAN_FILES`。
    pub truncated: bool,
    /// 最多记录前 20 条跳过样例，供设置面板排查。
    pub skipped_samples: Vec<String>,
    /// 本次扫描安全跳过的符号链接路径清单（不阻断全库索引）。
    pub skipped_symlinks: Vec<PathBuf>,
    /// 本次刷新通过元数据指纹直接复用内存解析结果的文档数。
    pub reused_cached: usize,
    pub(crate) stamps: BTreeMap<PathBuf, FileStamp>,
    sources: Sources,
    revision: Fingerprint,
}

/// 文档扫描收集结果。
pub(crate) struct CollectedSources {
    pub(crate) sources: Sources,
    pub(crate) stamps: BTreeMap<PathBuf, FileStamp>,
    pub(crate) skipped_large: usize,
    pub(crate) skipped_count: usize,
    pub(crate) truncated: bool,
    pub(crate) skipped_samples: Vec<String>,
    pub(crate) reused_cached: usize,
    pub(crate) skipped_symlinks: Vec<PathBuf>,
}

/// 扫描得到的待读取路径清单与上限状态。
pub(super) struct ScannedPaths {
    paths: BTreeSet<PathBuf>,
    skipped_symlinks: Vec<PathBuf>,
    truncated: bool,
    skipped_count: usize,
}

/// 记录最多 20 条跳过样例，避免日志或内存膨胀。
pub(super) fn record_skip_sample(
    samples: &mut Vec<String>,
    count: &mut usize,
    path: &Path,
    reason: &str,
) {
    *count += 1;
    if samples.len() < 20 {
        samples.push(format!("{}（{reason}）", path.display()));
    }
}
