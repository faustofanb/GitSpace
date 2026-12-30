//! 从已经过条件、依赖和上限检查的字段构造受限参数。无 I/O。

use super::{Effective, Operation, valid_id};
use serde::Serialize;
use std::path::{Component, PathBuf};

/// 用户显式配置的本地分支候选。实际引用及 OID 仍须在写入前查证。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Branch(String);

impl Branch {
    /// 用于展示与后续参数传递，禁止插值为 shell 文本。
    pub fn name(&self) -> &str {
        &self.0
    }
}

/// 模板存放策略。固定路径只能相对工作区解析。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Placement {
    /// 仅引用。
    RefOnly,
    /// 独立常驻树。
    FixedTree(PathBuf),
    /// 主目录常驻。
    MainCheckout,
    /// 不使用模板，直接取上游。
    Upstream,
}

/// 即使引用待选也能解释预览。未填字段不等于当前分支。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Template {
    /// 物理位置或直取上游策略。
    pub placement: Placement,
    /// 模板候选引用。
    pub branch: Option<Branch>,
    /// 派生来源角色对应的候选引用。
    pub upstream: Option<Branch>,
}

/// 同步时机与方法正交。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Timing {
    /// 建树前规划。
    BeforeCreate,
    /// 只作提醒。
    NotifyOnly,
    /// 留给本次计划选择。
    PerPlan,
}

/// 同步方式。变基另需项目允许。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Method {
    /// 只允许快进。
    FastForward,
    /// 合并上游。
    Merge,
    /// 变基。
    Rebase,
}

/// 预览参数，始终不代表审批结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Sync {
    /// 决策点。
    pub when: Timing,
    /// Git 合流方式。
    pub method: Method,
}

/// 将配置中的有限值域映射到类型化参数。
fn timing(value: &str) -> Option<Timing> {
    match value {
        "before_create" => Some(Timing::BeforeCreate),
        "notify_only" => Some(Timing::NotifyOnly),
        "per_plan" => Some(Timing::PerPlan),
        _ => None,
    }
}

/// 未知方法无默认回退。
fn method(value: &str) -> Option<Method> {
    match value {
        "merge" => Some(Method::Merge),
        "ff_only" => Some(Method::FastForward),
        "rebase" => Some(Method::Rebase),
        _ => None,
    }
}

/// 拒绝绝对路径、配置穿越及危险的特殊目录。根仓须单独指定目录名。
fn fixed_path(pattern: &str, repo: &str) -> Option<PathBuf> {
    let path = pattern.replace("{repo}", repo);
    if path.contains(['{', '}', ':', '\\'])
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|p| matches!(p, "" | "." | "..") || p.eq_ignore_ascii_case(".git"))
    {
        return None;
    }
    let path = PathBuf::from(path);
    (path.components().all(|p| matches!(p, Component::Normal(_)))
        && path != std::path::Path::new(repo))
    .then_some(path)
}

/// 只接收明确的分支短名。拒绝参数、表达式和缩写引用，真实存在性由 Git 复核。
pub fn branch_name(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().any(char::is_control)
        && !name.starts_with('-')
        && !name.starts_with("refs/")
        && !matches!(name, "@" | "HEAD")
        && !name.contains("..")
        && !name.contains("@{")
        && !name.ends_with('.')
        && !name.contains([' ', '~', '^', ':', '?', '*', '[', '\\'])
        && !name
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
}

/// 校验 `checkout.default` 取值：允许 `primary`、`template` 或安全相对工作树路径。
pub fn safe_default_checkout(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 240 || trimmed.chars().any(char::is_control) {
        return false;
    }
    matches!(trimmed, "primary" | "template")
        || (!trimmed.starts_with(['/', '\\'])
            && !trimmed.contains(['\\', ':'])
            && trimmed
                .split('/')
                .all(|seg| !seg.is_empty() && seg != "." && seg != ".." && seg != ".git"))
}

/// 校验 `git.generated_files` 单项模式：安全相对路径或 glob（禁绝对路径、禁 `..`、禁控制字符）。
pub fn safe_generated_pattern(pattern: &str) -> bool {
    let trimmed = pattern.trim();
    if trimmed.is_empty()
        || trimmed.len() > 240
        || trimmed.chars().any(char::is_control)
        || trimmed.starts_with(['/', '\\'])
        || trimmed.contains(['\\', ':'])
    {
        return false;
    }
    trimmed.split('/').all(|seg| {
        !seg.is_empty() && seg != "." && seg != ".." && !seg.eq_ignore_ascii_case(".git")
    })
}

