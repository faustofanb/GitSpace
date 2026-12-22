//! 安全 `${{ ... }}` 模板表达式解析与条件求值引擎。
//! 严格报错（Fail-Closed）：未知命名空间、未闭合占位符或缺失密钥一律返回可读错误，
//! 并精确记录本次展开命中的敏感值列表，供执行器动态注入日志脱敏器。

use std::collections::BTreeMap;

/// 产物在表达式上下文中的只读元数据。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArtifactExprValue {
    /// 本地绝对路径。
    pub path: String,
    /// 文件字节数。
    pub bytes: u64,
    /// 文件 KiB 大小（向上取整）。
    pub size_kb: u64,
    /// SHA-256 摘要。
    pub sha256: Option<String>,
    /// MD5 摘要。
    pub md5: Option<String>,
}

/// 当前节点的 Git 元数据上下文。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitExprContext {
    /// 分支名。
    pub branch: String,
    /// 完整提交 OID。
    pub commit: String,
    /// 工作目录绝对路径。
    pub worktree: String,
}

/// 模板表达式求值上下文。
#[derive(Clone, Debug, Default)]
pub struct ExprContext {
    /// 环境 ID。
    pub env_id: String,
    /// 环境名称。
    pub env_name: String,
    /// 非敏感环境变量映射。
    pub env_vars: BTreeMap<String, String>,
    /// 敏感凭据映射（仅存在于运行时内存）。
    pub secrets: BTreeMap<String, String>,
    /// 连接档案字段映射（`conn_id -> field -> value`）。
    pub connections: BTreeMap<String, BTreeMap<String, String>>,
    /// 运行时输入参数映射。
    pub inputs: BTreeMap<String, String>,
    /// 当前节点 ID。
    pub job_id: String,
    /// 当前节点名称。
    pub job_name: String,
    /// 当前节点 Git 上下文。
    pub git: GitExprContext,
    /// 当前运行是否处于预演模式。
    pub dry_run: bool,
    /// 当前步骤的局部输出映射（含 `version.name` / `version.code` 快捷映射）。
    pub version_name: Option<String>,
    /// 当前节点版本码。
    pub version_code: Option<String>,
    /// 当前节点内各已完成步骤输出（`step_id -> key -> value`）。
    pub step_outputs: BTreeMap<String, BTreeMap<String, String>>,
    /// 当前节点内各已完成步骤敏感输出（`step_id -> key -> secret_value`）。
    pub step_secrets: BTreeMap<String, BTreeMap<String, String>>,
    /// 当前节点内具名产物表（`artifact_name -> value`）。
    pub local_artifacts: BTreeMap<String, ArtifactExprValue>,
    /// 全部上游已完成节点输出（`job_id -> key -> value`）。
    pub job_outputs: BTreeMap<String, BTreeMap<String, String>>,
    /// 全部上游已完成节点产物（`job_id -> artifact_name -> value`）。
    pub job_artifacts: BTreeMap<String, BTreeMap<String, ArtifactExprValue>>,
    /// 兼容旧占位符的快捷映射（如 `target`、`artifact`、`remote_staged`、`remote_app_dir`）。
    pub legacy_vars: BTreeMap<String, String>,
}

/// 模板求值结果，携带本次展开命中的全部敏感字面量。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvaluatedValue {
    /// 展开后的最终文本。
    pub text: String,
    /// 本次求值引用到的敏感值（严禁写入日志或落盘）。
    pub referenced_secrets: Vec<String>,
}

