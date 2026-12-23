//! 无明文凭据的 YAML 流水线导入/导出器（适合提交到仓库 `.gitspace/pipelines/<id>.yaml`）。
//! 导出采用纯 Rust 确定性 JSON-compatible YAML（或缩进 YAML），导入复用锁定版本 `serde-saphyr`
//! 并立即执行 DAG 合法性与明文凭据静态检查。

use super::{dag::validate_pipeline_dag, model::PipelineSpec};
use serde_json::Value;

/// 将 `serde_json::Value` 以确定性可读缩进 YAML 格式渲染。
fn write_yaml_value(val: &Value, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    match val {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => out.push_str(&quote_yaml_str(s)),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            for item in items {
                out.push('\n');
                out.push_str(&pad);
                out.push_str("- ");
                match item {
                    Value::Object(map) if !map.is_empty() => {
                        let mut first = true;
                        for (k, v) in map {
                            if !first {
                                out.push('\n');
                                out.push_str(&pad);
                                out.push_str("  ");
                            }
                            first = false;
                            out.push_str(&quote_yaml_key(k));
                            out.push(':');
                            if is_block_value(v) {
                                out.push('\n');
                                if let Value::Array(arr) = v {
                                    write_yaml_array_block(arr, indent + 2, out);
                                } else if let Value::Object(obj) = v {
                                    write_yaml_object_block(obj, indent + 2, out);
                                }
                            } else {
                                out.push(' ');
                                write_yaml_value(v, indent + 2, out);
                            }
                        }
                    }
                    other => write_yaml_value(other, indent + 1, out),
                }
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            write_yaml_object_block(map, indent, out);
        }
    }
}

fn is_block_value(v: &Value) -> bool {
    match v {
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => false,
    }
}

fn write_yaml_array_block(items: &[Value], indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&pad);
        out.push_str("- ");
        match item {
            Value::Object(map) if !map.is_empty() => {
                let mut first = true;
                for (k, v) in map {
                    if !first {
                        out.push('\n');
                        out.push_str(&pad);
                        out.push_str("  ");
                    }
                    first = false;
                    out.push_str(&quote_yaml_key(k));
                    out.push(':');
                    if is_block_value(v) {
                        out.push('\n');
                        if let Value::Array(arr) = v {
                            write_yaml_array_block(arr, indent + 2, out);
                        } else if let Value::Object(obj) = v {
                            write_yaml_object_block(obj, indent + 2, out);
                        }
                    } else {
                        out.push(' ');
                        write_yaml_value(v, indent + 2, out);
                    }
                }
            }
            other => write_yaml_value(other, indent + 1, out),
        }
    }
}

fn write_yaml_object_block(map: &serde_json::Map<String, Value>, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    for (idx, (k, v)) in map.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&pad);
        out.push_str(&quote_yaml_key(k));
        out.push(':');
        if is_block_value(v) {
            out.push('\n');
            if let Value::Array(arr) = v {
                write_yaml_array_block(arr, indent + 1, out);
            } else if let Value::Object(obj) = v {
                write_yaml_object_block(obj, indent + 1, out);
            }
        } else {
            out.push(' ');
            write_yaml_value(v, indent + 1, out);
        }
    }
}

fn quote_yaml_key(key: &str) -> String {
    let lower = key.to_ascii_lowercase();
    let is_reserved = matches!(
        lower.as_str(),
        "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "y" | "n" | "~"
    );
    let starts_numeric_like = key
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_digit() || matches!(*b, b'+' | b'-' | b'.'));
    if !key.is_empty()
        && !is_reserved
        && !starts_numeric_like
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    {
        key.to_owned()
    } else {
        quote_yaml_str(key)
    }
}

