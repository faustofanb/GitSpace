//! 需求业务版本与变更追踪领域模型。
//! 纯领域模块：零文件系统 I/O、零 Git 子进程、零 UI 依赖。
//!
//! 严格区分四个概念：
//! - 需求业务版本（`spec_version`: `v1`, `v2`...）：记录业务规则新增、修改、取消、替代与否决方案。
//! - AI 编码检查点（`coding_round`: `CP #0`, `CP #1`...）：记录工作树代码快照。
//! - GitSpace 交付轮次（`delivery_round`: `R1`, `R2`...）：即 `需求.md` 中的 `round`。
//! - 正常 Git 提交历史：代码仓自身的提交对象。

use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};
use std::collections::{BTreeMap, BTreeSet};

/// 需求变更来源。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeSource {
    /// 人工直接提出或修订。
    Human,
    /// AI 协助整理并记录（不代表自动覆盖原始需求）。
    Ai,
}

impl ChangeSource {
    /// 中文展示标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Human => "人工",
            Self::Ai => "AI",
        }
    }
}

/// 需求条目变更类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// 初始基线要求。
    Initial,
    /// 新增要求。
    Added,
    /// 修改既有要求。
    Modified,
    /// 已取消要求。
    Cancelled,
    /// 被新规则替代的历史规则。
    Superseded,
    /// 用户明确否决的实现方案。
    RejectedOption,
}

impl ChangeKind {
    /// 中文展示标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Initial => "初始",
            Self::Added => "新增",
            Self::Modified => "修改",
            Self::Cancelled => "已取消",
            Self::Superseded => "已替代",
            Self::RejectedOption => "已否决方案",
        }
    }
}

/// 单条业务要求的当前有效状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementItemStatus {
    /// 当前生效。
    Active,
    /// 待人工确认。
    PendingConfirm,
    /// 已取消。
    Cancelled,
    /// 已被后续要求替代。
    Superseded,
    /// 已明确否决（禁止再次采用）。
    Rejected,
}

impl RequirementItemStatus {
    /// 中文展示标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "有效",
            Self::PendingConfirm => "待确认",
            Self::Cancelled => "已取消",
            Self::Superseded => "已替代",
            Self::Rejected => "已否决",
        }
    }
}

/// 单次版本中的一条结构化变更记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecChangeItem {
    /// 需求内稳定条目 ID（如 `ITEM-001`；新增时可留空，自动分配）。
    #[serde(default)]
    pub item_id: String,
    /// 本次变更类型。
    pub kind: ChangeKind,
    /// 本次变更后的条目状态。
    pub status: RequirementItemStatus,
    /// 当前描述。
    pub summary: String,
    /// 修改前描述（若有）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_summary: Option<String>,
    /// 变更原因。
    #[serde(default)]
    pub reason: String,
    /// 受影响的仓库键清单。
    #[serde(default)]
    pub impact_repos: Vec<String>,
    /// 受影响的代码文件、功能或验收项说明。
    #[serde(default)]
    pub impact_acceptance: Vec<String>,
    /// 若本规则替代了旧规则，指向被替代条目 ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_item_id: Option<String>,
}

/// 需求业务版本快照记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecVersionRecord {
    /// 单调递增业务版本号（从 `1` 开始）。
    pub spec_version: u64,
    /// 记录时间（RFC3339 / 本地带偏移 ISO 字符串）。
    pub created_at: String,
    /// 变更来源。
    pub source: ChangeSource,
    /// 关联的 GitSpace 交付轮次（`需求.md` 的 `round`）。
    pub delivery_round: u64,
    /// 可选关联的 AI 编码检查点轮次。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding_round: Option<u32>,
    /// 本版变更标题/概要。
    pub summary: String,
    /// 变更原因。
    #[serde(default)]
    pub reason: String,
    /// 当时 `需求.md` 正文 SHA-256。
    pub doc_digest: String,
    /// 当时 `原始需求.md` SHA-256（不存在时为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_digest: Option<String>,
    /// 当时 `需求.md` 正文快照（用于任意两版文本差异比较）。
    #[serde(default)]
    pub snapshot_body: String,
    /// 本版结构化变更条目。
    #[serde(default)]
    pub changes: Vec<SpecChangeItem>,
}

/// 工作区内单条需求的业务版本台账（持久化于 `.gitspace-local/<uid>/spec-versions/<fp>.json`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecVersionLedger {
    /// 结构版本号（当前固定为 `1`）。
    pub schema_version: u32,
    /// 需求编号。
    pub req_id: String,
    /// 当前最新业务版本号。
    pub current_version: u64,
    /// 历史版本清单（按 `spec_version` 升序）。
    #[serde(default)]
    pub versions: Vec<SpecVersionRecord>,
}

