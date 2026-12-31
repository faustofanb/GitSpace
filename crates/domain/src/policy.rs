//! 将版本化差量和单仓只读证据合成为参数。配置只能限制计划，不能授予执行权。

mod defaults;
mod graph;
mod parameters;
#[cfg(test)]
mod tests;

use crate::discovery::{
    DiscoveryConfig, Evidence, Layer, NODE_MANAGERS, Override, Provider, Resolution, resolve_field,
};
pub use parameters::{
    Branch, Method, Placement, Sync, Template, Timing, WorkflowMode, branch_name,
    matches_generated_file, ops_command_policy_from_effective, require_manual_project_approval,
    require_ops_command_activation, resolved_default_checkout,
    resolved_default_checkout_with_global, resolved_generated_files,
    resolved_generated_files_with_global, resolved_template_path,
    resolved_template_path_with_global, safe_default_checkout, safe_generated_pattern,
    workflow_mode_from_effective,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// 预设与配置 schema 一起定版。可选包只补声明过的字段。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pack {
    /// 只保留模板引用。
    #[default]
    General,
    /// 提供固定模板目录建议。
    Fixed,
    /// 经典 Git Flow 双主线分支策略预设。
    GitFlow,
    /// 主干开发策略预设，直取主分支且仅允许快进同步。
    TrunkBased,
}

/// 以选中的提供方 ID 为键，依赖及互斥指向能力字段。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Constraints {
    /// 所有依赖都必须已装配且无冲突。
    #[serde(default)]
    pub depends_on: BTreeSet<String>,
    /// 任一互斥项存在即暂停相关能力。
    #[serde(default)]
    pub conflicts_with: BTreeSet<String>,
}

/// 一个工作区的策略差量。需求补丁由调用者传入，不写回工作区。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// 未知版本拒绝启用。
    pub schema_version: u32,
    /// 通用预设上的可选配置包。
    #[serde(default)]
    pub pack: Pack,
    /// 复用发现阶段的声明格式和优先级。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<Provider>,
    /// 声明对其他能力的依赖，不能指定文件读取或命令执行。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub constraints: BTreeMap<String, Constraints>,
    /// 预设层的用户补丁。
    #[serde(default, skip_serializing_if = "Layer::is_empty")]
    pub preset: Layer,
    /// 本区共同差量。
    #[serde(default, skip_serializing_if = "Layer::is_empty")]
    pub workspace: Layer,
    /// 仅用登记的相对路径寻址。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub repositories: BTreeMap<String, Layer>,
}

impl Default for Policy {
    /// 首次使用无须写任何文件。
    fn default() -> Self {
        Self {
            schema_version: 1,
            pack: Pack::General,
            providers: vec![],
            constraints: BTreeMap::new(),
            preset: Layer::new(),
            workspace: Layer::new(),
            repositories: BTreeMap::new(),
        }
    }
}

/// 仅表示能够进入计划的动作。用户授权与实际 Git 预检独立于这个集合。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Operation {
    /// 固定树或主目录挂载。
    Mount,
    /// 模板同步。
    Sync,
    /// 改写基线还须此独立能力。
    Rebase,
    /// 单仓本人操作。与模板同步完全分权。
    SingleGit,
    /// 仅允许在本人确认后重排未发布的本地提交。
    Reorder,
    /// 安装器。
    Install,
    /// 已配置的最小编译。
    Compile,
    /// 静态检查。
    Check,
    /// 显式测试。
    Test,
    /// 产物打包。
    Package,
    /// 允许在已绑定的范围读取。
    McpRead,
    /// 允许受限回应本轮批注。
    McpReply,
    /// 允许请求人工审批的定向返工。
    McpEdit,
    /// 远端只读查询。
    Pipeline,
    /// 单次流水线触发。
    Trigger,
    /// 受管本地服务。
    Service,
    /// 本人交互终端。
    Terminal,
}

impl Operation {
    /// 桌面、应用层与 MCP 共用的默认项目权限上限（16 项，不含模板变基 `Operation::Rebase`）。
    pub const ALL_DEFAULT_CEILING: &[Self] = &[
        Self::Mount,
        Self::Sync,
        Self::SingleGit,
        Self::Reorder,
        Self::Install,
        Self::Compile,
        Self::Check,
        Self::Test,
        Self::Package,
        Self::McpRead,
        Self::McpReply,
        Self::McpEdit,
        Self::Pipeline,
        Self::Trigger,
        Self::Service,
        Self::Terminal,
    ];