/// 判断单段 glob（仅支持 `*` 与 `?`）是否匹配文本。
fn match_segment_glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// 按路径段递归匹配（支持 `**` 跨目录通配、`*` 单段通配与 `?` 单字符通配）。
fn match_path_segments(pat: &[&str], path: &[&str]) -> bool {
    if pat.is_empty() {
        return path.is_empty();
    }
    if pat[0] == "**" {
        return match_path_segments(&pat[1..], path)
            || (!path.is_empty() && match_path_segments(pat, &path[1..]));
    }
    if path.is_empty() {
        return false;
    }
    match_segment_glob(pat[0], path[0]) && match_path_segments(&pat[1..], &path[1..])
}

/// 判断仓库相对路径是否命中 `git.generated_files` 任一模式（统一 `/` 分隔并忽略前导 `./`）。
pub fn matches_generated_file(rel_path: &str, patterns: &[String]) -> bool {
    let normalized = rel_path.replace('\\', "/");
    let clean = normalized.trim_start_matches("./").trim_start_matches('/');
    if clean.is_empty() {
        return false;
    }
    let path_segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    if path_segs.is_empty() {
        return false;
    }
    patterns.iter().any(|raw| {
        let pat_clean = raw.trim().replace('\\', "/");
        let pat_clean = pat_clean.trim_start_matches("./").trim_start_matches('/');
        if pat_clean.is_empty() {
            return false;
        }
        let pat_segs: Vec<&str> = pat_clean.split('/').filter(|s| !s.is_empty()).collect();
        match_path_segments(&pat_segs, &path_segs)
    })
}

/// 通过统一四级层解析规则求值单个字段（含预设包、全局、预设、工作区、仓库与可选需求层，支持 `Override::Use(provider_id)`）。
fn resolve_policy_field_values(
    policy: &super::Policy,
    global: Option<&crate::discovery::Layer>,
    repo: &str,
    field: &str,
) -> Option<Vec<String>> {
    let defaults = super::defaults::providers();
    let patch = super::defaults::patch(policy.pack);
    let layers = [
        ("预设包", Some(&patch)),
        ("全局", global),
        ("预设", Some(&policy.preset)),
        ("工作区", Some(&policy.workspace)),
        ("仓库", policy.repositories.get(repo)),
    ];
    let res = crate::discovery::resolve_field(
        field,
        &defaults,
        &policy.providers,
        &std::collections::BTreeSet::new(),
        &layers,
    );
    if res.disabled || res.conflict.is_some() || res.values.is_empty() {
        None
    } else {
        Some(res.values)
    }
}

/// 读取指定仓库在当前策略下生效的 `template.path` 覆写路径并展开 `{repo}` 占位符（兼容无全局层调用）。
pub fn resolved_template_path(policy: &super::Policy, repo: &str) -> Option<String> {
    resolved_template_path_with_global(policy, None, repo)
}

/// 读取指定仓库在含全局默认层在内的策略下生效的 `template.path` 覆写路径并展开 `{repo}` 占位符。
pub fn resolved_template_path_with_global(
    policy: &super::Policy,
    global: Option<&crate::discovery::Layer>,
    repo: &str,
) -> Option<String> {
    resolve_policy_field_values(policy, global, repo, "template.path")
        .and_then(|vs| vs.into_iter().next())
        .map(|p| p.replace("{repo}", repo))
}

/// 读取指定仓库在当前策略下生效的 `checkout.default`（禁用、冲突或未配置返回 `None`）。
pub fn resolved_default_checkout(policy: &super::Policy, repo: &str) -> Option<String> {
    resolved_default_checkout_with_global(policy, None, repo)
}

/// 读取指定仓库在含全局默认层在内的策略下生效的 `checkout.default`（禁用、冲突或未配置返回 `None`）。
pub fn resolved_default_checkout_with_global(
    policy: &super::Policy,
    global: Option<&crate::discovery::Layer>,
    repo: &str,
) -> Option<String> {
    resolve_policy_field_values(policy, global, repo, "checkout.default")
        .filter(|vs| vs.len() == 1)
        .and_then(|vs| vs.into_iter().next())
        .filter(|v| safe_default_checkout(v))
        .map(|v| v.trim().to_owned())
}

