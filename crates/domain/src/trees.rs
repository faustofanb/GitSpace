//! 任务树的物理归属、命名与基线决策。路径和分支始终按本轮已确认的分工派生。

use crate::{
    CheckoutIdentity, DirectoryIdentity, Head,
    documents::DocKey,
    history::{History, Oid},
    policy::{Effective, Method, Operation, Placement, Timing, branch_name},
};
use icu_normalizer::ComposingNormalizer;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// 同一业务编号重新建项、重开或切换工作区时互不复用。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    /// 本区主记录。
    pub key: DocKey,
    /// 当前立项凭据。
    pub opened: Uuid,
    /// 实际轮次。
    pub round: u64,
    /// 原始已登记主检出。
    pub primary: CheckoutIdentity,
}

/// 创建成功后才能写入的映射。模板归属仓，业务树另有需求轮次。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// 未附带需求的绑定仅表示受管固定模板。
    pub owner: Option<Task>,
    /// 受管检出。
    pub checkout: CheckoutIdentity,
    /// 工作目录文件号和出生时间。
    pub location: DirectoryIdentity,
    /// 分离的管理目录身份。
    pub control: DirectoryIdentity,
    /// 唯一预期分支。
    pub branch: String,
    /// 建树时实际基线。
    pub base: Oid,
    /// 建树的确认操作。
    pub receipt: Uuid,
    /// 是否由人工显式复核认领的既有观测工作树（允许保留原核实路径与分支）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub claimed: bool,
}

/// 只用于冲突判定。磁盘访问始终使用原始名称。
pub fn folded(s: &str) -> String {
    ComposingNormalizer::new_nfc()
        .normalize(&s.to_lowercase())
        .into_owned()
}

/// 白名单是明确的相对文件名，拒绝控制目录、路径别名和通配语义。
pub fn safe_relative(s: &str) -> bool {
    !s.contains([':', '\\', '{', '}', '*', '?', '[', ']'])
        && !s.chars().any(char::is_control)
        && s.len() <= 1024
        && s.split('/').all(|v| {
            !v.is_empty()
                && !v.ends_with(['.', ' '])
                && v.len() <= 240
                && !v.eq_ignore_ascii_case(".git")
        })
}

/// 需求简述 `{slug}` 的策略约束。默认沿用需求简称，显式选 `zh_short` 时强制要求简短中文。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlugStyle {
    /// 沿用需求简称或从标题推导，不强制字符集。
    DocSlug,
    /// 强制使用简短中文概述；即使手填纯英文或超长也直接拒绝并要求调用方重新生成。
    ZhShort,
    /// 强制使用纯 ASCII 英文短标识。
    Ascii,
}

impl SlugStyle {
    /// 解析策略字段值。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "doc_slug" => Some(Self::DocSlug),
            "zh_short" => Some(Self::ZhShort),
            "ascii" => Some(Self::Ascii),
            _ => None,
        }
    }

    /// 返回策略标准键名。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DocSlug => "doc_slug",
            Self::ZhShort => "zh_short",
            Self::Ascii => "ascii",
        }
    }
}

/// 判断文本是否包含 CJK 汉字（基础区、扩展 A 与兼容汉字区）。
pub fn has_cjk(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF))
}

/// 清洗为可用于目录与分支的简述片段（保留字母、数字、汉字、`-` 与 `_`，去除首尾分隔符）。
fn clean_slug(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        .collect::<String>()
        .trim_matches(['-', '_'])
        .to_owned()
}

/// 优先在自然停顿符号处截取符合字数上限（且可选要求含中文）的首个分句，否则截断前 `max_chars` 字。
fn shorten_slug(raw: &str, max_chars: usize, require_cjk: bool) -> String {
    for part in raw
        .trim()
        .split(['，', '、', '；', '：', '（', '(', '—', '－', '/', '|'])
    {
        let seg = clean_slug(part);
        let len = seg.chars().count();
        if (4..=max_chars).contains(&len) && (!require_cjk || has_cjk(&seg)) {
            return seg;
        }
    }
    clean_slug(raw).chars().take(max_chars).collect()
}