/// 聚合后的「当前有效需求」视图（MCP 默认优先返回此视图）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveSpecView {
    /// 当前业务版本号。
    pub current_version: u64,
    /// 当前有效要求清单。
    pub active_items: Vec<SpecChangeItem>,
    /// 尚待确认的要求清单。
    pub pending_confirm_items: Vec<SpecChangeItem>,
    /// 已失效要求清单（含已取消与已被替代）。
    pub obsolete_items: Vec<SpecChangeItem>,
    /// 用户明确否决的实现方案清单。
    pub rejected_options: Vec<SpecChangeItem>,
    /// 汇总受影响的仓库清单。
    pub impacted_repos: Vec<String>,
    /// 汇总受影响的验收项清单。
    pub impacted_acceptance: Vec<String>,
}

/// 任意两次需求业务版本之间的差异。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecVersionDiff {
    /// 左侧起点版本号。
    pub from_version: u64,
    /// 右侧终点版本号。
    pub to_version: u64,
    /// 正文逐行差异（仅保留变动行与最多 2 行上下文，含 `+`/`-`/` ` 前缀）。
    pub body_diff_lines: Vec<String>,
    /// 区间内新增条目。
    pub added: Vec<SpecChangeItem>,
    /// 区间内修改条目。
    pub modified: Vec<SpecChangeItem>,
    /// 区间内取消或被替代条目。
    pub cancelled_or_superseded: Vec<SpecChangeItem>,
    /// 区间内新增的明确否决方案。
    pub rejected_options: Vec<SpecChangeItem>,
}

/// 追加需求业务版本记录时的入参集合。
#[derive(Clone, Debug)]
pub struct NewSpecVersion {
    /// 变更记录时间。
    pub created_at: String,
    /// 变更来源。
    pub source: ChangeSource,
    /// 对应交付轮次。
    pub delivery_round: u64,
    /// 关联的编码检查点轮次。
    pub coding_round: Option<u32>,
    /// 本次版本摘要。
    pub summary: String,
    /// 变更原因。
    pub reason: String,
    /// 正文摘要哈希。
    pub doc_digest: String,
    /// 原始需求摘要哈希。
    pub original_digest: Option<String>,
    /// 本次版本的正文快照。
    pub snapshot_body: String,
    /// 本次版本的明细变更项。
    pub changes: Vec<SpecChangeItem>,
}

impl SpecVersionLedger {
    /// 基于首版需求正文创建初始台账（`spec_version = 1`）。
    pub fn seed_initial(
        req_id: impl Into<String>,
        created_at: impl Into<String>,
        delivery_round: u64,
        doc_digest: impl Into<String>,
        original_digest: Option<String>,
        snapshot_body: impl Into<String>,
    ) -> Self {
        let req_id = req_id.into();
        Self {
            schema_version: 1,
            req_id,
            current_version: 1,
            versions: vec![SpecVersionRecord {
                spec_version: 1,
                created_at: created_at.into(),
                source: ChangeSource::Human,
                delivery_round,
                coding_round: None,
                summary: "初始需求基线".into(),
                reason: "首次建立业务版本台账（原始需求独立存档不变）".into(),
                doc_digest: doc_digest.into(),
                original_digest,
                snapshot_body: snapshot_body.into(),
                changes: Vec::new(),
            }],
        }
    }

    /// 获取最新一条版本记录。
    pub fn latest(&self) -> Option<&SpecVersionRecord> {
        self.versions.last()
    }

