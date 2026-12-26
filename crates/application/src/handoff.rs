//! 需求上下文自动交接应用层模型：结构化锚点、三层按需读取与过期检测。

use gitspace_domain::history::Oid;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

/// 交接上下文读取层级（避免新会话无条件加载全部历史）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffTier {
    /// 第一层：简短当前状态摘要（`handoff.md` + 过期状态 + 锚点摘要）。
    #[default]
    Summary,
    /// 第二层：详细开发记录、关键决策、已否决方案与已/未验证项。
    Detail,
    /// 第三层：额外附带原始需求摘录、近期业务版本与检查点文件范围。
    Full,
}

impl HandoffTier {
    /// 解析外部字符串参数（非法值回退 `None`）。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "summary" | "l1" | "" => Some(Self::Summary),
            "detail" | "l2" => Some(Self::Detail),
            "full" | "l3" => Some(Self::Full),
            _ => None,
        }
    }
}

/// 交接时刻单个关联工作树的实况锚点。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffRepoAnchor {
    /// 仓库相对路径键。
    pub repo: String,
    /// 分支名（游离 HEAD 为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// 工作树绝对路径。
    pub worktree_path: PathBuf,
    /// 交接时刻 HEAD OID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_oid: Option<Oid>,
    /// 交接时刻工作树脏状态摘要（SHA-256 of porcelain status）。
    pub dirty_fingerprint: String,
    /// 交接时刻最近一次有效检查点 ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_checkpoint_id: Option<Uuid>,
    /// 交接时刻最近一次检查点编码轮次。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding_round: Option<u32>,
}

/// 持久化于 `.gitspace-local/<uid>/handoff-state/<fp>.json` 的第二层结构化交接状态。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffState {
    /// 结构版本号（当前固定为 `1`）。
    pub schema_version: u32,
    /// 需求编号。
    pub req_id: String,
    /// 最近更新时间（本地带偏移 ISO 字符串）。
    pub updated_at: String,
    /// 对应 `handoff.md` 文件内容的 SHA-256（用于并发 CAS 校验）。
    pub handoff_md_digest: String,
    /// 交接时刻的需求业务版本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_version: Option<u64>,
    /// 交接时刻的交付轮次（`需求.md` 的 `round`）。
    pub delivery_round: u64,
    /// 交接时刻 `需求.md` 的 SHA-256。
    pub doc_digest: String,
    /// 交接时刻 `原始需求.md` 的 SHA-256。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_digest: Option<String>,
    /// 当前需求目标。
    pub goal: String,
    /// 当前有效的业务规则。
    #[serde(default)]
    pub effective_rules: Vec<String>,
    /// 本轮已完成工作。
    #[serde(default)]
    pub completed: Vec<String>,
    /// 当前实际修改范围。
    #[serde(default)]
    pub modified_scope: Vec<String>,
    /// 关键设计决策及其原因。
    #[serde(default)]
    pub decisions: Vec<String>,
    /// 已确认的业务结论。
    #[serde(default)]
    pub confirmed_conclusions: Vec<String>,
    /// 已否决的方案及原因。
    #[serde(default)]
    pub rejected_options: Vec<String>,
    /// 关联仓库、分支、工作树与检查点锚点。
    #[serde(default)]
    pub repos: Vec<HandoffRepoAnchor>,
    /// 已执行的编译和测试结果。
    #[serde(default)]
    pub verified_results: Vec<String>,
    /// 尚未验证的内容。
    #[serde(default)]
    pub unverified_items: Vec<String>,
    /// 遗留问题和阻塞原因。
    #[serde(default)]
    pub blockers_or_risks: Vec<String>,
    /// 后续推荐执行步骤。
    #[serde(default)]
    pub next_actions: Vec<String>,
    /// 需要人工决定的事项。
    #[serde(default)]
    pub human_decisions_needed: Vec<String>,
    /// 关联证据引用。
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

/// 交接上下文过期检测结果。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffStaleness {
    /// 是否已检测到代码/文档变化导致交接过期。
    pub stale: bool,
    /// 具体变化原因清单。
    #[serde(default)]
    pub reasons: Vec<String>,
    /// 引导后续会话重新核实的提示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
}