/// 从生效策略中读取 `task.slug_style` 与 `task.slug_max_chars`；冲突项直接阻断。
pub fn slug_policy(policy: &Effective) -> Result<(SlugStyle, usize), String> {
    let style = match policy.fields.get("task.slug_style") {
        Some(f) if f.conflict.is_some() => {
            return Err("task.slug_style 配置冲突，请先核对来源".into());
        }
        Some(f) if !f.disabled => match f.values.first().map(String::as_str) {
            Some(v) => {
                SlugStyle::parse(v).ok_or_else(|| format!("task.slug_style 取值无效：{v}"))?
            }
            None => SlugStyle::DocSlug,
        },
        _ => SlugStyle::DocSlug,
    };
    let max_chars = match policy.fields.get("task.slug_max_chars") {
        Some(f) if f.conflict.is_some() => {
            return Err("task.slug_max_chars 配置冲突，请先核对来源".into());
        }
        Some(f) if !f.disabled => match f.values.first().map(String::as_str) {
            Some(v) => v
                .parse::<usize>()
                .ok()
                .filter(|n| (4..=32).contains(n))
                .ok_or_else(|| format!("task.slug_max_chars 取值无效：{v}（允许 4..=32）"))?,
            None => 12,
        },
        _ => 12,
    };
    Ok((style, max_chars))
}

/// 按策略校验或推导需求简述 `{slug}`。
/// 当 `style == SlugStyle::ZhShort` 时严格执行：手填纯英文或超长也会直接报错，要求调用方重新生成简短中文。
pub fn resolve_slug(
    explicit: Option<&str>,
    doc_slug: Option<&str>,
    doc_title: Option<&str>,
    style: SlugStyle,
    max_chars: usize,
) -> Result<String, String> {
    let explicit = explicit.map(str::trim).filter(|s| !s.is_empty());
    match style {
        SlugStyle::ZhShort => {
            if let Some(raw) = explicit {
                let cleaned = clean_slug(raw);
                if cleaned.is_empty() || !has_cjk(&cleaned) {
                    return Err(format!(
                        "当前策略要求使用简短中文需求概述（task.slug_style=zh_short，上限 {max_chars} 字），传入的 slug \"{raw}\" 不含中文；请调用方重新生成不超过 {max_chars} 字的简短中文需求概述后重试"
                    ));
                }
                let len = cleaned.chars().count();
                if len > max_chars {
                    return Err(format!(
                        "当前策略要求简短中文需求概述不超过 {max_chars} 字（task.slug_style=zh_short），传入的 slug \"{cleaned}\" 共 {len} 字；请调用方重新生成更简短的中文需求概述后重试"
                    ));
                }
                return Ok(cleaned);
            }
            if let Some(ds) = doc_slug.map(str::trim).filter(|s| !s.is_empty()) {
                let cleaned = clean_slug(ds);
                if has_cjk(&cleaned) && cleaned.chars().count() <= max_chars {
                    return Ok(cleaned);
                }
                let shortened = shorten_slug(ds, max_chars, true);
                if !shortened.is_empty() && has_cjk(&shortened) {
                    return Ok(shortened);
                }
            }
            if let Some(dt) = doc_title.map(str::trim).filter(|s| !s.is_empty()) {
                let shortened = shorten_slug(dt, max_chars, true);
                if !shortened.is_empty() && has_cjk(&shortened) {
                    return Ok(shortened);
                }
            }
            Err(format!(
                "当前策略要求使用简短中文需求概述（task.slug_style=zh_short，上限 {max_chars} 字），需求标题与简称均不含中文；请调用方生成并传入不超过 {max_chars} 字的简短中文 slug 后重试"
            ))
        }
        SlugStyle::Ascii => {
            if let Some(raw) = explicit {
                let cleaned = clean_slug(raw);
                if cleaned.is_empty() || !cleaned.is_ascii() {
                    return Err(format!(
                        "当前策略要求使用纯 ASCII 英文短标识（task.slug_style=ascii，上限 {max_chars} 字），传入的 slug \"{raw}\" 无效；请调用方重新生成纯英文短标识后重试"
                    ));
                }
                let len = cleaned.chars().count();
                if len > max_chars {
                    return Err(format!(
                        "当前策略要求英文短标识不超过 {max_chars} 字（task.slug_style=ascii），传入的 slug \"{cleaned}\" 共 {len} 字；请调用方缩短后重试"
                    ));
                }
                return Ok(cleaned);
            }
            for src in [doc_slug, doc_title].into_iter().flatten() {
                let ascii: String = src
                    .trim()
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                    .collect::<String>()
                    .trim_matches(['-', '_'])
                    .chars()
                    .take(max_chars)
                    .collect();
                if !ascii.is_empty() {
                    return Ok(ascii);
                }
            }
            Err(format!(
                "当前策略要求使用纯 ASCII 英文短标识（task.slug_style=ascii，上限 {max_chars} 字），请调用方生成并传入短英文 slug 后重试"
            ))
        }
        SlugStyle::DocSlug => {
            if let Some(raw) = explicit {
                let cleaned: String = clean_slug(raw).chars().take(max_chars).collect();
                if !cleaned.is_empty() {
                    return Ok(cleaned);
                }
            }
            for src in [doc_slug, doc_title].into_iter().flatten() {
                let s = shorten_slug(src, max_chars, false);
                if !s.is_empty() {
                    return Ok(s);
                }
            }
            Ok(String::new())
        }
    }
}

