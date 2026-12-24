//! SSH 交付结果与重放保护。调度状态只表达能否继续，回执独立保留业务事实。
use super::model::PipelineSpec;
use super::model::{JobRunRecord, JobSpec, JobStatus, RunRecordV2, StepKind, StepStatus};
use serde::{Deserialize, Serialize};

/// 仅当步骤显式配置时收紧清理要求。连接的保留约定始终有效。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeliveryPolicy {
    /// 强制清理失败时暂停下游。
    pub require_cleanup: bool,
    /// 主流程失败时保留残留物。
    pub retain_on_failure: bool,
    /// 仅原子落盘，禁用继承脚本。
    pub disable_script: bool,
    /// 显式传递空参数列表。
    pub clear_args: bool,
    /// 采集受限脚本事件。
    pub progress_events: bool,
}

/// 在表单中无损表示空参数、空格和引号。
pub fn format_args(args: &[String]) -> String {
    serde_json::to_string(args).unwrap_or_default()
}

/// 解析结构化参数，错误时保持表单打开。
pub fn parse_args(raw: &str) -> Result<Vec<String>, String> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let args: Vec<String> = serde_json::from_str(raw).map_err(|e| {
        format!(
            "脚本参数须为字符串数组，第 {} 行第 {} 列",
            e.line(),
            e.column()
        )
    })?;
    if args.iter().any(|v| v.contains(['\0', '\r', '\n'])) {
        return Err("脚本参数不可包含换行或空字符".into());
    }
    Ok(args)
}

/// 由生效字段派生，避免路径与模式双写。
pub fn delivery_mode(staged: bool, dest: bool, script: bool) -> &'static str {
    match (staged, dest, script) {
        (true, false, true) => "直接交付暂存制品",
        (true, true, true) => "原子落盘并执行脚本",
        (true, true, false) => "仅原子落盘",
        (false, false, true) => "仅执行脚本",
        _ => "交付配置不完整",
    }
}

/// 单阶段时间及执行身份，未发生的阶段不生成成功记录。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeliveryPhase {
    /// 阶段标识。
    pub name: String,
    /// 执行身份。
    pub identity: String,
    /// 本地接收开始时间。
    pub started_ms: u64,
    /// 观测耗时。
    pub elapsed_ms: u64,
    /// 阶段退出状态。
    pub code: Option<i32>,
    /// 脱敏说明。
    pub detail: String,
    /// 可能已产生外部副作用。
    pub side_effect: bool,
}

/// 进程退出与部署、健康和清理事实保持正交。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeliveryReceipt {
    /// 独立尝试标识。
    pub attempt: String,
    /// 连接档案键。
    pub connection_id: String,
    /// 生效目标键。
    pub target: String,
    /// 实际交付模式。
    pub mode: String,
    /// 实际使用的暂存路径。
    pub staged: Option<String>,
    /// 正式目标路径。
    pub destination: Option<String>,
    /// 制品摘要。
    pub artifact_sha256: Option<String>,
    /// 只有远端实际计算成功，才有暂存摘要。它不能证明线上进程已经切换版本。
    pub remote_sha256: Option<String>,
    /// 已观测但尚未得到最终回执确认的主码也保留为证据。
    pub reported_main_code: Option<i32>,
    /// 当次清理与脚本策略。
    pub policy: DeliveryPolicy,
    /// 按执行顺序排列的阶段。
    pub phases: Vec<DeliveryPhase>,
    /// 远端主流程原始退出码。
    pub main_code: Option<i32>,
    /// SSH进程退出码。
    pub transport_code: Option<i32>,
    /// 首个主错误所在阶段。
    pub failed_phase: Option<String>,
    /// 部署脚本退出码。
    pub script_code: Option<i32>,
    /// 目标临时文件是否已重命名。
    pub consumed: bool,
    /// 由本次上传守卫交接的文件才归本次尝试所有。
    pub owns_upload: bool,
    /// 连接声明保留时，清理策略不得越权。
    pub keep_uploaded: bool,
    /// 目标临时文件实际路径，仅用于审计，禁止据此自动重删。
    pub temporary: Option<String>,
    /// 是否声明独立健康检查。
    pub health_required: bool,
    /// 实际健康检查结果。
    pub health_passed: Option<bool>,
    /// 本地已中止。
    pub cancelled: bool,
    /// 清理失败明细。
    pub warnings: Vec<String>,
    /// 主错误摘要。
    pub error: Option<String>,
    /// 脚本进度，不作为完成证据。
    pub progress: Vec<String>,
}

