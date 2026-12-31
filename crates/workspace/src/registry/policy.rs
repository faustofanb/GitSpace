//! 独立差量、脱敏审计和原子活动指针。孤立版本从不自动成为当前配置。

use super::{
    LocalRegistry, Registry, WorkspaceKey, read_json, read_regular, require_directory, write_json,
};
use gitspace_application::policy::{Activation, Audit, Fingerprint, Inputs, PolicyStore, Source};
use gitspace_domain::{discovery::Layer, policy::Policy};
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf};
use uuid::Uuid;

/// 全局默认策略文件（存储于登记根 `global-policy.json`，对所有工作区实时生效）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GlobalPolicyFile {
    schema_version: u32,
    #[serde(default)]
    layer: Layer,
}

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

    /// 全局默认策略文件路径（`global-policy.json`）。
    pub fn global_policy_path(&self) -> PathBuf {
        self.directory.join("global-policy.json")
    }

    /// 读取全局默认策略层（缺失时返回空层；文件损坏时显式报错）。
    pub fn load_global_policy_layer(&self) -> io::Result<Layer> {
        match require_directory(&self.directory) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Layer::new()),
            res => res?,
        }
        let path = self.global_policy_path();
        match read_json::<GlobalPolicyFile>(&path) {
            Ok(file) if file.schema_version == 1 => {
                Policy {
                    workspace: file.layer.clone(),
                    ..Policy::default()
                }
                .validate()
                .map_err(io::Error::other)?;
                Ok(file.layer)
            }
            Ok(_) => Err(io::Error::other("全局策略版本不受支持，已保留原文件")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Layer::new()),
            Err(e) => Err(e),
        }
    }

    /// 读取全局默认策略层及其内容指纹（文件损坏时显式报错）。
    pub fn load_global_policy_layer_with_fingerprint(&self) -> io::Result<(Layer, Fingerprint)> {
        let layer = self.load_global_policy_layer()?;
        let fp = Fingerprint::of(&layer)?;
        Ok((layer, fp))
    }

    /// 原子保存全局默认策略层（禁止受限工作区句柄写入；校验合法性并支持预期指纹 CAS 防覆盖）。
    pub fn save_global_policy_layer_checked(
        &self,
        layer: &Layer,
        expected: Option<&Fingerprint>,
    ) -> io::Result<Fingerprint> {
        if self.pinned.is_some() {
            return Err(io::Error::other("受限工作区句柄不可修改全局策略"));
        }
        Policy {
            workspace: layer.clone(),
            ..Policy::default()
        }
        .validate()
        .map_err(io::Error::other)?;
        let resolved = Policy::default()
            .resolve_with_global(
                Some(layer),
                "_sample",
                None,
                &gitspace_domain::discovery::Evidence::default(),
                gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
            )
            .map_err(io::Error::other)?;
        if let Some((k, f)) = resolved.fields.iter().find(|(_, f)| f.conflict.is_some()) {
            return Err(io::Error::other(format!(
                "全局策略字段 `{k}` 取值不合法：{}",
                f.conflict.as_deref().unwrap_or("请核对配置值")
            )));
        }
        self.ensure_registry_initialized()?;
        let _guard = self.lock_registry()?;
        if let Some(want) = expected {
            let (_, cur_fp) = self.load_global_policy_layer_with_fingerprint()?;
            if &cur_fp != want {
                return Err(io::Error::other("全局策略已被其他操作修改，请刷新后重试"));
            }
        }
        let path = self.global_policy_path();
        let overwrite = path.exists();
        write_json(
            &path,
            &GlobalPolicyFile {
                schema_version: 1,
                layer: layer.clone(),
            },
            overwrite,
        )?;
        let fp = Fingerprint::of(layer)?;
        // 追加精简全局策略审计记录（仅保留最近 64 条，避免无界膨胀）。
        let audit_path = self.directory.join("global-policy-audit.json");
        let mut audit: Vec<serde_json::Value> = match read_json(&audit_path) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(_) => {
                super::backup_corrupt_json(&audit_path);
                Vec::new()
            }
        };
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let keys: Vec<&String> = layer.keys().collect();
        audit.insert(
            0,
            serde_json::json!({
                "timestamp": ts,
                "fingerprint": fp.0,
                "keys": keys,
            }),
        );
        audit.truncate(64);
        let _ = write_json(&audit_path, &audit, audit_path.exists());
        Ok(fp)
    }

    /// 原子保存全局默认策略层（校验合法性后在全局登记锁下写入，无需重启立即对 GUI/MCP 生效）。
    pub fn save_global_policy_layer(&self, layer: &Layer) -> io::Result<()> {
        self.save_global_policy_layer_checked(layer, None)
            .map(|_| ())
    }

    /// 读取指定工作区严格基于已激活策略（及全局默认层）的默认需求工作流模式与来源。
    /// 绝不回退至未激活的 `policy.json` 草稿，确保 GUI 与 MCP 口径严格一致。
    pub fn effective_workflow_mode(
        &self,
        key: WorkspaceKey,
    ) -> io::Result<(gitspace_domain::policy::WorkflowMode, String)> {
        let inputs = self.inputs(key, Source::Active)?;
        inputs
            .active
            .effective_workflow_mode(Some(&inputs.global))
            .map_err(io::Error::other)
    }

    /// 读取指定工作区严格基于生效指针（及全局默认层）的「需求立项必须人工审核」配置与来源。
    /// 绝不回退至未激活的 `policy.json` 草稿，确保与 `confirm_work` / `record_decision` 严格一致。
    pub fn effective_manual_project_approval(
        &self,
        key: WorkspaceKey,
    ) -> io::Result<(bool, String)> {
        let inputs = self.inputs(key, Source::Active)?;
        inputs
            .active
            .effective_manual_project_approval(Some(&inputs.global))
            .map_err(io::Error::other)
    }

    /// 读取指定工作区严格基于已激活策略（及全局默认层）的运维命令校验策略与来源。
    /// 绝不回退至未激活的 `policy.json` 草稿，防止 AI 通过编辑草稿自行放宽策略。
    pub fn effective_ops_command_policy(
        &self,
        key: WorkspaceKey,
        repo: &str,
    ) -> io::Result<(gitspace_domain::jobs::CommandPolicy, String)> {
        let inputs = self.inputs(key, Source::Active)?;
        inputs
            .active
            .effective_ops_command_policy(Some(&inputs.global), repo)
            .map_err(io::Error::other)
    }

    /// 读取指定工作区严格基于已激活策略（及全局默认层）的「MCP 新增命令须先激活策略」配置与来源。
    /// 绝不回退至未激活的 `policy.json` 草稿，防止 AI 通过编辑草稿跳过审批激活。
    pub fn effective_ops_require_command_activation(
        &self,
        key: WorkspaceKey,
    ) -> io::Result<(bool, String)> {
        let inputs = self.inputs(key, Source::Active)?;
        inputs
            .active
            .effective_ops_require_command_activation(Some(&inputs.global))
            .map_err(io::Error::other)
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
        self.load_effective_policy_checked(key).unwrap_or_default()
    }

    /// 严格仅读取已激活策略（`policy-head.json`），绝不回退至未审批的 `policy.json` 草稿。
    /// 指针缺失时返回默认空策略；指针或审计摘要异常一律 Fail-Closed 返回 `Err`。
    pub fn load_active_policy_checked(&self, key: WorkspaceKey) -> io::Result<Policy> {
        let (_, active) = self.active_policy(key)?;
        Ok(active)
    }

    /// 严格读取指定工作区当前生效策略（Fail-Closed）：仅在活动版本与草稿均不存在时返回默认空策略，
    /// 指针损坏、审计指纹不符或草稿解析异常一律返回 `Err`，防止策略门禁静默降级。
    pub fn load_effective_policy_checked(&self, key: WorkspaceKey) -> io::Result<Policy> {
        match self.active_policy(key)? {
            (Some(_), active) => Ok(active),
            (None, _) => match self.draft(key) {
                Ok((p, _)) => Ok(p),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Policy::default()),
                Err(e) => Err(e),
            },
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
        let global = self.load_global_policy_layer()?;
        let global_revision = Some(Fingerprint::of(&global)?);
        Ok(Inputs {
            version: audit.map(|a| a.operation),
            global,
            global_revision,
            active,
            candidate,
            revision,
        })
    }

    /// 先同步两个不可变文件，最后替换指针。发布前失败不影响有效配置。
    fn activate(&self, change: Activation<'_>) -> io::Result<()> {
        let audit = change.audit();
        let key = audit.workspace;
        let _guard = self.lock_workspace(key)?;
        let check = || -> io::Result<()> {
            if !self.load()?.same_workspace_entry(change.catalog(), key)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_global_policy_rejects_invalid_values_and_accepts_valid_ones() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = LocalRegistry::at(tmp.path().join("data"));
        db.initialize()?;

        let mut bad_pat = Layer::new();
        bad_pat.insert(
            "git.generated_files".into(),
            gitspace_domain::discovery::Override::Set(vec!["../escape".into()]),
        );
        assert!(db.save_global_policy_layer_checked(&bad_pat, None).is_err());

        let mut bad_num = Layer::new();
        bad_num.insert(
            "mcp.timeout_minutes".into(),
            gitspace_domain::discovery::Override::Set(vec!["abc".into()]),
        );
        assert!(db.save_global_policy_layer_checked(&bad_num, None).is_err());

        let mut good = Layer::new();
        good.insert(
            "mcp.timeout_minutes".into(),
            gitspace_domain::discovery::Override::Set(vec!["120".into()]),
        );
        good.insert(
            "git.generated_files".into(),
            gitspace_domain::discovery::Override::Set(vec!["src/auto-imports.d.ts".into()]),
        );
        let fp = db.save_global_policy_layer_checked(&good, None)?;
        let (loaded, loaded_fp) = db.load_global_policy_layer_with_fingerprint()?;
        assert_eq!(fp, loaded_fp);
        assert_eq!(loaded, good);
        Ok(())
    }

    #[test]
    fn save_global_policy_initializes_registry_allows_permissions_and_caps_audit() -> io::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let data_dir = tmp.path().join("fresh-data");
        let db = LocalRegistry::at(data_dir.clone());

        // 尚未显式 initialize() 时保存全局策略应自动初始化登记目录，且允许包含 permissions（按 _sample + DEFAULT_PROJECT_CEILING 校验）。
        let mut layer = Layer::new();
        layer.insert(
            "permissions".into(),
            gitspace_domain::discovery::Override::Set(vec!["mount".into(), "mcp_read".into()]),
        );
        let fp = db.save_global_policy_layer_checked(&layer, None)?;
        assert!(data_dir.join("index.json").is_file());
        let (loaded, loaded_fp) = db.load_global_policy_layer_with_fingerprint()?;
        assert_eq!(loaded_fp, fp);
        assert_eq!(loaded, layer);

        // 连续写入超过 64 次，global-policy-audit.json 必须封顶在 64 条。
        for i in 1..=68u32 {
            let mut l = layer.clone();
            l.insert(
                "mcp.timeout_minutes".into(),
                gitspace_domain::discovery::Override::Set(vec![(30 + i).to_string()]),
            );
            db.save_global_policy_layer_checked(&l, None)?;
        }
        let audit_raw = std::fs::read_to_string(data_dir.join("global-policy-audit.json"))?;
        let audit: Vec<serde_json::Value> =
            serde_json::from_str(&audit_raw).map_err(io::Error::other)?;
        assert_eq!(audit.len(), 64);
        Ok(())
    }
}