/// 将 Unix 秒级时间戳转换为 UTC `YYYYMMDD` 字符串，供模板 `{date}` 占位符复用（纯函数无系统调用）。
pub fn today_yyyymmdd_from_unix_secs(unix_secs: i64) -> String {
    let z = unix_secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}{m:02}{d:02}")
}

/// 公开的模板展开入口，同时复用路径安全与分支名合法性校验。
pub fn expand_template(
    key: &str,
    template: &str,
    repo: &str,
    id: &str,
    round: u64,
    slug: &str,
    date: &str,
) -> Result<String, String> {
    expand(key, template, repo, id, round, slug, date)
}

/// 动态变量只贡献一个组件，保留可读 Unicode，冲突由后续实际位置判定。
fn component(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// 固定的模板语法不支持命令、环境插值或任意文件变量。
fn expand(
    key: &str,
    s: &str,
    repo: &str,
    id: &str,
    round: u64,
    slug: &str,
    date: &str,
) -> Result<String, String> {
    let name = s
        .replace("{repo}", &component(repo))
        .replace("{id}", &component(id))
        .replace("{round}", &round.to_string())
        .replace(
            "{slug}",
            &component(if slug.is_empty() { id } else { slug }),
        )
        .replace("{date}", &component(date));
    if !safe_relative(&name) || key == "task.branch" && !branch_name(&name) {
        return Err(format!("{key} 不安全或包含未知变量"));
    }
    Ok(name)
}

/// 策略发布前校验模板，执行时还需验证展开后的结果。
pub(crate) fn pattern(key: &str, value: &str) -> Result<(), String> {
    expand(key, value, "repo", "id", 1, "slug", "20260101").map(|_| ())
}

/// 安装和显式初始化命令分开留据。复制与链接永不并用到同一文件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Layout {
    /// 本区相对路径。
    pub path: PathBuf,
    /// 新建本地分支。
    pub branch: String,
    /// 文件名和软链标志。
    pub files: Vec<(PathBuf, bool)>,
    /// 可选单项目初始化程序。
    pub initialize: Option<Vec<String>>,
    /// 按工具链选择的安装器。
    pub installer: Option<Vec<String>>,
}

impl Layout {
    /// 权限或配置冲突不会被解释为可省略的安装步骤。
    pub fn resolve(task: &Task, policy: &Effective) -> Result<Self, String> {
        Self::resolve_with_slug(task, None, None, policy)
    }

    /// 结合需求简称与标题展开 `task.path` / `task.branch` 中的 `{slug}`，并严格执行 `task.slug_style`。
    /// 基于可选文档简称或标题求值路径和分支模板中的 `{slug}`（兼容固定测试基准日期 `20251231`；生产调用请使用 `resolve_with_slug_at`）。
    pub fn resolve_with_slug(
        task: &Task,
        doc_slug: Option<&str>,
        doc_title: Option<&str>,
        policy: &Effective,
    ) -> Result<Self, String> {
        Self::resolve_with_slug_at(task, doc_slug, doc_title, policy, 1_767_139_200)
    }

