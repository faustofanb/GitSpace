//! CI/CD v2 原子步骤执行器分发与共享上下文。

mod archive;
mod checkout;
mod command;
mod gate;
pub(super) mod http;
mod ssh;
mod verify;
pub(super) mod version_bump;

use super::super::{
    CdToolOverrides, CicdRunMode, EnvServerCredentials, RemoteStagingGuard, SecretScrubber,
};
use super::JobSourceBinding;
use gitspace_domain::cicd::*;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// 可感知取消与快速失败的轻量级计数信号量（用于 Build / Upload / Deploy 三池并发控制）。
pub struct CountingSemaphore {
    available: Mutex<usize>,
    cv: Condvar,
}

/// 计数信号量的 RAII 许可（离开作用域自动归还配额并唤醒等待线程）。
pub struct SemaphorePermit<'a> {
    sem: &'a CountingSemaphore,
}

impl CountingSemaphore {
    /// 创建具备指定并发上限的信号量（最小为 1）。
    pub fn new(limit: usize) -> Self {
        Self {
            available: Mutex::new(limit.max(1)),
            cv: Condvar::new(),
        }
    }

    /// 阻塞等待获取一个配额；等待期间若收到取消或快速失败信号则立即返回 `None`。
    pub fn acquire(
        &self,
        cancel: &AtomicBool,
        fail_abort: Option<&AtomicBool>,
    ) -> Option<SemaphorePermit<'_>> {
        let mut guard = self.available.lock().ok()?;
        loop {
            if cancel.load(Ordering::Acquire)
                || fail_abort.is_some_and(|f| f.load(Ordering::Acquire))
            {
                return None;
            }
            if *guard > 0 {
                *guard -= 1;
                return Some(SemaphorePermit { sem: self });
            }
            let (next, _) = self
                .cv
                .wait_timeout(guard, Duration::from_millis(80))
                .ok()?;
            guard = next;
        }
    }
}

impl Drop for SemaphorePermit<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.sem.available.lock() {
            *guard += 1;
            self.sem.cv.notify_one();
        }
    }
}

/// 在具备部署/外部脚本/写请求副作用的步骤执行器入口二次断言授权与人工验收保护门禁。
pub(super) fn ensure_deploy_authorized(ctx: &StepExecCtx<'_>, label: &str) -> io::Result<()> {
    if ctx.mode == CicdRunMode::DryRun {
        return Ok(());
    }
    if ctx.manual_protected {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("当前处于人工验收保护期，已拦截{label}"),
        ));
    }
    if (ctx.env.production || ctx.env.require_approval) && !ctx.approval_granted {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("目标环境要求本次独立审批，已拦截{label}"),
        ));
    }
    Ok(())
}