/// 读取指定仓库在当前策略下生效的 `git.generated_files` 列表（已处理仓级覆盖、清空与禁用）。
pub fn resolved_generated_files(policy: &super::Policy, repo: &str) -> Vec<String> {
    resolved_generated_files_with_global(policy, None, repo)
}

/// 读取指定仓库在含全局默认层在内的策略下生效的 `git.generated_files` 列表。
pub fn resolved_generated_files_with_global(
    policy: &super::Policy,
    global: Option<&crate::discovery::Layer>,
    repo: &str,
) -> Vec<String> {
    resolve_policy_field_values(policy, global, repo, "git.generated_files")
        .unwrap_or_default()
        .into_iter()
        .filter(|v| safe_generated_pattern(v))
        .map(|v| v.trim().to_owned())
        .collect()
}

impl Effective {
    /// 提取当前生效策略中的运维命令校验策略（禁用、冲突或未配置时回退默认 `Strict`）。
    pub fn command_policy(&self) -> crate::jobs::CommandPolicy {
        self.fields
            .get("ops.command_policy")
            .filter(|r| !r.disabled && r.conflict.is_none() && r.values.len() == 1)
            .and_then(|r| r.values.first())
            .and_then(|v| crate::jobs::CommandPolicy::parse(v))
            .unwrap_or_default()
    }

