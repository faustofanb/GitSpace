//! 需求业务版本与变更追踪应用层契约。

use gitspace_domain::spec_versions::{ChangeSource, SpecChangeItem};
use serde::{Deserialize, Serialize};

/// 记录一次新需求业务版本的请求（不修改 `原始需求.md`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordSpecVersionRequest {
    /// 需求编号。
    pub req_id: String,
    /// 变更来源。
    pub source: ChangeSource,
    /// 本版变更概要。
    pub summary: String,
    /// 变更原因。
    #[serde(default)]
    pub reason: String,
    /// 可选关联的 AI 编码检查点轮次。
    #[serde(default)]
    pub coding_round: Option<u32>,
    /// 本版结构化变更条目。
    #[serde(default)]
    pub changes: Vec<SpecChangeItem>,
}

/// 需求业务版本与原始存档对比摘要（用于 MCP 与桌面端轻量展示）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecVersionSummary {
    /// 当前业务版本号。
    pub current_version: u64,
    /// 有效条目数。
    pub active_count: usize,
    /// 待确认条目数。
    pub pending_confirm_count: usize,
    /// 已取消或被替代条目数。
    pub obsolete_count: usize,
    /// 明确否决方案数。
    pub rejected_count: usize,
    /// `原始需求.md` 是否在当前业务版本之后发生追加。
    pub original_appended_after_spec: bool,
}
