//! 通用 HTTP 请求步骤执行器（支持鉴权、就绪轮询、Multipart 文件上传、业务码断言与变量提取）。
//! 所有敏感 Header 与请求体严格经 `0600` 临时文件通过 `curl -K` 与 `--data-binary @` 传递，
//! 严禁把密码/Token 暴露在命令行参数 `argv` 中，临时文件随 RAII 守卫立即删除。

use super::{
    StepExecCtx, StepOutcome, evaluate_json_assertions, json_get_path, json_value_to_string,
};
use crate::cicd::{CicdRunMode, is_aborted};
use gitspace_domain::cicd::{ConnectionKind, HttpRequestStep};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs, io,
    io::Read,
    path::Path,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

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

/// 拼接目标 URL 与连接档案的 `base_url` 并验证协议白名单。
fn resolve_url(
    ctx: &StepExecCtx<'_>,
    spec: &HttpRequestStep,
) -> io::Result<(String, u64, bool, BTreeMap<String, String>)> {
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

    let raw_url = ctx.eval_str(&spec.url)?;
    let trimmed = raw_url.trim();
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
            format!(
                "HTTP URL 必须为 http:// 或 https://（请配置连接 base_url 或填写完整地址）· {full_url}"
            ),
        ));
    }
    Ok((full_url, timeout_secs, verify_tls, headers))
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