/// 单个步骤执行器共享的运行时上下文。
pub struct StepExecCtx<'a> {
    /// 仅适用于独立部署节点的受限恢复，禁止再次执行部署脚本。
    pub recovery: Option<&'a gitspace_domain::cicd::DeliveryReceipt>,
    /// 当前运行 ID。
    pub run_id: &'a str,
    /// 运行模式。
    pub mode: CicdRunMode,
    /// 当前目标环境档案。
    pub env: &'a EnvironmentProfile,
    /// 当前执行器全局配置。
    pub runner: &'a RunnerConfig,
    /// 从外部 `0600` 文件按连接 ID 加载的内存凭据映射（SSH / sudo）。
    pub ssh_creds_by_conn: &'a BTreeMap<String, EnvServerCredentials>,
    /// 环境默认 SSH 凭据（按连接未命中时兜底）。
    pub default_ssh_creds: &'a EnvServerCredentials,
    /// 外部工具额外搜索目录（来自 `.conf`）。
    pub extra_tool_bins: &'a [PathBuf],
    /// CD 底层命令行工具覆写（测试注入离线桩）。
    pub cd_tools: &'a CdToolOverrides,
    /// 运行级临时工作树父目录。
    pub tmp_root: &'a Path,
    /// 本节点产物输出目录。
    pub job_artifact_dir: &'a Path,
    /// 内容指纹缓存根目录。
    pub cache_root: &'a Path,
    /// 是否处于人工验收保护期。
    pub manual_protected: bool,
    /// 是否已人工批准高风险闸门。
    pub approval_granted: bool,
    /// 是否授权自动 `git commit && git push`。
    pub allow_ci_git_push: bool,
    /// 当前节点配置。
    pub job: &'a JobSpec,
    /// 当前节点源码绑定（纯运维节点为 `None`）。
    pub source_binding: Option<&'a JobSourceBinding>,
    /// 当前仓库生效的 `git.generated_files` 匹配规则（为空表示不启用生成文件豁免与还原）。
    pub generated_files: &'a [String],
    /// 本节点实际工作目录（检出步骤可修改）。
    pub work_dir: PathBuf,
    /// 本节点日志文件路径（聚合）。
    pub job_log_path: Option<PathBuf>,
    /// 本步骤独立日志文件路径。
    pub step_log_path: Option<PathBuf>,
    /// 模板表达式求值上下文。
    pub expr_ctx: &'a mut ExprContext,
    /// 全局共享敏感词脱敏器（支持运行期动态追加 `secret: true` 提取令牌）。
    pub scrubber: &'a Arc<Mutex<SecretScrubber>>,
    /// 动态累计的敏感词列表（用于重建 `SecretScrubber`）。
    pub secret_bag: &'a Arc<Mutex<Vec<String>>>,
    /// 按 `connection_id` 复用的远端暂存清理守卫映射。
    pub staging_guards: &'a Arc<Mutex<BTreeMap<String, Arc<RemoteStagingGuard>>>>,
    /// 本次运行内已确认上传成功的远端暂存路径集合（用于续跑时判断是否需补传）。
    pub live_staged_paths: &'a Arc<Mutex<BTreeSet<String>>>,
    /// 网络上传并发池信号量（供 `SshExec` 续跑补传时受 `upload_jobs` 限流）。
    pub upload_sem: &'a Arc<CountingSemaphore>,
    /// 用户取消标志。
    pub cancel: &'a Arc<AtomicBool>,
    /// 快速失败中止标志。
    pub fail_abort: Option<&'a Arc<AtomicBool>>,
    /// 实时日志输出回调（已脱敏）。
    pub on_log: &'a (dyn Fn(String) + Send + Sync),
}

impl StepExecCtx<'_> {
    /// 按连接 ID 获取对应的内存 SSH/sudo 凭据（未命中回退默认凭据）。
    pub fn ssh_creds_for(&self, conn_id: &str) -> &EnvServerCredentials {
        self.ssh_creds_by_conn
            .get(conn_id)
            .unwrap_or(self.default_ssh_creds)
    }

    /// 在持有锁期间直接对文本脱敏，避免每行日志深拷贝 `SecretScrubber`。
    pub fn scrub_line(&self, raw: &str) -> String {
        self.scrubber
            .lock()
            .map(|sc| sc.scrub(raw))
            .unwrap_or_else(|_| raw.to_owned())
    }

    /// 获取当前脱敏器快照。
    pub fn current_scrubber(&self) -> SecretScrubber {
        self.scrubber.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// 运行期动态登记一个新的敏感词（例如 HTTP 登录接口返回的 `token`），确保后续所有日志立刻脱敏。
    pub fn register_secret(&self, secret: String) {
        if secret.is_empty() {
            return;
        }
        if let Ok(mut bag) = self.secret_bag.lock() {
            if !bag.iter().any(|s| s == &secret) {
                bag.push(secret);
            }
            if let Ok(mut sc) = self.scrubber.lock() {
                *sc = SecretScrubber::new(bag.iter().cloned());
            }
        }
    }

    /// 安全展开模板字符串并立即将命中的 secret 加入全局脱敏器。
    pub fn eval_str(&self, raw: &str) -> io::Result<String> {
        let ev = eval_template(raw, self.expr_ctx)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        for s in ev.referenced_secrets {
            self.register_secret(s);
        }
        Ok(ev.text)
    }

    /// 脱敏后同时写入步骤日志、节点日志与流式回调（复用缓冲句柄避免每行开关文件）。
    pub fn emit(&self, line: impl AsRef<str>) {
        let clean = self.scrub_line(line.as_ref());
        if let Some(ref p) = self.step_log_path {
            append_line(p, &clean);
        }
        if let Some(ref p) = self.job_log_path {
            append_line(p, &clean);
        }
        (self.on_log)(format!("[{}] {clean}", self.job.id));
    }
}