/// 解析 `${{ ... }}` 内部表达式路径，返回 `(展开值, 是否来自 secret)`。
fn resolve_expr_key(expr: &str, ctx: &ExprContext) -> Result<(String, bool), String> {
    let key = expr.trim();
    if key.is_empty() {
        return Err("模板表达式不能为空：${{ }}".into());
    }
    if key == "env.id" {
        return Ok((ctx.env_id.clone(), false));
    }
    if key == "env.name" {
        return Ok((ctx.env_name.clone(), false));
    }
    if let Some(rest) = key.strip_prefix("env.vars.") {
        return ctx
            .env_vars
            .get(rest)
            .cloned()
            .map(|v| (v, false))
            .ok_or_else(|| format!("未找到环境变量 env.vars.{rest}"));
    }
    if let Some(rest) = key.strip_prefix("secrets.") {
        return ctx
            .secrets
            .get(rest)
            .cloned()
            .map(|v| (v, true))
            .ok_or_else(|| {
                format!("缺少必需凭据 secrets.{rest}（请在环境绑定的 0600 凭据文件中配置）")
            });
    }
    if let Some(rest) = key.strip_prefix("inputs.") {
        return ctx
            .inputs
            .get(rest)
            .cloned()
            .map(|v| (v, false))
            .ok_or_else(|| format!("未提供输入参数 inputs.{rest}"));
    }
    if let Some(rest) = key.strip_prefix("connections.") {
        let Some((cid, field)) = rest.split_once('.') else {
            return Err(format!("连接表达式格式无效：connections.{rest}"));
        };
        let conn = ctx
            .connections
            .get(cid)
            .ok_or_else(|| format!("当前环境不存在连接档案 connections.{cid}"))?;
        return conn
            .get(field)
            .cloned()
            .map(|v| (v, false))
            .ok_or_else(|| format!("连接档案 {cid} 缺少字段 {field}"));
    }
    match key {
        "job.id" => return Ok((ctx.job_id.clone(), false)),
        "job.name" => return Ok((ctx.job_name.clone(), false)),
        "git.branch" => return Ok((ctx.git.branch.clone(), false)),
        "git.commit" => return Ok((ctx.git.commit.clone(), false)),
        "git.worktree" => return Ok((ctx.git.worktree.clone(), false)),
        "version.name" => {
            return ctx
                .version_name
                .clone()
                .map(|v| (v, false))
                .ok_or_else(|| "当前上下文尚未解析 version.name".into());
        }
        "version.code" => {
            return ctx
                .version_code
                .clone()
                .map(|v| (v, false))
                .ok_or_else(|| "当前上下文尚未解析 version.code".into());
        }
        "dry_run_flag" => {
            return Ok((if ctx.dry_run { "--dry-run" } else { "" }.to_owned(), false));
        }
        _ => {}
    }
    if let Some(rest) = key.strip_prefix("steps.") {
        let parts: Vec<&str> = rest.split('.').collect();
        if parts.len() == 3 && parts[1] == "outputs" {
            let sid = parts[0];
            let okey = parts[2];
            if let Some(sec) = ctx.step_secrets.get(sid).and_then(|m| m.get(okey)) {
                return Ok((sec.clone(), true));
            }
            if let Some(val) = ctx.step_outputs.get(sid).and_then(|m| m.get(okey)) {
                return Ok((val.clone(), false));
            }
            return Err(format!("未找到步骤输出 steps.{sid}.outputs.{okey}"));
        }
        if parts.len() == 4 && parts[1] == "artifacts" {
            let art_name = parts[2];
            let field = parts[3];
            let art = ctx
                .local_artifacts
                .get(art_name)
                .ok_or_else(|| format!("未找到具名产物 {art_name}（表达式 steps.{rest}）"))?;
            return extract_artifact_field(art, field, &format!("steps.{rest}"))
                .map(|v| (v, false));
        }
        return Err(format!("不支持的步骤表达式：steps.{rest}"));
    }
    if let Some(rest) = key.strip_prefix("jobs.") {
        let parts: Vec<&str> = rest.split('.').collect();
        if parts.len() == 3 && parts[1] == "outputs" {
            let jid = parts[0];
            let okey = parts[2];
            return ctx
                .job_outputs
                .get(jid)
                .and_then(|m| m.get(okey))
                .cloned()
                .map(|v| (v, false))
                .ok_or_else(|| format!("未找到上游节点输出 jobs.{jid}.outputs.{okey}"));
        }
        if parts.len() == 4 && parts[1] == "artifacts" {
            let jid = parts[0];
            let art_name = parts[2];
            let field = parts[3];
            let art = ctx
                .job_artifacts
                .get(jid)
                .and_then(|m| m.get(art_name))
                .ok_or_else(|| format!("未找到上游产物 jobs.{jid}.artifacts.{art_name}"))?;
            return extract_artifact_field(art, field, &format!("jobs.{rest}")).map(|v| (v, false));
        }
        return Err(format!("不支持的节点表达式：jobs.{rest}"));
    }
    Err(format!("未知模板表达式命名空间：${{{{ {key} }}}}"))
}