/// 纯函数对比交接锚点与当前实况快照，判定上下文是否已过期。
pub fn evaluate_staleness(
    stored: Option<&HandoffState>,
    has_handoff_md: bool,
    live_doc_digest: &str,
    live_original_digest: Option<&str>,
    live_spec_version: Option<u64>,
    live_repos: &[HandoffRepoAnchor],
) -> HandoffStaleness {
    let Some(state) = stored else {
        return if has_handoff_md {
            HandoffStaleness {
                stale: false,
                reasons: vec!["历史交接记录尚无工作树状态锚点".into()],
                guidance: Some(
                    "建议先核实当前工作树分支与 git status，并在本轮结束时重新压缩写入以建立锚点。"
                        .into(),
                ),
            }
        } else {
            HandoffStaleness::default()
        };
    };
    let mut reasons = Vec::new();
    if state.doc_digest != live_doc_digest {
        reasons.push("需求.md 正文在交接后已发生修改".into());
    }
    if state.original_digest.as_deref() != live_original_digest && live_original_digest.is_some() {
        reasons.push("原始需求.md 在交接后有新增内容".into());
    }
    if let (Some(old_v), Some(new_v)) = (state.spec_version, live_spec_version)
        && new_v > old_v
    {
        reasons.push(format!("需求业务版本已从 v{old_v} 更新至 v{new_v}"));
    }
    for live in live_repos {
        match state.repos.iter().find(|r| r.repo == live.repo) {
            None => reasons.push(format!("新增关联工作树或仓库：{}", live.repo)),
            Some(old) => {
                if old.branch != live.branch {
                    reasons.push(format!(
                        "仓库 {} 分支已变化（{} → {}）",
                        live.repo,
                        old.branch.as_deref().unwrap_or("游离HEAD"),
                        live.branch.as_deref().unwrap_or("游离HEAD"),
                    ));
                }
                if old.head_oid != live.head_oid {
                    reasons.push(format!(
                        "仓库 {} 在交接后产生了新提交（HEAD 已变）",
                        live.repo
                    ));
                }
                if old.dirty_fingerprint != live.dirty_fingerprint {
                    reasons.push(format!(
                        "仓库 {} 工作树未提交状态在交接后发生变化",
                        live.repo
                    ));
                }
                if old.latest_checkpoint_id != live.latest_checkpoint_id
                    && live.latest_checkpoint_id.is_some()
                {
                    reasons.push(format!(
                        "仓库 {} 在交接后创建了新的编码检查点（CP #{}）",
                        live.repo,
                        live.coding_round.unwrap_or(0)
                    ));
                }
            }
        }
    }
    let stale = !reasons.is_empty();
    HandoffStaleness {
        stale,
        reasons,
        guidance: stale.then(|| {
            "交接上下文可能已过期：请先核对实际工作树源码、最新检查点差异与最新需求版本，再继续修改。".into()
        }),
    }
}

/// 解析 `handoff.md` 中指定段落的内容（兼容 `## 1. 目标`～`## 5. 下一步` 与无编号标题）。
pub fn parse_handoff_section(content: &str, title: &str) -> String {
    let mut inside = false;
    let mut lines = Vec::new();
    for line in content.lines() {
        let t = line.trim();
        if let Some(raw_heading) = t.strip_prefix("## ") {
            let trimmed = raw_heading.trim();
            let after_digits = trimmed.trim_start_matches(|c: char| c.is_ascii_digit());
            let normalized = if after_digits.len() < trimmed.len() {
                after_digits
                    .strip_prefix('.')
                    .or_else(|| after_digits.strip_prefix('、'))
                    .map(str::trim_start)
                    .unwrap_or(trimmed)
            } else {
                trimmed
            };
            if normalized.starts_with(title) {
                inside = true;
                continue;
            } else if inside {
                break;
            }
        }
        if inside && !t.is_empty() {
            let clean = t.strip_prefix("- ").unwrap_or(t);
            if clean != "（暂无）" && clean != "（待补充）" {
                lines.push(clean.to_owned());
            }
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 交接后 HEAD 或工作树脏状态变动必须触发过期警告。
    #[test]
    fn staleness_detects_worktree_and_spec_changes() -> Result<(), &'static str> {
        let anchor = HandoffRepoAnchor {
            repo: ".".into(),
            branch: Some("task/REQ-1".into()),
            worktree_path: PathBuf::from("/wt"),
            head_oid: Some(Oid::parse(&"1".repeat(40)).ok_or("invalid oid")?),
            dirty_fingerprint: "clean".into(),
            latest_checkpoint_id: None,
            coding_round: None,
        };
        let state = HandoffState {
            schema_version: 1,
            req_id: "REQ-1".into(),
            updated_at: "2026-12-25T09:00:00+08:00".into(),
            handoff_md_digest: "h1".into(),
            spec_version: Some(1),
            delivery_round: 1,
            doc_digest: "d1".into(),
            original_digest: Some("o1".into()),
            goal: "g".into(),
            effective_rules: vec![],
            completed: vec![],
            modified_scope: vec![],
            decisions: vec![],
            confirmed_conclusions: vec![],
            rejected_options: vec![],
            repos: vec![anchor.clone()],
            verified_results: vec![],
            unverified_items: vec![],
            blockers_or_risks: vec![],
            next_actions: vec![],
            human_decisions_needed: vec![],
            evidence_refs: vec![],
        };
        let ok = evaluate_staleness(
            Some(&state),
            true,
            "d1",
            Some("o1"),
            Some(1),
            std::slice::from_ref(&anchor),
        );
        assert!(!ok.stale);

        let mut changed = anchor;
        changed.dirty_fingerprint = "dirty-abc".into();
        let stale = evaluate_staleness(Some(&state), true, "d1", Some("o2"), Some(2), &[changed]);
        assert!(stale.stale);
        assert_eq!(stale.reasons.len(), 3);
        assert!(stale.guidance.is_some());
        Ok(())
    }

    /// 验证交接段落解析兼容带序号/中文顿号/无编号标题并过滤占位文本。
    #[test]
    fn parse_handoff_section_handles_headings_and_placeholders() {
        let md = concat!(
            "# 交接摘要\n",
            "## 1. 目标\n",
            "- 完成模块拆分\n",
            "## 2、已完成\n",
            "- （暂无）\n",
            "- 补齐单元测试\n",
            "## 下一步\n",
            "- （待补充）\n",
        );
        assert_eq!(parse_handoff_section(md, "目标"), "完成模块拆分");
        assert_eq!(parse_handoff_section(md, "已完成"), "补齐单元测试");
        assert_eq!(parse_handoff_section(md, "下一步"), "");
        assert_eq!(parse_handoff_section(md, "不存在"), "");
    }
}