/// 单个步骤执行完成后的返回结果。
#[derive(Clone, Debug, Default)]
pub struct StepOutcome {
    /// 由调度器在判定步骤成功或失败前持久化。
    pub delivery: Option<gitspace_domain::cicd::DeliveryReceipt>,
    /// HTTP 步骤结构化结果（无论成功或失败均由调度器在错误返回前接收并落盘）。
    pub http: Option<gitspace_domain::cicd::HttpStepResult>,
    /// 携带结构化回执后仍需将本步标记为失败的错误描述（与 `http` 配合，避免丢弃状态码）。
    pub step_error: Option<(io::ErrorKind, String)>,
    /// 公开输出键值（写入 `StepRunRecord.outputs_public` 与下游上下文）。
    pub outputs_public: BTreeMap<String, String>,
    /// 敏感输出键值（仅驻留内存上下文，绝不落盘或打印）。
    pub outputs_secret: BTreeMap<String, String>,
    /// 本步产生并校验通过的具名制品列表。
    pub artifacts: Vec<ArtifactRecord>,
    /// 进程退出码（命令/SSH；新 HTTP 步骤固定为 `None`，状态码统一放入 `http.http_status`）。
    pub exit_code: Option<i32>,
    /// 若本步为 `GitCheckout`，返回更新后的 `(work_dir, branch, commit_oid, dirty, tmp_guard, cleanup_branch)`。
    pub checkout_update: Option<CheckoutUpdate>,
    /// 本步是否命中内容指纹缓存。
    pub cache_hit: bool,
}

/// Git 检出步骤回写节点生命周期的元信息。
#[derive(Clone, Debug)]
pub struct CheckoutUpdate {
    /// 实际构建工作目录。
    pub work_dir: PathBuf,
    /// 当前分支名。
    pub branch: String,
    /// 当前提交 OID。
    pub commit_oid: String,
    /// 工作区是否含未提交修改。
    pub dirty: bool,
    /// 临时游离工作树路径（需在节点结束时清理）。
    pub cleanup_worktree: Option<(PathBuf, PathBuf)>,
    /// 临时发布分支（需先删工作树再删分支）。
    pub cleanup_branch: Option<(PathBuf, String)>,
    /// 基准开发分支 OID。
    pub base_dev_oid: Option<String>,
    /// 新建发布分支名。
    pub release_branch: Option<String>,
    /// 挑提交包含列表。
    pub included_commits: Vec<String>,
    /// 挑提交剔除列表。
    pub dropped_commits: Vec<String>,
}

/// 缓冲日志句柄池（最多保留 32 个活跃日志文件，超过 100ms 自动刷盘，运行结束统一释放）。
struct BufferedLogEntry {
    writer: std::io::BufWriter<fs::File>,
    last_flush: std::time::Instant,
    pending_lines: usize,
}

fn log_writer_pool() -> &'static Mutex<BTreeMap<PathBuf, BufferedLogEntry>> {
    static POOL: std::sync::OnceLock<Mutex<BTreeMap<PathBuf, BufferedLogEntry>>> =
        std::sync::OnceLock::new();
    POOL.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// 刷新并释放指定运行目录下的全部缓冲日志句柄。
pub(super) fn flush_log_dir(dir: &Path) {
    let Ok(mut pool) = log_writer_pool().lock() else {
        return;
    };
    let keys: Vec<PathBuf> = pool
        .keys()
        .filter(|p| p.starts_with(dir))
        .cloned()
        .collect();
    for key in keys {
        if let Some(mut entry) = pool.remove(&key) {
            let _ = entry.writer.flush();
        }
    }
}

/// 追加单行至指定日志文件（复用缓冲写句柄，每 100ms 或 64 行自动 flush，消除逐行 open/close）。
pub(super) fn append_line(path: &Path, line: &str) {
    append_line_inner(path, line);
}

fn open_private_log_file(path: &Path) -> io::Result<std::fs::File> {
    super::super::process::open_private_log_file(path)
}

fn append_line_inner(path: &Path, line: &str) {
    let now = std::time::Instant::now();
    if let Ok(mut pool) = log_writer_pool().lock() {
        if !pool.contains_key(path) {
            if pool.len() >= 32
                && let Some(oldest_key) = pool.keys().next().cloned()
                && let Some(mut evicted) = pool.remove(&oldest_key)
            {
                let _ = evicted.writer.flush();
            }
            if let Ok(f) = open_private_log_file(path) {
                pool.insert(
                    path.to_path_buf(),
                    BufferedLogEntry {
                        writer: std::io::BufWriter::with_capacity(8 * 1024, f),
                        last_flush: now,
                        pending_lines: 0,
                    },
                );
            }
        }
        if let Some(entry) = pool.get_mut(path) {
            let _ = writeln!(entry.writer, "{line}");
            entry.pending_lines += 1;
            if entry.pending_lines >= 64
                || now.saturating_duration_since(entry.last_flush)
                    >= std::time::Duration::from_millis(100)
            {
                let _ = entry.writer.flush();
                entry.last_flush = now;
                entry.pending_lines = 0;
            }
            return;
        }
    }
    if let Ok(mut f) = open_private_log_file(path) {
        let _ = writeln!(f, "{line}");
        let _ = f.flush();
    }
}