    /// 文件中的稳定键。
    pub fn key(self) -> &'static str {
        match self {
            Self::Mount => "mount",
            Self::Sync => "sync",
            Self::Rebase => "rebase",
            Self::SingleGit => "git_write",
            Self::Reorder => "git_reorder",
            Self::Install => "install",
            Self::Compile => "compile",
            Self::Check => "check",
            Self::Test => "test",
            Self::Package => "package",
            Self::McpRead => "mcp_read",
            Self::McpReply => "mcp_reply",
            Self::McpEdit => "mcp_edit",
            Self::Pipeline => "pipeline",
            Self::Trigger => "trigger",
            Self::Service => "service",
            Self::Terminal => "terminal",
        }
    }
}

/// 逐仓解析结果。待选择与配置错误分开，未受影响的参数仍可预览。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Effective {
    /// 字段值、来源、覆盖、退让与冲突。
    pub fields: BTreeMap<String, Resolution>,
    /// 项目与各层权限上限的交集。
    pub allowed: BTreeSet<Operation>,
    /// 模板或直取上游的参数。
    pub template: Option<Template>,
    /// 同步参数，受挂载与上游角色约束。
    pub sync: Option<Sync>,
    /// 结构化安装器预览，不拼装 shell 字符串。
    pub installer: Option<Vec<String>>,
    /// 缺事实、被限制及待核实的操作。
    pub pending: Vec<String>,
}

impl Effective {
    /// 只有冲突阻止启用差量。缺少事实阻止对应操作，不妨碍用户补齐配置。
    pub fn conflicted(&self) -> bool {
        self.fields.values().any(|r| r.conflict.is_some())
    }

    /// 可单独阻断一个字段，不抹去现场值与来源。
    fn block(&mut self, field: &str, reason: impl Into<String>) {
        self.fields
            .entry(field.into())
            .or_default()
            .conflict
            .get_or_insert_with(|| reason.into());
    }

    /// 清空、关闭及冲突项都不能生成执行参数。
    pub fn value(&self, field: &str) -> Option<&str> {
        self.fields
            .get(field)
            .filter(|f| f.conflict.is_none() && !f.disabled)
            .and_then(|f| f.values.first())
            .map(String::as_str)
    }

    /// 读取 `worktree.auto_sync_init_files` 显式策略值；未配置、禁用或冲突时返回 `None`，由调用方回退全局偏好。
    pub fn auto_sync_init_files(&self) -> Option<bool> {
        match self.value("worktree.auto_sync_init_files")? {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        }
    }

    /// 读取工作区 AI 协作提示词（`mcp.prompt`）；禁用、冲突或空白时返回 `None`。
    pub fn mcp_prompt(&self) -> Option<String> {
        self.value("mcp.prompt")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    }

    /// 读取 MCP 会话有效时长（分钟，限定 `5..=480`），缺省/禁用/冲突时返回 `60`。
    pub fn mcp_timeout_minutes(&self) -> u64 {
        self.value("mcp.timeout_minutes")
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| (5..=480).contains(n))
            .unwrap_or(60)
    }
}

/// 桌面、应用层与 MCP 共用的默认项目权限上限常量（不含 `Operation::Rebase`）。
pub const DEFAULT_PROJECT_CEILING: &[Operation] = Operation::ALL_DEFAULT_CEILING;