/// 读取产物记录的单个属性字段。
fn extract_artifact_field(
    art: &ArtifactExprValue,
    field: &str,
    expr_label: &str,
) -> Result<String, String> {
    match field {
        "path" => Ok(art.path.clone()),
        "bytes" => Ok(art.bytes.to_string()),
        "size_kb" => Ok(art.size_kb.to_string()),
        "sha256" => art
            .sha256
            .clone()
            .ok_or_else(|| format!("产物缺少 sha256：{expr_label}")),
        "md5" => art
            .md5
            .clone()
            .ok_or_else(|| format!("产物缺少 md5：{expr_label}")),
        "name" => Ok(std::path::Path::new(&art.path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned()),
        other => Err(format!("产物不支持字段 {other}：{expr_label}")),
    }
}

/// 展开字符串中的全部 `${{ ... }}` 模板表达式及遗留 `{placeholder}` 兼容占位符。
pub fn eval_template(raw: &str, ctx: &ExprContext) -> Result<EvaluatedValue, String> {
    let mut out = String::with_capacity(raw.len());
    let mut secrets = Vec::new();
    let mut rest = raw;

    while let Some(start) = rest.find("${{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 3..];
        let Some(end) = after_open.find("}}") else {
            return Err(format!("模板表达式缺少闭合符 `}}}}`：{raw}"));
        };
        let inner = &after_open[..end];
        let (val, is_secret) = resolve_expr_key(inner, ctx)?;
        if is_secret && !val.is_empty() {
            secrets.push(val.clone());
        }
        out.push_str(&val);
        rest = &after_open[end + 2..];
    }
    out.push_str(rest);

    // 兼容旧版单大括号占位符
    let legacy_pairs = [
        ("{env}", ctx.env_id.as_str()),
        ("{branch}", ctx.git.branch.as_str()),
        ("{commit}", ctx.git.commit.as_str()),
        ("{worktree}", ctx.git.worktree.as_str()),
        ("{dry_run_flag}", if ctx.dry_run { "--dry-run" } else { "" }),
    ];
    for (pat, val) in legacy_pairs {
        if out.contains(pat) {
            out = out.replace(pat, val);
        }
    }
    for (k, v) in &ctx.legacy_vars {
        let pat = format!("{{{k}}}");
        if out.contains(&pat) {
            out = out.replace(&pat, v);
        }
    }

    Ok(EvaluatedValue {
        text: out,
        referenced_secrets: secrets,
    })
}

/// 去除单/双引号包裹字面量。
fn unquote_literal(raw: &str) -> &str {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('\'') && t.ends_with('\'')) || (t.starts_with('"') && t.ends_with('"')))
    {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

/// 对节点或步骤的轻量条件表达式求值（支持 `true`/`false`、`!`、`==`、`!=` 与模板展开）。
pub fn eval_condition(raw: &str, ctx: &ExprContext) -> Result<bool, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(true);
    }
    if let Some(neg) = trimmed.strip_prefix('!') {
        return Ok(!eval_condition(neg, ctx)?);
    }
    if let Some((lhs, rhs)) = trimmed.split_once("==") {
        let lv = eval_template(unquote_literal(lhs), ctx)?.text;
        let rv = eval_template(unquote_literal(rhs), ctx)?.text;
        return Ok(lv.trim() == rv.trim());
    }
    if let Some((lhs, rhs)) = trimmed.split_once("!=") {
        let lv = eval_template(unquote_literal(lhs), ctx)?.text;
        let rv = eval_template(unquote_literal(rhs), ctx)?.text;
        return Ok(lv.trim() != rv.trim());
    }
    let val = eval_template(trimmed, ctx)?.text;
    let norm = unquote_literal(&val).trim().to_ascii_lowercase();
    Ok(!matches!(norm.as_str(), "" | "false" | "0" | "null"))
}
