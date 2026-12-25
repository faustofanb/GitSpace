//! AI 编码检查点领域模型与敏感文件过滤规则。
//! 纯领域模块：零文件系统 I/O、零 Git 子进程、零 UI 依赖。
//!
//! 概念边界（严禁混用）：
//! - `coding_round`：同一需求与工作树内的 AI/人工编码检查点序号（`0` 为初始基线，`1..` 为后续轮次）。
//! - `delivery_round`：GitSpace 原有需求交付轮次（`需求.md` 中的 `round`）。
//! - `spec_version`：需求业务版本（见 `crate::spec_versions`）。
//! - Git 正常提交历史：`base_head_oid` 与业务分支提交相互独立，检查点对象隔离在影子裸库中。

use crate::{WorkspaceKey, history::Oid};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// 单个文件在检查点快照中的默认最大体积（10 MiB）。
pub const DEFAULT_MAX_CHECKPOINT_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// 检查点排除路径清单保留上限，避免大仓 JSON 膨胀。
pub const MAX_EXCLUDED_PATHS: usize = 64;
/// 单个检查点快照最多读取前 64 KiB 做高精度密钥特征扫描。
pub const SECRET_SCAN_PREFIX_BYTES: usize = 64 * 1024;

/// 检查点创建来源。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointSource {
    /// 由外部 AI 通过 MCP 主动创建。
    Ai,
    /// 由开发者在 GitSpace 桌面端手动创建。
    Manual,
}

impl CheckpointSource {
    /// 中文展示标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Ai => "AI",
            Self::Manual => "人工",
        }
    }
}

/// 检查点相对前一检查点（或初始基线）的文件级变更摘要。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointFileChange {
    /// Git 变更类型码（`A`/`M`/`D`/`R`/`C` 等）。
    pub code: char,
    /// 当前相对路径。
    pub path: PathBuf,
    /// 重命名或复制时的原路径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<PathBuf>,
}

/// 单次编码检查点记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointEntry {
    /// 全局唯一检查点 ID。
    pub id: Uuid,
    /// 所属工作区。
    pub workspace: WorkspaceKey,
    /// 关联需求编号。
    pub req_id: String,
    /// 关联仓库相对路径键（如 `"."` 或 `"backend"`）。
    pub repo: String,
    /// 拍摄时工作树绝对路径。
    pub worktree_path: PathBuf,
    /// 稳定工作树指纹（规范化 `git_dir` 的 SHA-256）。
    pub worktree_id: String,
    /// AI 编码轮次（`0` 表示首轮修改前初始基线，后续递增）。
    pub coding_round: u32,
    /// 是否为初始基线检查点。
    #[serde(default)]
    pub is_initial: bool,
    /// 对应的 GitSpace 需求交付轮次（`需求.md` 的 `round`）。
    pub delivery_round: u64,
    /// 对应的需求业务版本（见 `spec_versions`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_version: Option<u64>,
    /// 创建时间（RFC3339 / 本地带偏移 ISO 字符串）。
    pub created_at: String,
    /// 创建来源（AI / 人工）。
    pub source: CheckpointSource,
    /// 本轮修改说明。
    pub summary: String,
    /// 拍摄时业务仓 HEAD OID（无提交仓库为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_head_oid: Option<Oid>,
    /// 拍摄时业务仓分支名（游离 HEAD 为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// 影子裸库中的不可变检查点提交 OID。
    pub commit_oid: Oid,
    /// 影子裸库中的不可变检查点树 OID。
    pub tree_oid: Oid,
    /// 上一个检查点记录 ID（初始基线为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_checkpoint_id: Option<Uuid>,
    /// 可选幂等键，防止同一轮重复创建重复记录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// 相对父检查点（或初始提交）的文件修改范围。
    #[serde(default)]
    pub changed_files: Vec<CheckpointFileChange>,
    /// 因敏感规则、体积上限或忽略规则被排除的路径（截断至 `MAX_EXCLUDED_PATHS`）。
    #[serde(default)]
    pub excluded_paths: Vec<String>,
}

