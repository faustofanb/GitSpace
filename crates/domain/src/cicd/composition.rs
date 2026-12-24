//! 可复用步骤组与发布协议的显式展开。实例是普通 Job 中受版本约束的步骤片段。
use super::{
    CicdWorkspaceConfigV2, StepKind, StepSpec,
    dag::{map_json_strings, replace_expr_token},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// 模板版本不可变，升级需要比较旧版、当前实例与目标版。
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Library {
    definitions: BTreeMap<String, Vec<Vec<StepSpec>>>,
    instances: Vec<Binding>,
}

/// 作用域唯一标识一次引用，参数仅映射到现有步骤的同类型字段。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Binding {
    pipeline: String,
    job: String,
    scope: String,
    template: String,
    version: usize,
    connection: Option<String>,
    target: Option<String>,
}

/// 只引用已有步骤，不允许将用户文本当作可执行命令。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    action: String,
    template: String,
    #[serde(default)]
    steps: Vec<String>,
    #[serde(default)]
    scope: String,
    version: Option<usize>,
    connection: Option<String>,
    target: Option<String>,
}

/// 以作用域限定内部 ID 和 HTTP 公开输出，不重新解释表达式的值。
fn expand(raw: &[StepSpec], b: &Binding) -> Result<Vec<StepSpec>, String> {
    let mut value = serde_json::to_value(raw).map_err(|_| "无法展开步骤组")?;
    let prefix = format!("{}_", b.scope);
    let mut ids = BTreeSet::new();
    for s in raw {
        if !ids.insert(&s.id) {
            return Err("步骤组内部 ID 重复".into());
        }
    }
    map_json_strings(&mut value, &|text| {
        if !text.contains("${{") {
            return text.to_string();
        }
        let mut s = text.to_string();
        for step in raw {
            if let StepKind::HttpRequest(h) = &step.kind {
                for out in &h.extract_outputs {
                    s = replace_expr_token(
                        &s,
                        &format!("steps.{}.outputs.{}", step.id, out.output_key),
                        &format!("steps.{}.outputs.{prefix}{}", step.id, out.output_key),
                        true,
                    );
                }
            }
            s = replace_expr_token(
                &s,
                &format!("steps.{}.", step.id),
                &format!("steps.{prefix}{}.", step.id),
                false,
            );
        }
        s
    });
    let mut steps: Vec<StepSpec> =
        serde_json::from_value(value).map_err(|_| "步骤组展开后模型无效")?;
    for s in &mut steps {
        s.id.insert_str(0, &prefix);
        match &mut s.kind {
            StepKind::HttpRequest(h) => {
                if b.connection.is_some() {
                    h.connection_id.clone_from(&b.connection);
                }
                for out in &mut h.extract_outputs {
                    out.output_key.insert_str(0, &prefix);
                }
            }
            StepKind::SshExec(x) => {
                if let Some(c) = &b.connection {
                    x.connection_id.clone_from(c);
                }
                if let Some(t) = &b.target {
                    x.target_key.clone_from(t);
                }
            }
            StepKind::SshUpload(x) => {
                if let Some(c) = &b.connection {
                    x.connection_id.clone_from(c);
                }
            }
            _ => {}
        }
    }
    Ok(steps)
}

/// 三方比较保留局部字段。数组和类型变化作为整体判断，冲突不写入。
fn merge(base: &Value, current: &Value, next: &Value, path: &str) -> Result<Value, String> {
    if current == base || current == next {
        return Ok(next.clone());
    }
    if next == base {
        return Ok(current.clone());
    }
    if let (Some(a), Some(b), Some(c)) = (base.as_object(), current.as_object(), next.as_object())
        && a.keys().eq(b.keys())
        && a.keys().eq(c.keys())
        && a.get("kind").and_then(Value::as_str) == c.get("kind").and_then(Value::as_str)
    {
        let mut result = b.clone();
        for (k, val) in a {
            result.insert(k.clone(), merge(val, &b[k], &c[k], &format!("{path}.{k}"))?);
        }
        return Ok(Value::Object(result));
    }
    Err(format!("模板与实例均修改了 {path}，请先解决冲突"))
}

impl Library {
    /// 仅列出版本、使用位置与覆盖参数来源，不泄露步骤正文。
    pub fn inventory(&self) -> Value {
        json!({"templates":self.definitions.iter().map(|(id,versions)|json!({"id":id,"versions":versions.len(),"steps":versions.last().map(Vec::len)})).collect::<Vec<_>>(),
            "instances":self.instances.iter().map(|b|json!({"template":b.template,"version":b.version,"pipeline":b.pipeline,"job":b.job,"scope":b.scope})).collect::<Vec<_>>()})
    }
}