/// 按类型分派执行单个步骤。
pub fn execute_step(ctx: &mut StepExecCtx<'_>, step: &StepSpec) -> io::Result<StepOutcome> {
    match &step.kind {
        StepKind::GitCheckout(spec) => checkout::run_checkout(ctx, spec),
        StepKind::Command(spec) => command::run_command(ctx, spec),
        StepKind::VersionBump(spec) => version_bump::run_version_bump(ctx, step, spec),
        StepKind::ArchivePack(spec) => archive::run_archive_pack(ctx, spec),
        StepKind::ArtifactVerify(spec) => verify::run_artifact_verify(ctx, spec),
        StepKind::SshUpload(spec) => ssh::run_ssh_upload(ctx, spec),
        StepKind::SshExec(spec) => ssh::run_ssh_exec(ctx, spec),
        StepKind::HttpRequest(spec) => http::run_http_request(ctx, spec),
        StepKind::ApprovalGate(spec) => gate::run_approval_gate(ctx, spec),
        StepKind::LocalScript(spec) => gate::run_local_script(ctx, spec),
    }
}

/// 当 `VersionBump` 被禁用（默认关闭）时，只读读取版本文件以向后续打包/校验/通知步骤注入 `version.name`/`version.code`。
pub fn probe_disabled_version_bump(
    ctx: &mut StepExecCtx<'_>,
    step: &StepSpec,
    spec: &VersionBumpStep,
) {
    if let Ok((name, code)) = version_bump::read_version_readonly(&ctx.work_dir, spec) {
        ctx.expr_ctx.version_name = Some(name.clone());
        ctx.expr_ctx.version_code = Some(code.clone());
        let mut map = BTreeMap::new();
        map.insert("version_name".into(), name);
        map.insert("version_code".into(), code);
        ctx.expr_ctx.step_outputs.insert(step.id.clone(), map);
    }
}

/// 标准化 JSON 点路径（移除前导 `$.` 或 `.`）。
pub(super) fn normalize_json_path(raw: &str) -> Vec<&str> {
    let trimmed = raw
        .trim()
        .strip_prefix("$.")
        .or_else(|| raw.trim().strip_prefix('$'))
        .unwrap_or(raw.trim())
        .trim_start_matches('.');
    if trimmed.is_empty() {
        Vec::new()
    } else {
        trimmed.split('.').filter(|s| !s.is_empty()).collect()
    }
}