/// 角色 ID 可扩展，作用域固定为预设、工作区、单仓与本需求内的单仓。
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// 限制未知字段，避免把拼写错误当成成功的配置。
fn field_supported(key: &str) -> bool {
    matches!(
        key,
        "template.placement"
            | "template.path"
            | "checkout.default"
            | "git.generated_files"
            | "sync.when"
            | "sync.method"
            | "installer"
            | "permissions"
            | "git.actions"
            | "task.path"
            | "task.branch"
            | "task.slug_style"
            | "task.slug_max_chars"
            | "init.copy"
            | "init.link"
            | "init.command"
            | "worktree.auto_sync_init_files"
            | "review.snapshot_bytes"
            | "mcp.audit_days"
            | "mcp.tools"
            | "mcp.timeout_minutes"
            | "mcp.prompt"
            | "workflow.mode"
            | "workflow.skip"
            | "workflow.require_manual_project_approval"
            | "delivery.requires"
            | "delivery.environment"
            | "delivery.targets"
            | "delivery.tests"
            | "delivery.private"
            | "delivery.test_type"
            | "delivery.test_body"
            | "delivery.business"
            | "delivery.validation"
            | "delivery.cleanup"
            | "delivery.commit"
            | "open.editor"
            | "open.terminal"
            | "open.apps"
            | "ops.allowed_executables"
            | "ops.command_policy"
            | "ops.require_command_activation"
            | "cicd.build"
            | "cicd.artifact"
            | "cicd.extra_build"
            | "cicd.extra_artifact"
            | "cicd.extra_requires_primary"
            | "cicd.deploy"
            | "cicd.target"
            | "cicd.workers"
            | "cicd.node_heap_mb"
    ) || key
        .strip_prefix("role.")
        .or_else(|| key.strip_prefix("base."))
        .or_else(|| key.strip_prefix("branch.pattern."))
        .or_else(|| key.strip_prefix("job."))
        .or_else(|| key.strip_prefix("needs."))
        .or_else(|| key.strip_prefix("pipeline."))
        .or_else(|| key.strip_prefix("service."))
        .or_else(|| key.strip_prefix("terminal."))
        .or_else(|| key.strip_prefix("port."))
        .or_else(|| key.strip_prefix("probe."))
        .or_else(|| key.strip_prefix("endpoint."))
        .is_some_and(valid_id)
}