fn quote_yaml_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 扫描单行文本内嵌的 JSON 敏感键值对（兼容 YAML 双引号转义的 `\"`）。
fn detect_embedded_json_secret(line: &str, line_no: usize) -> Option<String> {
    let embedded_keys = [
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "private_key",
        "access_token",
        "auth_token",
    ];
    let normalized = line.replace("\\\"", "\"");
    let lower = normalized.to_ascii_lowercase();
    for key in embedded_keys {
        let needle = format!("\"{key}\"");
        let mut start = 0usize;
        while let Some(pos) = lower[start..].find(&needle) {
            let abs = start + pos;
            let after_key = &normalized[abs + needle.len()..];
            start = abs + needle.len();
            let Some(after_colon) = after_key.trim_start().strip_prefix(':') else {
                continue;
            };
            let rhs = after_colon.trim_start();
            let Some(inner) = rhs.strip_prefix('"') else {
                continue;
            };
            let Some(end_q) = inner.find('"') else {
                continue;
            };
            let val = inner[..end_q].trim();
            if !val.is_empty() && !val.contains("${{") {
                return Some(format!(
                    "第 {} 行检测到疑似内嵌明文敏感字段 `{key}`，请改用 ${{{{ secrets.<KEY> }}}} 引用外部 0600 凭据文件",
                    line_no + 1
                ));
            }
        }
    }
    None
}

/// 静态扫描导入 YAML 中的疑似明文凭据（若未使用 `${{ secrets.* }}` 则拒绝导入）。
pub(super) fn detect_inline_secret(yaml_text: &str) -> Option<String> {
    let suspicious_keys = [
        "password",
        "passwd",
        "api_key",
        "private_key",
        "secret",
        "token",
        "access_token",
        "auth_token",
        "authorization",
    ];
    for (line_no, raw_line) in yaml_text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k_raw, v_raw)) = trimmed.split_once(':') {
            let key = k_raw
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .to_ascii_lowercase();
            let val = v_raw.trim().trim_matches(|c| c == '"' || c == '\'');
            if key == "authorization" {
                let lower_val = val.to_ascii_lowercase();
                if lower_val.contains("bearer ") && !val.contains("${{") {
                    return Some(format!(
                        "第 {} 行检测到疑似明文 `Authorization: Bearer` 令牌，请改用 ${{{{ secrets.<KEY> }}}} 引用外部 0600 凭据文件",
                        line_no + 1
                    ));
                }
            }
            if suspicious_keys.iter().any(|s| key == *s)
                && !val.is_empty()
                && !val.contains("${{")
                && !matches!(val, "true" | "false" | "null")
            {
                return Some(format!(
                    "第 {} 行检测到疑似明文敏感字段 `{key}`，请改用 ${{{{ secrets.<KEY> }}}} 引用外部 0600 凭据文件",
                    line_no + 1
                ));
            }
        }
        if let Some(msg) = detect_embedded_json_secret(trimmed, line_no) {
            return Some(msg);
        }
    }
    None
}

/// 将流水线导出为无明文凭据的标准 YAML 文本。
pub fn export_pipeline_yaml(pipeline: &PipelineSpec) -> String {
    let mut out = String::new();
    out.push_str("# 由 GitSpace 导出的通用 CI/CD 流水线定义（不含任何密码或明文凭据）\n");
    out.push_str("# 建议保存至仓库目录：.gitspace/pipelines/<pipeline-id>.yaml\n");
    if let Ok(val) = serde_json::to_value(pipeline) {
        write_yaml_value(&val, 0, &mut out);
        out.push('\n');
    }
    out
}

/// 从 YAML 文本导入并校验流水线定义（自动拦截疑似明文凭据与环路依赖）。
pub fn import_pipeline_yaml(yaml_text: &str) -> Result<PipelineSpec, String> {
    if let Some(msg) = detect_inline_secret(yaml_text) {
        return Err(msg);
    }
    let pipeline: PipelineSpec =
        serde_saphyr::from_str(yaml_text).map_err(|e| format!("YAML 流水线解析失败 · {e}"))?;
    if pipeline.id.trim().is_empty() {
        return Err("YAML 流水线缺少有效 id".into());
    }
    validate_pipeline_dag(&pipeline.stages, &pipeline.jobs)
        .map_err(|e| format!("YAML 流水线 DAG 校验未通过 · {e}"))?;
    Ok(pipeline)
}
