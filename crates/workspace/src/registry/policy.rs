//! 独立差量、脱敏审计和原子活动指针。孤立版本从不自动成为当前配置。

use super::{
    LocalRegistry, Registry, WorkspaceKey, read_json, read_regular, require_directory, write_json,
};
use gitspace_application::policy::{Activation, Audit, Fingerprint, Inputs, PolicyStore, Source};
use gitspace_domain::policy::Policy;
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf};
use uuid::Uuid;

/// 唯一可变指针。不能引用其他工作区的版本。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    schema_version: u32,
    workspace: WorkspaceKey,
    operation: Uuid,
    audit: Fingerprint,
}

impl LocalRegistry {
    /// 用户可自行编写的差量。只读此文件，不覆盖编辑器里的修改。
    pub fn policy_path(&self, key: WorkspaceKey) -> PathBuf {
        self.folder(key).join("policy.json")
    }

    /// 只读取明确指向的版本，并用审计摘要核对差量。
    fn policy_version(&self, key: WorkspaceKey, id: Uuid) -> io::Result<(Audit, Policy)> {
        let folder = self.folder(key);
        let audit: Audit = read_json(&folder.join(format!("audit-{id}.json")))?;
        let config: Policy = read_json(&folder.join(format!("policy-{id}.json")))?;
        if audit.schema_version != 1
            || audit.workspace != key
            || audit.operation != id
            || audit.previous == Some(id)
            || audit.config != Fingerprint::of(&config)?
        {
            return Err(io::Error::other("配置版本、归属或审计不符，请核对原文件"));
        }
        config.validate().map_err(io::Error::other)?;
        Ok((audit, config))
    }

    /// 第一次无活动文件即使用通用预设。原有文件损坏时保留现场。
    pub(super) fn active_policy(&self, key: WorkspaceKey) -> io::Result<(Option<Audit>, Policy)> {
        require_directory(&self.directory)?;
        require_directory(&self.folder(key))?;
        let head: Head = match read_json(&self.folder(key).join("policy-head.json")) {
            Ok(value) => value,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((None, Policy::default())),
            Err(e) => return Err(e),
        };
        if head.schema_version != 1 || head.workspace != key {
            return Err(io::Error::other("策略索引版本或归属不符，已停止读取"));
        }
        let (audit, config) = self.policy_version(key, head.operation)?;
        if Fingerprint::of(&audit)? != head.audit {
            return Err(io::Error::other("策略审计已变化，请核对原文件"));
        }
        Ok((Some(audit), config))
    }

    /// 读取指定工作区当前生效策略（优先活动指针，无活动版本时回退草稿，均缺失或异常时返回默认空策略）。
    pub fn load_effective_policy(&self, key: WorkspaceKey) -> Policy {
        match self.active_policy(key) {
            Ok((Some(_), active)) => active,
            _ => self.draft(key).map(|(p, _)| p).unwrap_or_default(),
        }
    }

    /// 原始文件在确认前后保持同一版本。错误只报告行列，不回显字段内容。
    fn draft(&self, key: WorkspaceKey) -> io::Result<(Policy, Fingerprint)> {
        let bytes = read_regular(&self.policy_path(key), 256 * 1024).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                io::Error::new(e.kind(), "未找到 policy.json，请按详情中的路径创建策略草稿")
            } else {
                e
            }
        })?;
        let value = serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::other(format!(
                "策略草稿格式异常 · 第 {} 行 {} 列，请核对字段类型与操作",
                e.line(),
                e.column()
            ))
        })?;
        Ok((value, Fingerprint::bytes(&bytes)))
    }
}

impl PolicyStore for LocalRegistry {
    /// 查看生效值与恢复上一版均不依赖草稿可读。
    fn inputs(&self, key: WorkspaceKey, source: Source) -> io::Result<Inputs> {
        let (audit, active) = self.active_policy(key)?;
        let (candidate, revision) = match source {
            Source::Active => (active.clone(), Fingerprint::of(&active)?),
            Source::Draft => self.draft(key)?,
            Source::Previous => {
                let current = audit
                    .as_ref()
                    .ok_or_else(|| io::Error::other("尚无可回退版本"))?;
                let old = match current.previous {
                    Some(id) => self.policy_version(key, id)?.1,
                    None => Policy::default(),
                };
                let revision = Fingerprint::of(&old)?;
                (old, revision)
            }
        };
        Ok(Inputs {
            version: audit.map(|a| a.operation),
            active,
            candidate,
            revision,
        })
    }

    /// 先同步两个不可变文件，最后替换指针。发布前失败不影响有效配置。
    fn activate(&self, change: Activation<'_>) -> io::Result<()> {
        let _guard = self.lock_registry()?;
        let audit = change.audit();
        let key = audit.workspace;
        let check = || -> io::Result<()> {
            if self.load()? != *change.catalog()
                || self.read(&change.profile().workspace)? != *change.profile()
                || self.inputs(key, audit.source)? != *change.inputs()
            {
                return Err(io::Error::other("登记或策略已被其他窗口修改，请重新预览"));
            }
            Ok(())
        };
        check()?;
        let folder = self.folder(key);
        let id = audit.operation;
        let policy = &change.inputs().candidate;
        write_json(&folder.join(format!("policy-{id}.json")), policy, false)?;
        write_json(&folder.join(format!("audit-{id}.json")), audit, false)?;
        let (saved, config) = self.policy_version(key, id)?;
        if &saved != audit || &config != policy {
            return Err(io::Error::other("策略与审计回读不符，未启用"));
        }
        let head = Head {
            schema_version: 1,
            workspace: key,
            operation: id,
            audit: Fingerprint::of(audit)?,
        };
        check()?;
        write_json(
            &folder.join("policy-head.json"),
            &head,
            audit.previous.is_some(),
        )?;
        let (active, config) = self.active_policy(key)?;
        if active.as_ref() != Some(audit) || &config != policy {
            return Err(io::Error::other("启用后索引不一致，请先重新加载核对"));
        }
        Ok(())
    }
}
