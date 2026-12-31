//! 通用 HTTP 请求步骤执行器（支持鉴权、就绪轮询、Multipart 文件上传、业务码断言与变量提取）。
//! 所有敏感 Header 与请求体严格经 `0600` 临时文件通过 `curl -K` 与 `--data-binary @` 传递，
//! 严禁把密码/Token 暴露在命令行参数 `argv` 中，临时文件随 RAII 守卫立即删除。

use super::{
    StepExecCtx, StepOutcome, evaluate_json_assertions_detailed, json_get_path,
    json_value_to_string,
};
use crate::cicd::{
    CicdRunMode,
    archive::file_sha256,
    conf::{
        safe_http_url_display, safe_scalar_display, sanitize_log_label, sanitize_upload_filename,
    },
    format_bytes, is_aborted,
};
use gitspace_domain::cicd::{ConnectionKind, HttpRequestStep, HttpStepResult, eval_template};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    io::Read,
    path::Path,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

/// 单步骤 HTTP 日志字节上限（保留尾部摘要缓冲，避免异常配置或超大断言集刷屏）。
const MAX_HTTP_STEP_LOG_BYTES: usize = 32 * 1024;
/// 预留给最终状态摘要行的日志字节预算。
const SUMMARY_RESERVE_BYTES: usize = 1024;
/// 单步骤最多逐条打印的断言明细条数（超出部分仍全部执行并汇总计数）。
const MAX_HTTP_ASSERTION_LOGS: usize = 64;
/// 单步骤最多逐条打印的输出提取明细条数。
const MAX_HTTP_OUTPUT_LOGS: usize = 64;
/// 单步骤最多写入结构化记录的警告条数。
const MAX_HTTP_WARNINGS_LOGGED: usize = 16;
/// 本地待上传文件自动计算 SHA-256 摘要的最大字节数（避免大文件阻塞）。
const MAX_UPLOAD_HASH_BYTES: u64 = 64 * 1024 * 1024;

/// 带字节上限的步骤日志发射器（保证敏感脱敏在持久化前完成，且摘要不被截断）。
struct HttpLogEmitter<'a, 'b> {
    ctx: &'a StepExecCtx<'b>,
    used_bytes: usize,
    truncated: bool,
}

impl<'a, 'b> HttpLogEmitter<'a, 'b> {
    fn new(ctx: &'a StepExecCtx<'b>) -> Self {
        Self {
            ctx,
            used_bytes: 0,
            truncated: false,
        }
    }

    fn emit(&mut self, line: impl AsRef<str>) {
        let raw = line.as_ref();
        let clean = self.ctx.scrub_line(raw);
        let next_bytes = self.used_bytes.saturating_add(clean.len() + 1);
        if next_bytes > MAX_HTTP_STEP_LOG_BYTES.saturating_sub(SUMMARY_RESERVE_BYTES) {
            if !self.truncated {
                self.truncated = true;
                self.ctx
                    .emit("[WARN] 本步骤 HTTP 日志达到大小上限，后续明细已折叠");
            }
            return;
        }
        self.used_bytes = next_bytes;
        self.ctx.emit(&clean);
    }

    fn emit_summary(&mut self, line: impl AsRef<str>) {
        let clean = self.ctx.scrub_line(line.as_ref());
        self.used_bytes = self.used_bytes.saturating_add(clean.len() + 1);
        self.ctx.emit(&clean);
    }
}

/// 单次 `curl` 调用结果（严格区分真实 HTTP 响应、响应体超限与无响应传输层错误）。
struct CurlResult {
    /// 仅当收到合法 HTTP 响应码（`100..600`）时为 `Some`。
    http_status: Option<u16>,
    /// 响应正文（仅在 `http_status.is_some()` 且未超限时有效）。
    body: String,
    /// 是否因响应体超过 4 MiB 安全上限而中止读取。
    body_too_large: bool,
    /// 未收到 HTTP 响应或响应体超限时的脱敏中文错误。
    transport_error: Option<(io::ErrorKind, String)>,
    /// 单次请求耗时（毫秒）。
    elapsed_ms: u64,
}

/// 将值转义为 `curl -K` 配置文件双引号字符串。
fn curl_cfg_quote(raw: &str) -> io::Result<String> {
    if raw.contains('\0') || raw.contains('\n') || raw.contains('\r') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "HTTP 请求配置包含非法换行或空字符",
        ));
    }
    let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

/// 写入权限为 `0600` 的临时文件（显式向上传递权限设置错误）。
fn write_private_temp(content: &[u8]) -> io::Result<tempfile::NamedTempFile> {
    let f = tempfile::NamedTempFile::new()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(f.path(), fs::Permissions::from_mode(0o600))?;
    }
    fs::write(f.path(), content)?;
    Ok(f)
}

/// 解析连接档案与 URL 模板后的 HTTP 请求配置。
struct ResolvedHttpRequest {
    full_url: String,
    timeout_secs: u64,
    verify_tls: bool,
    headers: BTreeMap<String, String>,
    url_used_secret: bool,
}

/// 拼接目标 URL 与连接档案的 `base_url`，验证协议白名单并返回 [`ResolvedHttpRequest`]。
fn resolve_url(ctx: &StepExecCtx<'_>, spec: &HttpRequestStep) -> io::Result<ResolvedHttpRequest> {
    let mut timeout_secs = 60u64;
    let mut verify_tls = true;
    let mut base_url = String::new();
    let mut headers = BTreeMap::new();

    if let Some(ref cid) = spec.connection_id
        && !cid.trim().is_empty()
    {
        let conn = ctx.env.find_connection(cid).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "当前环境「{}」未找到 HTTP 连接档案「{cid}」（请前往「配置 → 环境与连接」添加）",
                    ctx.env.name
                ),
            )
        })?;
        match &conn.kind {
            ConnectionKind::HttpApi(api) => {
                base_url = api.base_url.trim().trim_end_matches('/').to_owned();
                timeout_secs = api.timeout_secs.max(5);
                verify_tls = api.verify_tls;
                headers.extend(api.default_headers.clone());
            }
            ConnectionKind::Webhook(wh) => {
                base_url = wh.url.trim().to_owned();
                timeout_secs = wh.timeout_secs.max(5);
                headers.extend(wh.default_headers.clone());
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "连接「{}」类型为 {}，不是 HTTP API 或 Webhook",
                        conn.name,
                        other.label()
                    ),
                ));
            }
        }
    }
    headers.extend(spec.headers.clone());

    let url_ev = eval_template(&spec.url, ctx.expr_ctx)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let url_used_secret = !url_ev.referenced_secrets.is_empty();
    for s in url_ev.referenced_secrets {
        ctx.register_secret(s);
    }
    let trimmed = url_ev.text.trim();
    let full_url = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_owned()
    } else if !base_url.is_empty() {
        if trimmed.is_empty() {
            base_url
        } else if trimmed.starts_with('/') {
            format!("{base_url}{trimmed}")
        } else {
            format!("{base_url}/{trimmed}")
        }
    } else {
        trimmed.to_owned()
    };
    if !(full_url.starts_with("http://") || full_url.starts_with("https://")) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "HTTP URL 必须为 http:// 或 https://（请配置连接 base_url 或填写完整地址）",
        ));
    }
    Ok(ResolvedHttpRequest {
        full_url,
        timeout_secs,
        verify_tls,
        headers,
        url_used_secret,
    })
}