/// 执行单次 `curl` 调用并返回 `(HTTP 状态码, 响应体字符串)`。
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
) -> io::Result<(u16, String)> {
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
        .map_err(|e| io::Error::other(format!("无法执行 curl · {e}")))?;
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
        let mut buf = Vec::new();
        if let Some(mut r) = stderr_pipe {
            let _ = r.by_ref().take(MAX_CURL_PIPE_BYTES).read_to_end(&mut buf);
            let _ = std::io::copy(&mut r, &mut std::io::sink());
        }
        buf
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
    let stdout_bytes = out_reader.join().unwrap_or_default();
    let stderr_bytes = err_reader.join().unwrap_or_default();

    let code_str = String::from_utf8_lossy(&stdout_bytes).trim().to_owned();
    let status_code = code_str.parse::<u16>().unwrap_or(0);
    // 单次 HTTP 响应体读取上限设为 4 MiB，防止异常流响应体推高内存。
    const MAX_HTTP_BODY_BYTES: u64 = 4 * 1024 * 1024;
    let body = match fs::File::open(resp_file.path()) {
        Ok(file) => {
            let mut raw = Vec::new();
            file.take(MAX_HTTP_BODY_BYTES + 1).read_to_end(&mut raw)?;
            if raw.len() as u64 > MAX_HTTP_BODY_BYTES {
                return Err(io::Error::other(
                    "HTTP 响应体超过 4 MiB 安全上限，已中止读取",
                ));
            }
            String::from_utf8_lossy(&raw).into_owned()
        }
        Err(_) => String::new(),
    };
    if status_code == 0 && !status.success() {
        let err = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
        if !err.is_empty() {
            return Ok((0, err));
        }
    }
    Ok((status_code, body))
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

/// 执行 `HttpRequest` 步骤：支持轮询等待、HTTP 状态码校验、JSON 业务断言与输出提取。
pub(super) fn run_http_request(
    ctx: &mut StepExecCtx<'_>,
    spec: &HttpRequestStep,
) -> io::Result<StepOutcome> {
    super::super::settings::validate_http(spec)?;
    let (url, timeout_secs, verify_tls, raw_headers) = resolve_url(ctx, spec)?;
    let method = spec.method.trim().to_ascii_uppercase();

    // 在预演判断之前展开全部模板表达式，提前暴露缺失密钥或无效表达式。
    let mut headers = Vec::with_capacity(raw_headers.len() + 1);
    let mut has_content_type = false;
    for (k, v) in raw_headers {
        if k.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
        headers.push((k, ctx.eval_str(&v)?));
    }

    let body_text = if let Some(ref tpl) = spec.body_json
        && !tpl.trim().is_empty()
    {
        if !has_content_type {
            headers.push(("Content-Type".into(), "application/json".into()));
        }
        Some(render_body(tpl, |expr| ctx.eval_str(expr))?)
    } else {
        None
    };

    let mut mp_fields = Vec::with_capacity(spec.multipart_fields.len());
    for f in &spec.multipart_fields {
        mp_fields.push((f.name.clone(), ctx.eval_str(&f.value)?));
    }
    let mut mp_files = Vec::with_capacity(spec.multipart_files.len());
    for f in &spec.multipart_files {
        let p = ctx.eval_str(&f.path)?;
        mp_files.push((f.name.clone(), p, f.content_type.clone()));
    }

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
        ctx.emit(format!(
            "预演 HTTP 请求：{method} [地址已隐藏]（{} 条业务断言，{} 个提取输出）",
            spec.json_assertions.len(),
            spec.extract_outputs.len()
        ));
        return Ok(StepOutcome {
            outputs_public,
            outputs_secret,
            exit_code: Some(0),
            ..Default::default()
        });
    }
    if gitspace_domain::cicd::StepKind::HttpRequest(spec.clone()).has_deploy_side_effect() {
        super::ensure_deploy_authorized(ctx, "HTTP 变更请求")?;
    }

    let body_temp = match body_text {
        Some(body) => Some(write_private_temp(body.as_bytes())?),
        None => None,
    };
    for (_, p, _) in &mp_files {
        if !Path::new(p).is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("Multipart 待上传文件不存在 · {p}"),
            ));
        }
    }

    let curl_bin = ctx.cd_tools.curl();
    let expected = if spec.expected_statuses.is_empty() {
        vec![200u16, 201, 204]
    } else {
        spec.expected_statuses.clone()
    };

    let deadline = spec
        .wait_until_ready
        .as_ref()
        .map(|w| Instant::now() + Duration::from_secs(w.max_wait_secs.max(1)));
    let interval = spec
        .wait_until_ready
        .as_ref()
        .map(|w| Duration::from_secs(w.interval_secs.max(1)))
        .unwrap_or_else(|| Duration::from_secs(1));

    let mut attempt = 0u32; // 写请求不得因轮询配置被盲目重复执行。
    let (status_code, body) = loop {
        if is_aborted(ctx.cancel, ctx.fail_abort.map(Arc::as_ref)) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "HTTP 请求已中止",
            ));
        }
        attempt += 1;
        ctx.emit(format!("[HTTP] {method} [地址已隐藏]（第 {attempt} 次）"));
        let (code, body) = execute_single_curl(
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
        )?;
        let should_retry = spec.wait_until_ready.as_ref().is_some_and(|w| {
            matches!(method.as_str(), "GET" | "HEAD" | "OPTIONS")
                && w.retry_statuses.contains(&code)
                && deadline.is_some_and(|d| Instant::now() < d)
        });
        if should_retry {
            ctx.emit(format!("[HTTP] 服务尚未就绪（状态 {code}），等待重试…"));
            let sleep_end = Instant::now() + interval;
            while Instant::now() < sleep_end {
                if is_aborted(ctx.cancel, ctx.fail_abort.map(Arc::as_ref)) {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "HTTP 轮询已中止",
                    ));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            continue;
        }
        break (code, body);
    };

    ctx.emit(format!("[HTTP] 响应状态 {status_code}"));
    if !expected.contains(&status_code) {
        // 未完成提取的响应可能包含新令牌，不进入诊断与运行日志。
        return Err(io::Error::other(format!(
            "HTTP 状态校验失败：期望 {:?}，实际 {status_code}，响应正文已隐藏",
            expected
        )));
    }

    let need_json = !spec.json_assertions.is_empty() || !spec.extract_outputs.is_empty();
    let mut outputs_public = BTreeMap::new();
    let mut outputs_secret = BTreeMap::new();
    if need_json {
        let json: Value = serde_json::from_str(&body).map_err(|e| {
            let line = e.line();
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("HTTP 响应不是合法 JSON（第 {line} 行）"),
            )
        })?;
        // 严格校验业务码与全部自定义断言（防 HTTP 200 但业务体失败假阳性）
        evaluate_json_assertions(&json, &spec.json_assertions, &|tpl| ctx.eval_str(tpl))?;
        for ext in &spec.extract_outputs {
            let (val, used_default) = extract_response(&json, ext, &ctx.env.id)?;
            if used_default {
                ctx.emit(format!(
                    "[WARN] HTTP 响应缺少 {}，输出 {} 使用环境 {} 的已配置缺省值",
                    ext.json_path, ext.output_key, ctx.env.id
                ));
            }
            if ext.secret {
                ctx.register_secret(val.clone());
                outputs_secret.insert(ext.output_key.clone(), val);
            } else {
                outputs_public.insert(ext.output_key.clone(), val);
            }
        }
    }

    Ok(StepOutcome {
        outputs_public,
        outputs_secret,
        exit_code: Some(status_code as i32),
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
        evaluate_json_assertions(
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
