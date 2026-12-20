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
        .replace("{slug}", &component(if slug.is_empty() { id } else { slug }))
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
        let name = |key: &str| -> Result<String, String> {
            let raw = values(key)?
                .first()
                .ok_or_else(|| format!("{key} 已关闭或清空"))?;
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            let z = secs.div_euclid(86_400) + 719_468;
            let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
            let doe = (z - era * 146_097) as u64;
            let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
            let y = yoe as i64 + era * 400;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let d = doy - (153 * mp + 2) / 5 + 1;
            let m = if mp < 10 { mp + 3 } else { mp - 9 };
            let year = if m <= 2 { y + 1 } else { y };
            let date = format!("{year:04}{m:02}{d:02}");
            expand(
                key,
                raw,
                if repo == "." { "root" } else { repo },
                &task.key.id,
                task.round,
                &task.key.id,
                &date,
            )
        };
        let path = PathBuf::from(name("task.path")?);
        let branch = name("task.branch")?;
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