impl Policy {
    /// 拒绝歧义声明。匹配冲突留到实际仓求值，便于展示影响与修复位置。
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != 1 {
            return Err("不支持的策略版本，请保留原文件".into());
        }
        let mut ids: BTreeSet<_> = defaults::providers().into_iter().map(|p| p.id).collect();
        for p in &self.providers {
            if !valid_id(&p.id)
                || !ids.insert(p.id.clone())
                || !field_supported(&p.field)
                || matches!(
                    p.field.as_str(),
                    "permissions"
                        | "git.actions"
                        | "mcp.tools"
                        | "ops.command_policy"
                        | "ops.allowed_executables"
                        | "workflow.require_manual_project_approval"
                        | "ops.require_command_activation"
                )
                || p.values.is_empty()
            {
                return Err("策略提供方 ID 重复、字段越界或值为空，请核对 providers".into());
            }
        }
        for (id, deps) in &self.constraints {
            if !ids.contains(id)
                || deps
                    .depends_on
                    .iter()
                    .chain(&deps.conflicts_with)
                    .any(|key| {
                        !field_supported(key)
                            || matches!(
                                key.as_str(),
                                "permissions"
                                    | "git.actions"
                                    | "mcp.tools"
                                    | "ops.command_policy"
                                    | "ops.allowed_executables"
                                    | "workflow.require_manual_project_approval"
                                    | "ops.require_command_activation"
                            )
                    })
            {
                return Err("依赖声明引用了未知提供方或越界能力".into());
            }
        }
        for layer in [&self.preset, &self.workspace]
            .into_iter()
            .chain(self.repositories.values())
        {
            if let Some(field) = layer.keys().find(|key| !field_supported(key)) {
                return Err(format!("未知策略字段 · {field}"));
            }
        }
        if self
            .preset
            .contains_key("workflow.require_manual_project_approval")
            || self
                .repositories
                .values()
                .any(|l| l.contains_key("workflow.require_manual_project_approval"))
        {
            return Err("workflow.require_manual_project_approval 仅支持全局或工作区级配置".into());
        }
        if self.preset.contains_key("ops.require_command_activation")
            || self
                .repositories
                .values()
                .any(|l| l.contains_key("ops.require_command_activation"))
        {
            return Err("ops.require_command_activation 仅支持全局或工作区级配置".into());
        }
        Ok(())
    }

    /// 基于全局默认层与工作区层求值默认需求工作流模式（`workflow.mode`）及来源标签（统一 GUI/MCP 口径）。
    pub fn effective_workflow_mode(
        &self,
        global: Option<&Layer>,
    ) -> Result<(WorkflowMode, String), String> {
        let eff = self.resolve_with_global(
            global,
            ".",
            None,
            &Evidence::default(),
            DEFAULT_PROJECT_CEILING,
        )?;
        workflow_mode_from_effective(&eff)
    }

    /// 基于全局默认层与工作区层求值「需求立项必须人工审核」及来源标签（统一 GUI/MCP/应用层口径）。
    pub fn effective_manual_project_approval(
        &self,
        global: Option<&Layer>,
    ) -> Result<(bool, String), String> {
        let eff = self.resolve_with_global(
            global,
            ".",
            None,
            &Evidence::default(),
            DEFAULT_PROJECT_CEILING,
        )?;
        require_manual_project_approval(&eff)
    }

    /// 基于全局默认层、工作区层与仓库层求值运维命令校验策略（`ops.command_policy`）及来源标签。
    pub fn effective_ops_command_policy(
        &self,
        global: Option<&Layer>,
        repo: &str,
    ) -> Result<(crate::jobs::CommandPolicy, String), String> {
        let eff = self.resolve_with_global(
            global,
            repo,
            None,
            &Evidence::default(),
            DEFAULT_PROJECT_CEILING,
        )?;
        ops_command_policy_from_effective(&eff)
    }

    /// 基于全局默认层与工作区层求值「MCP 新增命令须先激活策略」（`ops.require_command_activation`）及来源标签。
    pub fn effective_ops_require_command_activation(
        &self,
        global: Option<&Layer>,
    ) -> Result<(bool, String), String> {
        let eff = self.resolve_with_global(
            global,
            ".",
            None,
            &Evidence::default(),
            DEFAULT_PROJECT_CEILING,
        )?;
        require_ops_command_activation(&eff)
    }

    /// 对本次仓身份对应的相对路径求值（不含全局层，兼容既有调用方）。
    pub fn resolve(
        &self,
        repo: &str,
        evidence: &Evidence,
        requirement: Option<&Layer>,
        ceiling: &[Operation],
    ) -> Result<Effective, String> {
        self.resolve_with_global(None, repo, requirement, evidence, ceiling)
    }

    /// 在预设包与工作区之间叠加可选全局默认层后求值；上限来自受信任调用端。
    pub fn resolve_with_global(
        &self,
        global: Option<&Layer>,
        repo: &str,
        requirement: Option<&Layer>,
        evidence: &Evidence,
        ceiling: &[Operation],
    ) -> Result<Effective, String> {
        self.validate()?;
        if global.is_some_and(|l| l.keys().any(|key| !field_supported(key))) {
            return Err("未知全局策略字段".into());
        }
        if requirement.is_some_and(|l| l.keys().any(|key| !field_supported(key))) {
            return Err("未知需求策略字段".into());
        }
        if requirement.is_some_and(|l| {
            l.contains_key("workflow.require_manual_project_approval")
                || l.contains_key("workflow.mode")
                || l.contains_key("ops.require_command_activation")
                || l.contains_key("ops.command_policy")
                || l.contains_key("ops.allowed_executables")
                || l.contains_key("mcp.tools")
        }) {
            return Err(
                "安全与工作流门禁字段（workflow.*/ops.*/mcp.tools）禁止在需求层覆盖".into(),
            );
        }
        let defaults = defaults::providers();
        let patch = defaults::patch(self.pack);
        let layers = [
            ("预设包", Some(&patch)),
            ("全局", global),
            ("预设", Some(&self.preset)),
            ("工作区", Some(&self.workspace)),
            ("仓库", self.repositories.get(repo)),
            ("需求", requirement),
        ];
        let mut facts = evidence.features.clone();
        // 原始锁文件和声明的矛盾不能用自定义工具名称或安装器掩盖。
        let detected = DiscoveryConfig::default().tools(repo, None, &facts);
        let raw = detected.get("tool.node");
        let tool = evidence.fields.get("tool.node").or(raw);
        let unknown = facts
            .iter()
            .filter_map(|f| f.strip_prefix("packageManager="))
            .any(|name| !NODE_MANAGERS.contains(&name));
        if let Some(manager) = raw.and_then(|r| r.values.first())
            && tool.is_some_and(|r| !r.disabled && !r.values.is_empty())
        {
            facts.insert(format!("manager={manager}"));
        }
        let mut keys: BTreeSet<_> = defaults
            .iter()
            .chain(&self.providers)
            .map(|p| p.field.as_str())
            .collect();
        for layer in layers.iter().filter_map(|(_, l)| *l) {
            keys.extend(layer.keys().map(String::as_str));
        }
        let mut result = Effective::default();
        for &key in &keys {
            if !matches!(key, "permissions" | "git.actions" | "mcp.tools") {
                let r = if key == "workflow.mode" {
                    let wf_layers = [
                        ("预设包", Some(&patch)),
                        ("全局", global),
                        ("工作区", Some(&self.workspace)),
                    ];
                    let mut res =
                        resolve_field(key, &defaults, &self.providers, &facts, &wf_layers);
                    if self.preset.contains_key("workflow.mode")
                        || self
                            .repositories
                            .values()
                            .any(|l| l.contains_key("workflow.mode"))
                    {
                        res.trace.push(
                            "兼容提示 · 已忽略历史预设/单仓层 workflow.mode（仅全局与工作区层生效）"
                                .into(),
                        );
                    }
                    res
                } else {
                    resolve_field(key, &defaults, &self.providers, &facts, &layers)
                };
                result.fields.insert(key.into(), r);
            }
        }
        result.permissions(ceiling, &layers);
        result.git_actions(&layers);
        if keys.contains("mcp.tools") {
            result.mcp_tools(&layers);
        }
        result.enforce_monotonic_command_policy(&layers);
        result.enforce_monotonic_allowed_executables(&layers);
        result.enforce_monotonic_true_gate(
            "workflow.require_manual_project_approval",
            &layers,
            "上层已启用强制人工立项审核，低层禁止关闭",
        );
        result.enforce_monotonic_true_gate(
            "ops.require_command_activation",
            &layers,
            "上层已启用命令激活门禁，低层禁止关闭",
        );
        if result.value("installer").is_some()
            && (raw.is_some_and(|r| r.conflict.is_some())
                || tool.is_some_and(|r| r.conflict.is_some())
                || unknown)
        {
            result.block(
                "installer",
                "包管理器声明、锁文件或工具候选冲突，请先核实来源",
            );
        } else if (unknown || raw.is_some_and(|r| r.conflict.is_some()))
            && !result.fields["installer"].disabled
        {
            result.pending.push("安装暂停 · 包管理器证据冲突".into());
        }
        result.validate_values(repo);
        result.check_graph(&self.constraints);
        result.parameters(repo);
        Ok(result)
    }

    /// 仅按已生效策略层核对单仓 Git 动作权限（不含全局默认层，兼容既有调用方）。
    pub fn allows_git_action(
        &self,
        repo: &str,
        action: crate::history::GitAction,
    ) -> Result<(), String> {
        self.allows_git_action_with_global(None, repo, action)
    }

    /// 按含全局默认层在内的已生效策略层核对单仓 Git 动作权限，无需全工作区磁盘扫描。
    pub fn allows_git_action_with_global(
        &self,
        global: Option<&Layer>,
        repo: &str,
        action: crate::history::GitAction,
    ) -> Result<(), String> {
        self.validate()?;
        if global.is_some_and(|l| l.keys().any(|key| !field_supported(key))) {
            return Err("未知全局策略字段".into());
        }
        let patch = defaults::patch(self.pack);
        let layers = [
            ("预设包", Some(&patch)),
            ("全局", global),
            ("预设", Some(&self.preset)),
            ("工作区", Some(&self.workspace)),
            ("仓库", self.repositories.get(repo)),
        ];
        let mut result = Effective::default();
        result.permissions(DEFAULT_PROJECT_CEILING, &layers);
        result.git_actions(&layers);
        let allowed = result.allowed.contains(&Operation::SingleGit)
            && !result.conflicted()
            && result.fields.get("git.actions").is_some_and(|p| {
                !p.disabled && p.conflict.is_none() && p.values.iter().any(|v| v == action.key())
            });
        if allowed {
            Ok(())
        } else {
            Err("当前项目或仓库策略不允许该操作".into())
        }
    }
}