/// 对 `curl -F` 参数中嵌入的双引号路径进行转义。
fn escape_curl_form_path(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

/// 终止子进程及其独立进程组。
fn kill_curl_group(child: &mut Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        if pid > 1 {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// 将 curl 无 HTTP 响应时的退出码映射为标准中文传输层错误（绝不回显任意 stderr 以防泄漏 URL 或凭据）。
fn describe_transport_error(exit_code: Option<i32>) -> (io::ErrorKind, String) {
    match exit_code {
        Some(6) => (io::ErrorKind::Other, "DNS 解析失败（curl 6）".to_owned()),
        Some(7) => (
            io::ErrorKind::ConnectionRefused,
            "无法连接目标服务（curl 7）".to_owned(),
        ),
        Some(26) => (
            io::ErrorKind::InvalidInput,
            "读取待发送请求体或上传文件失败（curl 26）".to_owned(),
        ),
        Some(28) => (io::ErrorKind::TimedOut, "请求超时（curl 28）".to_owned()),
        Some(c @ (35 | 51 | 58 | 60)) => (
            io::ErrorKind::Other,
            format!("TLS/SSL 握手或证书校验失败（curl {c}）"),
        ),
        Some(52) => (
            io::ErrorKind::UnexpectedEof,
            "服务器返回空响应（curl 52）".to_owned(),
        ),
        Some(56) => (
            io::ErrorKind::ConnectionReset,
            "接收响应数据时连接中断（curl 56）".to_owned(),
        ),
        Some(c) => (
            io::ErrorKind::Other,
            format!("HTTP 网络请求失败，未收到响应（curl {c}）"),
        ),
        None => (
            io::ErrorKind::Other,
            "HTTP 网络请求异常中止，未收到响应".to_owned(),
        ),
    }
}

/// 执行单次 `curl` 调用并返回结构化 [`CurlResult`]（区分真实 HTTP 状态码与无响应传输错误）。
/// 全部请求头与 Multipart 字段统一写入 `0600` `-K` 配置文件，杜绝敏感值暴露于命令行 `argv`。
#[allow(clippy::too_many_arguments)]
fn execute_single_curl(
    curl_bin: &Path,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body_file: Option<&Path>,
    multipart_fields: &[(String, String)],
    multipart_files: &[(String, String, Option<String>)],
    timeout_secs: u64,
    verify_tls: bool,
    cancel: &Arc<std::sync::atomic::AtomicBool>,
    fail_abort: Option<&Arc<std::sync::atomic::AtomicBool>>,
) -> io::Result<CurlResult> {
    let started = Instant::now();
    let resp_file = write_private_temp(b"")?;
    let mut cfg = String::new();
    cfg.push_str("proto = \"=http,https\"\n");
    cfg.push_str("silent\n");
    cfg.push_str("show-error\n");
    cfg.push_str(&format!("request = {}\n", curl_cfg_quote(method)?));
    cfg.push_str(&format!("url = {}\n", curl_cfg_quote(url)?));
    cfg.push_str(&format!("max-time = {timeout_secs}\n"));
    cfg.push_str("connect-timeout = 10\n");
    if !verify_tls {
        cfg.push_str("insecure\n");
    }
    for (k, v) in headers {
        cfg.push_str(&format!(
            "header = {}\n",
            curl_cfg_quote(&format!("{k}: {v}"))?
        ));
    }
    for (name, val) in multipart_fields {
        cfg.push_str(&format!(
            "form-string = {}\n",
            curl_cfg_quote(&format!("{name}={val}"))?
        ));
    }
    for (name, path, mime) in multipart_files {
        let mut spec = format!("{name}=@\"{}\"", escape_curl_form_path(path));
        if let Some(ct) = mime.as_deref().filter(|s| !s.trim().is_empty()) {
            spec.push_str(";type=");
            spec.push_str(ct.trim());
        }
        cfg.push_str(&format!("form = {}\n", curl_cfg_quote(&spec)?));
    }
    cfg.push_str(&format!(
        "output = {}\n",
        curl_cfg_quote(&resp_file.path().display().to_string())?
    ));
    cfg.push_str("write-out = \"%{http_code}\"\n");
    let cfg_file = write_private_temp(cfg.as_bytes())?;

    let mut cmd = Command::new(curl_bin);
    cmd.arg("-q").arg("-K").arg(cfg_file.path());
    if let Some(bf) = body_file {
        cmd.arg("--data-binary").arg(format!("@{}", bf.display()));
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .map_err(|_| io::Error::other("无法启动 curl 进程"))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    const MAX_CURL_PIPE_BYTES: u64 = 256 * 1024;
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe {
            let _ = r.by_ref().take(MAX_CURL_PIPE_BYTES).read_to_end(&mut buf);
            let _ = std::io::copy(&mut r, &mut std::io::sink());
        }
        buf
    });
    let err_reader = std::thread::spawn(move || {
        if let Some(mut r) = stderr_pipe {
            let _ = std::io::copy(&mut r, &mut std::io::sink());
        }
    });

    let status = loop {
        if is_aborted(cancel, fail_abort.map(Arc::as_ref)) {
            kill_curl_group(&mut child);
            let _ = out_reader.join();
            let _ = err_reader.join();
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "HTTP 请求已中止",
            ));
        }
        match child.try_wait()? {
            Some(st) => break st,
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let stdout_bytes = out_reader.join().unwrap_or_default();
    let _ = err_reader.join();

    let code_str = String::from_utf8_lossy(&stdout_bytes).trim().to_owned();
    let parsed_code = code_str
        .parse::<u16>()
        .ok()
        .filter(|c| (100..600).contains(c));
    if parsed_code.is_none() {
        return Ok(CurlResult {
            http_status: None,
            body: String::new(),
            body_too_large: false,
            transport_error: Some(describe_transport_error(status.code())),
            elapsed_ms,
        });
    }
    // 单次 HTTP 响应体读取上限设为 4 MiB，防止异常流响应体推高内存。
    const MAX_HTTP_BODY_BYTES: u64 = 4 * 1024 * 1024;
    let body = match fs::File::open(resp_file.path()) {
        Ok(file) => {
            let mut raw = Vec::new();
            file.take(MAX_HTTP_BODY_BYTES + 1).read_to_end(&mut raw)?;
            if raw.len() as u64 > MAX_HTTP_BODY_BYTES {
                return Ok(CurlResult {
                    http_status: parsed_code,
                    body: String::new(),
                    body_too_large: true,
                    transport_error: Some((
                        io::ErrorKind::InvalidData,
                        "HTTP 响应体超过 4 MiB 安全上限，已中止读取".into(),
                    )),
                    elapsed_ms,
                });
            }
            String::from_utf8_lossy(&raw).into_owned()
        }
        Err(_) => String::new(),
    };
    Ok(CurlResult {
        http_status: parsed_code,
        body,
        body_too_large: false,
        transport_error: None,
        elapsed_ms,
    })
}

/// 文本位置按 JSON 字符串编码，非文本位置只接受单个完整 JSON 值。
/// 仅扫描模板原文一次，防止变量值携带表达式、引号或逗号改变请求结构。
pub(in crate::cicd::v2) fn render_body(
    template: &str,
    eval: impl Fn(&str) -> io::Result<String>,
) -> io::Result<String> {
    let mut out = String::new();
    let mut rest = template;
    let mut quoted = false;
    let mut escaped = false;
    while !rest.is_empty() {
        if !escaped && let Some(after) = rest.strip_prefix("${{") {
            let end = after
                .find("}}")
                .ok_or_else(|| io::Error::other("JSON 表达式缺少闭合符"))?
                + 5;
            let value = eval(&rest[..end])?;
            if quoted {
                let encoded = serde_json::to_string(&value).map_err(io::Error::other)?;
                out.push_str(&encoded[1..encoded.len() - 1]);
            } else {
                let v: Value = serde_json::from_str(&value).map_err(|_| {
                    io::Error::other("未加引号的 JSON 表达式必须解析为单个 JSON 值")
                })?;
                out.push_str(&v.to_string());
            }
            rest = &rest[end..];
            continue;
        }
        let Some(c) = rest.chars().next() else {
            break;
        };
        if c == '"' && !escaped {
            quoted = !quoted;
        }
        escaped = c == '\\' && !escaped;
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    let parsed: Value = serde_json::from_str(&out).map_err(|e| {
        io::Error::other(format!(
            "请求 JSON 不合法，第 {} 行第 {} 列",
            e.line(),
            e.column()
        ))
    })?;
    Ok(parsed.to_string())
}

/// 验证 JSON 转义、类型及结构注入保护。
#[test]
fn delivery_regression_json_values() -> io::Result<()> {
    let input = "引号\"\\\t\n${{ never }}";
    let rendered = render_body(
        r#"{"label":"pre-${{ text }}-${{ text }}","n":${{ count }},"ok":${{ flag }}}"#,
        |s| {
            Ok(if s.contains("count") {
                "21"
            } else if s.contains("flag") {
                "true"
            } else {
                input
            }
            .to_owned())
        },
    )?;
    let actual: Value = serde_json::from_str(&rendered)?;
    assert_eq!(
        actual,
        serde_json::json!({"label":format!("pre-{input}-{input}"),"n":21,"ok":true})
    );
    assert!(render_body(r#"{"n":${{ bad }}}"#, |_| Ok("1,\"evil\":true".into())).is_err());
    Ok(())
}

/// 业务断言通过后优先采用真实响应。仅可选叶子或中间对象缺失时使用本环境显式缺省值。
fn extract_response(
    root: &Value,
    ext: &gitspace_domain::cicd::HttpExtractOutput,
    env_id: &str,
) -> io::Result<(String, bool)> {
    let val = json_get_path(root, &ext.json_path)
        .map(json_value_to_string)
        .unwrap_or_default();
    if !val.trim().is_empty() {
        return Ok((val, false));
    }
    if !ext.secret
        && let Some(v) = ext.fallback_by_env.get(env_id)
    {
        // 响应外壳也缺失时拒绝使用缺省值，避免接口变更后静默发布。
        let path = ext.json_path.trim().trim_start_matches("$.");
        if let Some((first, _)) = path.split_once('.')
            && !json_get_path(root, first).is_some_and(|x| x.is_object() || x.is_array())
        {
            return Err(io::Error::other(format!(
                "HTTP 响应缺少有效的 {first} 容器，禁止使用缺省值"
            )));
        }
        return Ok((v.clone(), true));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "HTTP 响应缺少待提取字段 `{}`（输出键 `{}`），当前环境未配置可用的缺省值",
            ext.json_path, ext.output_key
        ),
    ))
}

/// 格式化期望的 HTTP 状态码列表（单项显示 `200`，多项显示 `[200, 201, 204]`）。
fn format_expected_statuses(expected: &[u16]) -> String {
    if let [single] = expected {
        format!("期望 {single}")
    } else {
        let items: Vec<String> = expected.iter().map(u16::to_string).collect();
        format!("期望属于 [{}]", items.join(", "))
    }
}

/// 生成不含主机、查询串、片段及动态变量值的安全请求接口路径描述。
fn format_safe_request_target(
    raw_url_template: &str,
    resolved_url: &str,
    url_used_secret: bool,
    scrubber: &crate::cicd::SecretScrubber,
) -> String {
    if url_used_secret
        || raw_url_template.contains("secrets.")
        || raw_url_template.contains("step_secrets")
    {
        return "[包含敏感变量的动态地址已隐藏]".into();
    }
    safe_http_url_display(resolved_url, Some(raw_url_template), scrubber)
}

/// 推算 HTTP 请求类型中文标签。
fn request_kind_label(method: &str, has_json_body: bool, has_multipart: bool) -> String {
    if has_multipart {
        "Multipart".into()
    } else if has_json_body {
        "JSON".into()
    } else {
        format!("普通 {method}")
    }
}

/// 在不暴露完整本地路径、控制字符或二进制内容的前提下采集上传文件元数据。
fn summarize_upload_file(
    ctx: &StepExecCtx<'_>,
    path_str: &str,
    scrubber: &crate::cicd::SecretScrubber,
) -> (String, u64, Option<String>) {
    let path = Path::new(path_str);
    let file_name = sanitize_upload_filename(path_str, scrubber);
    let bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let cached_sha = ctx
        .expr_ctx
        .job_artifacts
        .values()
        .flat_map(|m| m.values())
        .chain(ctx.expr_ctx.local_artifacts.values())
        .find(|a| a.path == path_str)
        .and_then(|a| a.sha256.clone());
    let sha_opt = cached_sha.or_else(|| {
        if bytes <= MAX_UPLOAD_HASH_BYTES {
            file_sha256(path).ok()
        } else {
            None
        }
    });
    let short_sha = sha_opt.map(|s| s.chars().take(12).collect::<String>());
    (file_name, bytes, short_sha)
}

/// 早退失败时统一补写脱敏错误摘要，保证步骤日志闭合。
fn emit_early_failure(
    ctx: &StepExecCtx<'_>,
    started: Instant,
    expected: &[u16],
    assertions_total: usize,
    err: io::Error,
) -> StepOutcome {
    let total_ms = started.elapsed().as_millis() as u64;
    let msg = ctx.scrub_line(&err.to_string());
    let mut log = HttpLogEmitter::new(ctx);
    log.emit_summary(format!("[ERROR] {msg}"));
    log.emit_summary(format!(
        "[ERROR] 步骤执行失败（总耗时 {total_ms}ms，警告 0 条）"
    ));
    StepOutcome {
        http: Some(HttpStepResult {
            http_status: None,
            expected_statuses: expected.to_vec(),
            assertions_passed: 0,
            assertions_total,
            business_failed: false,
            transport_error: false,
            warnings: Vec::new(),
            total_warnings: 0,
        }),
        step_error: Some((err.kind(), msg)),
        exit_code: None,
        ..Default::default()
    }
}

/// 执行 `HttpRequest` 步骤：支持就绪轮询、Multipart 元数据记录、HTTP 状态码校验、首错即停断言明细与变量提取。
pub(super) fn run_http_request(
    ctx: &mut StepExecCtx<'_>,
    spec: &HttpRequestStep,
) -> io::Result<StepOutcome> {
    let step_started = Instant::now();
    let expected = if spec.expected_statuses.is_empty() {
        vec![200u16, 201, 204]
    } else {
        spec.expected_statuses.clone()
    };
    let assertions_total = spec.json_assertions.len();
    let outputs_total = spec.extract_outputs.len();
    if let Err(e) = super::super::settings::validate_http(spec) {
        return Ok(emit_early_failure(
            ctx,
            step_started,
            &expected,
            assertions_total,
            e,
        ));
    }
    let ResolvedHttpRequest {
        full_url: url,
        timeout_secs,
        verify_tls,
        headers: raw_headers,
        url_used_secret,
    } = match resolve_url(ctx, spec) {
        Ok(v) => v,
        Err(e) => {
            return Ok(emit_early_failure(
                ctx,
                step_started,
                &expected,
                assertions_total,
                e,
            ));
        }
    };
    let method = spec.method.trim().to_ascii_uppercase();

    // 在预演判断之前展开全部模板表达式，提前暴露缺失密钥或无效表达式。
    let mut headers = Vec::with_capacity(raw_headers.len() + 1);
    let mut has_content_type = false;
    for (k, v) in raw_headers {
        if k.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
        match ctx.eval_str(&v) {
            Ok(val) => headers.push((k, val)),
            Err(e) => {
                return Ok(emit_early_failure(
                    ctx,
                    step_started,
                    &expected,
                    assertions_total,
                    e,
                ));
            }
        }
    }

    let body_text = if let Some(ref tpl) = spec.body_json
        && !tpl.trim().is_empty()
    {
        if !has_content_type {
            headers.push(("Content-Type".into(), "application/json".into()));
        }
        match render_body(tpl, |expr| ctx.eval_str(expr)) {
            Ok(rendered) => Some(rendered),
            Err(e) => {
                return Ok(emit_early_failure(
                    ctx,
                    step_started,
                    &expected,
                    assertions_total,
                    e,
                ));
            }
        }
    } else {
        None
    };

    let mut mp_fields = Vec::with_capacity(spec.multipart_fields.len());
    for f in &spec.multipart_fields {
        match ctx.eval_str(&f.value) {
            Ok(val) => mp_fields.push((f.name.clone(), val)),
            Err(e) => {
                return Ok(emit_early_failure(
                    ctx,
                    step_started,
                    &expected,
                    assertions_total,
                    e,
                ));
            }
        }
    }
    let mut mp_files = Vec::with_capacity(spec.multipart_files.len());
    for f in &spec.multipart_files {
        match ctx.eval_str(&f.path) {
            Ok(p) => mp_files.push((f.name.clone(), p, f.content_type.clone())),
            Err(e) => {
                return Ok(emit_early_failure(
                    ctx,
                    step_started,
                    &expected,
                    assertions_total,
                    e,
                ));
            }
        }
    }

    let has_multipart = !mp_fields.is_empty() || !mp_files.is_empty();
    let req_type = request_kind_label(&method, body_text.is_some(), has_multipart);
    let scrubber_snap = ctx.current_scrubber();
    let safe_target = format_safe_request_target(&spec.url, &url, url_used_secret, &scrubber_snap);

    if ctx.mode == CicdRunMode::DryRun {
        let mut outputs_public = BTreeMap::new();
        let mut outputs_secret = BTreeMap::new();
        for ext in &spec.extract_outputs {
            let placeholder = format!("<dry-run:{}>", ext.output_key);
            if ext.secret {
                outputs_secret.insert(ext.output_key.clone(), placeholder);
            } else {
                outputs_public.insert(ext.output_key.clone(), placeholder);
            }
        }
        let mut log = HttpLogEmitter::new(ctx);
        log.emit(format!(
            "[HTTP] 预演 {method} {safe_target}（{req_type}，{assertions_total} 条业务断言，{outputs_total} 个提取输出）"
        ));
        return Ok(StepOutcome {
            outputs_public,
            outputs_secret,
            exit_code: None,
            ..Default::default()
        });
    }
    if gitspace_domain::cicd::StepKind::HttpRequest(spec.clone()).has_deploy_side_effect()
        && let Err(e) = super::ensure_deploy_authorized(ctx, "HTTP 变更请求")
    {
        return Ok(emit_early_failure(
            ctx,
            step_started,
            &expected,
            assertions_total,
            e,
        ));
    }

    let body_temp = match body_text {
        Some(body) => match write_private_temp(body.as_bytes()) {
            Ok(f) => Some(f),
            Err(e) => {
                return Ok(emit_early_failure(
                    ctx,
                    step_started,
                    &expected,
                    assertions_total,
                    io::Error::new(e.kind(), "无法创建私有临时请求体文件"),
                ));
            }
        },
        None => None,
    };
    for (_, p, _) in &mp_files {
        if !Path::new(p).is_file() {
            let safe_name = sanitize_upload_filename(p, &scrubber_snap);
            return Ok(emit_early_failure(
                ctx,
                step_started,
                &expected,
                assertions_total,
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Multipart 待上传文件不存在 · {safe_name}"),
                ),
            ));
        }
    }

    let curl_bin = ctx.cd_tools.curl();
    let mut warnings: Vec<String> = Vec::new();
    let mut total_warnings = 0usize;
    let mut push_warning = |msg: String, scrubber: &crate::cicd::SecretScrubber| {
        total_warnings += 1;
        if warnings.len() < MAX_HTTP_WARNINGS_LOGGED {
            warnings.push(scrubber.scrub(&msg));
        }
    };

    let poll_enabled = spec
        .wait_until_ready
        .as_ref()
        .is_some_and(|_| matches!(method.as_str(), "GET" | "HEAD" | "OPTIONS"));
    let deadline = spec
        .wait_until_ready
        .as_ref()
        .map(|w| Instant::now() + Duration::from_secs(w.max_wait_secs.max(1)));
    let interval = spec
        .wait_until_ready
        .as_ref()
        .map(|w| Duration::from_secs(w.interval_secs.max(1)))
        .unwrap_or_else(|| Duration::from_secs(1));

    let mut log = HttpLogEmitter::new(ctx);
    log.emit(format!("[HTTP] {method} {safe_target}（{req_type}）"));
    for (_, p, _) in &mp_files {
        let (file_name, bytes, short_sha) = summarize_upload_file(ctx, p, &scrubber_snap);
        log.emit(format!("[UPLOAD] 文件 {file_name}"));
        log.emit(format!("[UPLOAD] 文件大小 {}", format_bytes(bytes)));
        if let Some(prefix) = short_sha {
            log.emit(format!("[UPLOAD] 文件摘要 sha256:{prefix}…"));
        }
    }

    let mut attempt = 0u32; // 写请求不得因轮询配置被盲目重复执行。
    let curl_res = loop {
        if is_aborted(ctx.cancel, ctx.fail_abort.map(Arc::as_ref)) {
            let total_ms = step_started.elapsed().as_millis() as u64;
            log.emit_summary("[ERROR] HTTP 请求已中止");
            log.emit_summary(format!(
                "[ERROR] 步骤执行失败（总耗时 {total_ms}ms，警告 {total_warnings} 条）"
            ));
            return Ok(StepOutcome {
                http: Some(HttpStepResult {
                    http_status: None,
                    expected_statuses: expected,
                    assertions_passed: 0,
                    assertions_total,
                    business_failed: false,
                    transport_error: false,
                    warnings,
                    total_warnings,
                }),
                step_error: Some((io::ErrorKind::Interrupted, "HTTP 请求已中止".into())),
                exit_code: None,
                ..Default::default()
            });
        }
        attempt += 1;
        if poll_enabled {
            let max_wait = spec
                .wait_until_ready
                .as_ref()
                .map_or(0, |w| w.max_wait_secs.max(1));
            log.emit(format!(
                "[HTTP] 第 {attempt} 次请求（已启用就绪轮询，最长等待 {max_wait}s）"
            ));
        } else {
            log.emit(format!("[HTTP] 第 {attempt} 次请求"));
        }
        let res = match execute_single_curl(
            &curl_bin,
            &method,
            &url,
            &headers,
            body_temp.as_ref().map(|t| t.path()),
            &mp_fields,
            &mp_files,
            timeout_secs,
            verify_tls,
            ctx.cancel,
            ctx.fail_abort,
        ) {
            Ok(r) => r,
            Err(e) => {
                let total_ms = step_started.elapsed().as_millis() as u64;
                let safe_err = if e.kind() == io::ErrorKind::Interrupted {
                    "HTTP 请求已中止".to_owned()
                } else {
                    "无法执行或等待 curl 请求（详情已隐藏）".to_owned()
                };
                log.emit_summary(format!("[ERROR] {safe_err}"));
                log.emit_summary(format!(
                    "[ERROR] 步骤执行失败（总耗时 {total_ms}ms，警告 {total_warnings} 条）"
                ));
                return Ok(StepOutcome {
                    http: Some(HttpStepResult {
                        http_status: None,
                        expected_statuses: expected,
                        assertions_passed: 0,
                        assertions_total,
                        business_failed: false,
                        transport_error: e.kind() != io::ErrorKind::Interrupted,
                        warnings,
                        total_warnings,
                    }),
                    step_error: Some((e.kind(), safe_err)),
                    exit_code: None,
                    ..Default::default()
                });
            }
        };
        let retry_code = res.http_status.unwrap_or(0);
        let should_retry = !res.body_too_large
            && spec.wait_until_ready.as_ref().is_some_and(|w| {
                poll_enabled
                    && w.retry_statuses.contains(&retry_code)
                    && deadline.is_some_and(|d| Instant::now() < d)
            });
        if should_retry {
            let reason = match res.http_status {
                Some(code) => format!("HTTP {code}"),
                None => res
                    .transport_error
                    .as_ref()
                    .map(|(_, m)| m.clone())
                    .unwrap_or_else(|| "连接未就绪".into()),
            };
            // 第 1 次请求失败后发起的是「第 1 次重试（第 2 次请求）」，同时记录本次耗时与失败原因。
            let warn_line = format!(
                "服务尚未就绪（{reason}，耗时 {}ms），{}s 后进行第 {attempt} 次重试（将发起第 {} 次请求）",
                res.elapsed_ms,
                interval.as_secs(),
                attempt + 1
            );
            log.emit(format!("[WARN] {warn_line}"));
            push_warning(warn_line, &scrubber_snap);
            let sleep_end = Instant::now() + interval;
            while Instant::now() < sleep_end {
                if is_aborted(ctx.cancel, ctx.fail_abort.map(Arc::as_ref)) {
                    let total_ms = step_started.elapsed().as_millis() as u64;
                    log.emit_summary("[ERROR] HTTP 轮询已中止");
                    log.emit_summary(format!(
                        "[ERROR] 步骤执行失败（总耗时 {total_ms}ms，警告 {total_warnings} 条）"
                    ));
                    return Ok(StepOutcome {
                        http: Some(HttpStepResult {
                            http_status: res.http_status,
                            expected_statuses: expected,
                            assertions_passed: 0,
                            assertions_total,
                            business_failed: false,
                            transport_error: res.http_status.is_none(),
                            warnings,
                            total_warnings,
                        }),
                        step_error: Some((io::ErrorKind::Interrupted, "HTTP 轮询已中止".into())),
                        exit_code: None,
                        ..Default::default()
                    });
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            continue;
        }
        break res;
    };

    if attempt > 1 {
        let retry_note = format!("共发起 {attempt} 次请求（重试 {} 次）", attempt - 1);
        push_warning(retry_note, &scrubber_snap);
    }

    // 分支 1：无 HTTP 响应的网络 / 超时 / DNS / TLS 错误（禁止伪造 HTTP 0）。
    let Some(status_code) = curl_res.http_status else {
        let (err_kind, err_msg) = curl_res
            .transport_error
            .unwrap_or_else(|| (io::ErrorKind::Other, "HTTP 请求未收到有效响应".to_owned()));
        let total_ms = step_started.elapsed().as_millis() as u64;
        log.emit("[HTTP] 未收到 HTTP 响应");
        log.emit(format!("[HTTP] 请求耗时 {}ms", curl_res.elapsed_ms));
        if has_multipart && !mp_files.is_empty() {
            log.emit("[UPLOAD] 文件上传失败");
        }
        log.emit_summary(format!("[ERROR] {err_msg}"));
        log.emit_summary(format!(
            "[ERROR] 步骤执行失败（总耗时 {total_ms}ms，警告 {total_warnings} 条）"
        ));
        return Ok(StepOutcome {
            http: Some(HttpStepResult {
                http_status: None,
                expected_statuses: expected,
                assertions_passed: 0,
                assertions_total,
                business_failed: false,
                transport_error: true,
                warnings,
                total_warnings,
            }),
            step_error: Some((err_kind, err_msg)),
            exit_code: None,
            ..Default::default()
        });
    };

    log.emit(format!("[HTTP] 响应状态 {status_code}"));
    log.emit(format!("[HTTP] 请求耗时 {}ms", curl_res.elapsed_ms));

    // 分支 1b：已收到 HTTP 状态码但响应体超过 4 MiB 安全上限。
    if curl_res.body_too_large {
        let (err_kind, err_msg) = curl_res.transport_error.unwrap_or_else(|| {
            (
                io::ErrorKind::InvalidData,
                "HTTP 响应体超过 4 MiB 安全上限，已中止读取".into(),
            )
        });
        let total_ms = step_started.elapsed().as_millis() as u64;
        log.emit_summary(format!("[ERROR] {err_msg}"));
        log.emit_summary(format!(
            "[ERROR] 步骤执行失败（总耗时 {total_ms}ms，警告 {total_warnings} 条）"
        ));
        return Ok(StepOutcome {
            http: Some(HttpStepResult {
                http_status: Some(status_code),
                expected_statuses: expected,
                assertions_passed: 0,
                assertions_total,
                business_failed: true,
                transport_error: false,
                warnings,
                total_warnings,
            }),
            step_error: Some((err_kind, err_msg)),
            exit_code: None,
            ..Default::default()
        });
    }

    let status_op = if expected.len() == 1 { "equals" } else { "in" };
    let expected_desc = format_expected_statuses(&expected);
    if !expected.contains(&status_code) {
        let total_ms = step_started.elapsed().as_millis() as u64;
        log.emit_summary(format!("[FAIL] HTTP 状态码（{status_op}）"));
        log.emit_summary(format!("       {expected_desc}"));
        log.emit_summary(format!("       实际 {status_code}"));
        if has_multipart && !mp_files.is_empty() {
            log.emit_summary("[UPLOAD] 文件上传失败");
        }
        log.emit_summary("[ERROR] HTTP 状态校验失败（响应正文已隐藏）");
        log.emit_summary(format!(
            "[ERROR] 步骤执行失败（总耗时 {total_ms}ms，警告 {total_warnings} 条）"
        ));
        // 未完成提取的响应可能包含新令牌，不进入诊断与运行日志。
        return Ok(StepOutcome {
            http: Some(HttpStepResult {
                http_status: Some(status_code),
                expected_statuses: expected.clone(),
                assertions_passed: 0,
                assertions_total,
                business_failed: false,
                transport_error: false,
                warnings,
                total_warnings,
            }),
            step_error: Some((
                io::ErrorKind::Other,
                format!("HTTP 状态校验失败：{expected_desc}，实际 {status_code}，响应正文已隐藏"),
            )),
            exit_code: None,
            ..Default::default()
        });
    }

    log.emit(format!("[PASS] HTTP 状态码（{status_op}）"));
    log.emit(format!("       {expected_desc}"));
    log.emit(format!("       实际 {status_code}"));

    let need_json = assertions_total > 0 || outputs_total > 0;
    let mut outputs_public = BTreeMap::new();
    let mut outputs_secret = BTreeMap::new();
    let mut assertions_passed = 0usize;
    let mut outputs_ok = 0usize;
    let mut fallback_count = 0usize;

    if need_json {
        let json: Value = match serde_json::from_str(&curl_res.body) {
            Ok(v) => v,
            Err(e) => {
                let line = e.line();
                let total_ms = step_started.elapsed().as_millis() as u64;
                log.emit(format!(
                    "[FAIL] JSON 响应解析失败（第 {line} 行，响应正文已隐藏）"
                ));
                log.emit_summary("[ERROR] HTTP 请求成功，业务校验失败");
                log.emit_summary(format!(
                    "[ERROR] 步骤执行失败（总耗时 {total_ms}ms，警告 {total_warnings} 条）"
                ));
                return Ok(StepOutcome {
                    http: Some(HttpStepResult {
                        http_status: Some(status_code),
                        expected_statuses: expected,
                        assertions_passed: 0,
                        assertions_total,
                        business_failed: true,
                        transport_error: false,
                        warnings,
                        total_warnings,
                    }),
                    step_error: Some((
                        io::ErrorKind::InvalidData,
                        format!("业务校验失败：HTTP 响应不是合法 JSON（第 {line} 行）"),
                    )),
                    exit_code: None,
                    ..Default::default()
                });
            }
        };

        // 在执行任何断言前先保护全部声明为 secret（或字段名敏感）的响应路径及其别名值。
        let mut secret_paths = BTreeSet::new();
        for ext in &spec.extract_outputs {
            if ext.secret
                || crate::cicd::conf::is_sensitive_field_name(&ext.output_key)
                || crate::cicd::conf::is_sensitive_field_name(&ext.json_path)
            {
                secret_paths.insert(super::canonical_json_path(&ext.json_path));
                secret_paths.insert(ext.json_path.clone());
                secret_paths.insert(ext.output_key.clone());
                if let Some(found) = json_get_path(&json, &ext.json_path) {
                    let s = json_value_to_string(found);
                    if !s.is_empty() {
                        ctx.register_secret(s);
                    }
                }
            }
        }

        // 逐条执行断言并在首条失败后立即停止（保留既有短路语义，避免后续模板异常掩盖首错）。
        let cur_scrubber = ctx.current_scrubber();
        let (results, unexecuted) = match evaluate_json_assertions_detailed(
            &json,
            &spec.json_assertions,
            &secret_paths,
            &|tpl| {
                let ev = eval_template(tpl, ctx.expr_ctx)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
                let used_secret = !ev.referenced_secrets.is_empty();
                for s in ev.referenced_secrets {
                    ctx.register_secret(s);
                }
                Ok((ev.text, used_secret))
            },
            &cur_scrubber,
        ) {
            Ok(v) => v,
            Err(e) => {
                let total_ms = step_started.elapsed().as_millis() as u64;
                let msg = cur_scrubber.scrub(&e.to_string());
                log.emit_summary(format!("[ERROR] 断言表达式求值失败：{msg}"));
                log.emit_summary(format!(
                    "[ERROR] 步骤执行失败（总耗时 {total_ms}ms，警告 {total_warnings} 条）"
                ));
                return Ok(StepOutcome {
                    http: Some(HttpStepResult {
                        http_status: Some(status_code),
                        expected_statuses: expected,
                        assertions_passed: 0,
                        assertions_total,
                        business_failed: true,
                        transport_error: false,
                        warnings,
                        total_warnings,
                    }),
                    step_error: Some((e.kind(), msg)),
                    exit_code: None,
                    ..Default::default()
                });
            }
        };

        let mut first_fail_msg: Option<String> = None;
        let mut logged_failure = false;
        for (idx, r) in results.iter().enumerate() {
            let safe_path = sanitize_log_label(&r.path, 64, &cur_scrubber);
            if r.passed {
                assertions_passed += 1;
            } else if first_fail_msg.is_none() {
                let why = r.reason.as_deref().unwrap_or("校验不通过");
                first_fail_msg = Some(format!(
                    "业务校验失败：字段 `{safe_path}`（{}）· {why}（期望 {}，实际 {}）",
                    r.op_label, r.expected_display, r.actual_display
                ));
            }
            if !r.passed {
                // 失败项无论是否超过逐条上限或日志预算，都强制写入摘要以精确定位具体字段。
                logged_failure = true;
                log.emit_summary(format!("[FAIL] {safe_path} 校验失败（{}）", r.op_label));
                log.emit_summary(format!("       比较方式 {}", r.op_label));
                log.emit_summary(format!("       期望 {}", r.expected_display));
                log.emit_summary(format!("       实际 {}", r.actual_display));
                if let Some(ref why) = r.reason {
                    log.emit_summary(format!("       原因 {why}"));
                }
            } else if idx < MAX_HTTP_ASSERTION_LOGS {
                log.emit(format!("[PASS] {safe_path}（{}）", r.op_label));
                let exp_line = match r.op_label {
                    "in" => format!("       期望属于 {}", r.expected_display),
                    _ => format!("       期望 {}", r.expected_display),
                };
                log.emit(exp_line);
                log.emit(format!("       实际 {}", r.actual_display));
            }
        }
        if results.len() > MAX_HTTP_ASSERTION_LOGS {
            let passed_omitted = results
                .len()
                .saturating_sub(MAX_HTTP_ASSERTION_LOGS)
                .saturating_sub(usize::from(logged_failure));
            if passed_omitted > 0 {
                log.emit_summary(format!(
                    "[WARN] 业务断言明细超过 {MAX_HTTP_ASSERTION_LOGS} 条，已省略 {passed_omitted} 条通过明细（已执行断言均已完成校验）"
                ));
            }
        }
        if unexecuted > 0 {
            log.emit_summary(format!(
                "[INFO] 遇首条断言失败已停止后续校验（其余 {unexecuted} 条未执行）"
            ));
        }

        if let Some(fail_msg) = first_fail_msg {
            let total_ms = step_started.elapsed().as_millis() as u64;
            if has_multipart && !mp_files.is_empty() {
                log.emit("[UPLOAD] 文件上传未通过业务校验");
            }
            log.emit_summary("[ERROR] HTTP 请求成功，业务校验失败");
            log.emit_summary(format!(
                "[ERROR] 业务断言 {assertions_passed}/{assertions_total} 通过（未执行 {unexecuted} 条）"
            ));
            log.emit_summary(format!(
                "[ERROR] 步骤执行失败（总耗时 {total_ms}ms，警告 {total_warnings} 条）"
            ));
            return Ok(StepOutcome {
                http: Some(HttpStepResult {
                    http_status: Some(status_code),
                    expected_statuses: expected,
                    assertions_passed,
                    assertions_total,
                    business_failed: true,
                    transport_error: false,
                    warnings,
                    total_warnings,
                }),
                step_error: Some((io::ErrorKind::Other, fail_msg)),
                exit_code: None,
                ..Default::default()
            });
        }

        // 业务断言全部通过后，逐项提取输出变量（遇错即停，拒绝部分写入或继续吞错）。
        let mut extract_err: Option<String> = None;
        let safe_env = sanitize_log_label(&ctx.env.id, 32, &cur_scrubber);
        for (idx, ext) in spec.extract_outputs.iter().enumerate() {
            let safe_key = sanitize_log_label(&ext.output_key, 48, &cur_scrubber);
            let safe_path = sanitize_log_label(&ext.json_path, 64, &cur_scrubber);
            match extract_response(&json, ext, &ctx.env.id) {
                Ok((val, used_default)) => {
                    outputs_ok += 1;
                    if used_default {
                        fallback_count += 1;
                        let safe_def =
                            safe_scalar_display(&ext.output_key, &val, ext.secret, &cur_scrubber);
                        let warn_text = format!(
                            "响应缺少 {safe_path}，输出 {safe_key} 使用环境 {safe_env} 配置的默认值"
                        );
                        if idx < MAX_HTTP_OUTPUT_LOGS {
                            log.emit(format!("[WARN] 未找到响应字段 {safe_path}"));
                            log.emit(format!(
                                "[WARN] {safe_key} 使用环境 {safe_env} 配置的默认值（值 {safe_def}）"
                            ));
                            log.emit(format!(
                                "[OUTPUT] {safe_key}（来源 {safe_path}）已就绪（使用环境 {safe_env} 默认值）"
                            ));
                        }
                        push_warning(warn_text, &cur_scrubber);
                    } else if idx < MAX_HTTP_OUTPUT_LOGS {
                        if ext.secret {
                            log.emit(format!(
                                "[OUTPUT] {safe_key}（来源 {safe_path}）提取成功（敏感值已隐藏）"
                            ));
                        } else {
                            let safe_val =
                                safe_scalar_display(&ext.output_key, &val, false, &cur_scrubber);
                            log.emit(format!(
                                "[OUTPUT] {safe_key}（来源 {safe_path}）提取成功，值 {safe_val}"
                            ));
                        }
                    }
                    if ext.secret {
                        ctx.register_secret(val.clone());
                        outputs_secret.insert(ext.output_key.clone(), val);
                    } else {
                        outputs_public.insert(ext.output_key.clone(), val);
                    }
                }
                Err(e) => {
                    let msg = sanitize_log_label(&e.to_string(), 160, &cur_scrubber);
                    log.emit_summary(format!(
                        "[FAIL] 输出变量 {safe_key}（来源 {safe_path}）提取失败：{msg}"
                    ));
                    extract_err = Some(msg);
                    break;
                }
            }
        }
        if spec.extract_outputs.len() > MAX_HTTP_OUTPUT_LOGS {
            log.emit(format!(
                "[WARN] 输出变量共 {} 个，已省略 {} 条明细",
                spec.extract_outputs.len(),
                spec.extract_outputs.len() - MAX_HTTP_OUTPUT_LOGS
            ));
        }

        if let Some(msg) = extract_err {
            let total_ms = step_started.elapsed().as_millis() as u64;
            log.emit_summary("[ERROR] HTTP 请求成功，业务校验失败");
            if assertions_total > 0 {
                log.emit_summary(format!(
                    "[ERROR] 业务断言 {assertions_passed}/{assertions_total} 通过"
                ));
            }
            log.emit_summary(format!(
                "[ERROR] 输出变量 {outputs_ok}/{outputs_total} 提取成功"
            ));
            log.emit_summary(format!(
                "[ERROR] 步骤执行失败（总耗时 {total_ms}ms，警告 {total_warnings} 条）"
            ));
            return Ok(StepOutcome {
                http: Some(HttpStepResult {
                    http_status: Some(status_code),
                    expected_statuses: expected,
                    assertions_passed,
                    assertions_total,
                    business_failed: true,
                    transport_error: false,
                    warnings,
                    total_warnings,
                }),
                step_error: Some((io::ErrorKind::InvalidData, msg)),
                exit_code: None,
                ..Default::default()
            });
        }
    }

    let total_ms = step_started.elapsed().as_millis() as u64;
    if has_multipart && !mp_files.is_empty() {
        log.emit_summary("[UPLOAD] 文件上传成功");
    }
    log.emit_summary("[SUCCESS] HTTP 请求成功");
    if assertions_total > 0 {
        log.emit_summary(format!(
            "[SUCCESS] 业务断言 {assertions_passed}/{assertions_total} 通过"
        ));
    }
    if outputs_total > 0 {
        let fb_suffix = if fallback_count > 0 {
            format!("（含 {fallback_count} 个默认值兜底）")
        } else {
            String::new()
        };
        log.emit_summary(format!(
            "[SUCCESS] 输出变量 {outputs_ok}/{outputs_total} 提取成功{fb_suffix}"
        ));
    }
    log.emit_summary(format!(
        "[SUCCESS] 步骤执行成功（总耗时 {total_ms}ms，警告 {total_warnings} 条）"
    ));

    Ok(StepOutcome {
        http: Some(HttpStepResult {
            http_status: Some(status_code),
            expected_statuses: expected,
            assertions_passed,
            assertions_total,
            business_failed: false,
            transport_error: false,
            warnings,
            total_warnings,
        }),
        outputs_public,
        outputs_secret,
        exit_code: None,
        ..Default::default()
    })
}

/// 非敏感可选字段在指定环境回退，缺失外壳、其他环境、敏感字段和写入回执仍严格校验。
#[test]
fn delivery_regression_http_fallback() -> io::Result<()> {
    use serde_json::json;
    let mut spec = HttpRequestStep {
        method: "GET".into(),
        json_assertions: serde_json::from_value(
            json!([{"path":"code","op":"equals","value":"0"}]),
        )?,
        extract_outputs: serde_json::from_value(json!([{
            "output_key":"app","json_path":"data.default.id","fallback_by_env":{"blue":"123456789012345678"}
        }]))?,
        ..Default::default()
    };
    super::super::settings::validate_http(&spec)?;
    let ext = &spec.extract_outputs[0];
    for data in [
        json!({}),
        json!({"default":null}),
        json!({"default":{"id":" "}}),
    ] {
        let body = json!({"code":0,"data":data});
        assert_eq!(
            extract_response(&body, ext, "blue")?,
            ("123456789012345678".into(), true)
        );
        assert!(extract_response(&body, ext, "green").is_err());
    }
    let real = json!({"data":{"default":{"id":42}}});
    assert_eq!(extract_response(&real, ext, "blue")?, ("42".into(), false));
    assert!(extract_response(&json!({"code":0}), ext, "blue").is_err());
    assert!(
        super::evaluate_json_assertions(
            &json!({"code":9,"data":{}}),
            &spec.json_assertions,
            &|s| Ok(s.to_owned())
        )
        .is_err()
    );
    spec.extract_outputs[0].secret = true;
    assert!(super::super::settings::validate_http(&spec).is_err());
    spec.extract_outputs[0].secret = false;
    spec.method = "POST".into();
    assert!(super::super::settings::validate_http(&spec).is_err());
    spec.method = "GET".into();
    spec.json_assertions.clear();
    assert!(super::super::settings::validate_http(&spec).is_err());
    Ok(())
}