    /// 提取当前生效策略中声明且合法的额外允许可执行文件名（不包含冲突或禁用层）。
    pub fn extra_allowed_executables(&self) -> Vec<String> {
        let cmd_policy = self.command_policy();
        self.fields
            .get("ops.allowed_executables")
            .filter(|r| !r.disabled && r.conflict.is_none())
            .map(|r| {
                r.values
                    .iter()
                    .filter(|v| crate::jobs::is_safe_executable_name_for_policy(v, cmd_policy))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 按字段校验基数和值域。失败保留用户原值，并给出明确中文阻因。
    pub(super) fn validate_values(&mut self, repo: &str) {
        // 先校验 `ops.command_policy`，再按生效策略校验 `ops.allowed_executables`，确保后续命令校验口径一致。
        let mut cmd_policy = crate::jobs::CommandPolicy::Strict;
        if let Some(r) = self.fields.get_mut("ops.command_policy")
            && r.conflict.is_none()
            && !r.disabled
            && !r.values.is_empty()
        {
            if r.values.len() != 1 {
                r.conflict = Some(
                    "ops.command_policy · 只能设置单个值（strict / dev / unrestricted）".into(),
                );
            } else if let Some(parsed) = r
                .values
                .first()
                .and_then(|v| crate::jobs::CommandPolicy::parse(v))
            {
                cmd_policy = parsed;
            } else {
                let bad = r.values.first().map(String::as_str).unwrap_or_default();
                r.conflict = Some(format!(
                    "ops.command_policy · 取值「{bad}」无效，仅支持 strict / dev / unrestricted"
                ));
            }
        }
        let extra_allowed: Vec<String> = self
            .fields
            .get("ops.allowed_executables")
            .filter(|r| !r.disabled && r.conflict.is_none())
            .map(|r| {
                r.values
                    .iter()
                    .filter(|v| {
                        !v.is_empty()
                            && !v.chars().any(char::is_control)
                            && crate::jobs::is_safe_executable_name_for_policy(v, cmd_policy)
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for (key, r) in &mut self.fields {
            if r.conflict.is_some()
                || matches!(
                    key.as_str(),
                    "permissions" | "git.actions" | "ops.command_policy"
                )
            {
                continue;
            }
            if r.values.is_empty() {
                continue;
            }
            if key == "mcp.tools" && r.values.iter().any(|t| t == "codegraph") {
                r.values.retain(|t| t != "codegraph");
                r.trace.push("已忽略停用工具 · codegraph".into());
            }
            let Some(value) = r.values.first() else {
                continue;
            };
            let check = (|| -> Result<(), String> {
                if !r
                    .values
                    .iter()
                    .all(|v| !v.is_empty() && !v.chars().any(char::is_control))
                {
                    return Err("参数不能为空或包含控制字符".into());
                }
                let allow_multi = matches!(
                    key.as_str(),
                    "installer"
                        | "init.command"
                        | "init.copy"
                        | "init.link"
                        | "delivery.requires"
                        | "delivery.targets"
                        | "delivery.tests"
                        | "delivery.private"
                        | "mcp.tools"
                        | "workflow.skip"
                        | "git.generated_files"
                        | "cicd.build"
                        | "cicd.extra_build"
                        | "cicd.deploy"
                        | "cicd.deploy_cmd"
                        | "cicd.precheck"
                        | "open.apps"
                        | "ops.allowed_executables"
                ) || key.starts_with("job.")
                    || key.starts_with("needs.")
                    || key.starts_with("pipeline.")
                    || key.starts_with("service.")
                    || key.starts_with("terminal.")
                    || key.starts_with("port.")
                    || key.starts_with("probe.")
                    || key.starts_with("endpoint.");
                if !allow_multi && r.values.len() != 1 {
                    return Err(format!("只能设置单个值，当前为 {} 项", r.values.len()));
                }
                match key.as_str() {
                    _ if key.starts_with("job.") => {
                        if key == "job.install" {
                            return Err("job.install 为保留字段，请改用 installer 配置".into());
                        }
                        if crate::jobs::Kind::parse(value).is_none() {
                            return Err(format!(
                                "任务类别「{value}」无效，仅支持 compile / check / test / package"
                            ));
                        }
                        crate::jobs::validate_command_with_policy(
                            &r.values[1..],
                            cmd_policy,
                            &extra_allowed,
                        )
                    }
                    _ if key.starts_with("needs.") => {
                        if key == "needs.install" {
                            return Err("needs.install 为保留字段，不能自定义安装依赖".into());
                        }
                        for dep in &r.values {
                            let ok = dep.split_once("::").map_or_else(
                                || valid_id(dep),
                                |(repo, id)| !repo.is_empty() && valid_id(id),
                            );
                            if !ok {
                                return Err(format!("依赖标识「{dep}」格式无效"));
                            }
                        }
                        Ok(())
                    }
                    _ if key.starts_with("service.") || key.starts_with("terminal.") => {
                        crate::jobs::validate_command_with_policy(
                            &r.values,
                            cmd_policy,
                            &extra_allowed,
                        )
                    }
                    _ if key.starts_with("port.") => {
                        if r.values.len() == 1
                            && (value == "auto" || value.parse::<u16>().is_ok_and(|v| v >= 1024))
                        {
                            Ok(())
                        } else {
                            Err(format!(
                                "端口「{}」无效，须为 auto 或 1024–65535 的单个整数",
                                r.values.join(" ")
                            ))
                        }
                    }
                    _ if key.starts_with("probe.") => {
                        if r.values.len() == 1 && crate::services::probe(value) {
                            Ok(())
                        } else {
                            Err(format!(
                                "探针「{}」无效，仅支持 tcp 或 http:/路径",
                                r.values.join(" ")
                            ))
                        }
                    }
                    _ if key.starts_with("endpoint.") => {
                        for s in &r.values {
                            if crate::services::endpoint(s).is_none() {
                                return Err(format!("端点「{s}」无效，须形如 API_URL=任务名"));
                            }
                        }
                        Ok(())
                    }
                    _ if key.starts_with("pipeline.") => {
                        if crate::remote::valid(&r.values) {
                            Ok(())
                        } else {
                            Err("流水线适配器参数无效，须为 <程序> <项目> <流水线> <read|trigger>".into())
                        }
                    }
                    "delivery.requires" => {
                        for v in &r.values {
                            let ok = v.split_once('.').is_some_and(|(layer, id)| {
                                matches!(
                                    layer,
                                    "job" | "pipeline" | "artifact" | "deployment" | "health"
                                ) && valid_id(id)
                            });
                            if !ok {
                                return Err(format!(
                                    "交付要求「{v}」无效，须形如 job/pipeline/artifact/deployment/health.<标识>"
                                ));
                            }
                        }
                        Ok(())
                    }
                    "delivery.targets" => {
                        for s in &r.values {
                            if !branch_name(s) {
                                return Err(format!("目标分支名「{s}」格式无效"));
                            }
                        }
                        let uniq = r
                            .values
                            .iter()
                            .collect::<std::collections::BTreeSet<_>>()
                            .len();
                        if uniq != r.values.len() {
                            return Err("目标分支列表存在重复项".into());
                        }
                        Ok(())
                    }
                    "delivery.tests" | "delivery.private" => {
                        for s in &r.values {
                            if s.len() > 180 || s.contains(['/', '\\']) {
                                return Err(format!(
                                    "匹配项「{s}」须为单段名称且不超过 180 字节"
                                ));
                            }
                        }
                        Ok(())
                    }
                    "delivery.business" => {
                        if value.contains("{summary}") && value.len() <= 240 {
                            Ok(())
                        } else {
                            Err("提交模板须包含 {summary} 且不超过 240 字节".into())
                        }
                    }
                    "delivery.test_body" => {
                        if !value.trim().is_empty() && value.len() <= 120 {
                            Ok(())
                        } else {
                            Err("测试提交标识不能为空且不超过 120 字节".into())
                        }
                    }
                    "delivery.validation" => {
                        if matches!(value.as_str(), "human" | "tests" | "both") {
                            Ok(())
                        } else {
                            Err(format!(
                                "取值「{value}」无效，仅支持 human / tests / both"
                            ))
                        }
                    }
                    "delivery.cleanup" => {
                        if matches!(value.as_str(), "retain" | "remove" | "retain_or_remove") {
                            Ok(())
                        } else {
                            Err(format!(
                                "取值「{value}」无效，仅支持 retain / remove / retain_or_remove"
                            ))
                        }
                    }
                    "delivery.commit" => {
                        if value == "human" {
                            Ok(())
                        } else {
                            Err(format!("取值「{value}」无效，仅支持 human"))
                        }
                    }
                    "sync.when" => timing(value).map(|_| ()).ok_or_else(|| {
                        format!(
                            "取值「{value}」无效，仅支持 before_create / notify_only / per_plan"
                        )
                    }),
                    "review.snapshot_bytes" => {
                        if value.parse::<usize>().is_ok_and(|n| n <= 1024 * 1024) {
                            Ok(())
                        } else {
                            Err("须为 0–1048576 之间的字节数".into())
                        }
                    }
                    "mcp.audit_days" => {
                        if value.parse::<u16>().is_ok_and(|n| (1..=365).contains(&n)) {
                            Ok(())
                        } else {
                            Err("须为 1–365 之间的天数".into())
                        }
                    }
                    "mcp.timeout_minutes" => {
                        if value.parse::<u16>().is_ok_and(|n| (5..=480).contains(&n)) {
                            Ok(())
                        } else {
                            Err("须为 5–480 之间的分钟数".into())
                        }
                    }
                    "mcp.tools" => {
                        for t in &r.values {
                            if !matches!(
                                t.as_str(),
                                "request"
                                    | "policy"
                                    | "review"
                                    | "diff"
                                    | "reply"
                                    | "propose"
                                    | "proposal_status"
                                    | "cancel"
                            ) {
                                return Err(format!("未知 MCP 工具「{t}」"));
                            }
                        }
                        Ok(())
                    }
                    "mcp.prompt" => {
                        if value.len() <= 2048 {
                            Ok(())
                        } else {
                            Err("协作提示词不能超过 2048 字节".into())
                        }
                    }
                    "workflow.mode" => {
                        if matches!(value.as_str(), "standard" | "lite" | "strict") {
                            Ok(())
                        } else {
                            Err(format!(
                                "取值「{value}」无效，仅支持 standard / lite / strict"
                            ))
                        }
                    }
                    "workflow.require_manual_project_approval"
                    | "ops.require_command_activation" => {
                        if matches!(value.as_str(), "true" | "false") {
                            Ok(())
                        } else {
                            Err(format!("取值「{value}」无效，仅支持 true / false"))
                        }
                    }
                    "workflow.skip" => {
                        for s in &r.values {
                            if !valid_id(s) {
                                return Err(format!("步骤标识「{s}」无效"));
                            }
                        }
                        Ok(())
                    }
                    _ if key.starts_with("branch.pattern.") => {
                        if !value.is_empty() && value.len() <= 160 {
                            Ok(())
                        } else {
                            Err("分支规则须非空且不超过 160 字节".into())
                        }
                    }
                    "sync.method" => method(value).map(|_| ()).ok_or_else(|| {
                        format!("取值「{value}」无效，仅支持 merge / ff_only / rebase")
                    }),
                    "template.path" => fixed_path(value, repo).map(|_| ()).ok_or_else(|| {
                        format!("固定模板路径「{value}」无效（须为工作区内相对路径，不能与仓目录相同或包含 ..）")
                    }),
                    "checkout.default" => {
                        if safe_default_checkout(value) {
                            Ok(())
                        } else {
                            Err(format!(
                                "默认检出「{value}」无效（仅支持 primary / template 或安全相对路径）"
                            ))
                        }
                    }
                    "git.generated_files" => {
                        for p in &r.values {
                            if !safe_generated_pattern(p) {
                                return Err(format!(
                                    "生成文件模式「{p}」无效（须为安全相对路径或 glob）"
                                ));
                            }
                        }
                        Ok(())
                    }
                    "template.placement" => {
                        if matches!(
                            value.as_str(),
                            "ref_only" | "main_checkout" | "fixed_tree" | "upstream"
                        ) {
                            Ok(())
                        } else {
                            Err(format!(
                                "取值「{value}」无效，仅支持 ref_only / main_checkout / fixed_tree / upstream"
                            ))
                        }
                    }
                    "installer" | "init.command" => {
                        if valid_id(value) && !value.starts_with(['.', '-']) {
                            Ok(())
                        } else {
                            Err(format!("可执行程序名「{value}」无效"))
                        }
                    }
                    "init.copy" | "init.link" => {
                        for s in &r.values {
                            if !crate::trees::safe_relative(s) {
                                return Err(format!("相对路径「{s}」不安全或包含穿越段"));
                            }
                        }
                        Ok(())
                    }
                    "task.path" | "task.branch" => crate::trees::pattern(key, value),
                    "task.slug_style" => {
                        if matches!(value.as_str(), "doc_slug" | "zh_short" | "ascii") {
                            Ok(())
                        } else {
                            Err(format!(
                                "取值「{value}」无效，仅支持 doc_slug / zh_short / ascii"
                            ))
                        }
                    }
                    "task.slug_max_chars" => {
                        if value.parse::<usize>().is_ok_and(|n| (4..=32).contains(&n)) {
                            Ok(())
                        } else {
                            Err("须为 4–32 之间的字符数".into())
                        }
                    }
                    "cicd.build" | "cicd.extra_build" | "cicd.deploy" | "cicd.deploy_cmd"
                    | "cicd.precheck" => crate::jobs::validate_command_with_policy(
                        &r.values,
                        cmd_policy,
                        &extra_allowed,
                    ),
                    "cicd.artifact" | "cicd.extra_artifact" => {
                        if crate::trees::safe_relative(value) {
                            Ok(())
                        } else {
                            Err(format!("产物路径「{value}」须为安全的相对路径"))
                        }
                    }
                    "cicd.extra_requires_primary" | "worktree.auto_sync_init_files" => {
                        if matches!(value.as_str(), "true" | "false" | "0" | "1") {
                            Ok(())
                        } else {
                            Err(format!("取值「{value}」无效，仅支持 true / false / 0 / 1"))
                        }
                    }
                    "cicd.target" | "delivery.environment" => {
                        if valid_id(value) {
                            Ok(())
                        } else {
                            Err(format!("标识「{value}」只能包含字母、数字、-、_、."))
                        }
                    }
                    "cicd.workers" => {
                        if value.parse::<usize>().is_ok_and(|w| (1..=16).contains(&w)) {
                            Ok(())
                        } else {
                            Err("须为 1–16 之间的整数".into())
                        }
                    }
                    "cicd.node_heap_mb" => {
                        if value
                            .parse::<usize>()
                            .is_ok_and(|h| (256..=16384).contains(&h))
                        {
                            Ok(())
                        } else {
                            Err("须为 256–16384 之间的 MB 数值".into())
                        }
                    }
                    "cicd.remote_dir" | "cicd.key" => {
                        if !value.is_empty() && value.len() <= 260 {
                            Ok(())
                        } else {
                            Err("路径须非空且不超过 260 字节".into())
                        }
                    }
                    "cicd.host" | "cicd.user" | "open.editor" | "open.terminal" => {
                        if !value.is_empty() && value.len() <= 160 {
                            Ok(())
                        } else {
                            Err("取值须非空且不超过 160 字节".into())
                        }
                    }
                    "cicd.port" => {
                        if value.parse::<u16>().is_ok_and(|p| p > 0) {
                            Ok(())
                        } else {
                            Err("端口须为 1–65535 的整数".into())
                        }
                    }
                    "ops.allowed_executables" => {
                        for v in &r.values {
                            if !crate::jobs::is_safe_executable_name_for_policy(v, cmd_policy) {
                                return Err(format!(
                                    "「{v}」在当前命令策略（{}）下不可放行，可切换 ops.command_policy 为 dev / unrestricted",
                                    cmd_policy.label()
                                ));
                            }
                        }
                        Ok(())
                    }
                    "open.apps" => {
                        for v in &r.values {
                            if v.is_empty() || v.len() > 260 {
                                return Err("应用配置须非空且不超过 260 字节".into());
                            }
                        }
                        Ok(())
                    }
                    _ if key.starts_with("role.") => {
                        if branch_name(value) {
                            Ok(())
                        } else {
                            Err(format!("分支名「{value}」不符合 Git 分支命名规范"))
                        }
                    }
                    _ => {
                        if valid_id(value) {
                            Ok(())
                        } else {
                            Err(format!("标识「{value}」只能包含字母、数字、-、_、."))
                        }
                    }
                }
            })();
            if let Err(reason) = check {
                r.conflict = Some(format!("{key} · {reason}"));
            }
        }
    }

    /// 策略可以包含待选项。禁止把空引用或未知路径解释为当前分支或工作目录。
    pub(super) fn parameters(&mut self, repo: &str) {
        if self.value("installer").is_some() {
            if self.allowed.contains(&Operation::Install) {
                self.installer = Some(self.fields["installer"].values.clone());
            } else {
                self.pending.push("安装被权限上限阻止".into());
            }
        }
        let Some(kind) = self.value("template.placement") else {
            return;
        };
        let placement = match kind {
            "ref_only" => Placement::RefOnly,
            "upstream" => Placement::Upstream,
            "main_checkout" => Placement::MainCheckout,
            "fixed_tree" => {
                let Some(path) = self
                    .value("template.path")
                    .and_then(|p| fixed_path(p, repo))
                else {
                    self.pending.push("待指定固定树的工作区内相对路径".into());
                    return;
                };
                Placement::FixedTree(path)
            }
            _ => return,
        };
        if matches!(placement, Placement::FixedTree(_) | Placement::MainCheckout)
            && !self.allowed.contains(&Operation::Mount)
        {
            self.pending.push("挂载被权限上限阻止".into());
            return;
        }
        let direct = placement == Placement::Upstream;
        let role = if direct {
            "upstream"
        } else {
            let Some(source) = self.value("base.template") else {
                self.pending
                    .push("模板基线不可用，请核对 base.template".into());
                return;
            };
            source
        };
        let source_id = format!("role.{role}");
        // 未指定的引用允许继续预览策略。明确禁用或冲突的引用不能进入依赖计划。
        let blocked = |key: &str| {
            self.fields
                .get(key)
                .is_some_and(|r| r.disabled || r.conflict.is_some())
        };
        if blocked(&source_id) || (!direct && blocked("role.template")) {
            self.pending
                .push("分支角色已禁用或有冲突，挂载与同步暂停".into());
            return;
        }
        let upstream = self.value(&source_id).map(|s| Branch(s.into()));
        let branch = if direct {
            None
        } else {
            self.value("role.template").map(|s| Branch(s.into()))
        };
        if upstream.is_none() {
            self.pending.push(format!("待选择上游引用 · role.{role}"));
        }
        if !direct && branch.is_none() {
            self.pending.push("待选择模板引用 · role.template".into());
        }
        let same = upstream.is_some() && upstream == branch;
        self.template = Some(Template {
            placement,
            branch,
            upstream,
        });
        if direct || same {
            self.pending.push(
                if direct {
                    "直取上游，跳过模板同步"
                } else {
                    "同分支基线，跳过自合并"
                }
                .into(),
            );
            return;
        }
        if let (Some(when), Some(method)) = (
            self.value("sync.when").and_then(timing),
            self.value("sync.method").and_then(method),
        ) {
            if !self.allowed.contains(&Operation::Sync)
                || (method == Method::Rebase && !self.allowed.contains(&Operation::Rebase))
            {
                self.pending.push("同步方式受权限上限限制".into());
            } else {
                self.sync = Some(Sync { when, method });
            }
        }
    }
}

/// 提取某字段在溯源链中的最新来源层名称。
fn latest_origin(trace: &[String]) -> String {
    trace
        .iter()
        .rev()
        .find_map(|line| {
            let prefix = line.split(" · ").next()?.trim();
            matches!(
                prefix,
                "工作区" | "预设" | "全局" | "预设包" | "需求" | "仓库"
            )
            .then_some(prefix.to_owned())
        })
        .unwrap_or_else(|| "默认".into())
}

/// 需求默认工作流模式（`workflow.mode`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkflowMode {
    /// 轻量优先（默认）：新需求默认以轻量跟踪创建，由 AI 或人工按工作量决定是否升级为受管研发。
    #[default]
    Lite,
    /// 标准受管：常规研发需求默认走受管立项。
    Standard,
    /// 严格受管：强制默认走受管研发立项与全量门禁。
    Strict,
}

impl WorkflowMode {
    /// 从策略字符串解析工作流模式（忽略首尾空白与大小写）。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "lite" => Some(Self::Lite),
            "standard" => Some(Self::Standard),
            "strict" => Some(Self::Strict),
            _ => None,
        }
    }

    /// 返回稳定策略枚举键。
    pub fn key(self) -> &'static str {
        match self {
            Self::Lite => "lite",
            Self::Standard => "standard",
            Self::Strict => "strict",
        }
    }

    /// 返回面向桌面端与 MCP 的中文展示标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Lite => "轻量优先",
            Self::Standard => "标准受管",
            Self::Strict => "严格受管",
        }
    }

    /// 未显式指定工作流与分工仓时是否默认创建轻量需求。
    pub fn defaults_to_lightweight(self) -> bool {
        matches!(self, Self::Lite)
    }
}

/// 从生效策略解析默认需求工作流模式（`workflow.mode`）及来源标签（缺省为 `Lite`，冲突时失败闭合）。
pub fn workflow_mode_from_effective(
    effective: &Effective,
) -> Result<(WorkflowMode, String), String> {
    let Some(field) = effective.fields.get("workflow.mode") else {
        return Ok((WorkflowMode::Lite, "默认".into()));
    };
    if let Some(conflict) = &field.conflict {
        return Err(conflict.clone());
    }
    let mode = if field.disabled {
        WorkflowMode::Lite
    } else {
        match field.values.first().map(String::as_str) {
            None => WorkflowMode::Lite,
            Some(raw) => {
                WorkflowMode::parse(raw).ok_or_else(|| format!("workflow.mode 取值无效 · {raw}"))?
            }
        }
    };
    Ok((mode, latest_origin(&field.trace)))
}

/// 从生效策略解析「需求立项必须人工审核」及生效来源标签（冲突时失败闭合，缺省为 `false`）。
pub fn require_manual_project_approval(effective: &Effective) -> Result<(bool, String), String> {
    let Some(field) = effective
        .fields
        .get("workflow.require_manual_project_approval")
    else {
        return Ok((false, "默认".into()));
    };
    if let Some(conflict) = &field.conflict {
        return Err(conflict.clone());
    }
    let enabled = if field.disabled {
        false
    } else {
        match field.values.first().map(String::as_str) {
            None | Some("false") => false,
            Some("true") => true,
            Some(other) => {
                return Err(format!(
                    "workflow.require_manual_project_approval 取值无效 · {other}"
                ));
            }
        }
    };
    Ok((enabled, latest_origin(&field.trace)))
}

/// 从生效策略解析运维命令校验策略（`ops.command_policy`）及来源标签（缺省为 `Strict`）。
pub fn ops_command_policy_from_effective(
    effective: &Effective,
) -> Result<(crate::jobs::CommandPolicy, String), String> {
    let Some(field) = effective.fields.get("ops.command_policy") else {
        return Ok((crate::jobs::CommandPolicy::Strict, "默认".into()));
    };
    if let Some(conflict) = &field.conflict {
        return Err(conflict.clone());
    }
    let policy = if field.disabled {
        crate::jobs::CommandPolicy::Strict
    } else {
        match field.values.first().map(String::as_str) {
            None => crate::jobs::CommandPolicy::Strict,
            Some(raw) => crate::jobs::CommandPolicy::parse(raw)
                .ok_or_else(|| format!("ops.command_policy 取值无效 · {raw}"))?,
        }
    };
    Ok((policy, latest_origin(&field.trace)))
}

/// 从生效策略解析「MCP 新增命令须先在桌面端激活策略」（`ops.require_command_activation`）及来源标签（缺省为 `true`）。
pub fn require_ops_command_activation(effective: &Effective) -> Result<(bool, String), String> {
    let Some(field) = effective.fields.get("ops.require_command_activation") else {
        return Ok((true, "默认".into()));
    };
    if let Some(conflict) = &field.conflict {
        return Err(conflict.clone());
    }
    let required = if field.disabled {
        false
    } else {
        match field.values.first().map(String::as_str) {
            None | Some("true") => true,
            Some("false") => false,
            Some(other) => {
                return Err(format!("ops.require_command_activation 取值无效 · {other}"));
            }
        }
    };
    Ok((required, latest_origin(&field.trace)))
}