/// 远端部署的业务结论。未知包含中断及回执缺失。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryVerdict {
    /// 无警告。
    Success,
    /// 普通清理告警。
    Warning,
    /// 主流程失败。
    Failed,
    /// 已部署但健康检查未通过。
    HealthFailed,
    /// 回执缺失或冲突。
    Unknown,
    /// 强制清理未通过。
    CleanupBlocked,
    /// 中止后须核验。
    Cancelled,
}

impl DeliveryReceipt {
    /// 只有收到本次唯一回执且传输码相符，才采信主流程结论。
    pub fn verdict(&self) -> DeliveryVerdict {
        use DeliveryVerdict::*;
        if self.cancelled {
            return Cancelled;
        }
        match self.main_code {
            None => return Unknown,
            Some(c) if Some(c) != self.transport_code => return Unknown,
            Some(0) => {}
            _ => return Failed,
        }
        if self.health_required {
            match self.health_passed {
                None => return Unknown,
                Some(false) => return HealthFailed,
                Some(true) => {}
            }
        }
        if self.warnings.is_empty() {
            Success
        } else if self.policy.require_cleanup {
            CleanupBlocked
        } else {
            Warning
        }
    }

    /// 普通告警仍满足 on_success 和阶段栅栏。
    pub fn allows_downstream(&self) -> bool {
        matches!(
            self.verdict(),
            DeliveryVerdict::Success | DeliveryVerdict::Warning
        )
    }

    /// 统一用于桌面与 MCP 的简短结论。
    pub fn label(&self) -> &'static str {
        use DeliveryVerdict::*;
        match self.verdict() {
            Success => "部署完成",
            Warning => "部署完成，有清理警告",
            Failed => "部署失败",
            HealthFailed => "已部署，健康检查失败",
            CleanupBlocked => "已部署，强制清理未通过",
            Unknown => "远端结果未知，须人工核验",
            Cancelled => "已取消，须核验远端状态",
        }
    }
}

/// 具有不可盲目重放的外部副作用的步骤。
pub fn replay_sensitive(kind: &StepKind) -> bool {
    match kind {
        StepKind::SshExec(_) | StepKind::VersionBump(_) | StepKind::LocalScript(_) => true,
        StepKind::HttpRequest(h) => !matches!(
            h.method.to_ascii_uppercase().as_str(),
            "GET" | "HEAD" | "OPTIONS"
        ),
        _ => false,
    }
}

/// 当前失败节点若已产生外部操作，禁止整节点自动重试。
pub fn replay_risk(job: &JobSpec, record: &JobRunRecord) -> bool {
    job.steps.iter().any(|s| {
        replay_sensitive(&s.kind)
            && record.steps.iter().any(|r| {
                r.id == s.id && !matches!(r.status, StepStatus::Pending | StepStatus::Skipped)
            })
    })
}

/// 一次性选择节点，前缀 + 表示包含声明的依赖。不会改变配置中的启用状态。
pub fn temporary_scope(
    pipe: &PipelineSpec,
    raw: &str,
    prior: Option<&RunRecordV2>,
) -> Result<std::collections::BTreeSet<String>, String> {
    use std::collections::BTreeSet;
    let raw = raw.trim();
    let expand = raw.starts_with('+');
    let mut pending = raw
        .strip_prefix('+')
        .unwrap_or(raw)
        .split([',', '，'])
        .map(str::trim)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut ids = BTreeSet::new();
    let candidates =
        prior.map(|r| super::compute_resume_set_with_stages(&pipe.stages, &pipe.jobs, r));
    while let Some(id) = pending.pop() {
        let job = pipe
            .jobs
            .iter()
            .find(|j| j.id == id && j.enabled)
            .ok_or_else(|| format!("节点 {id} 不存在或已禁用"))?;
        if candidates
            .as_ref()
            .is_some_and(|allowed| !allowed.contains(&id))
        {
            return Err(format!("节点 {id} 不在原运行的未完成范围内"));
        }
        if ids.insert(id) && expand {
            for dep in &job.needs {
                if !prior.is_some_and(|r| r.successful_jobs().any(|j| j.id == dep.job_id)) {
                    pending.push(dep.job_id.clone());
                }
            }
        }
    }
    Ok(ids)
}

