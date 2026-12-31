//! 通用工业级 CI/CD v2 纯领域模型、DAG 拓扑算法、安全模板表达式与无凭据 YAML 编解码。
//! 本模块纯内存计算，零 I/O、零 GPUI 依赖、零客户或业务硬编码。

pub mod composition;
pub mod dag;
pub mod delivery;
pub mod dsl;
pub use delivery::*;
pub mod expr;
pub mod model;
pub mod yaml;

#[cfg(test)]
mod tests;

pub use dag::{
    DagAnalysis, DagError, JobSplitMode, auto_layout_pipeline, auto_layout_pipeline_with_stages,
    can_split_job, clear_default_resource_groups, compile_effective_jobs, compute_resume_set,
    compute_resume_set_with_stages, format_dag_waves_summary, is_auto_default_resource_group,
    job_references_upstream_job, move_job_to_stage, ordered_stages, prune_subgraph,
    set_group_enabled, set_job_enabled_smart, split_job_in_pipeline, split_pipeline_coarse_jobs,
    upgrade_pipeline_to_matrix_stages, validate_dag, validate_pipeline_dag, would_create_cycle,
    would_create_cycle_with_stages,
};
pub use expr::{
    ArtifactExprValue, EvaluatedValue, ExprContext, GitExprContext, eval_condition, eval_template,
};
pub use model::{
    ApprovalGateStep, ArchiveFormat, ArchiveJsonTransform, ArchivePackStep, ArtifactExportSpec,
    ArtifactRecord, ArtifactVerifyStep, CanvasPos, CicdRunEventV2, CicdWorkspaceConfigV2,
    CommandStep, ConnectionKind, ConnectionProfile, DependencyTrigger, DirtyPolicyV2,
    EnvironmentProfile, GitCheckoutStep, HttpApiConnectionSpec, HttpExtractOutput, HttpRequestStep,
    HttpStepResult, HttpWaitPolicy, JobDependency, JobRunRecord, JobSpec, JobStatus, JsonAssertOp,
    JsonAssertion, LocalScriptConnectionSpec, LocalScriptStep, MultipartField, MultipartFile,
    PipelineInputSpec, PipelineLane, PipelineSpec, RemoteOpsTemplatesV2, RepoBinding, RetryPolicy,
    RunRecordV2, RunnerConfig, SshAuthModeV2, SshConnectionSpec, SshExecStep, SshUploadStep,
    StageSpec, StepBadgeTone, StepCodeBadge, StepConcurrencyPool, StepKind, StepPhase,
    StepRunRecord, StepSpec, StepStatus, ToolchainConfigV2, VersionBumpStep, VersionFileFormat,
    WebhookConnectionSpec, default_environments_v2, default_matrix_stages,
};
pub use yaml::{export_pipeline_yaml, import_pipeline_yaml};
