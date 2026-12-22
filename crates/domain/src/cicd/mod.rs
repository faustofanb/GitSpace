//! 通用工业级 CI/CD v2 纯领域模型、DAG 拓扑算法、安全模板表达式与无凭据 YAML 编解码。
//! 本模块纯内存计算，零 I/O、零 GPUI 依赖、零客户或业务硬编码。

pub mod dag;
pub mod expr;
pub mod model;
pub mod yaml;

#[cfg(test)]
mod tests;

pub use dag::{
    DagAnalysis, DagError, auto_layout_pipeline, compute_resume_set, format_dag_waves_summary,
    prune_subgraph, validate_dag, would_create_cycle,
};
pub use expr::{
    ArtifactExprValue, EvaluatedValue, ExprContext, GitExprContext, eval_condition, eval_template,
};
pub use model::{
    ApprovalGateStep, ArchiveFormat, ArchiveJsonTransform, ArchivePackStep, ArtifactExportSpec,
    ArtifactRecord, ArtifactVerifyStep, CanvasPos, CicdRunEventV2, CicdWorkspaceConfigV2,
    CommandStep, ConnectionKind, ConnectionProfile, DependencyTrigger, DirtyPolicyV2,
    EnvironmentProfile, GitCheckoutStep, HttpApiConnectionSpec, HttpExtractOutput, HttpRequestStep,
    HttpWaitPolicy, JobDependency, JobRunRecord, JobSpec, JobStatus, JsonAssertOp, JsonAssertion,
    LocalScriptConnectionSpec, LocalScriptStep, MultipartField, MultipartFile, PipelineInputSpec,
    PipelineLane, PipelineSpec, RemoteOpsTemplatesV2, RepoBinding, RetryPolicy, RunRecordV2,
    RunnerConfig, SshAuthModeV2, SshConnectionSpec, SshExecStep, SshUploadStep, StepKind,
    StepPhase, StepRunRecord, StepSpec, StepStatus, ToolchainConfigV2, VersionBumpStep,
    VersionFileFormat, WebhookConnectionSpec, default_environments_v2,
};
pub use yaml::{export_pipeline_yaml, import_pipeline_yaml};