/// 工作区级检查点台账（持久化于 `.gitspace-local/<uid>/checkpoints-ledger.json`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointLedger {
    /// 结构版本号（当前固定为 `1`）。
    pub schema_version: u32,
    /// 按追加顺序保存的检查点记录。
    #[serde(default)]
    pub entries: Vec<CheckpointEntry>,
}

impl Default for CheckpointLedger {
    fn default() -> Self {
        Self {
            schema_version: 1,
            entries: Vec::new(),
        }
    }
}

impl CheckpointLedger {
    /// 查找同一 `(req_id, repo, worktree_id)` 下的初始基线检查点。
    pub fn initial_for(
        &self,
        req_id: &str,
        repo: &str,
        worktree_id: &str,
    ) -> Option<&CheckpointEntry> {
        self.entries
            .iter()
            .find(|e| {
                e.req_id == req_id
                    && e.repo == repo
                    && e.worktree_id == worktree_id
                    && (e.is_initial || e.coding_round == 0)
            })
            .or_else(|| {
                self.entries
                    .iter()
                    .find(|e| e.req_id == req_id && e.repo == repo && e.worktree_id == worktree_id)
            })
    }

    /// 查找同一 `(req_id, repo, worktree_id)` 下最近一条检查点。
    pub fn latest_for(
        &self,
        req_id: &str,
        repo: &str,
        worktree_id: &str,
    ) -> Option<&CheckpointEntry> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.req_id == req_id && e.repo == repo && e.worktree_id == worktree_id)
    }

    /// 查找同一 `(req_id, repo)` 下最近一条检查点（不限工作树路径，用于概览与交接汇总）。
    pub fn latest_for_repo(&self, req_id: &str, repo: &str) -> Option<&CheckpointEntry> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.req_id == req_id && e.repo == repo)
    }

    /// 计算下一个建议编码轮次：`is_initial` 固定 `0`，否则至少为 `1` 且严格递增。
    pub fn next_coding_round(
        &self,
        req_id: &str,
        repo: &str,
        worktree_id: &str,
        is_initial: bool,
    ) -> u32 {
        if is_initial {
            return 0;
        }
        let max_round = self
            .entries
            .iter()
            .filter(|e| e.req_id == req_id && e.repo == repo && e.worktree_id == worktree_id)
            .map(|e| e.coding_round)
            .max();
        match max_round {
            None => 1,
            Some(r) => r.saturating_add(1),
        }
    }

    /// 幂等命中判断：优先匹配显式 `idempotency_key`，其次匹配同 `(coding_round, tree_oid)`。
    pub fn find_idempotent(
        &self,
        req_id: &str,
        repo: &str,
        worktree_id: &str,
        coding_round: u32,
        tree_oid: &Oid,
        idempotency_key: Option<&str>,
    ) -> Option<&CheckpointEntry> {
        if let Some(key) = idempotency_key.map(str::trim).filter(|s| !s.is_empty())
            && let Some(hit) = self.entries.iter().rev().find(|e| {
                e.req_id == req_id
                    && e.repo == repo
                    && e.worktree_id == worktree_id
                    && e.idempotency_key.as_deref() == Some(key)
            })
        {
            return Some(hit);
        }
        self.entries.iter().rev().find(|e| {
            e.req_id == req_id
                && e.repo == repo
                && e.worktree_id == worktree_id
                && e.coding_round == coding_round
                && &e.tree_oid == tree_oid
        })
    }

    /// 按需求 ID 汇总各仓库最近检查点（按仓库键排序）。
    pub fn latest_by_repo(&self, req_id: &str) -> Vec<&CheckpointEntry> {
        let mut by_repo: std::collections::BTreeMap<&str, &CheckpointEntry> =
            std::collections::BTreeMap::new();
        for entry in &self.entries {
            if entry.req_id == req_id {
                by_repo.insert(entry.repo.as_str(), entry);
            }
        }
        by_repo.into_values().collect()
    }
}

/// 检查点差异比较模式。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum CheckpointDiffMode {
    /// 比较任意两个检查点。
    Between {
        /// 左侧起点检查点 ID。
        from_id: Uuid,
        /// 右侧终点检查点 ID。
        to_id: Uuid,
    },
    /// 比较初始基线与指定检查点。
    FromInitial {
        /// 右侧终点检查点 ID。
        to_id: Uuid,
    },
    /// 比较指定检查点与当前工作树实时状态。
    ToWorktree {
        /// 左侧基准检查点 ID。
        from_id: Uuid,
    },
}