impl Effective {
    /// 单仓操作只允许逐层收窄。进入预览范围仍然需要执行权限和一次性批准。
    fn git_actions(&mut self, layers: &[(&str, Option<&Layer>)]) {
        let mut field = Resolution {
            values: crate::history::GitAction::ALL
                .iter()
                .map(|action| action.key().to_owned())
                .collect(),
            ..Default::default()
        };
        field
            .trace
            .push("通用预设 · 仅允许核对影响，执行需单独批准".into());
        for &(label, layer) in layers {
            let Some(item) = layer.and_then(|l| l.get("git.actions")) else {
                continue;
            };
            field.trace.push(format!("{label} · {item:?}"));
            match item {
                Override::Inherit => (),
                Override::Set(values) => {
                    if values.iter().any(|v| !field.values.contains(v)) {
                        field.conflict = Some(format!("{label} 的 Git 操作未知或超出上层限制"))
                    }
                    field.values.retain(|v| values.contains(v));
                }
                Override::Clear | Override::Disable => {
                    field.values.clear();
                    field.disabled |= *item == Override::Disable
                }
                Override::Use(_) => field.conflict = Some("授权不能由提供方赋予".into()),
            }
        }
        self.fields.insert("git.actions".into(), field);
    }

    /// 逐层求交集。权限不是普通覆盖字段，越权请求即使被后层遮住也不可发布。
    fn permissions(&mut self, ceiling: &[Operation], layers: &[(&str, Option<&Layer>)]) {
        self.allowed = ceiling.iter().copied().collect();
        let mut r = Resolution::default();
        let names = |set: &BTreeSet<Operation>| {
            set.iter().map(|op| op.key().to_owned()).collect::<Vec<_>>()
        };
        r.trace
            .push(format!("项目上限 · {}", names(&self.allowed).join("、")));
        for &(source, layer) in layers {
            let Some(op) = layer.and_then(|l| l.get("permissions")) else {
                continue;
            };
            r.trace.push(format!("{source} · {op:?}"));
            match op {
                Override::Inherit => continue,
                Override::Set(keys) => {
                    if keys
                        .iter()
                        .any(|key| !self.allowed.iter().any(|op| op.key() == key))
                    {
                        r.conflict.get_or_insert_with(|| {
                            format!("{source} 试图放宽权限，请删除越界操作")
                        });
                    }
                    self.allowed
                        .retain(|op| keys.iter().any(|key| op.key() == key));
                }
                Override::Clear | Override::Disable => {
                    self.allowed.clear();
                    r.disabled |= *op == Override::Disable;
                }
                Override::Use(_) => {
                    self.allowed.clear();
                    r.conflict = Some("权限上限不能由提供方赋予".into());
                }
            }
        }
        r.values = names(&self.allowed);
        self.fields.insert("permissions".into(), r);
    }