/// 续跑仅在原工作区上下文使用，历史复用项不写成当前新执行的节点。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunOrigin {
    /// 父运行号。
    pub parent: Option<String>,
    /// 原始运行号。
    pub root: Option<String>,
    /// 环境和执行输入摘要。
    pub fingerprint: Option<String>,
    /// 中断的恢复不能丢掉其父运行中尚未解决的副作用。
    pub review_required: bool,
    /// 人工核验引用号按原运行和节点留证，不将原结果改为通过。
    pub reviewed: std::collections::BTreeMap<String, String>,
    /// 历次有效复用节点。
    pub reused: Vec<JobRunRecord>,
}

/// 只读恢复方案。只要有阻断项，不能将候选集合交给执行器。
#[derive(Clone, Debug, Default, Serialize)]
pub struct RecoveryPlan {
    /// 可复用上游。
    pub reuse: Vec<String>,
    /// 待运行的节点。
    pub execute: Vec<String>,
    /// 未决事实及硬性冲突。
    pub blocked: Vec<String>,
    /// 本次仅复核、不部署的节点。
    pub verify: Vec<String>,
    /// 无回执的独立 SSH 节点须在桌面输入外部核验凭据编号后才能跳过。
    pub manual: Vec<String>,
    /// 本地历史制品、提交和版本。运行前仍须校验文件内容。
    pub sources: Vec<String>,
    /// 配置推导的潜在副作用和自动补传，不尝试解析任意脚本内容。
    pub effects: Vec<String>,
    /// 已完成节点的非阻断告警。
    pub warnings: Vec<String>,
}

/// 只有独立 SSH 步骤已获得完整主流程回执时，允许在原节点内替换为局部恢复。
pub fn recoverable_delivery<'a>(j: &JobSpec, r: &'a JobRunRecord) -> Option<&'a DeliveryReceipt> {
    let mut enabled = j.steps.iter().filter(|s| s.enabled);
    let step = enabled.next()?;
    if enabled.next().is_some() || !matches!(step.kind, StepKind::SshExec(_)) {
        return None;
    }
    let receipt = r
        .steps
        .iter()
        .find(|s| s.id == step.id)?
        .delivery
        .as_ref()?;
    match receipt.verdict() {
        DeliveryVerdict::HealthFailed => Some(receipt),
        DeliveryVerdict::CleanupBlocked
            if receipt.owns_upload
                && !receipt.keep_uploaded
                && receipt.artifact_sha256.is_some()
                && receipt
                    .phases
                    .iter()
                    .any(|p| p.name == "cleanup_upload" && p.code.is_some_and(|v| v != 0))
                && receipt
                    .phases
                    .iter()
                    .filter(|p| p.code != Some(0))
                    .all(|p| {
                        matches!(
                            p.name.as_str(),
                            "cleanup_upload" | "retry_cleanup_upload" | "health" | "retry_health"
                        )
                    }) =>
        {
            Some(receipt)
        }
        _ => None,
    }
}

/// 仅允许外部核验独立 SSH 步骤。显式失败、强制清理、无摘要不得以人工核验替代。
pub fn manual_review_candidate(spec: &JobSpec, record: &JobRunRecord) -> bool {
    let mut steps = spec.steps.iter().filter(|s| s.enabled);
    let Some(step) = steps.next() else {
        return false;
    };
    steps.next().is_none()
        && matches!(step.kind, StepKind::SshExec(_))
        && record
            .steps
            .iter()
            .find(|s| s.id == step.id)
            .and_then(|s| s.delivery.as_ref())
            .is_some_and(|r| {
                matches!(
                    r.verdict(),
                    DeliveryVerdict::Unknown | DeliveryVerdict::Cancelled
                ) && r.main_code.is_none()
                    && !r.policy.require_cleanup
                    && r.artifact_sha256.is_some()
                    && r.script_code.is_none_or(|v| v == 0)
                    && r.phases.iter().any(|p| p.name == "script")
            })
}