    /// 生成下一个未占用的 `ITEM-NNN` 条目编号。
    pub fn next_item_id(&self) -> String {
        let max_num = self
            .versions
            .iter()
            .flat_map(|v| v.changes.iter())
            .filter_map(|item| item.item_id.strip_prefix("ITEM-")?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        format!("ITEM-{:03}", max_num.saturating_add(1))
    }

    /// 追加一条新的业务版本记录；自动分配递增 `spec_version`、缺失条目 ID，并将被替代旧条目状态置为 `Superseded`。
    pub fn append_version(&mut self, input: NewSpecVersion) -> SpecVersionRecord {
        let NewSpecVersion {
            created_at,
            source,
            delivery_round,
            coding_round,
            summary,
            reason,
            doc_digest,
            original_digest,
            snapshot_body,
            mut changes,
        } = input;
        let next_version = self.current_version.saturating_add(1).max(1);
        let mut next_seq = self
            .versions
            .iter()
            .flat_map(|v| v.changes.iter())
            .filter_map(|item| item.item_id.strip_prefix("ITEM-")?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        let mut superseded_records = Vec::new();
        let current_items = self.latest_item_map();
        for item in &mut changes {
            if item.item_id.trim().is_empty() {
                next_seq = next_seq.saturating_add(1);
                item.item_id = format!("ITEM-{next_seq:03}");
            }
            if let Some(old_id) = item
                .replaced_item_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && let Some(old_item) = current_items.get(old_id)
                && old_item.status != RequirementItemStatus::Superseded
            {
                superseded_records.push(SpecChangeItem {
                    item_id: old_item.item_id.clone(),
                    kind: ChangeKind::Superseded,
                    status: RequirementItemStatus::Superseded,
                    summary: old_item.summary.clone(),
                    previous_summary: Some(old_item.summary.clone()),
                    reason: format!("已被 {} 替代", item.item_id),
                    impact_repos: old_item.impact_repos.clone(),
                    impact_acceptance: old_item.impact_acceptance.clone(),
                    replaced_item_id: Some(item.item_id.clone()),
                });
            }
        }
        changes.extend(superseded_records);
        let record = SpecVersionRecord {
            spec_version: next_version,
            created_at,
            source,
            delivery_round,
            coding_round,
            summary,
            reason,
            doc_digest,
            original_digest,
            snapshot_body,
            changes,
        };
        self.current_version = next_version;
        self.versions.push(record.clone());
        record
    }

    fn latest_item_map(&self) -> BTreeMap<String, SpecChangeItem> {
        let mut map = BTreeMap::new();
        for v in &self.versions {
            for item in &v.changes {
                map.insert(item.item_id.clone(), item.clone());
            }
        }
        map
    }

    /// 折叠全部版本变更，生成当前有效要求、待确认、已失效与已否决方案视图。
    pub fn effective_view(&self) -> EffectiveSpecView {
        let map = self.latest_item_map();
        let mut view = EffectiveSpecView {
            current_version: self.current_version,
            ..EffectiveSpecView::default()
        };
        let mut repos = BTreeSet::new();
        let mut acceptance = BTreeSet::new();
        for item in map.into_values() {
            for r in &item.impact_repos {
                if !r.trim().is_empty() {
                    repos.insert(r.trim().to_owned());
                }
            }
            for a in &item.impact_acceptance {
                if !a.trim().is_empty() {
                    acceptance.insert(a.trim().to_owned());
                }
            }
            match item.status {
                RequirementItemStatus::Active => view.active_items.push(item),
                RequirementItemStatus::PendingConfirm => view.pending_confirm_items.push(item),
                RequirementItemStatus::Cancelled | RequirementItemStatus::Superseded => {
                    view.obsolete_items.push(item)
                }
                RequirementItemStatus::Rejected => view.rejected_options.push(item),
            }
        }
        view.impacted_repos = repos.into_iter().collect();
        view.impacted_acceptance = acceptance.into_iter().collect();
        view
    }

    /// 比较任意两次需求业务版本的正文文本与结构化变更条目。
    pub fn diff_versions(&self, from_version: u64, to_version: u64) -> Option<SpecVersionDiff> {
        let from_rec = self
            .versions
            .iter()
            .find(|v| v.spec_version == from_version)?;
        let to_rec = self
            .versions
            .iter()
            .find(|v| v.spec_version == to_version)?;
        let diff = TextDiff::from_lines(&from_rec.snapshot_body, &to_rec.snapshot_body);
        let mut body_diff_lines = Vec::new();
        for group in diff.grouped_ops(2) {
            body_diff_lines.push("@@".to_owned());
            for op in group {
                for change in diff.iter_changes(&op) {
                    let sign = match change.tag() {
                        ChangeTag::Delete => '-',
                        ChangeTag::Insert => '+',
                        ChangeTag::Equal => ' ',
                    };
                    let text = change.value().trim_end_matches(['\r', '\n']);
                    body_diff_lines.push(format!("{sign}{text}"));
                }
            }
        }
        let (lo, hi) = if from_version <= to_version {
            (from_version, to_version)
        } else {
            (to_version, from_version)
        };
        let mut added = Vec::new();
        let mut modified = Vec::new();
        let mut cancelled_or_superseded = Vec::new();
        let mut rejected_options = Vec::new();
        for v in &self.versions {
            if v.spec_version <= lo || v.spec_version > hi {
                continue;
            }
            for item in &v.changes {
                match item.kind {
                    ChangeKind::Initial | ChangeKind::Added => added.push(item.clone()),
                    ChangeKind::Modified => modified.push(item.clone()),
                    ChangeKind::Cancelled | ChangeKind::Superseded => {
                        cancelled_or_superseded.push(item.clone())
                    }
                    ChangeKind::RejectedOption => rejected_options.push(item.clone()),
                }
            }
        }
        Some(SpecVersionDiff {
            from_version,
            to_version,
            body_diff_lines,
            added,
            modified,
            cancelled_or_superseded,
            rejected_options,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 替代旧规则、否决方案与任意两版正文差异均可准确追踪。
    #[test]
    fn append_supersede_effective_and_diff() -> Result<(), String> {
        let mut ledger = SpecVersionLedger::seed_initial(
            "REQ-100",
            "2026-12-25T09:00:00+08:00",
            1,
            "digest-v1",
            Some("orig-1".into()),
            "规则 A：允许空提交\n规则 B：手动验收\n",
        );
        ledger.append_version(NewSpecVersion {
            created_at: "2026-12-25T09:10:00+08:00".into(),
            source: ChangeSource::Human,
            delivery_round: 1,
            coding_round: Some(1),
            summary: "新增防空提交与否决方案".into(),
            reason: "评审反馈".into(),
            doc_digest: "digest-v2".into(),
            original_digest: Some("orig-1".into()),
            snapshot_body: "规则 A：允许空提交\n规则 B：手动验收\n规则 C：禁止空提交\n".into(),
            changes: vec![
                SpecChangeItem {
                    item_id: String::new(),
                    kind: ChangeKind::Added,
                    status: RequirementItemStatus::Active,
                    summary: "规则 C：允许空提交需先确认".into(),
                    previous_summary: None,
                    reason: "初始要求".into(),
                    impact_repos: vec![".".into()],
                    impact_acceptance: vec!["空提交提示".into()],
                    replaced_item_id: None,
                },
                SpecChangeItem {
                    item_id: String::new(),
                    kind: ChangeKind::RejectedOption,
                    status: RequirementItemStatus::Rejected,
                    summary: "直接自动提交代码".into(),
                    previous_summary: None,
                    reason: "用户明确禁止".into(),
                    impact_repos: vec![".".into()],
                    impact_acceptance: vec![],
                    replaced_item_id: None,
                },
            ],
        });
        ledger.append_version(NewSpecVersion {
            created_at: "2026-12-25T09:20:00+08:00".into(),
            source: ChangeSource::Human,
            delivery_round: 1,
            coding_round: Some(2),
            summary: "替代规则 C".into(),
            reason: "规则升级".into(),
            doc_digest: "digest-v3".into(),
            original_digest: Some("orig-2".into()),
            snapshot_body: "规则 B：手动验收\n规则 D：彻底禁止空提交\n".into(),
            changes: vec![SpecChangeItem {
                item_id: String::new(),
                kind: ChangeKind::Modified,
                status: RequirementItemStatus::Active,
                summary: "规则 D：彻底禁止空提交".into(),
                previous_summary: Some("规则 C：允许空提交需先确认".into()),
                reason: "收紧门禁".into(),
                impact_repos: vec![".".into()],
                impact_acceptance: vec!["拦截空提交".into()],
                replaced_item_id: Some("ITEM-001".into()),
            }],
        });

        let view = ledger.effective_view();
        assert_eq!(view.current_version, 3);
        assert_eq!(view.active_items.len(), 1);
        assert_eq!(view.active_items[0].item_id, "ITEM-003");
        assert_eq!(view.obsolete_items.len(), 1);
        assert_eq!(view.obsolete_items[0].item_id, "ITEM-001");
        assert_eq!(
            view.obsolete_items[0].status,
            RequirementItemStatus::Superseded
        );
        assert_eq!(view.rejected_options.len(), 1);

        let diff = ledger.diff_versions(1, 3).ok_or("missing diff")?;
        assert!(
            diff.body_diff_lines
                .iter()
                .any(|l| l.starts_with("-规则 A"))
        );
        assert!(
            diff.body_diff_lines
                .iter()
                .any(|l| l.starts_with("+规则 D"))
        );
        assert_eq!(diff.rejected_options.len(), 1);
        assert_eq!(diff.cancelled_or_superseded.len(), 1);
        Ok(())
    }
}