/// 检查点快照排除规则（与 `review::snapshot_allowed` 分离，绝不误排除含 `password`/`token` 的正常源码）。
pub struct CheckpointExclusion;

impl CheckpointExclusion {
    /// 判断相对路径是否属于敏感配置、构建产物或内部元数据目录。
    pub fn is_sensitive_path(path: &Path) -> bool {
        let raw = path.to_string_lossy().replace('\\', "/");
        let lower = raw.to_ascii_lowercase();
        for seg in lower.split('/') {
            if matches!(
                seg,
                ".git" | ".gitspace-local" | ".codegraph" | "node_modules" | "target" | "dist"
            ) {
                return true;
            }
        }
        let Some(name) = lower.rsplit('/').next() else {
            return true;
        };
        if name == ".env" {
            return true;
        }
        if name.starts_with(".env.")
            && !matches!(
                name,
                ".env.example" | ".env.sample" | ".env.template" | ".env.dist"
            )
        {
            return true;
        }
        if matches!(
            name,
            ".npmrc" | ".netrc" | "kubeconfig" | "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa"
        ) {
            return true;
        }
        if name.starts_with("id_rsa.")
            || name.starts_with("id_ed25519.")
            || name.starts_with("id_ecdsa.")
            || name.contains("kubeconfig")
        {
            return true;
        }
        if name.ends_with(".pem")
            || name.ends_with(".key")
            || name.ends_with(".p12")
            || name.ends_with(".pfx")
            || name.ends_with(".jks")
            || name.ends_with(".keystore")
        {
            return true;
        }
        if name.ends_with(".json") && (name.contains("credentials") || name.contains("secret")) {
            return true;
        }
        false
    }

    /// 仅检测高置信度真实私钥或 API 令牌前缀，绝不因普通标识符 `password`/`token`/`secret` 误伤业务代码。
    pub fn has_high_precision_secret(bytes: &[u8]) -> bool {
        let slice = if bytes.len() > SECRET_SCAN_PREFIX_BYTES {
            &bytes[..SECRET_SCAN_PREFIX_BYTES]
        } else {
            bytes
        };
        if slice.contains(&0) {
            return false;
        }
        let Ok(text) = std::str::from_utf8(slice) else {
            return false;
        };
        const MARKERS: &[&str] = &[
            "-----BEGIN RSA PRIVATE KEY-----",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "-----BEGIN EC PRIVATE KEY-----",
            "-----BEGIN DSA PRIVATE KEY-----",
            "-----BEGIN PRIVATE KEY-----",
            "-----BEGIN ENCRYPTED PRIVATE KEY-----",
            "ghp_",
            "github_pat_",
            "sk-ant-",
            "sk-proj-",
            "xoxb-",
            "xoxp-",
            "xoxa-",
            "xoxr-",
            "xoxs-",
        ];
        if MARKERS.iter().any(|m| text.contains(m)) {
            return true;
        }
        // AWS Access Key ID：`AKIA` 后紧跟 16 个大写字母或数字。
        let tb = text.as_bytes();
        if tb.len() >= 20 {
            for i in 0..=(tb.len() - 20) {
                if &tb[i..i + 4] == b"AKIA"
                    && tb[i + 4..i + 20]
                        .iter()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                {
                    let prev_ok = i == 0 || !tb[i - 1].is_ascii_alphanumeric();
                    let next_ok = i + 20 == tb.len() || !tb[i + 20].is_ascii_alphanumeric();
                    if prev_ok && next_ok {
                        return true;
                    }
                }
            }
        }
        false
    }
}