/// 仅接受核验工单编号，不在审计中记录令牌、自由文本或远端命令。
pub fn valid_review_reference(id: &str) -> bool {
    (4..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

/// 按已记录运行顺序检查后续发布，绝不根据日志或单纯文件名推定已发布。
pub fn recovery_plan(
    pipe: &PipelineSpec,
    prior: &RunRecordV2,
    history: &[RunRecordV2],
) -> RecoveryPlan {
    let mut plan = RecoveryPlan::default();
    if prior.origin.review_required {
        plan.blocked
            .push("此前恢复未完成核验，请核对原运行回执，禁止从本轮重复发布".into());
    }
    if pipe.id != prior.pipeline_id || prior.origin.fingerprint.is_none() {
        plan.blocked
            .push("缺少原始配置证据或流水线已切换，须人工复核".into());
    }
    if let Some(pos) = history.iter().position(|r| r.run_id == prior.run_id) {
        for newer in history[..pos]
            .iter()
            .filter(|n| n.env_id == prior.env_id && n.mode_key != "dry_run")
        {
            for j in &newer.jobs {
                let stage = if j.steps.iter().any(|s| {
                    s.delivery
                        .as_ref()
                        .is_some_and(DeliveryReceipt::allows_downstream)
                }) {
                    "部署完成"
                } else if j.outputs_public.contains_key("remote_staged") {
                    "已上传"
                } else if !j.artifacts.is_empty() {
                    "已构建"
                } else if j.outputs_public.contains_key("version_name") {
                    "已生成版本"
                } else if newer.passed {
                    "后续运行已通过"
                } else {
                    "结果待核验"
                };
                if j.status != JobStatus::Skipped {
                    plan.blocked.push(format!(
                        "{} · {} · {} {}，防止旧版覆盖",
                        newer.run_id,
                        j.id,
                        stage,
                        j.outputs_public
                            .get("version_name")
                            .map_or("", String::as_str)
                    ));
                }
            }
        }
    } else {
        plan.blocked.push("原始记录不在本工作区已保留历史内".into());
    }
    for j in prior.successful_jobs() {
        plan.reuse.push(j.id.clone());
        for file in &j.artifacts {
            plan.sources.push(format!(
                "{}/{} · {} B · SHA-256 {} · {} · {}",
                j.id,
                file.name,
                file.bytes,
                file.sha256.as_deref().unwrap_or("无摘要"),
                j.commit_oid,
                j.outputs_public
                    .get("version_name")
                    .map_or("", String::as_str)
            ));
        }
        for r in j.steps.iter().filter_map(|s| s.delivery.as_ref()) {
            plan.warnings
                .extend(r.warnings.iter().map(|w| format!("{} · {w}", j.id)));
        }
    }
    for id in super::compute_resume_set_with_stages(&pipe.stages, &pipe.jobs, prior) {
        if let Some(job) = pipe.jobs.iter().find(|j| j.id == id)
            && let Some(r) = prior.jobs.iter().find(|j| j.id == id)
            && replay_risk(job, r)
        {
            if let Some(receipt) = recoverable_delivery(job, r) {
                let what = if receipt.verdict() == DeliveryVerdict::HealthFailed {
                    "仅健康检查"
                } else {
                    "仅核对摘要并清理暂存"
                };
                plan.verify.push(format!("{id} · {what}"));
                plan.execute.push(id);
                continue;
            } else if manual_review_candidate(job, r) {
                plan.manual.push(id);
                continue;
            } else {
                plan.blocked.push(format!(
                    "{id} 已尝试执行外部操作，先核验线上状态，禁止自动重放"
                ));
                continue;
            }
        }
        if let Some(spec) = pipe.jobs.iter().find(|s| s.id == id) {
            for step in spec.steps.iter().filter(|s| s.enabled) {
                let action = match &step.kind {
                    StepKind::SshExec(x) => {
                        if x.fallback_local_path.is_some() {
                            plan.effects
                                .push(format!("{id}/{} 暂存过期时会核验摘要并补传", step.id));
                        }
                        if x.remote_dest_path
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty())
                        {
                            plan.effects
                                .push(format!("{id}/{} 会原子替换正式文件", step.id));
                        }
                        if x.delivery.disable_script {
                            continue;
                        }
                        "脚本可能重启服务或修改数据"
                    }
                    StepKind::VersionBump(x) if x.auto_commit_push => "升位并请求提交推送",
                    StepKind::VersionBump(_) => "修改版本",
                    StepKind::SshUpload(_) => "上传制品",
                    StepKind::HttpRequest(_) if replay_sensitive(&step.kind) => {
                        "HTTP 写入，核实幂等性"
                    }
                    StepKind::LocalScript(_) => "本地脚本副作用须人工核实",
                    _ => continue,
                };
                plan.effects.push(format!("{id}/{} · {action}", step.id));
            }
        }
        plan.execute.push(id);
    }
    plan
}

impl RunRecordV2 {
    /// 合并跨轮公共输出；当前轮有同名节点时绝不回退到较早成功项。
    pub fn successful_jobs(&self) -> impl Iterator<Item = &JobRunRecord> {
        self.jobs
            .iter()
            .chain(
                self.origin
                    .reused
                    .iter()
                    .filter(|old| !self.jobs.iter().any(|cur| cur.id == old.id)),
            )
            .filter(|j| j.status == JobStatus::Passed)
    }
}
