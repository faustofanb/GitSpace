//! AI 编码检查点应用层契约与多仓结果模型。

use gitspace_domain::{
    checkpoints::{CheckpointDiffMode, CheckpointEntry, CheckpointSource},
    history::Change,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

/// 创建检查点请求（支持单仓或按需求批量覆盖全部关联工作树）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureCheckpointRequest {
    /// 需求编号。
    pub req_id: String,
    /// 可选限定仓库相对路径键；留空时尝试为该需求关联的全部工作树拍摄快照。
    #[serde(default)]
    pub repo: Option<String>,
    /// 可选指定工作树路径（桌面端从单仓 Git 视图发起时传入）。
    #[serde(default)]
    pub worktree_path: Option<PathBuf>,
    /// 是否作为首轮编码前的初始基线（强制 `coding_round = 0`）。
    #[serde(default)]
    pub is_initial: bool,
    /// 可选显式指定编码轮次（留空时自动递增）。
    #[serde(default)]
    pub coding_round: Option<u32>,
    /// 创建来源（AI / 人工）。
    pub source: CheckpointSource,
    /// 本轮修改说明。
    pub summary: String,
    /// 可选幂等键，防止重复调用写入重复检查点。
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// 单仓库检查点拍摄结果（多仓失败隔离：部分失败不丢弃已成功仓库）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RepoCheckpointStatus {
    /// 新建成功。
    Created {
        /// 生成的检查点记录。
        entry: CheckpointEntry,
    },
    /// 幂等命中或与上次快照树完全一致，复用已有记录。
    Reused {
        /// 复用的检查点记录。
        entry: CheckpointEntry,
        /// 复用原因说明。
        reason: String,
    },
    /// 该仓库快照失败（不影响其余仓库结果）。
    Failed {
        /// 失败仓库键。
        repo: String,
        /// 工作树路径（若有）。
        worktree_path: Option<PathBuf>,
        /// 错误原因。
        error: String,
    },
}

/// 一次检查点创建操作的汇总结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureCheckpointOutcome {
    /// 所属需求编号。
    pub req_id: String,
    /// 各仓库执行结果。
    pub results: Vec<RepoCheckpointStatus>,
}

impl CaptureCheckpointOutcome {
    /// 是否全部仓库均未失败且至少处理了一个仓库。
    pub fn all_ok(&self) -> bool {
        !self.results.is_empty()
            && self
                .results
                .iter()
                .all(|r| !matches!(r, RepoCheckpointStatus::Failed { .. }))
    }
}

/// 检查点差异查询请求。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointDiffQuery {
    /// 所属需求编号。
    pub req_id: String,
    /// 仓库相对路径键。
    pub repo: String,
    /// 比较模式。
    pub mode: CheckpointDiffMode,
    /// 是否附带统一补丁文本（默认 `false`）。
    #[serde(default)]
    pub include_patch: bool,
    /// 当 `include_patch == true` 时可选限定单文件相对路径。
    #[serde(default)]
    pub file_path: Option<String>,
}

/// 检查点差异查询结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointDiffResult {
    /// 所属需求编号。
    pub req_id: String,
    /// 仓库键。
    pub repo: String,
    /// 左侧说明（如 `"CP #0 (初始)"`）。
    pub left_label: String,
    /// 右侧说明（如 `"CP #2"` 或 `"当前工作树"`）。
    pub right_label: String,
    /// 左侧检查点 ID。
    pub left_checkpoint_id: Option<Uuid>,
    /// 右侧检查点 ID（对比工作树时为 `None`）。
    pub right_checkpoint_id: Option<Uuid>,
    /// 涉及工作树路径。
    pub worktree_path: PathBuf,
    /// 变更文件清单。
    pub changes: Vec<Change>,
    /// 可选统一差异文本（受大小上限保护）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    /// 统一差异是否因超出上限而被截断。
    #[serde(default)]
    pub patch_truncated: bool,
}