/// 以副本生成操作预览，取消时不改变工作区。版本从 1 开始，可显式退回旧版。
pub fn preview(
    cfg: &CicdWorkspaceConfigV2,
    pipeline: &str,
    job: &str,
    raw: &str,
) -> Result<(CicdWorkspaceConfigV2, String), String> {
    let req: Request = serde_json::from_str(raw)
        .map_err(|e| format!("模板请求无效，第 {} 行第 {} 列", e.line(), e.column()))?;
    let valid = |s: &str| {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    };
    if !valid(&req.template) {
        return Err("模板 ID 仅支持字母、数字、下划线及短横线".into());
    }
    let mut copy = cfg.clone();
    let j = copy
        .pipelines
        .iter_mut()
        .find(|p| p.id == pipeline)
        .and_then(|p| p.jobs.iter_mut().find(|j| j.id == job))
        .ok_or("节点不存在")?;
    let lib = &mut copy.library;
    if req.action == "capture" {
        let steps: Vec<_> = j
            .steps
            .iter()
            .filter(|s| req.steps.is_empty() || req.steps.contains(&s.id))
            .cloned()
            .collect();
        if steps.is_empty() || (!req.steps.is_empty() && steps.len() != req.steps.len()) {
            return Err("所选步骤缺失、为空或重复".into());
        }
        let versions = lib.definitions.entry(req.template.clone()).or_default();
        if versions.last() == Some(&steps) {
            return Err("此版本内容无变化".into());
        }
        versions.push(steps);
        let summary = format!(
            "{} v{} · 仅保存新版本，不自动覆盖已有实例",
            req.template,
            versions.len()
        );
        return Ok((copy, summary));
    }
    if !valid(&req.scope) {
        return Err("须填写独立的 scope 标识".into());
    }
    let pos = lib
        .instances
        .iter()
        .position(|i| i.pipeline == pipeline && i.job == job && i.scope == req.scope);
    let versions = lib.definitions.get(&req.template).ok_or("未找到模板")?;
    let version = req.version.unwrap_or(versions.len());
    let raw = versions
        .get(version.checked_sub(1).ok_or("版本从 1 开始")?)
        .ok_or("模板版本不存在")?;
    let mut binding = Binding {
        pipeline: pipeline.into(),
        job: job.into(),
        template: req.template.clone(),
        scope: req.scope.clone(),
        version,
        connection: req.connection,
        target: req.target,
    };
    let summary = match (req.action.as_str(), pos) {
        ("attach", None) => {
            let steps = expand(raw, &binding)?;
            if steps
                .iter()
                .any(|s| j.steps.iter().any(|local| local.id == s.id))
            {
                return Err("步骤 ID 已被占用".into());
            }
            let names = steps
                .iter()
                .map(|s| s.id.clone())
                .collect::<Vec<_>>()
                .join("、");
            j.steps.extend(steps);
            lib.instances.push(binding);
            format!("追加 {names}")
        }
        ("detach", Some(i)) if lib.instances[i].template == req.template => {
            lib.instances.remove(i);
            "解除关联，保留已展开步骤".into()
        }
        ("upgrade", Some(i)) if lib.instances[i].template == req.template => {
            let prev = &lib.instances[i];
            let base = expand(
                versions
                    .get(prev.version.saturating_sub(1))
                    .ok_or("缺少原始版本")?,
                prev,
            )?;
            if binding.connection.is_none() {
                binding.connection.clone_from(&prev.connection);
            }
            if binding.target.is_none() {
                binding.target.clone_from(&prev.target);
            }
            let mut updated = expand(raw, &binding)?;
            let offset = j
                .steps
                .iter()
                .position(|s| base.first().is_some_and(|f| s.id == f.id))
                .ok_or("实例定位失败")?;
            let range = offset..offset + base.len();
            let local = j.steps.get(range.clone()).ok_or("实例结构已变化")?;
            for (old, cur) in base.iter().zip(local) {
                if old.id != cur.id {
                    return Err("实例顺序已改变，请先核对".into());
                }
                if let Some(next) = updated.iter_mut().find(|s| s.id == old.id) {
                    let val = merge(&json!(old), &json!(cur), &json!(next), &old.id)?;
                    *next = serde_json::from_value(val).map_err(|_| "合并后步骤无效")?;
                } else {
                    return Err(format!(
                        "新版本移除了 {}，请先检查引用并手动解除关联",
                        old.id
                    ));
                }
            }
            let summary = format!(
                "v{} → v{} · {} 步 → {} 步，保留局部覆盖",
                prev.version,
                version,
                base.len(),
                updated.len()
            );
            j.steps.splice(range, updated);
            lib.instances[i] = binding;
            summary
        }
        _ => return Err("操作、作用域或模板关联不匹配".into()),
    };
    Ok((
        copy,
        format!("{pipeline}/{job} · {} · {summary}", req.scope),
    ))
}