/// 纯领域统一补丁文本生成（供影子库检查点与 MCP 复用，超限安全按 UTF-8 字符边界截断）。
pub fn unified_text_diff(
    old_label: &str,
    new_label: &str,
    left_text: &str,
    right_text: &str,
    max_patch_bytes: usize,
) -> (String, bool) {
    let unified = similar::TextDiff::from_lines(left_text, right_text)
        .unified_diff()
        .context_radius(3)
        .header(old_label, new_label)
        .to_string();
    if unified.len() > max_patch_bytes {
        let mut end = max_patch_bytes;
        while !unified.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        (unified[..end].to_owned(), true)
    } else {
        (unified, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 敏感路径排除同时放行 `.env.example` 与包含 `password` 字样的正常业务源码。
    #[test]
    fn exclusion_filters_secrets_without_dropping_auth_code() {
        assert!(CheckpointExclusion::is_sensitive_path(Path::new(".env")));
        assert!(CheckpointExclusion::is_sensitive_path(Path::new(
            "config/.env.production"
        )));
        assert!(!CheckpointExclusion::is_sensitive_path(Path::new(
            "config/.env.example"
        )));
        assert!(CheckpointExclusion::is_sensitive_path(Path::new(
            "certs/server.key"
        )));
        assert!(CheckpointExclusion::is_sensitive_path(Path::new(
            "app/node_modules/a/index.js"
        )));
        assert!(CheckpointExclusion::is_sensitive_path(Path::new(
            ".gitspace-local/x.json"
        )));
        assert!(CheckpointExclusion::is_sensitive_path(Path::new(
            "target/debug/bin"
        )));
        assert!(CheckpointExclusion::is_sensitive_path(Path::new(
            "firebase-credentials.json"
        )));

        let normal_auth = b"pub fn verify_password(token: &str, secret: &str) -> bool { !token.is_empty() && !secret.is_empty() }";
        assert!(!CheckpointExclusion::has_high_precision_secret(normal_auth));
        assert!(CheckpointExclusion::has_high_precision_secret(
            b"key = \"-----BEGIN OPENSSH PRIVATE KEY-----\""
        ));
        assert!(CheckpointExclusion::has_high_precision_secret(
            b"token = ghp_abcdefghijklmnopqrstuvwxyz0123456789"
        ));
        assert!(CheckpointExclusion::has_high_precision_secret(
            b"id=AKIAIOSFODNN7EXAMPLE"
        ));
        assert!(!CheckpointExclusion::has_high_precision_secret(
            b"const AKIA = \"short\";"
        ));
    }

    /// 幂等键和 `(coding_round, tree_oid)` 均可命中复用。
    #[test]
    fn ledger_idempotency_and_round_numbering() -> Result<(), &'static str> {
        let ws = WorkspaceKey::fresh();
        let tree_a = Oid::parse(&"1".repeat(40)).ok_or("invalid oid")?;
        let commit_a = Oid::parse(&"a".repeat(40)).ok_or("invalid oid")?;
        let mut ledger = CheckpointLedger::default();
        assert_eq!(ledger.next_coding_round("REQ-1", ".", "wt1", true), 0);
        assert_eq!(ledger.next_coding_round("REQ-1", ".", "wt1", false), 1);
        ledger.entries.push(CheckpointEntry {
            id: Uuid::new_v4(),
            workspace: ws,
            req_id: "REQ-1".into(),
            repo: ".".into(),
            worktree_path: PathBuf::from("/wt1"),
            worktree_id: "wt1".into(),
            coding_round: 0,
            is_initial: true,
            delivery_round: 1,
            spec_version: Some(1),
            created_at: "2026-12-25T09:00:00+08:00".into(),
            source: CheckpointSource::Ai,
            summary: "初始状态".into(),
            base_head_oid: None,
            base_branch: Some("task/REQ-1".into()),
            commit_oid: commit_a.clone(),
            tree_oid: tree_a.clone(),
            parent_checkpoint_id: None,
            idempotency_key: Some("init-key".into()),
            changed_files: vec![],
            excluded_paths: vec![],
        });
        assert_eq!(ledger.next_coding_round("REQ-1", ".", "wt1", false), 1);
        assert!(
            ledger
                .find_idempotent("REQ-1", ".", "wt1", 0, &tree_a, None)
                .is_some()
        );
        let tree_b = Oid::parse(&"2".repeat(40)).ok_or("invalid oid")?;
        assert!(
            ledger
                .find_idempotent("REQ-1", ".", "wt1", 9, &tree_b, Some("init-key"))
                .is_some()
        );
        Ok(())
    }
}