    /// `mcp.tools` 只允许逐层取交集收窄；上层禁用或清空后，低层不得重新放开。
    /// 历史停用工具 `codegraph` 静默过滤以免旧配置阻断。
    fn mcp_tools(&mut self, layers: &[(&str, Option<&Layer>)]) {
        let mut restricted = false;
        let mut field = Resolution::default();
        for &(source, layer) in layers {
            let Some(op) = layer.and_then(|l| l.get("mcp.tools")) else {
                continue;
            };
            field.trace.push(format!("{source} · {op:?}"));
            match op {
                Override::Inherit => {
                    field.trace.push(format!("{source} · 恢复继承"));
                }
                Override::Set(raw_values) => {
                    let mut clean: Vec<String> = Vec::new();
                    for v in raw_values {
                        if v == "codegraph" {
                            field.trace.push("已忽略停用工具 · codegraph".into());
                            continue;
                        }
                        if !clean.contains(v) {
                            clean.push(v.clone());
                        }
                    }
                    if restricted {
                        if field.disabled || clean.iter().any(|v| !field.values.contains(v)) {
                            field.conflict.get_or_insert_with(|| {
                                format!("{source} 试图放宽上层 mcp.tools 限制，请移除越界工具")
                            });
                        }
                        field.values.retain(|v| clean.contains(v));
                    } else {
                        field.values = clean;
                        restricted = true;
                    }
                }
                Override::Clear | Override::Disable => {
                    field.values.clear();
                    field.disabled |= *op == Override::Disable;
                    restricted = true;
                }
                Override::Use(_) => {
                    field.values.clear();
                    field.conflict = Some("mcp.tools 不能由提供方赋予".into());
                    restricted = true;
                }
            }
        }
        if restricted {
            self.fields.insert("mcp.tools".into(), field);
        }
    }