    /// 基于可选文档简称/标题与显式当前 Unix 秒数求值路径和分支模板中的 `{slug}`、`{date}`。
    pub fn resolve_with_slug_at(
        task: &Task,
        doc_slug: Option<&str>,
        doc_title: Option<&str>,
        policy: &Effective,
        now_unix_secs: i64,
    ) -> Result<Self, String> {
        let values = |key: &str| -> Result<&[String], String> {
            match policy.fields.get(key) {
                Some(f) if f.conflict.is_some() => Err(format!("{key} 配置冲突，请先核对来源")),
                Some(f) if !f.disabled => Ok(&f.values),
                _ => Ok(&[]),
            }
        };
        if !policy.allowed.contains(&Operation::Mount) {
            return Err("当前策略禁止建树".into());
        }
        let repo = task.primary.relative_path.to_str().ok_or("仓名无法表示")?;
        let path_raw = values("task.path")?
            .first()
            .ok_or_else(|| "task.path 已关闭或清空".to_owned())?;
        let branch_raw = values("task.branch")?
            .first()
            .ok_or_else(|| "task.branch 已关闭或清空".to_owned())?;
        let uses_slug = path_raw.contains("{slug}") || branch_raw.contains("{slug}");
        let resolved_slug = if uses_slug {
            let (style, max_chars) = slug_policy(policy)?;
            let s = resolve_slug(None, doc_slug, doc_title, style, max_chars)?;
            if s.is_empty() { task.key.id.clone() } else { s }
        } else {
            task.key.id.clone()
        };
        let date = today_yyyymmdd_from_unix_secs(now_unix_secs);
        let repo_arg = if repo == "." { "root" } else { repo };
        let path = PathBuf::from(expand_template(
            "task.path",
            path_raw,
            repo_arg,
            &task.key.id,
            task.round,
            &resolved_slug,
            &date,
        )?);
        let branch = expand_template(
            "task.branch",
            branch_raw,
            repo_arg,
            &task.key.id,
            task.round,
            &resolved_slug,
            &date,
        )?;
        let files = seed_entries(policy)?;
        let command = |key: &str| -> Result<Option<Vec<String>>, String> {
            let args = values(key)?;
            if !args.is_empty() && !policy.allowed.contains(&Operation::Install) {
                return Err(format!("{key} 未取得安装权限，请停用或更正配置"));
            }
            Ok((!args.is_empty()).then(|| args.to_vec()))
        };
        Ok(Self {
            path,
            branch,
            files,
            initialize: command("init.command")?,
            installer: command("installer")?,
        })
    }
}

/// 从已求值策略中解析 `init.copy` 与 `init.link` 白名单文件。
///
/// 返回 `(相对路径, 是否为软链)` 列表；仅在 `init.copy` / `init.link` 自身存在冲突、
/// 路径越界或大小写/Unicode 归一化碰撞时返回错误，不受其他无关策略字段冲突影响。
pub fn seed_entries(policy: &Effective) -> Result<Vec<(PathBuf, bool)>, String> {
    let values = |key: &str| -> Result<&[String], String> {
        match policy.fields.get(key) {
            Some(f) if f.conflict.is_some() => Err(format!("{key} 配置冲突，请先核对来源")),
            Some(f) if !f.disabled => Ok(&f.values),
            _ => Ok(&[]),
        }
    };
    let mut seen = BTreeSet::new();
    let mut files = vec![];
    for (key, link) in [("init.copy", false), ("init.link", true)] {
        for file in values(key)? {
            if !safe_relative(file) || !seen.insert(folded(file)) {
                return Err("白名单路径冲突或超出边界".into());
            }
            files.push((PathBuf::from(file), link));
        }
    }
    Ok(files)
}

/// 只对已经查证的本地分支求值，不接受表达式、缩写提交号或选项。
pub fn local(h: &History, name: &str) -> Result<Oid, String> {
    let mut found = None;
    for r in h
        .refs
        .iter()
        .filter(|r| r.group() == "本地" && folded(r.short()) == folded(name))
    {
        if r.short() != name || r.symbolic.is_some() || found.is_some() {
            return Err(format!("分支名存在别名或归一化碰撞 · {name}"));
        }
        found = r.commit.clone();
    }
    found.ok_or_else(|| format!("本地分支不存在或未提交 · {name}"))
}

/// 目标分支、已有模板、上游及本次同步选择一次解析。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Baseline {
    /// 已选模板或直取分支。
    pub name: String,
    /// 当前基线对象。
    pub oid: Oid,
    /// 上游本地分支。
    pub upstream: String,
    /// 实际来源对象。
    pub source: Oid,
    /// 同名时不另行检出。
    pub placement: Placement,
    /// 仅提醒、同名或明确不选时不执行同步。
    pub method: Option<Method>,
    /// 每次计划都需允许用户重新选择。
    pub optional: bool,
    /// 未指定角色时需在预览上标明当次选择。
    pub suggested: bool,
}