/// 按点路径读取 JSON 节点引用。
pub(super) fn json_get_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let segs = normalize_json_path(path);
    let mut cur = root;
    for seg in segs {
        match cur {
            Value::Object(map) => cur = map.get(seg)?,
            Value::Array(arr) => {
                let idx = seg.parse::<usize>().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

/// 按点路径删除 JSON 对象字段（若不存在则静默忽略）。
pub(super) fn json_delete_path(root: &mut Value, path: &str) {
    let segs = normalize_json_path(path);
    if segs.is_empty() {
        return;
    }
    let mut cur = root;
    for seg in &segs[..segs.len() - 1] {
        match cur {
            Value::Object(map) => match map.get_mut(*seg) {
                Some(next) => cur = next,
                None => return,
            },
            _ => return,
        }
    }
    if let Value::Object(map) = cur
        && let Some(last) = segs.last()
    {
        map.remove(*last);
    }
}

/// 将 JSON 标量转换为稳定字符串以便断言比较与变量输出。
pub(super) fn json_value_to_string(val: &Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// 单条 JSON 断言的执行明细（用于结构化安全日志输出与定位失败字段）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct JsonAssertionResult {
    /// 断言字段路径。
    pub path: String,
    /// 比较操作符名称。
    pub op_label: &'static str,
    /// 经安全脱敏后的期望值描述。
    pub expected_display: String,
    /// 经安全脱敏后的实际值描述。
    pub actual_display: String,
    /// 本条断言是否通过。
    pub passed: bool,
    /// 失败时的明确原因（字段缺失、为 null、类型不匹配、值不匹配等）。
    pub reason: Option<String>,
}

/// 将 JSON 节点分类并格式化为安全可读文本（对象与数组仅展示类型与规模，不展开原始载荷）。
fn format_json_actual_safe(
    field_path: &str,
    found: Option<&Value>,
    force_secret: bool,
    scrubber: &SecretScrubber,
) -> (String, &'static str) {
    match found {
        None => ("缺失".into(), "缺失"),
        Some(Value::Null) => ("null".into(), "null"),
        Some(Value::Bool(b)) => (
            if force_secret || super::super::conf::is_sensitive_field_name(field_path) {
                "[已隐藏]".into()
            } else {
                b.to_string()
            },
            "布尔",
        ),
        Some(Value::Number(n)) => (
            if force_secret || super::super::conf::is_sensitive_field_name(field_path) {
                "[已隐藏]".into()
            } else {
                n.to_string()
            },
            "数字",
        ),
        Some(Value::String(s)) => (
            super::super::conf::safe_scalar_display(field_path, s, force_secret, scrubber),
            "字符串",
        ),
        Some(Value::Object(_)) => ("[对象已隐藏]".into(), "对象"),
        Some(Value::Array(arr)) => (format!("[数组({}项)已隐藏]", arr.len()), "数组"),
    }
}

/// 规范化用于敏感路径别名比对的 JSON 路径文本。
pub(super) fn canonical_json_path(raw: &str) -> String {
    normalize_json_path(raw).join(".")
}

/// 逐条执行 JSON 断言并遇首错即停（保留原有比较与短路语义，绝不二次求值或把未执行项计为通过）。
pub(super) fn evaluate_json_assertions_detailed(
    root: &Value,
    assertions: &[JsonAssertion],
    secret_paths: &BTreeSet<String>,
    eval_expected_meta: &dyn Fn(&str) -> io::Result<(String, bool)>,
    scrubber: &SecretScrubber,
) -> io::Result<(Vec<JsonAssertionResult>, usize)> {
    let mut results = Vec::with_capacity(assertions.len());
    for (idx, assertion) in assertions.iter().enumerate() {
        let found = json_get_path(root, &assertion.path);
        let canon = canonical_json_path(&assertion.path);
        let path_is_secret = secret_paths.contains(&canon)
            || secret_paths.contains(&assertion.path)
            || super::super::conf::is_sensitive_field_name(&assertion.path);
        let item = match &assertion.op {
            JsonAssertOp::Exists => {
                let (actual_display, kind) =
                    format_json_actual_safe(&assertion.path, found, path_is_secret, scrubber);
                let passed = found.is_some_and(|v| !v.is_null());
                let reason = (!passed).then(|| {
                    if found.is_none() {
                        "字段缺失".into()
                    } else {
                        format!("字段值为 {kind}")
                    }
                });
                JsonAssertionResult {
                    path: assertion.path.clone(),
                    op_label: "exists",
                    expected_display: "存在（非 null）".into(),
                    actual_display,
                    passed,
                    reason,
                }
            }
            JsonAssertOp::NotExists => {
                let (actual_display, kind) =
                    format_json_actual_safe(&assertion.path, found, path_is_secret, scrubber);
                let passed = found.is_none_or(Value::is_null);
                let reason = (!passed).then(|| format!("字段不应存在（实际类型为 {kind}）"));
                JsonAssertionResult {
                    path: assertion.path.clone(),
                    op_label: "not_exists",
                    expected_display: "不存在或为 null".into(),
                    actual_display,
                    passed,
                    reason,
                }
            }
            JsonAssertOp::NonEmpty => {
                let (actual_display, _) =
                    format_json_actual_safe(&assertion.path, found, path_is_secret, scrubber);
                let s = found.map(json_value_to_string).unwrap_or_default();
                let passed = !s.trim().is_empty();
                let reason = (!passed).then(|| match found {
                    None => "字段缺失".into(),
                    Some(Value::Null) => "字段值为 null".into(),
                    Some(Value::String(_)) => "字段值为空字符串".into(),
                    _ => "字段值为空".into(),
                });
                JsonAssertionResult {
                    path: assertion.path.clone(),
                    op_label: "non_empty",
                    expected_display: "非空值".into(),
                    actual_display,
                    passed,
                    reason,
                }
            }
            JsonAssertOp::Equals(expected_tpl) => {
                let (expected, exp_secret) = eval_expected_meta(expected_tpl)?;
                let force_secret = exp_secret || path_is_secret;
                let (actual_display, kind) =
                    format_json_actual_safe(&assertion.path, found, force_secret, scrubber);
                let expected_display = super::super::conf::safe_scalar_display(
                    &assertion.path,
                    &expected,
                    force_secret,
                    scrubber,
                );
                // 严格保留既有 json_value_to_string 比较语义（含容器序列化）。
                let actual_raw = found.map(json_value_to_string).unwrap_or_default();
                let passed = actual_raw == expected;
                let reason = (!passed).then(|| match found {
                    None => "字段缺失".into(),
                    Some(Value::Null) => "字段值为 null".into(),
                    Some(Value::Object(_)) | Some(Value::Array(_)) => {
                        format!("与期望不符（实际为{kind}）")
                    }
                    Some(Value::String(s)) if s.trim().is_empty() => "字段值为空字符串".into(),
                    _ => "值不匹配".into(),
                });
                JsonAssertionResult {
                    path: assertion.path.clone(),
                    op_label: "equals",
                    expected_display,
                    actual_display,
                    passed,
                    reason,
                }
            }
            JsonAssertOp::In(candidates) => {
                let mut expanded = Vec::with_capacity(candidates.len());
                let mut any_secret = path_is_secret;
                for c in candidates {
                    let (val, is_sec) = eval_expected_meta(c)?;
                    any_secret |= is_sec;
                    expanded.push(val);
                }
                let (actual_display, kind) =
                    format_json_actual_safe(&assertion.path, found, any_secret, scrubber);
                let expected_display = if any_secret {
                    super::super::conf::REDACTED_OUTPUT_PLACEHOLDER.into()
                } else {
                    let shown: Vec<String> = expanded
                        .iter()
                        .take(8)
                        .map(|v| {
                            super::super::conf::safe_scalar_display(
                                &assertion.path,
                                v,
                                false,
                                scrubber,
                            )
                        })
                        .collect();
                    if expanded.len() > 8 {
                        format!("[{}, …（共 {} 项）]", shown.join(", "), expanded.len())
                    } else {
                        format!("[{}]", shown.join(", "))
                    }
                };
                // 严格保留既有 json_value_to_string 比较语义（含容器序列化）。
                let actual_raw = found.map(json_value_to_string).unwrap_or_default();
                let passed = expanded.iter().any(|e| e == &actual_raw);
                let reason = (!passed).then(|| match found {
                    None => "字段缺失".into(),
                    Some(Value::Null) => "字段值为 null".into(),
                    Some(Value::Object(_)) | Some(Value::Array(_)) => {
                        format!("不在允许值集合中（实际为{kind}）")
                    }
                    Some(Value::String(s)) if s.trim().is_empty() => "字段值为空字符串".into(),
                    _ => "不在允许值集合中".into(),
                });
                JsonAssertionResult {
                    path: assertion.path.clone(),
                    op_label: "in",
                    expected_display,
                    actual_display,
                    passed,
                    reason,
                }
            }
        };
        let failed = !item.passed;
        results.push(item);
        if failed {
            let unexecuted = assertions.len().saturating_sub(idx + 1);
            return Ok((results, unexecuted));
        }
    }
    Ok((results, 0))
}

/// 对 JSON 文档执行全部断言规则，任一条不通过立即返回脱敏中文错误（Fail-Closed，供 `Verify` 复用）。
pub(super) fn evaluate_json_assertions(
    root: &Value,
    assertions: &[JsonAssertion],
    eval_expected: &dyn Fn(&str) -> io::Result<String>,
) -> io::Result<()> {
    let scrubber = SecretScrubber::default();
    let empty = BTreeSet::new();
    let (results, _) = evaluate_json_assertions_detailed(
        root,
        assertions,
        &empty,
        &|tpl| Ok((eval_expected(tpl)?, false)),
        &scrubber,
    )?;
    if let Some(first_fail) = results.into_iter().find(|r| !r.passed) {
        let msg = match first_fail.op_label {
            "exists" => format!("JSON 断言失败：字段 `{}` 缺失或为 null", first_fail.path),
            "not_exists" => format!("JSON 断言失败：字段 `{}` 不应存在", first_fail.path),
            "non_empty" => format!("JSON 断言失败：字段 `{}` 为空或不存在", first_fail.path),
            "equals" => format!(
                "JSON 断言失败：字段 `{}` 与期望不符（响应值已隐藏）",
                first_fail.path
            ),
            _ => format!(
                "JSON 断言失败：字段 `{}` 不在允许值集合中（响应值已隐藏）",
                first_fail.path
            ),
        };
        return Err(io::Error::other(msg));
    }
    Ok(())
}