    /// `ops.command_policy` 只允许逐层收紧（`unrestricted -> dev -> strict`），低层不得放宽上层。
    fn enforce_monotonic_command_policy(&mut self, layers: &[(&str, Option<&Layer>)]) {
        let mut strictest: Option<crate::jobs::CommandPolicy> = None;
        for &(source, layer) in layers {
            let Some(op) = layer.and_then(|l| l.get("ops.command_policy")) else {
                continue;
            };
            match op {
                Override::Inherit => {}
                Override::Disable | Override::Clear => {
                    strictest = Some(crate::jobs::CommandPolicy::Strict);
                }
                Override::Set(values) => {
                    if let Some(raw) = values.first()
                        && let Some(cur) = crate::jobs::CommandPolicy::parse(raw)
                    {
                        if let Some(upper) = strictest
                            && cur.rank() > upper.rank()
                        {
                            self.block(
                                "ops.command_policy",
                                format!(
                                    "{source} 试图将命令策略放宽为「{}」（上层限制为「{}」）",
                                    cur.label(),
                                    upper.label()
                                ),
                            );
                            let entry = self.fields.entry("ops.command_policy".into()).or_default();
                            entry.values = vec![upper.key().into()];
                            entry.disabled = false;
                        } else {
                            strictest = Some(cur);
                        }
                    }
                }
                Override::Use(_) => {
                    self.block("ops.command_policy", "ops.command_policy 不能由提供方赋予");
                }
            }
        }
    }

    /// 若上层已显式限制 `ops.allowed_executables`，低层仅允许取子集或禁用/清空，不得新增越界程序。
    fn enforce_monotonic_allowed_executables(&mut self, layers: &[(&str, Option<&Layer>)]) {
        let mut upper_set: Option<BTreeSet<String>> = None;
        let mut upper_values: Option<Vec<String>> = None;
        for &(source, layer) in layers {
            let Some(op) = layer.and_then(|l| l.get("ops.allowed_executables")) else {
                continue;
            };
            match op {
                Override::Inherit => {}
                Override::Clear | Override::Disable => {
                    upper_set = Some(BTreeSet::new());
                    upper_values = Some(Vec::new());
                }
                Override::Set(values) => {
                    let cur: BTreeSet<String> = values
                        .iter()
                        .map(|v| v.trim().to_ascii_lowercase())
                        .collect();
                    if let Some(upper) = &upper_set {
                        if cur.iter().any(|v| !upper.contains(v)) {
                            self.block(
                                "ops.allowed_executables",
                                format!(
                                    "{source} 试图放宽上层 ops.allowed_executables 白名单，请删除越界程序"
                                ),
                            );
                            if let Some(prev) = &upper_values {
                                self.fields
                                    .entry("ops.allowed_executables".into())
                                    .or_default()
                                    .values = prev.clone();
                            }
                        } else {
                            upper_set = Some(cur);
                            upper_values = Some(values.clone());
                        }
                    } else {
                        upper_set = Some(cur);
                        upper_values = Some(values.clone());
                    }
                }
                Override::Use(_) => {
                    self.block(
                        "ops.allowed_executables",
                        "ops.allowed_executables 不能由提供方赋予",
                    );
                }
            }
        }
    }

    /// 布尔安全门禁字段：一旦上层显式设置为 `"true"`，低层不得关闭（设为 `"false"` 或 `Disable`）。
    fn enforce_monotonic_true_gate(
        &mut self,
        field: &str,
        layers: &[(&str, Option<&Layer>)],
        reason: &str,
    ) {
        let mut locked_true = false;
        for &(source, layer) in layers {
            let Some(op) = layer.and_then(|l| l.get(field)) else {
                continue;
            };
            match op {
                Override::Inherit => {}
                Override::Disable | Override::Clear | Override::Use(_) => {
                    if locked_true {
                        self.block(field, format!("{source} · {reason}"));
                        let entry = self.fields.entry(field.into()).or_default();
                        entry.values = vec!["true".into()];
                        entry.disabled = false;
                    }
                }
                Override::Set(values) => {
                    match values
                        .first()
                        .map(|s| s.trim().to_ascii_lowercase())
                        .as_deref()
                    {
                        Some("true") => locked_true = true,
                        _ if locked_true => {
                            self.block(field, format!("{source} · {reason}"));
                            let entry = self.fields.entry(field.into()).or_default();
                            entry.values = vec!["true".into()];
                            entry.disabled = false;
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}