impl Baseline {
    /// 模板策略和同步策略互不推导。没有任何分支角色配置时只提议当前已提交的本地分支。
    pub fn resolve(h: &History, e: &Effective, sync: bool) -> Result<Self, String> {
        let t = e
            .template
            .as_ref()
            .ok_or_else(|| format!("模板不可用 · {}", e.pending.join(" · ")))?;
        let direct = t.placement == Placement::Upstream;
        let suggested = t.placement == Placement::RefOnly
            && t.upstream.is_none()
            && t.branch.is_none()
            && !e.fields.contains_key("role.upstream")
            && !e.fields.contains_key("role.template")
            && e.fields
                .get("base.template")
                .and_then(|r| r.values.first())
                .is_some_and(|s| s == "upstream");
        let upstream = match (&t.upstream, &h.head) {
            (Some(b), _) => b.name().to_owned(),
            (None, Head::Branch(b)) if suggested => b.clone(),
            _ => return Err("待明确选择上游角色".into()),
        };
        let name = if direct || suggested {
            upstream.clone()
        } else {
            t.branch
                .as_ref()
                .ok_or("待明确选择模板分支")?
                .name()
                .to_owned()
        };
        let source = local(h, &upstream)?;
        let oid = local(h, &name)?;
        let same = upstream == name;
        let optional = !same && e.sync.as_ref().is_some_and(|s| s.when == Timing::PerPlan);
        let method = if same {
            None
        } else if let Some(plan) = &e.sync {
            match plan.when {
                Timing::NotifyOnly => None,
                Timing::PerPlan if !sync => None,
                _ => Some(plan.method),
            }
        } else if e
            .fields
            .get("sync.when")
            .is_some_and(|f| f.disabled || f.values.is_empty() && f.conflict.is_none())
        {
            None
        } else {
            return Err("同步策略不可用或超出权限，请核对时机和方式".into());
        };
        let placement = if same {
            Placement::Upstream
        } else {
            t.placement.clone()
        };
        if placement == Placement::MainCheckout && !matches!(&h.head,Head::Branch(b) if b==&name) {
            return Err("主目录不在模板分支，禁止切换用户分支".into());
        }
        Ok(Self {
            name,
            oid,
            upstream,
            source,
            placement,
            method,
            optional,
            suggested,
        })
    }
}

/// 防止用户指定的名称占用其他分支或父路径。
pub fn available(h: &History, layout: &Layout, root: &Path) -> Result<(), String> {
    let wanted = folded(&layout.branch);
    let collides = |s: &str| {
        let other = folded(s);
        other == wanted
            || other.starts_with(&format!("{wanted}/"))
            || wanted.starts_with(&format!("{other}/"))
    };
    if h.refs
        .iter()
        .any(|r| r.group() == "本地" && collides(r.short()))
        || matches!(&h.head,Head::Branch(s) if collides(s))
    {
        return Err("任务分支或前缀已存在，不能自动接管".into());
    }
    let path = root.join(&layout.path);
    if h.occupied.iter().any(|t| {
        t.path.starts_with(&path)
            || path.starts_with(&t.path)
            || matches!(&t.head,Some(Head::Branch(b)) if collides(b))
    }) {
        return Err("任务路径或分支另有注册，不能自动清理".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod binding_compat_tests {
    use super::*;

    #[test]
    fn binding_without_claimed_deserializes_to_false_and_omits_default() -> Result<(), String> {
        let ws = crate::WorkspaceKey(Uuid::nil());
        let dir = DirectoryIdentity {
            path: "/tmp/repo".into(),
            inode: 1,
            created: None,
        };
        let co = CheckoutIdentity {
            repo: crate::RepoKey {
                workspace: ws,
                common: dir.clone(),
            },
            git_dir: "/tmp/repo/.git".into(),
            relative_path: ".".into(),
        };
        let b = Binding {
            owner: None,
            checkout: co,
            location: dir.clone(),
            control: dir,
            branch: "task/REQ-1".into(),
            base: Oid::parse(&"a".repeat(40)).ok_or("oid")?,
            receipt: Uuid::nil(),
            claimed: false,
        };
        let json = serde_json::to_string(&b).map_err(|e| e.to_string())?;
        assert!(!json.contains("\"claimed\""));
        let decoded: Binding = serde_json::from_str(&json).map_err(|e| e.to_string())?;
        assert!(!decoded.claimed);
        Ok(())
    }
}
