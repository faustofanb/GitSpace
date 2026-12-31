//! 仓库联动运维命令共享逻辑。
//! 提供命令自动装配、规范化校验、`policy.json` 草稿写入、诊断定位解析，
//! 以及继承登录 Shell / `mise` 工具链的受控非交互命令执行，供桌面端与 MCP 复用。

use crate::{LocalRegistry, cicd::toolchain};
use gitspace_domain::{WorkspaceKey, discovery::Override, policy::Policy};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// 仓库命令来源分类（用于在运维页按来源分组与筛选）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandOrigin {
    /// 用户通过桌面端界面手动新增或编辑维护的命令。
    Manual,
    /// 工作区级策略配置（`policy.json -> workspace`）定义的共享命令。
    Workspace,
    /// 单仓级策略配置（`policy.json -> repositories`）定义的仓库命令。
    Repo,
    /// 根据仓库清单文件自动装配的默认命令。
    #[default]
    Auto,
    /// 由外部 AI 客户端经 MCP 新增或维护的命令。
    Ai,
}

impl CommandOrigin {
    /// 全部分类顺序（按展示优先级排列：人工维护 → 单仓 → 工作区 → 自动装配 → AI 新增）。
    pub const ALL: [CommandOrigin; 5] = [
        CommandOrigin::Manual,
        CommandOrigin::Repo,
        CommandOrigin::Workspace,
        CommandOrigin::Auto,
        CommandOrigin::Ai,
    ];

    /// 中文来源名称。
    pub fn label(self) -> &'static str {
        match self {
            CommandOrigin::Manual => "手动维护",
            CommandOrigin::Workspace => "工作区配置",
            CommandOrigin::Repo => "仓库配置",
            CommandOrigin::Auto => "自动识别",
            CommandOrigin::Ai => "AI 新增",
        }
    }
}

/// 命令来源标记表（外层键 `""` 表示工作区级，其余为仓库相对路径；内层为策略键到显式来源）。
pub type CommandOrigins = BTreeMap<String, BTreeMap<String, CommandOrigin>>;

/// 仓库命令扩展元数据（持久化于 `command-meta.json`，与 `policy.json` 策略层解耦，向后兼容）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoCommandMeta {
    /// 可选显示名称（快捷按钮及列表优先显示，不改变稳定策略键）。
    #[serde(default)]
    pub display_name: Option<String>,
    /// 可选相对工作目录（相对于当前仓库或工作树根目录）。
    #[serde(default)]
    pub cwd: Option<String>,
    /// 可选追加环境变量（受安全变量名与危险加载器黑名单约束）。
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// 可选默认超时秒数（`1..=3600`）。
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// 是否显式指定出现在仓库快捷命令栏（`None` 时按非临时、未隐藏、未禁用自动决定）。
    #[serde(default)]
    pub show_in_shortcuts: Option<bool>,
    /// 是否隐藏（尤其用于自动识别命令，重新扫描仓库后仍保留隐藏状态）。
    #[serde(default)]
    pub hidden: bool,
    /// 是否禁用自定义命令（不覆盖 `policy.json` 中已保存的 `args`，支持无损重新启用）。
    #[serde(default)]
    pub disabled: bool,
    /// 是否为临时验证命令（默认不显示在快捷命令栏，便于按需求批量清理）。
    #[serde(default)]
    pub temporary: bool,
    /// 可选关联的需求 ID（供临时命令分组筛选与需求结案提醒清理）。
    #[serde(default)]
    pub requirement_id: Option<String>,
    /// 可选关联的工作树相对或绝对路径（供工作树清理时提醒清理）。
    #[serde(default)]
    pub worktree_path: Option<String>,
    /// 可选备注说明。
    #[serde(default)]
    pub notes: Option<String>,
}

impl RepoCommandMeta {
    /// 是否不包含任何有效元数据字段（全空时自动从持久化文件中移除）。
    pub fn is_empty(&self) -> bool {
        self.display_name
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
            && self.cwd.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.env.is_empty()
            && self.timeout_secs.is_none()
            && self.show_in_shortcuts.is_none()
            && !self.hidden
            && !self.disabled
            && !self.temporary
            && self
                .requirement_id
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && self
                .worktree_path
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && self.notes.as_deref().is_none_or(|s| s.trim().is_empty())
    }
}

/// 命令扩展元数据表（外层键 `""` 表示工作区级，其余为仓库相对路径；内层为策略键到元数据）。
pub type CommandMetas = BTreeMap<String, BTreeMap<String, RepoCommandMeta>>;

/// 单条命令的关联引用位置（删除或重命名阻断提示用）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CommandReference {
    /// 引用来源位置（如 `policy.json`、`CI/CD 流水线`）。
    pub location: String,
    /// 引用对象名称（如 `job.verify` 或流水线节点名）。
    pub name: String,
    /// 具体引用说明。
    pub detail: String,
}

/// 仓库命令状态维护动作（供桌面端与 MCP 共用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandStateAction {
    /// 禁用命令（自定义命令保留原参数以便无损启用）。
    Disable,
    /// 启用命令（同时解除隐藏与禁用标记）。
    Enable,
    /// 隐藏命令（持久化于元数据，重扫自动识别命令后保留）。
    Hide,
    /// 取消隐藏。
    Show,
    /// 移除当前作用域覆写与元数据，恢复自动识别或工作区继承默认配置。
    Reset,
    /// 将临时命令转为长期命令（清除需求/工作树临时绑定并恢复默认快捷栏策略）。
    Promote,
    /// 显式设置是否显示在仓库快捷命令栏。
    SetShortcut(bool),
}

/// 创建或编辑仓库命令的统一业务请求（桌面端与 MCP 共用）。
#[derive(Clone, Debug)]
pub struct SaveRepoCommandRequest {
    /// 目标仓库相对路径键（工作区作用域时仍可传当前仓用于引用检查）。
    pub repo_rel: String,
    /// 是否保存到单仓作用域（`false` 表示工作区默认）。
    pub repo_scope: bool,
    /// 编辑前的原作用域与策略键（新建或复制时为 `None`）。
    pub old_target: Option<(bool, String)>,
    /// 命令标识短名或带匹配前缀的完整策略键。
    pub name: String,
    /// 命令类别（`compile` / `check` / `test` / `package` / `service`）。
    pub kind: String,
    /// 可执行程序与参数数组。
    pub args: Vec<String>,
    /// 显式来源标记（桌面端 `Manual`，MCP `Ai`；`None` 保持现有来源）。
    pub origin: Option<CommandOrigin>,
    /// 是否允许创建时直接覆盖已存在同名键（MCP upsert 为 `true`，桌面端新建为 `false`）。
    pub allow_overwrite: bool,
    /// 待合并或替换的扩展元数据。
    pub meta_patch: RepoCommandMetaPatch,
}

/// 扩展元数据差量补丁（`None` 保留原字段，`Some(None)` 清空字段，`Some(Some(v))` 写入字段）。
#[derive(Clone, Debug, Default)]
pub struct RepoCommandMetaPatch {
    /// 显示名称补丁。
    pub display_name: Option<Option<String>>,
    /// 相对工作目录补丁。
    pub cwd: Option<Option<String>>,
    /// 环境变量全量替换（`None` 保留原值）。
    pub env: Option<BTreeMap<String, String>>,
    /// 超时秒数补丁。
    pub timeout_secs: Option<Option<u64>>,
    /// 快捷栏显隐补丁。
    pub show_in_shortcuts: Option<Option<bool>>,
    /// 隐藏标记补丁。
    pub hidden: Option<bool>,
    /// 禁用标记补丁。
    pub disabled: Option<bool>,
    /// 临时标记补丁。
    pub temporary: Option<bool>,
    /// 关联需求 ID 补丁。
    pub requirement_id: Option<Option<String>>,
    /// 关联工作树路径补丁。
    pub worktree_path: Option<Option<String>>,
    /// 备注补丁。
    pub notes: Option<Option<String>>,
}

/// 保存命令结果摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveRepoCommandOutcome {
    /// 规范化后的最终策略键。
    pub policy_key: String,
    /// 保存前目标键是否已存在。
    pub updated: bool,
    /// 是否发生了重命名或作用域迁移。
    pub relocated: bool,
}

/// 删除命令结果摘要。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeleteRepoCommandOutcome {
    /// 已移除的策略键。
    pub policy_key: String,
    /// 是否移除了策略层覆写或自定义定义。
    pub deleted_override: bool,
    /// 删除覆写后是否恢复显示自动识别默认值。
    pub restored_auto: bool,
    /// 命令是否已从该仓命令列表中完全移除。
    pub removed_completely: bool,
}

/// 单条可配置或自动装配的仓库命令。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoCommand {
    /// 策略键（如 `job.compile`、`job.test`、`service.dev`、`terminal.shell`）。
    pub key: String,
    /// 显示短名（策略键去除前缀后的稳定标识）。
    pub name: String,
    /// 可选用户自定义显示名称。
    #[serde(default)]
    pub display_name: Option<String>,
    /// 类别键（`compile` / `check` / `test` / `package` / `service` / `terminal`）。
    pub kind_key: String,
    /// 实际可执行程序与参数列表。
    pub args: Vec<String>,
    /// 可选相对工作目录。
    #[serde(default)]
    pub cwd: Option<String>,
    /// 可选附加环境变量。
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// 可选默认超时秒数。
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// 来源说明（如 `自动装配 · pom.xml`、`工作区配置`、`单仓覆写`、`AI 新增（单仓）`）。
    pub source: String,
    /// 结构化来源分类。
    pub origin: CommandOrigin,
    /// 是否已在当前作用域被显式禁用。
    pub disabled: bool,
    /// 是否已隐藏（自动识别命令重扫后保留隐藏）。
    #[serde(default)]
    pub hidden: bool,
    /// 是否显示在仓库快捷命令栏。
    #[serde(default = "default_true")]
    pub show_in_shortcuts: bool,
    /// 是否为临时验证命令。
    #[serde(default)]
    pub temporary: bool,
    /// 可选关联需求 ID。
    #[serde(default)]
    pub requirement_id: Option<String>,
    /// 可选关联工作树路径。
    #[serde(default)]
    pub worktree_path: Option<String>,
    /// 可选备注说明。
    #[serde(default)]
    pub notes: Option<String>,
    /// 是否存在单仓级覆写。
    pub repo_override: bool,
    /// 是否存在工作区级覆写。
    pub ws_override: bool,
    /// 该策略键在当前仓库下是否具备清单自动识别默认实现。
    #[serde(default)]
    pub has_auto_default: bool,
    /// 自动识别默认实现来源文件（如 `package.json` / `pom.xml`）。
    #[serde(default)]
    pub auto_origin_file: Option<String>,
}

/// 旧版仓库命令未存快捷栏标记时沿用原有可见行为。
fn default_true() -> bool {
    true
}

impl RepoCommand {
    /// 面向界面按钮与列表展示的名称（优先使用 `display_name`，否则回退 `name`）。
    pub fn label(&self) -> &str {
        self.display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.name)
    }

    /// 中文类别标签。
    pub fn kind_label(&self) -> &'static str {
        match self.kind_key.as_str() {
            "compile" => "构建",
            "check" => "检查",
            "test" => "测试",
            "package" => "打包",
            "service" => "服务",
            "terminal" => "终端",
            _ => "命令",
        }
    }

    /// 人工验收保护开启时仅允许 `compile` 类命令执行。
    pub fn allowed_under_manual(&self) -> bool {
        self.kind_key == "compile"
    }

    /// 是否为长驻服务或交互终端命令（非单次任务，不允许由无交互通道直接阻塞执行）。
    pub fn is_long_running(&self) -> bool {
        matches!(self.kind_key.as_str(), "service" | "terminal")
    }
}

/// 单次受控仓库命令执行结果快照。
#[derive(Clone, Debug)]
pub struct RepoCommandOutput {
    /// 合并后的有界输出行（含可选 `--- stderr ---` 分隔行）。
    pub lines: Vec<String>,
    /// 子进程退出码（被信号终止时为 `None`）。
    pub exit_code: Option<i32>,
    /// 实际耗时（毫秒）。
    pub elapsed_ms: u64,
    /// 是否由取消令牌主动中止。
    pub cancelled: bool,
    /// 是否因超出时长上限而被中止。
    pub timed_out: bool,
    /// 输出是否超过行上限而被裁剪。
    pub truncated: bool,
    /// 从输出中提取的真实存在的 `路径:行号` 诊断定位。
    pub diagnostics: Vec<(String, PathBuf, usize)>,
}

/// 从 `package.json` 极简安全提取 `scripts` 中的脚本名。
fn parse_package_scripts(raw: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(idx) = raw.find("\"scripts\"") else {
        return out;
    };
    let tail = &raw[idx + "\"scripts\"".len()..];
    let Some(open) = tail.find('{') else {
        return out;
    };
    let inner = &tail[open + 1..];
    let mut depth = 1usize;
    let mut in_str = false;
    let mut esc = false;
    let mut cur_key = String::new();
    let mut reading_key = false;
    let mut at_key_pos = true;
    for ch in inner.chars() {
        if in_str {
            if esc {
                esc = false;
                if reading_key {
                    cur_key.push(ch);
                }
                continue;
            }
            match ch {
                '\\' => esc = true,
                '"' => {
                    in_str = false;
                    if reading_key && depth == 1 {
                        let name = cur_key.trim();
                        if !name.is_empty() && name.len() <= 48 {
                            out.insert(name.to_owned());
                        }
                        reading_key = false;
                        cur_key.clear();
                    }
                }
                _ => {
                    if reading_key {
                        cur_key.push(ch);
                    }
                }
            }
            continue;
        }
        match ch {
            '"' => {
                in_str = true;
                if depth == 1 && at_key_pos {
                    reading_key = true;
                    cur_key.clear();
                }
            }
            '{' => {
                depth += 1;
                at_key_pos = false;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            ':' if depth == 1 => at_key_pos = false,
            ',' if depth == 1 => at_key_pos = true,
            _ => {}
        }
    }
    out
}

/// 判断工作区级命令是否匹配目标仓库检测到的技术栈标记（单仓显式覆写不受此过滤限制）。
fn command_matches_repo_stack(args: &[String], detected: &[String]) -> bool {
    if detected.is_empty() {
        return true;
    }
    let Some(raw_bin) = args.iter().find(|tok| {
        let t = tok.trim();
        !t.is_empty() && !t.contains('=') && !matches!(t, "env" | "rtk" | "proxy")
    }) else {
        return true;
    };
    let bin = raw_bin
        .rsplit('/')
        .next()
        .unwrap_or(raw_bin)
        .to_ascii_lowercase();
    let has = |marker: &str| detected.iter().any(|d| d == marker);
    match bin.as_str() {
        "pnpm" | "npm" | "yarn" | "bun" | "npx" | "node" | "vite" | "tsc" | "eslint"
        | "prettier" => has("package.json"),
        "mvn" | "mvnw" => has("pom.xml"),
        "gradle" | "gradlew" => has("gradle"),
        "cargo" | "rustc" => has("Cargo.toml"),
        "go" => has("go.mod"),
        _ => true,
    }
}

/// 读取仓库根清单并叠加 `policy.json` 的预设/工作区/单仓覆写，自动装配默认命令。
pub fn assemble_repo_commands(
    root: &Path,
    rel: &str,
    policy: &Policy,
) -> (Vec<RepoCommand>, Vec<String>) {
    assemble_repo_commands_with_global(root, rel, None, policy)
}

/// 读取仓库根清单并叠加全局默认层与 `policy.json` 的预设/工作区/单仓覆写，自动装配默认命令。
pub fn assemble_repo_commands_with_global(
    root: &Path,
    rel: &str,
    global: Option<&gitspace_domain::discovery::Layer>,
    policy: &Policy,
) -> (Vec<RepoCommand>, Vec<String>) {
    let mut map: BTreeMap<String, RepoCommand> = BTreeMap::new();
    let mut detected = Vec::new();
    let mut insert_auto = |key: &str, kind_key: &str, args: &[&str], origin: &str| {
        let name = key.split_once('.').map_or(key, |(_, tail)| tail).to_owned();
        map.insert(
            key.to_owned(),
            RepoCommand {
                key: key.to_owned(),
                name,
                display_name: None,
                kind_key: kind_key.to_owned(),
                args: args.iter().map(|s| (*s).to_owned()).collect(),
                cwd: None,
                env: BTreeMap::new(),
                timeout_secs: None,
                source: format!("自动识别 · {origin}"),
                origin: CommandOrigin::Auto,
                disabled: false,
                hidden: false,
                show_in_shortcuts: true,
                temporary: false,
                requirement_id: None,
                worktree_path: None,
                notes: None,
                repo_override: false,
                ws_override: false,
                has_auto_default: true,
                auto_origin_file: Some(origin.to_owned()),
            },
        );
    };

    if root.join("pom.xml").is_file() {
        detected.push("pom.xml".into());
        insert_auto(
            "job.compile",
            "compile",
            &["mvn", "-DskipTests", "compile"],
            "pom.xml",
        );
        insert_auto("job.test", "test", &["mvn", "test"], "pom.xml");
        insert_auto(
            "job.package",
            "package",
            &["mvn", "-DskipTests", "package"],
            "pom.xml",
        );
    }
    let pkg_path = root.join("package.json");
    if pkg_path.is_file() {
        detected.push("package.json".into());
        let pm = if root.join("pnpm-lock.yaml").is_file() {
            "pnpm"
        } else if root.join("yarn.lock").is_file() {
            "yarn"
        } else if root.join("bun.lock").is_file() || root.join("bun.lockb").is_file() {
            "bun"
        } else {
            "npm"
        };
        let scripts = std::fs::read_to_string(&pkg_path)
            .map(|s| parse_package_scripts(&s))
            .unwrap_or_default();
        for s in ["dev", "serve", "start"] {
            if scripts.contains(s) {
                insert_auto("service.dev", "service", &[pm, "run", s], "package.json");
                break;
            }
        }
        if scripts.contains("build") {
            insert_auto(
                "job.build",
                "compile",
                &[pm, "run", "build"],
                "package.json",
            );
        }
        for s in ["lint", "typecheck", "check"] {
            if scripts.contains(s) {
                insert_auto("job.lint", "check", &[pm, "run", s], "package.json");
                break;
            }
        }
        if scripts.contains("test") {
            insert_auto("job.test", "test", &[pm, "run", "test"], "package.json");
        }
    }
    if root.join("Cargo.toml").is_file() {
        detected.push("Cargo.toml".into());
        insert_auto("job.check", "check", &["cargo", "check"], "Cargo.toml");
        insert_auto("job.test", "test", &["cargo", "test"], "Cargo.toml");
    }
    if root.join("go.mod").is_file() {
        detected.push("go.mod".into());
        insert_auto("job.build", "compile", &["go", "build", "./..."], "go.mod");
        insert_auto("job.test", "test", &["go", "test", "./..."], "go.mod");
    }
    if root.join("build.gradle").is_file() || root.join("build.gradle.kts").is_file() {
        detected.push("gradle".into());
        insert_auto(
            "job.compile",
            "compile",
            &["gradle", "compileJava"],
            "gradle",
        );
        insert_auto("job.test", "test", &["gradle", "test"], "gradle");
    }

    let apply_layer = |map: &mut BTreeMap<String, RepoCommand>,
                       layer: &gitspace_domain::discovery::Layer,
                       src_label: &str,
                       is_repo: bool,
                       is_ws: bool| {
        for (k, v) in layer {
            if !(k.starts_with("job.") || k.starts_with("service.") || k.starts_with("terminal.")) {
                continue;
            }
            let name = k.split_once('.').map_or(k.as_str(), |(_, t)| t).to_owned();
            match v {
                Override::Disable => {
                    let entry = map.entry(k.clone()).or_insert_with(|| RepoCommand {
                        key: k.clone(),
                        name,
                        display_name: None,
                        kind_key: if k.starts_with("service.") {
                            "service".into()
                        } else if k.starts_with("terminal.") {
                            "terminal".into()
                        } else {
                            "check".into()
                        },
                        args: vec![],
                        cwd: None,
                        env: BTreeMap::new(),
                        timeout_secs: None,
                        source: src_label.into(),
                        origin: if is_repo {
                            CommandOrigin::Repo
                        } else {
                            CommandOrigin::Workspace
                        },
                        disabled: true,
                        hidden: false,
                        show_in_shortcuts: false,
                        temporary: false,
                        requirement_id: None,
                        worktree_path: None,
                        notes: None,
                        repo_override: false,
                        ws_override: false,
                        has_auto_default: false,
                        auto_origin_file: None,
                    });
                    entry.disabled = true;
                    entry.origin = if is_repo {
                        CommandOrigin::Repo
                    } else {
                        CommandOrigin::Workspace
                    };
                    entry.source = format!("{src_label}（已禁用）");
                    if is_repo {
                        entry.repo_override = true;
                    } else if is_ws {
                        entry.ws_override = true;
                    }
                }
                Override::Clear => {
                    if let Some(entry) = map.get_mut(k) {
                        entry.args.clear();
                        entry.disabled = true;
                        entry.origin = if is_repo {
                            CommandOrigin::Repo
                        } else {
                            CommandOrigin::Workspace
                        };
                        entry.source = format!("{src_label}（已清空）");
                        if is_repo {
                            entry.repo_override = true;
                        } else if is_ws {
                            entry.ws_override = true;
                        }
                    }
                }
                Override::Set(list) if !list.is_empty() => {
                    let (kind_key, args) = if k.starts_with("job.") && list.len() >= 2 {
                        let parsed = match list[0].as_str() {
                            "compile" | "check" | "test" | "package" => Some(list[0].clone()),
                            _ => None,
                        };
                        if let Some(kind) = parsed {
                            (kind, list[1..].to_vec())
                        } else {
                            ("check".into(), list.clone())
                        }
                    } else if k.starts_with("service.") {
                        ("service".into(), list.clone())
                    } else if k.starts_with("terminal.") {
                        ("terminal".into(), list.clone())
                    } else {
                        ("check".into(), list.clone())
                    };
                    let (prev_ws, prev_auto, prev_auto_file) = map
                        .get(k)
                        .map(|old| {
                            (
                                old.ws_override,
                                old.has_auto_default,
                                old.auto_origin_file.clone(),
                            )
                        })
                        .unwrap_or((false, false, None));
                    let entry = RepoCommand {
                        key: k.clone(),
                        name,
                        display_name: None,
                        kind_key,
                        args,
                        cwd: None,
                        env: BTreeMap::new(),
                        timeout_secs: None,
                        source: src_label.into(),
                        origin: if is_repo {
                            CommandOrigin::Repo
                        } else {
                            CommandOrigin::Workspace
                        },
                        disabled: false,
                        hidden: false,
                        show_in_shortcuts: true,
                        temporary: false,
                        requirement_id: None,
                        worktree_path: None,
                        notes: None,
                        repo_override: is_repo,
                        ws_override: is_ws || prev_ws,
                        has_auto_default: prev_auto,
                        auto_origin_file: prev_auto_file,
                    };
                    if !is_repo && !command_matches_repo_stack(&entry.args, &detected) {
                        continue;
                    }
                    map.insert(k.clone(), entry);
                }
                _ => {}
            }
        }
    };

    if let Some(g) = global {
        apply_layer(&mut map, g, "全局默认", false, false);
    }
    apply_layer(&mut map, &policy.preset, "预设", false, false);
    apply_layer(&mut map, &policy.workspace, "工作区配置", false, true);
    if let Some(repo_layer) = policy.repositories.get(rel) {
        apply_layer(&mut map, repo_layer, "单仓覆写", true, false);
    }

    let mut commands: Vec<RepoCommand> = map.into_values().collect();
    commands.sort_by(|a, b| {
        let rank = |k: &str| match k {
            "compile" => 0,
            "service" => 1,
            "check" => 2,
            "test" => 3,
            "package" => 4,
            "terminal" => 5,
            _ => 6,
        };
        rank(&a.kind_key)
            .cmp(&rank(&b.kind_key))
            .then_with(|| a.name.cmp(&b.name))
    });
    (commands, detected)
}

/// 将持久化记录的显式来源标记（手动维护 / AI 新增）应用到已装配命令，
/// 并稳定重排使 `AI 新增` 默认排在非 AI 命令之后，避免临时验证命令挤占快捷命令栏。
pub fn apply_command_origins(
    commands: &mut [RepoCommand],
    repo_rel: &str,
    origins: &CommandOrigins,
) {
    let repo_map = origins.get(repo_rel);
    let ws_map = origins.get("");
    for cmd in commands.iter_mut() {
        let matched = if cmd.repo_override {
            repo_map
                .and_then(|m| m.get(&cmd.key).copied())
                .filter(|o| matches!(o, CommandOrigin::Manual | CommandOrigin::Ai))
                .map(|o| (o, "单仓"))
        } else if cmd.ws_override {
            ws_map
                .and_then(|m| m.get(&cmd.key).copied())
                .filter(|o| matches!(o, CommandOrigin::Manual | CommandOrigin::Ai))
                .map(|o| (o, "工作区"))
        } else {
            None
        };
        if let Some((origin, scope_label)) = matched {
            cmd.origin = origin;
            let suffix = if cmd.disabled { "（已禁用）" } else { "" };
            cmd.source = format!("{}（{scope_label}）{suffix}", origin.label());
        }
    }
    commands.sort_by_key(|c| u8::from(c.origin == CommandOrigin::Ai));
}

/// 按用户自定义的命令策略键顺序对已装配命令列表进行稳定排序；未收录的命令保持原相对顺序追加在后。
pub fn apply_repo_command_order(commands: &mut [RepoCommand], order: &[String]) {
    if order.is_empty() || commands.len() <= 1 {
        return;
    }
    let rank: BTreeMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(idx, key)| (key.as_str(), idx))
        .collect();
    commands.sort_by_key(|c| rank.get(c.key.as_str()).copied().unwrap_or(usize::MAX));
}

/// 校验并规范化仓库命令配置为 `(policy_key, override_values)`。
/// 拒绝非法命令标识、不支持的类别、以及不符合 `gitspace_domain::jobs::command` 白名单的程序。
pub fn normalize_repo_command_spec(
    name: &str,
    kind: &str,
    args: &[String],
) -> Result<(String, Vec<String>), String> {
    normalize_repo_command_spec_with_allowlist(name, kind, args, &[])
}

/// 校验并规范化仓库命令配置，允许传入已激活策略中声明的额外安全可执行文件名。
pub fn normalize_repo_command_spec_with_allowlist(
    name: &str,
    kind: &str,
    args: &[String],
    extra_allowed: &[String],
) -> Result<(String, Vec<String>), String> {
    normalize_repo_command_spec_with_policy(
        name,
        kind,
        args,
        gitspace_domain::jobs::CommandPolicy::Strict,
        extra_allowed,
    )
}

/// 按指定命令校验策略与额外白名单校验并规范化仓库命令配置。
pub fn normalize_repo_command_spec_with_policy(
    name: &str,
    kind: &str,
    args: &[String],
    policy: gitspace_domain::jobs::CommandPolicy,
    extra_allowed: &[String],
) -> Result<(String, Vec<String>), String> {
    let kind = kind.trim();
    if !matches!(kind, "compile" | "check" | "test" | "package" | "service") {
        return Err(format!(
            "不支持的命令类别：{kind}（仅允许 compile / check / test / package / service）"
        ));
    }
    let raw = name.trim();
    let short = if kind == "service" {
        if raw.starts_with("job.") || raw.starts_with("terminal.") {
            return Err("service 类别命令标识只能使用无前缀短名或 service. 前缀".into());
        }
        raw.strip_prefix("service.").unwrap_or(raw)
    } else {
        if raw.starts_with("service.") || raw.starts_with("terminal.") {
            return Err(format!("{kind} 类别命令标识只能使用无前缀短名或 job. 前缀"));
        }
        raw.strip_prefix("job.").unwrap_or(raw)
    };
    if short.is_empty()
        || short.len() > 64
        || !short
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(
            "命令标识须为 1..=64 位 ASCII 字母、数字、连字符或下划线（不含 . 或 ::）".into(),
        );
    }
    gitspace_domain::jobs::validate_command_with_policy(args, policy, extra_allowed)?;
    let (policy_key, values) = if kind == "service" {
        (format!("service.{short}"), args.to_vec())
    } else {
        let mut v = Vec::with_capacity(args.len() + 1);
        v.push(kind.to_owned());
        v.extend(args.iter().cloned());
        (format!("job.{short}"), v)
    };
    Ok((policy_key, values))
}

/// 将持久化记录的显式扩展元数据应用到已装配命令（保留自动识别隐藏配置，并将临时命令默认后置）。
pub fn apply_command_metas(commands: &mut [RepoCommand], repo_rel: &str, metas: &CommandMetas) {
    let ws_map = metas.get("");
    let repo_map = metas.get(repo_rel);
    for cmd in commands.iter_mut() {
        let mut merged = ws_map
            .and_then(|m| m.get(&cmd.key))
            .cloned()
            .unwrap_or_default();
        if let Some(rm) = repo_map.and_then(|m| m.get(&cmd.key)) {
            if rm.display_name.is_some() {
                merged.display_name = rm.display_name.clone();
            }
            if rm.cwd.is_some() {
                merged.cwd = rm.cwd.clone();
            }
            if !rm.env.is_empty() {
                merged.env = rm.env.clone();
            }
            if rm.timeout_secs.is_some() {
                merged.timeout_secs = rm.timeout_secs;
            }
            if rm.show_in_shortcuts.is_some() {
                merged.show_in_shortcuts = rm.show_in_shortcuts;
            }
            merged.hidden = merged.hidden || rm.hidden;
            merged.disabled = merged.disabled || rm.disabled;
            merged.temporary = merged.temporary || rm.temporary;
            if rm.requirement_id.is_some() {
                merged.requirement_id = rm.requirement_id.clone();
            }
            if rm.worktree_path.is_some() {
                merged.worktree_path = rm.worktree_path.clone();
            }
            if rm.notes.is_some() {
                merged.notes = rm.notes.clone();
            }
        }
        cmd.display_name = merged.display_name;
        cmd.cwd = merged.cwd;
        cmd.env = merged.env;
        cmd.timeout_secs = merged.timeout_secs;
        cmd.hidden = merged.hidden;
        cmd.disabled = cmd.disabled || merged.disabled;
        cmd.temporary = merged.temporary;
        cmd.requirement_id = merged.requirement_id;
        cmd.worktree_path = merged.worktree_path;
        cmd.notes = merged.notes;
        cmd.show_in_shortcuts = merged
            .show_in_shortcuts
            .unwrap_or(!cmd.temporary && !cmd.hidden && !cmd.disabled);
        if cmd.disabled && !cmd.source.contains("已禁用") {
            cmd.source.push_str("（已禁用）");
        }
    }
    commands.sort_by_key(|c| u8::from(c.temporary || c.origin == CommandOrigin::Ai));
}

/// 命令编辑、列表和运行共用草稿。仅在草稿不存在时继承生效版本，损坏的配置须显式报错。
pub fn read_ops_policy(db: &LocalRegistry, ws_key: WorkspaceKey) -> io::Result<Policy> {
    match db.policy_path(ws_key).symlink_metadata() {
        Ok(meta) if meta.is_file() => {
            LocalRegistry::parse_policy(&db.read_policy_draft_text(ws_key)?)
        }
        Ok(_) => Err(io::Error::other("仓库命令策略草稿必须是普通文件")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            Ok(gitspace_application::policy::PolicyStore::inputs(
                db,
                ws_key,
                gitspace_application::policy::Source::Active,
            )?
            .active)
        }
        Err(e) => Err(e),
    }
}

/// 兼容无需返回错误的只读调用。写入及命令执行均使用 read_ops_policy。
pub fn load_ops_policy(db: &LocalRegistry, ws_key: WorkspaceKey) -> Policy {
    read_ops_policy(db, ws_key).unwrap_or_default()
}

/// 统一装配某仓库完整命令清单（自动识别 + 策略层 + 来源标记 + 扩展元数据 + 用户排序）。
pub fn assemble_repo_commands_full(
    db: &LocalRegistry,
    ws_key: WorkspaceKey,
    root: &Path,
    repo_rel: &str,
    policy: &Policy,
) -> (Vec<RepoCommand>, Vec<String>) {
    let global = db.load_global_policy_layer().ok();
    let (mut commands, detected) =
        assemble_repo_commands_with_global(root, repo_rel, global.as_ref(), policy);
    let origins = db.load_command_origins(ws_key).unwrap_or_default();
    let metas = db.load_command_metas(ws_key).unwrap_or_default();
    apply_command_origins(&mut commands, repo_rel, &origins);
    apply_command_metas(&mut commands, repo_rel, &metas);
    if let Ok(ui_state) = db.load_ui_state(ws_key)
        && let Some(order) = ui_state.repo_command_order.get(repo_rel)
    {
        apply_repo_command_order(&mut commands, order);
    }
    (commands, detected)
}

/// 将用户输入的命令行文本安全拆分为参数数组（支持单引号、双引号与反斜杠转义，绝不经 shell 执行）。
pub fn parse_command_args_input(raw: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in raw.chars() {
        if escaped {
            cur.push(ch);
            in_token = true;
            escaped = false;
            continue;
        }
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            Some('"') => match ch {
                '"' => quote = None,
                '\\' => escaped = true,
                _ => cur.push(ch),
            },
            Some(_) => {}
            None => match ch {
                '\\' => {
                    escaped = true;
                    in_token = true;
                }
                '\'' | '"' => {
                    quote = Some(ch);
                    in_token = true;
                }
                c if c.is_whitespace() => {
                    if in_token {
                        args.push(std::mem::take(&mut cur));
                        in_token = false;
                    }
                }
                _ => {
                    cur.push(ch);
                    in_token = true;
                }
            },
        }
    }
    if escaped {
        return Err("命令参数末尾存在未完成的转义符 '\\'".into());
    }
    if quote.is_some() {
        return Err("命令参数存在未闭合的引号".into());
    }
    if in_token {
        args.push(cur);
    }
    Ok(args)
}

/// 将参数数组格式化为可回显编辑的字符串（含空格或引号的参数自动加引号）。
pub fn format_command_args_input(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if !arg.is_empty()
                && !arg
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '\\'))
            {
                arg.clone()
            } else {
                let mut escaped = String::with_capacity(arg.len() + 2);
                escaped.push('"');
                for ch in arg.chars() {
                    if matches!(ch, '"' | '\\') {
                        escaped.push('\\');
                    }
                    escaped.push(ch);
                }
                escaped.push('"');
                escaped
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 解析并校验环境变量文本（每行 `KEY=VALUE`，忽略空行与 `#` 注释）。
pub fn parse_env_lines(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            return Err(format!(
                "环境变量第 {} 行格式无效（应为 KEY=VALUE）",
                idx + 1
            ));
        };
        let key = k.trim();
        validate_env_entry(key, v)?;
        env.insert(key.to_owned(), v.to_owned());
    }
    Ok(env)
}

/// 校验单个环境变量名与值（阻止注入动态库劫持或 shell 启动钩子变量）。
pub fn validate_env_entry(key: &str, val: &str) -> Result<(), String> {
    let valid_key = !key.is_empty()
        && key.len() <= 64
        && key
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid_key {
        return Err(format!("环境变量名无效：{key}"));
    }
    let upper = key.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "LD_PRELOAD"
            | "LD_LIBRARY_PATH"
            | "DYLD_INSERT_LIBRARIES"
            | "DYLD_LIBRARY_PATH"
            | "DYLD_FRAMEWORK_PATH"
            | "BASH_ENV"
            | "ENV"
            | "IFS"
            | "CDPATH"
            | "PATH"
            | "ZDOTDIR"
            | "PROMPT_COMMAND"
            | "NODE_OPTIONS"
            | "PYTHONSTARTUP"
            | "PYTHONPATH"
            | "RUBYOPT"
            | "PERL5OPT"
            | "JAVA_TOOL_OPTIONS"
            | "_JAVA_OPTIONS"
            | "RUSTC_WRAPPER"
            | "GIT_SSH_COMMAND"
            | "GIT_EXEC_PATH"
            | "GIT_EXTERNAL_DIFF"
    ) {
        return Err(format!("出于安全保护，禁止在命令中覆盖环境变量 {key}"));
    }
    if val.len() > 4096 || val.contains('\0') {
        return Err(format!("环境变量 {key} 的值过长或包含非法 NUL 字符"));
    }
    Ok(())
}

/// 校验并规范化命令扩展元数据。
pub fn validate_command_meta(meta: &RepoCommandMeta) -> Result<RepoCommandMeta, String> {
    let clean_opt =
        |opt: &Option<String>, max_len: usize, field: &str| -> Result<Option<String>, String> {
            let Some(s) = opt.as_deref() else {
                return Ok(None);
            };
            let t = s.trim();
            if t.is_empty() {
                return Ok(None);
            }
            if t.chars().count() > max_len || t.chars().any(char::is_control) {
                return Err(format!("{field} 长度不能超过 {max_len} 且不能包含控制字符"));
            }
            Ok(Some(t.to_owned()))
        };
    let cwd = clean_opt(&meta.cwd, 240, "工作目录")?;
    if let Some(ref rel) = cwd
        && !gitspace_domain::history::work_path(Path::new(rel))
    {
        return Err("工作目录必须是仓库或工作树内的相对路径（不能包含 .. 或越界）".into());
    }
    for (k, v) in &meta.env {
        validate_env_entry(k, v)?;
    }
    if let Some(secs) = meta.timeout_secs
        && !(1..=3600).contains(&secs)
    {
        return Err("超时时间需在 1 至 3600 秒之间".into());
    }
    Ok(RepoCommandMeta {
        display_name: clean_opt(&meta.display_name, 80, "显示名称")?,
        cwd,
        env: meta.env.clone(),
        timeout_secs: meta.timeout_secs,
        show_in_shortcuts: meta.show_in_shortcuts,
        hidden: meta.hidden,
        disabled: meta.disabled,
        temporary: meta.temporary,
        requirement_id: clean_opt(&meta.requirement_id, 64, "关联需求 ID")?,
        worktree_path: clean_opt(&meta.worktree_path, 240, "关联工作树路径")?,
        notes: clean_opt(&meta.notes, 500, "备注")?,
    })
}

/// 将元数据补丁合并到已有元数据，确保编辑部分字段时完整保留未修改项。
fn apply_meta_patch(mut base: RepoCommandMeta, patch: RepoCommandMetaPatch) -> RepoCommandMeta {
    if let Some(v) = patch.display_name {
        base.display_name = v;
    }
    if let Some(v) = patch.cwd {
        base.cwd = v;
    }
    if let Some(v) = patch.env {
        base.env = v;
    }
    if let Some(v) = patch.timeout_secs {
        base.timeout_secs = v;
    }
    if let Some(v) = patch.show_in_shortcuts {
        base.show_in_shortcuts = v;
    }
    if let Some(v) = patch.hidden {
        base.hidden = v;
    }
    if let Some(v) = patch.disabled {
        base.disabled = v;
    }
    if let Some(v) = patch.temporary {
        base.temporary = v;
    }
    if let Some(v) = patch.requirement_id {
        base.requirement_id = v;
    }
    if let Some(v) = patch.worktree_path {
        base.worktree_path = v;
    }
    if let Some(v) = patch.notes {
        base.notes = v;
    }
    base
}

/// 安全解析命令执行工作目录（支持相对仓库/工作树根的子目录，严格防越界）。
pub fn resolve_command_cwd(
    checkout_root: &Path,
    relative_cwd: Option<&str>,
) -> io::Result<PathBuf> {
    let base_canon = checkout_root.canonicalize()?;
    let Some(rel_raw) = relative_cwd.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(base_canon);
    };
    let rel = Path::new(rel_raw);
    if !gitspace_domain::history::work_path(rel) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("命令工作目录越界或非法：{rel_raw}"),
        ));
    }
    let target = base_canon.join(rel);
    let target_canon = target.canonicalize().map_err(|e| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("命令工作目录不存在：{rel_raw} · {e}"),
        )
    })?;
    if !target_canon.is_dir() || !target_canon.starts_with(&base_canon) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("命令工作目录超出检出边界：{rel_raw}"),
        ));
    }
    Ok(target_canon)
}

/// 原子写入或移除单条仓库命令覆写到 `policy.json` 草稿；草稿不存在时继承当前生效策略。
pub fn upsert_repo_command_policy(
    db: &LocalRegistry,
    ws_key: WorkspaceKey,
    repo_rel: &str,
    repo_scope: bool,
    policy_key: &str,
    value: Option<Override>,
) -> io::Result<bool> {
    let _guard = db.lock_workspace(ws_key)?;
    upsert_repo_command_policy_locked(db, ws_key, repo_rel, repo_scope, policy_key, value)
}

/// 调用方须已持有 `lock_workspace(ws_key)`：原子写入或移除单条仓库命令覆写到 `policy.json` 草稿。
fn upsert_repo_command_policy_locked(
    db: &LocalRegistry,
    ws_key: WorkspaceKey,
    repo_rel: &str,
    repo_scope: bool,
    policy_key: &str,
    value: Option<Override>,
) -> io::Result<bool> {
    let mut pol = read_ops_policy(db, ws_key)?;
    let existed = if repo_scope {
        pol.repositories
            .get(repo_rel)
            .is_some_and(|l| l.contains_key(policy_key))
    } else {
        pol.workspace.contains_key(policy_key)
    };
    let layer = if repo_scope {
        pol.repositories.entry(repo_rel.to_owned()).or_default()
    } else {
        &mut pol.workspace
    };
    match value {
        Some(ov) => {
            layer.insert(policy_key.to_owned(), ov);
        }
        None => {
            layer.remove(policy_key);
        }
    }
    pol.repositories.retain(|_, l| !l.is_empty());
    let formatted = LocalRegistry::format_policy(&pol);
    db.save_policy_draft_text_locked(ws_key, &formatted)?;
    Ok(existed)
}

/// 检查某条命令是否被策略依赖、交付门禁、服务辅助配置或 CI/CD 流水线引用。
pub fn find_command_references(
    db: &LocalRegistry,
    ws_key: WorkspaceKey,
    repo_rel: &str,
    policy_key: &str,
    repo_scope: bool,
) -> io::Result<Vec<CommandReference>> {
    let draft = read_ops_policy(db, ws_key)?;
    Ok(CommandReferences::load(db, ws_key)?.find(&draft, repo_rel, policy_key, repo_scope))
}

/// 批量操作复用同一份依赖快照，避免每个勾选项都重新读取并序列化所有流水线。
struct CommandReferences {
    active: Policy,
    jobs: Vec<(String, String)>,
}

impl CommandReferences {
    /// 任何配置无法解析时均中止移除，以免将缺少证据当成无引用。
    fn load(db: &LocalRegistry, key: WorkspaceKey) -> io::Result<Self> {
        use gitspace_application::policy::{PolicyStore, Source};
        let active = db.inputs(key, Source::Active)?.active;
        let mut jobs = Vec::new();
        for pipe in db.load_cicd_config_v2(key)?.pipelines {
            for job in pipe.jobs {
                jobs.push((
                    format!("{} / {}", pipe.name, job.name),
                    serde_json::to_string(&job)?,
                ));
            }
        }
        Ok(Self { active, jobs })
    }

    /// 逐一核对精确策略键，不把其他同前缀命令算作引用。
    fn find(
        &self,
        draft: &Policy,
        repo_rel: &str,
        policy_key: &str,
        repo_scope: bool,
    ) -> Vec<CommandReference> {
        let short_name = policy_key
            .split_once('.')
            .map_or(policy_key, |(_, tail)| tail);
        let is_service = policy_key.starts_with("service.") || policy_key.starts_with("terminal.");
        let mut refs = Vec::new();
        let mut seen = BTreeSet::new();
        let mut push_ref = |location: &str, name: &str, detail: String| {
            let key = (location.to_owned(), name.to_owned(), detail.clone());
            if seen.insert(key) {
                refs.push(CommandReference {
                    location: location.to_owned(),
                    name: name.to_owned(),
                    detail,
                });
            }
        };

        let policies = [("策略草稿", draft), ("生效策略", &self.active)];
        let inspect_layer = |loc: &str,
                             layer_owner: &str,
                             layer: &gitspace_domain::discovery::Layer,
                             push: &mut dyn FnMut(&str, &str, String)| {
            let same_repo = layer_owner == repo_rel;
            for (k, v) in layer {
                let vals: Vec<&str> = match v {
                    Override::Set(list) => list.iter().map(String::as_str).collect(),
                    Override::Use(s) => vec![s.as_str()],
                    _ => continue,
                };
                if k.starts_with("needs.") {
                    for dep in &vals {
                        let hit = if let Some((dep_repo, dep_name)) = dep.split_once("::") {
                            dep_name == short_name && (!repo_scope || dep_repo == repo_rel)
                        } else {
                            dep == &short_name
                                && (!repo_scope || same_repo || layer_owner.is_empty())
                        };
                        if hit {
                            let owner_lbl = if layer_owner.is_empty() {
                                "workspace".to_owned()
                            } else {
                                layer_owner.to_owned()
                            };
                            push(
                                loc,
                                &format!("{owner_lbl} · {k}"),
                                format!("任务依赖引用了 {dep}"),
                            );
                        }
                    }
                } else if k == "delivery.requires" && vals.contains(&policy_key) {
                    let owner_lbl = if layer_owner.is_empty() {
                        "workspace".to_owned()
                    } else {
                        layer_owner.to_owned()
                    };
                    push(
                        loc,
                        &format!("{owner_lbl} · delivery.requires"),
                        format!("交付门禁必选检查引用了 {policy_key}"),
                    );
                } else if is_service
                    && (!repo_scope || same_repo || layer_owner.is_empty())
                    && (k == &format!("port.{short_name}")
                        || k == &format!("probe.{short_name}")
                        || k == &format!("endpoint.{short_name}"))
                {
                    let owner_lbl = if layer_owner.is_empty() {
                        "workspace".to_owned()
                    } else {
                        layer_owner.to_owned()
                    };
                    push(
                        loc,
                        &format!("{owner_lbl} · {k}"),
                        format!("服务附属配置引用了 {policy_key}"),
                    );
                }
            }
        };

        for (loc, pol) in &policies {
            inspect_layer(loc, "", &pol.workspace, &mut push_ref);
            for (owner, layer) in &pol.repositories {
                inspect_layer(loc, owner, layer, &mut push_ref);
            }
        }

        for (name, raw) in &self.jobs {
            if raw
                .split(|ch: char| !ch.is_ascii_alphanumeric() && !matches!(ch, '-' | '_' | '.'))
                .any(|word| word == policy_key)
            {
                push_ref(
                    "CI/CD 流水线",
                    name,
                    format!("节点配置中引用了 {policy_key}"),
                );
            }
        }
        refs
    }
}

/// 统一新增、编辑、复制、重命名或迁移作用域的仓库命令持久化入口（桌面端与 MCP 共用）。
pub fn save_repo_command(
    db: &LocalRegistry,
    ws_key: WorkspaceKey,
    req: SaveRepoCommandRequest,
) -> Result<SaveRepoCommandOutcome, String> {
    let guard = db
        .lock_workspace(ws_key)
        .map_err(|e| format!("获取工作区锁失败 · {e}"))?;
    let pol = read_ops_policy(db, ws_key).map_err(|e| e.to_string())?;
    let active_inputs = gitspace_application::policy::PolicyStore::inputs(
        db,
        ws_key,
        gitspace_application::policy::Source::Active,
    )
    .map_err(|e| format!("读取已激活策略失败 · {e}"))?;
    let eff = active_inputs
        .active
        .resolve_with_global(
            Some(&active_inputs.global),
            &req.repo_rel,
            None,
            &gitspace_domain::discovery::Evidence::default(),
            gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
        )
        .map_err(|e| format!("解析已激活策略失败 · {e}"))?;
    let cmd_policy = eff.command_policy();
    let extra_allowed = eff.extra_allowed_executables();
    let (new_key, values) = normalize_repo_command_spec_with_policy(
        &req.name,
        &req.kind,
        &req.args,
        cmd_policy,
        &extra_allowed,
    )?;
    let target_layer_has = |repo_scope: bool, key: &str| {
        if repo_scope {
            pol.repositories
                .get(&req.repo_rel)
                .is_some_and(|l| l.contains_key(key))
        } else {
            pol.workspace.contains_key(key)
        }
    };

    let relocated = req
        .old_target
        .as_ref()
        .is_some_and(|(old_scope, old_key)| *old_scope != req.repo_scope || old_key != &new_key);

    if let Some((old_scope, ref old_key)) = req.old_target {
        if relocated {
            if target_layer_has(req.repo_scope, &new_key) {
                return Err(format!(
                    "目标作用域已存在命令标识「{new_key}」，请更换标识或直接编辑目标命令"
                ));
            }
            let refs = find_command_references(db, ws_key, &req.repo_rel, old_key, old_scope)
                .map_err(|e| format!("检查命令引用失败 · {e}"))?;
            if !refs.is_empty() {
                let sample: Vec<String> = refs
                    .iter()
                    .take(4)
                    .map(|r| format!("{}（{}）", r.name, r.location))
                    .collect();
                return Err(format!(
                    "命令「{old_key}」正被 {} 处配置引用（{}），请保持标识稳定或先解除引用",
                    refs.len(),
                    sample.join("、")
                ));
            }
        }
    } else if !req.allow_overwrite && target_layer_has(req.repo_scope, &new_key) {
        return Err(format!(
            "命令标识「{new_key}」在当前作用域已存在，请更换标识或编辑现有命令"
        ));
    }

    let existing_meta = {
        let metas = db.load_command_metas(ws_key).map_err(|e| e.to_string())?;
        let read_from = |scope: bool, key: &str| {
            let sk = if scope { req.repo_rel.as_str() } else { "" };
            metas.get(sk).and_then(|m| m.get(key)).cloned()
        };
        if let Some((old_scope, ref old_key)) = req.old_target {
            read_from(old_scope, old_key).unwrap_or_default()
        } else {
            read_from(req.repo_scope, &new_key).unwrap_or_default()
        }
    };
    let merged_meta = validate_command_meta(&apply_meta_patch(existing_meta, req.meta_patch))?;
    let existing_origin = req.old_target.as_ref().and_then(|(old_scope, old_key)| {
        let sk = if *old_scope {
            req.repo_rel.as_str()
        } else {
            ""
        };
        db.load_command_origins(ws_key)
            .ok()
            .and_then(|m| m.get(sk).and_then(|sm| sm.get(old_key).copied()))
    });

    let updated = upsert_repo_command_policy_locked(
        db,
        ws_key,
        &req.repo_rel,
        req.repo_scope,
        &new_key,
        Some(Override::Set(values)),
    )
    .map_err(|e| format!("写入策略草稿失败 · {e}"))?;

    let new_scope_key = if req.repo_scope {
        req.repo_rel.as_str()
    } else {
        ""
    };
    if let Some(origin) = req.origin.or(existing_origin) {
        db.set_command_origin_locked(ws_key, new_scope_key, &new_key, Some(origin))
            .map_err(|e| format!("已写入命令，但来源标记保存失败 · {e}"))?;
    }
    db.set_command_meta_locked(
        ws_key,
        new_scope_key,
        &new_key,
        (!merged_meta.is_empty()).then_some(merged_meta),
    )
    .map_err(|e| format!("保存命令扩展元数据失败 · {e}"))?;

    if relocated && let Some((old_scope, ref old_key)) = req.old_target {
        let old_scope_key = if old_scope { req.repo_rel.as_str() } else { "" };
        upsert_repo_command_policy_locked(db, ws_key, &req.repo_rel, old_scope, old_key, None)
            .map_err(|e| format!("已写入新命令，但清理旧策略键失败 · {e}"))?;
        db.set_command_origin_locked(ws_key, old_scope_key, old_key, None)
            .map_err(|e| format!("已写入新命令，但清理旧来源标记失败 · {e}"))?;
        db.set_command_meta_locked(ws_key, old_scope_key, old_key, None)
            .map_err(|e| format!("已写入新命令，但清理旧扩展元数据失败 · {e}"))?;
    }
    drop(guard);

    if relocated
        && let Some((_, ref old_key)) = req.old_target
        && old_key != &new_key
    {
        let _ = db.update_repo_command_order(ws_key, &req.repo_rel, |order| {
            for item in order.iter_mut() {
                if item == old_key {
                    *item = new_key.clone();
                }
            }
            order.dedup();
        });
    }

    Ok(SaveRepoCommandOutcome {
        policy_key: new_key,
        updated,
        relocated,
    })
}

/// 统一删除自定义命令或移除覆写（校验引用保护、自动识别保护，绝不修改仓库文件与运行历史）。
pub fn delete_repo_command(
    db: &LocalRegistry,
    ws_key: WorkspaceKey,
    repo_rel: &str,
    repo_scope: bool,
    policy_key: &str,
    checkout_root: Option<&Path>,
) -> Result<DeleteRepoCommandOutcome, String> {
    let keys = [(policy_key, None)];
    remove_command_overrides(db, ws_key, repo_rel, repo_scope, &keys, checkout_root)?
        .pop()
        .ok_or_else(|| "未找到命令".to_owned())
}

/// 桌面传入打开确认框时的命令快照，拒绝跨仓批量删除和确认期间被替换的命令。
pub fn delete_selected_commands(
    db: &LocalRegistry,
    ws_key: WorkspaceKey,
    repo_rel: &str,
    root: &Path,
    selected: &[RepoCommand],
) -> Result<Vec<DeleteRepoCommandOutcome>, String> {
    let first = selected.first().ok_or("请先选择命令")?;
    if selected
        .iter()
        .any(|c| !c.repo_override && (!c.ws_override || selected.len() != 1))
    {
        return Err("批量删除仅限本仓配置。共享命令须单独确认，自动识别命令可在本仓禁用".into());
    }
    let keys: Vec<_> = selected.iter().map(|c| (c.key.as_str(), Some(c))).collect();
    remove_command_overrides(db, ws_key, repo_rel, first.repo_override, &keys, Some(root))
}

/// 先核对整个选择集的版本、来源与引用，再一次替换策略草稿，禁止逐条写入半个选择集。
fn remove_command_overrides(
    db: &LocalRegistry,
    ws_key: WorkspaceKey,
    repo_rel: &str,
    repo_scope: bool,
    keys: &[(&str, Option<&RepoCommand>)],
    root: Option<&Path>,
) -> Result<Vec<DeleteRepoCommandOutcome>, String> {
    let guard = db.lock_workspace(ws_key).map_err(|e| e.to_string())?;
    let mut policy = read_ops_policy(db, ws_key).map_err(|e| e.to_string())?;
    let before = LocalRegistry::format_policy(&policy);
    let scope = if repo_scope { repo_rel } else { "" };
    let origins = db.load_command_origins(ws_key).map_err(|e| e.to_string())?;
    let metas = db.load_command_metas(ws_key).map_err(|e| e.to_string())?;
    let mut current = root
        .map(|p| assemble_repo_commands(p, repo_rel, &policy).0)
        .unwrap_or_default();
    apply_command_origins(&mut current, repo_rel, &origins);
    apply_command_metas(&mut current, repo_rel, &metas);
    let dependencies = CommandReferences::load(db, ws_key).map_err(|e| e.to_string())?;
    let mut unique = BTreeSet::new();
    for &(key, expected) in keys {
        if !unique.insert(key)
            || !["job.", "service.", "terminal."]
                .iter()
                .any(|prefix| key.starts_with(prefix))
        {
            return Err(format!("重复或无效的命令键 {key}"));
        }
        if let Some(cmd) = expected
            && !current.contains(cmd)
        {
            return Err(format!("命令 {key} 已变化，请刷新后重新选择"));
        }
        let layer = if repo_scope {
            policy.repositories.get(repo_rel)
        } else {
            Some(&policy.workspace)
        };
        if !layer.is_some_and(|l| l.contains_key(key)) {
            return Err(format!(
                "当前作用域未找到命令覆写 {key}，自动识别命令只能禁用"
            ));
        }
        let refs = dependencies.find(&policy, repo_rel, key, repo_scope);
        if !refs.is_empty() {
            let sample = refs
                .iter()
                .take(4)
                .map(|r| format!("{} · {}", r.location, r.name))
                .collect::<Vec<_>>()
                .join("、");
            return Err(format!(
                "命令 {key} 被引用，未删除任何命令。请先检查 {sample}"
            ));
        }
    }
    let layer = if repo_scope {
        policy.repositories.entry(repo_rel.to_owned()).or_default()
    } else {
        &mut policy.workspace
    };
    for &(key, _) in keys {
        layer.remove(key);
    }
    policy.repositories.retain(|_, l| !l.is_empty());
    let remaining = root
        .map(|p| assemble_repo_commands(p, repo_rel, &policy).0)
        .unwrap_or_default();
    if before
        != LocalRegistry::format_policy(&read_ops_policy(db, ws_key).map_err(|e| e.to_string())?)
    {
        return Err("命令配置已变化，请刷新后重试".into());
    }
    db.save_policy_draft_text_locked(ws_key, &LocalRegistry::format_policy(&policy))
        .map_err(|e| e.to_string())?;
    let cleanup_error = |e: io::Error| format!("策略已移除，附属信息清理失败，请刷新核对 · {e}");
    db.prune_command_metadata(ws_key, scope, &unique)
        .map_err(cleanup_error)?;
    drop(guard);
    let mut outcomes = Vec::new();
    for &(key, _) in keys {
        let next = remaining.iter().find(|cmd| cmd.key == key);
        outcomes.push(DeleteRepoCommandOutcome {
            policy_key: key.into(),
            deleted_override: true,
            restored_auto: next.is_some_and(|c| c.origin == CommandOrigin::Auto),
            removed_completely: next.is_none(),
        });
    }
    if !repo_rel.is_empty() {
        db.update_repo_command_order(ws_key, repo_rel, |order| {
            order.retain(|k| {
                !outcomes
                    .iter()
                    .any(|r| r.removed_completely && r.policy_key == *k)
            })
        })
        .map_err(cleanup_error)?;
    }
    Ok(outcomes)
}

/// 统一更新仓库命令状态（禁用/启用/隐藏/显示/恢复默认/转为长期命令/快捷栏开关）。
pub fn set_repo_command_state(
    db: &LocalRegistry,
    ws_key: WorkspaceKey,
    repo_rel: &str,
    repo_scope: bool,
    policy_key: &str,
    action: CommandStateAction,
) -> Result<bool, String> {
    let scope_key = if repo_scope { repo_rel } else { "" };
    let metas = db
        .load_command_metas(ws_key)
        .map_err(|e| format!("读取命令元数据失败 · {e}"))?;
    let mut meta = metas
        .get(scope_key)
        .and_then(|m| m.get(policy_key))
        .cloned()
        .unwrap_or_default();
    let pol = read_ops_policy(db, ws_key).map_err(|e| e.to_string())?;
    let entry = if repo_scope {
        pol.repositories
            .get(repo_rel)
            .and_then(|l| l.get(policy_key))
    } else {
        pol.workspace.get(policy_key)
    };
    let has_custom_args = matches!(entry, Some(Override::Set(v)) if !v.is_empty());

    match action {
        CommandStateAction::Disable => {
            if has_custom_args {
                meta.disabled = true;
                db.set_command_meta(ws_key, scope_key, policy_key, Some(meta))
                    .map_err(|e| format!("更新命令禁用状态失败 · {e}"))?;
            } else {
                upsert_repo_command_policy(
                    db,
                    ws_key,
                    repo_rel,
                    repo_scope,
                    policy_key,
                    Some(Override::Disable),
                )
                .map_err(|e| format!("更新策略草稿失败 · {e}"))?;
            }
            Ok(true)
        }
        CommandStateAction::Enable => {
            let mut changed = false;
            if matches!(entry, Some(Override::Disable)) {
                upsert_repo_command_policy(db, ws_key, repo_rel, repo_scope, policy_key, None)
                    .map_err(|e| format!("恢复命令启用状态失败 · {e}"))?;
                changed = true;
            }
            if meta.disabled || meta.hidden {
                meta.disabled = false;
                meta.hidden = false;
                db.set_command_meta(
                    ws_key,
                    scope_key,
                    policy_key,
                    (!meta.is_empty()).then_some(meta),
                )
                .map_err(|e| format!("更新命令元数据失败 · {e}"))?;
                changed = true;
            }
            Ok(changed)
        }
        CommandStateAction::Hide => {
            meta.hidden = true;
            meta.show_in_shortcuts = Some(false);
            db.set_command_meta(ws_key, scope_key, policy_key, Some(meta))
                .map_err(|e| format!("隐藏命令失败 · {e}"))?;
            Ok(true)
        }
        CommandStateAction::Show => {
            let changed = meta.hidden || meta.show_in_shortcuts == Some(false);
            meta.hidden = false;
            if meta.show_in_shortcuts == Some(false) && !meta.temporary {
                meta.show_in_shortcuts = None;
            }
            db.set_command_meta(
                ws_key,
                scope_key,
                policy_key,
                (!meta.is_empty()).then_some(meta),
            )
            .map_err(|e| format!("恢复显示命令失败 · {e}"))?;
            Ok(changed)
        }
        CommandStateAction::Reset => {
            let existed =
                upsert_repo_command_policy(db, ws_key, repo_rel, repo_scope, policy_key, None)
                    .map_err(|e| format!("重置策略草稿失败 · {e}"))?;
            let _ = db.set_command_origin(ws_key, scope_key, policy_key, None);
            let had_meta = !meta.is_empty();
            let _ = db.set_command_meta(ws_key, scope_key, policy_key, None);
            Ok(existed || had_meta)
        }
        CommandStateAction::Promote => {
            let changed =
                meta.temporary || meta.requirement_id.is_some() || meta.worktree_path.is_some();
            meta.temporary = false;
            meta.requirement_id = None;
            meta.worktree_path = None;
            if meta.show_in_shortcuts == Some(false) && !meta.hidden {
                meta.show_in_shortcuts = None;
            }
            db.set_command_meta(
                ws_key,
                scope_key,
                policy_key,
                (!meta.is_empty()).then_some(meta),
            )
            .map_err(|e| format!("转为长期命令失败 · {e}"))?;
            Ok(changed)
        }
        CommandStateAction::SetShortcut(show) => {
            meta.show_in_shortcuts = Some(show);
            db.set_command_meta(ws_key, scope_key, policy_key, Some(meta))
                .map_err(|e| format!("更新快捷栏设置失败 · {e}"))?;
            Ok(true)
        }
    }
}

/// 查询绑定到指定需求 ID 或工作树路径的临时命令列表（用于结案/删树时提示清理）。
pub fn find_temporary_commands(
    db: &LocalRegistry,
    ws_key: WorkspaceKey,
    req_id: Option<&str>,
    worktree_path: Option<&str>,
) -> Vec<(String, String, RepoCommandMeta)> {
    let Ok(metas) = db.load_command_metas(ws_key) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (scope_key, map) in metas {
        for (policy_key, meta) in map {
            if !meta.temporary {
                continue;
            }
            let match_req = req_id.is_some_and(|r| meta.requirement_id.as_deref() == Some(r));
            let match_wt = worktree_path.is_some_and(|w| {
                meta.worktree_path.as_deref() == Some(w)
                    || meta
                        .worktree_path
                        .as_deref()
                        .is_some_and(|mw| w.ends_with(mw) || mw.ends_with(w))
            });
            if match_req || match_wt {
                out.push((scope_key.clone(), policy_key, meta));
            }
        }
    }
    out
}

/// 线程安全的有界实时日志缓冲区，供后台子进程流式写入与界面定时拉取。
pub struct LiveLogBuffer {
    lines: Mutex<Vec<String>>,
    partial: Mutex<String>,
    cap: usize,
    clipped: AtomicBool,
    revision: AtomicUsize,
}

impl LiveLogBuffer {
    /// 创建指定最大行数的日志缓冲区。
    pub fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            lines: Mutex::new(Vec::new()),
            partial: Mutex::new(String::new()),
            cap: cap.max(16),
            clipped: AtomicBool::new(false),
            revision: AtomicUsize::new(0),
        })
    }

    /// 追加一行日志（超限丢弃最旧行）并递增版本号。
    pub fn push(&self, line: String) {
        if let Ok(mut buf) = self.lines.lock() {
            buf.push(line);
            if buf.len() > self.cap {
                let drop_n = buf.len() - self.cap;
                buf.drain(..drop_n);
                self.clipped.store(true, Ordering::Release);
            }
            self.revision.fetch_add(1, Ordering::Release);
        }
    }

    /// 更新当前尚未以换行结束的实时行（如交互提示或即时回显）；内容变化时递增版本号。
    pub fn set_partial(&self, text: String) {
        if let Ok(mut cur) = self.partial.lock()
            && *cur != text
        {
            *cur = text;
            self.revision.fetch_add(1, Ordering::Release);
        }
    }

    /// 读取当前更新版本号（无锁）。
    pub fn revision(&self) -> usize {
        self.revision.load(Ordering::Acquire)
    }

    /// 取得当前日志快照及是否发生过截断。
    pub fn snapshot(&self) -> (Vec<String>, bool) {
        let lines = self.lines.lock().map(|g| g.clone()).unwrap_or_default();
        (lines, self.clipped.load(Ordering::Acquire))
    }

    /// 取得当前已完成日志行、未换行实时行及是否发生过截断。
    pub fn snapshot_with_partial(&self) -> (Vec<String>, String, bool) {
        let lines = self.lines.lock().map(|g| g.clone()).unwrap_or_default();
        let partial = self.partial.lock().map(|g| g.clone()).unwrap_or_default();
        (lines, partial, self.clipped.load(Ordering::Acquire))
    }
}

/// 线程安全的交互式标准输入句柄，用于在命令运行期间直接向 PTY 写入按键与粘贴文本。
pub struct LiveStdinHandle {
    stdin: Mutex<Option<std::process::ChildStdin>>,
}

impl LiveStdinHandle {
    /// 创建尚未绑定子进程的输入句柄。
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            stdin: Mutex::new(None),
        })
    }

    /// 判断底层标准输入管道当前是否可用。
    pub fn is_open(&self) -> bool {
        self.stdin.lock().is_ok_and(|g| g.is_some())
    }

    /// 向运行中的子进程标准输入写入字节并立即刷新。
    pub fn write_bytes(&self, bytes: &[u8]) -> io::Result<()> {
        use std::io::Write;
        let mut guard = self
            .stdin
            .lock()
            .map_err(|_| io::Error::other("终端输入锁不可用"))?;
        let Some(stdin) = guard.as_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "当前终端不支持交互输入或已结束",
            ));
        };
        stdin.write_all(bytes)?;
        stdin.flush()
    }

    /// 绑定子进程标准输入。
    fn attach(&self, stdin: std::process::ChildStdin) {
        if let Ok(mut guard) = self.stdin.lock() {
            *guard = Some(stdin);
        }
    }

    /// 取出并关闭子进程标准输入。
    fn take(&self) -> Option<std::process::ChildStdin> {
        self.stdin.lock().ok().and_then(|mut g| g.take())
    }
}

/// 清除输出中的 ANSI 转义序列（CSI / OSC / 双字符 ESC）以及不可见控制字符，保留 UTF-8 中文与制表符。
pub fn strip_ansi_and_control(input: &str) -> String {
    gitspace_domain::strip_ansi_and_control(input)
}

/// 将单行原始字节解码、清洗 ANSI 转义并写入本地缓冲与可选实时缓冲。
fn push_decoded_segment(
    raw: &[u8],
    buf: &mut Vec<String>,
    cap: usize,
    clipped: &mut bool,
    live: Option<&Arc<LiveLogBuffer>>,
) {
    if raw.is_empty() {
        return;
    }
    let decoded = String::from_utf8_lossy(raw);
    let cleaned = strip_ansi_and_control(&decoded);
    let trimmed = cleaned.trim_end_matches('\r');
    if trimmed.trim().is_empty() {
        return;
    }
    let line = crate::ai_agent::redact_secret_line(trimmed);
    if let Some(sink) = live {
        sink.push(line.clone());
    }
    buf.push(line);
    if buf.len() > cap {
        buf.remove(0);
        *clipped = true;
    }
}

/// 以原始字节块流式读取子进程输出：同时按 `\n` 与 `\r` 切分、容忍非法 UTF-8 字节并实时推送。
fn drain_stream_to_live(
    mut stream: impl std::io::Read + Send + 'static,
    cap: usize,
    live: Option<Arc<LiveLogBuffer>>,
) -> (Vec<String>, bool) {
    let mut buf = Vec::new();
    let mut clipped = false;
    let mut pending = Vec::<u8>::new();
    let mut chunk = [0u8; 4096];
    let mut prev_cr = false;
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                for &b in &chunk[..n] {
                    if b == b'\n' {
                        if prev_cr {
                            prev_cr = false;
                            continue;
                        }
                        push_decoded_segment(&pending, &mut buf, cap, &mut clipped, live.as_ref());
                        pending.clear();
                    } else if b == b'\r' {
                        prev_cr = true;
                        push_decoded_segment(&pending, &mut buf, cap, &mut clipped, live.as_ref());
                        pending.clear();
                    } else {
                        prev_cr = false;
                        pending.push(b);
                    }
                }
                if pending.len() > 256 {
                    push_decoded_segment(&pending, &mut buf, cap, &mut clipped, live.as_ref());
                    pending.clear();
                }
                if let Some(sink) = live.as_ref() {
                    if pending.is_empty() {
                        sink.set_partial(String::new());
                    } else {
                        let decoded = String::from_utf8_lossy(&pending);
                        let cleaned = strip_ansi_and_control(&decoded);
                        sink.set_partial(crate::ai_agent::redact_secret_line(&cleaned));
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    if !pending.is_empty() {
        push_decoded_segment(&pending, &mut buf, cap, &mut clipped, live.as_ref());
    }
    if let Some(sink) = live.as_ref() {
        sink.set_partial(String::new());
    }
    (buf, clipped)
}

/// 构造流式运行子进程：macOS 实时输出场景优先经 `/usr/bin/script` 分配 PTY 以解除 `pnpm`/`vite` 行缓冲，
/// 其余场景直接建立管道并放入独立进程组，便于取消时连同子孙进程一并回收。
fn spawn_streaming_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
    extra_env: Option<&BTreeMap<String, String>>,
    use_pty: bool,
) -> io::Result<(std::process::Child, Option<std::process::ChildStdin>)> {
    let want_pty = use_pty && cfg!(target_os = "macos") && Path::new("/usr/bin/script").is_file();
    let mut cmd = if want_pty {
        let mut pty = Command::new("/usr/bin/script");
        pty.args(["-q", "/dev/null"]).arg(program).args(args);
        pty
    } else {
        let mut direct = Command::new(program);
        direct.args(args);
        direct
    };
    cmd.current_dir(cwd)
        .env_clear()
        .envs(crate::cicd::process::sanitized_host_env())
        .envs(
            env_map
                .iter()
                .filter(|(k, _)| !crate::cicd::process::is_sensitive_env_key(k)),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // 用户显式配置的命令 env 在过滤工具链环境后叠加，确保 DATABASE_URL/AUTH_* 等合法业务变量不被静默丢弃。
    if let Some(extras) = extra_env {
        cmd.envs(extras);
    }
    if want_pty {
        cmd.env("TERM", "dumb")
            .env("NO_COLOR", "1")
            .env("FORCE_COLOR", "0")
            .env("NPM_CONFIG_COLOR", "false")
            .env_remove("CI")
            .stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    let stdin = if want_pty { child.stdin.take() } else { None };
    Ok((child, stdin))
}

/// 递归收集指定根进程的全部子孙 PID 及独立进程组 PGID（排除自身 PID 所属组，供清理 PTY 子树使用）。
pub fn collect_descendant_tree(root_pid: u32) -> (Vec<u32>, BTreeSet<u32>) {
    let mut desc_pids = Vec::new();
    let mut desc_pgids = BTreeSet::new();
    #[cfg(unix)]
    {
        let self_pid = std::process::id();
        let ps_bin = ["/bin/ps", "/usr/bin/ps"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .unwrap_or("/bin/ps");
        let Ok(out) = Command::new(ps_bin)
            .args(["-eo", "pid=,ppid=,pgid="])
            .env("LC_ALL", "C")
            .output()
        else {
            return (desc_pids, desc_pgids);
        };
        if !out.status.success() {
            return (desc_pids, desc_pgids);
        }
        let mut children_map: BTreeMap<u32, Vec<(u32, u32)>> = BTreeMap::new();
        let mut self_pgid = 0u32;
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut it = line.split_whitespace();
            let (Some(p), Some(pp), Some(pg)) = (it.next(), it.next(), it.next()) else {
                continue;
            };
            let (Ok(pid), Ok(ppid), Ok(pgid)) =
                (p.parse::<u32>(), pp.parse::<u32>(), pg.parse::<u32>())
            else {
                continue;
            };
            if pid == self_pid {
                self_pgid = pgid;
            }
            children_map.entry(ppid).or_default().push((pid, pgid));
        }
        let mut queue = vec![root_pid];
        let mut visited = BTreeSet::new();
        visited.insert(root_pid);
        while let Some(cur) = queue.pop() {
            if let Some(kids) = children_map.get(&cur) {
                for &(kid, pgid) in kids {
                    if kid != self_pid && visited.insert(kid) {
                        desc_pids.push(kid);
                        if pgid > 1 && pgid != self_pgid {
                            desc_pgids.insert(pgid);
                        }
                        queue.push(kid);
                    }
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = root_pid;
    (desc_pids, desc_pgids)
}

/// 在取消或超时时按 `Ctrl-C -> SIGTERM(进程树及独立PGID) -> SIGKILL(进程树及独立PGID)` 优雅回收子孙进程。
fn terminate_process_group(
    child: &mut std::process::Child,
    mut child_stdin: Option<std::process::ChildStdin>,
) {
    use std::io::Write;
    let root_pid = child.id();
    let (desc_pids, desc_pgids) = collect_descendant_tree(root_pid);
    if let Some(mut stdin) = child_stdin.take() {
        let _ = stdin.write_all(b"\x03");
        let _ = stdin.flush();
        drop(stdin);
        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    #[cfg(unix)]
    {
        let root_pgid = format!("-{root_pid}");
        let _ = Command::new("/bin/kill")
            .args(["-TERM", "--", &root_pgid])
            .status();
        for pgid in &desc_pgids {
            let _ = Command::new("/bin/kill")
                .args(["-TERM", "--", &format!("-{pgid}")])
                .status();
        }
        for pid in &desc_pids {
            let _ = Command::new("/bin/kill")
                .args(["-TERM", "--", &pid.to_string()])
                .status();
        }
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &root_pgid])
            .status();
        for pgid in &desc_pgids {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{pgid}")])
                .status();
        }
        for pid in &desc_pids {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &pid.to_string()])
                .status();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// 在指定工作目录内受控执行单条非交互命令，继承登录 Shell / `mise` 工具链并支持超时与取消。
pub fn run_repo_command_blocking(
    cwd: &Path,
    args: &[String],
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
) -> io::Result<RepoCommandOutput> {
    run_repo_command_streaming(cwd, args, toolchain_cfg, timeout, cancel, None)
}

/// 在指定工作目录内受控执行单条非交互命令，并将 stdout/stderr 逐行实时推送至 `live`。
pub fn run_repo_command_streaming(
    cwd: &Path,
    args: &[String],
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
) -> io::Result<RepoCommandOutput> {
    run_repo_command_with_stdin_and_allowlist(
        cwd,
        args,
        toolchain_cfg,
        timeout,
        cancel,
        live,
        None,
        &[],
    )
}

/// 在指定工作目录内受控执行命令，允许传入已激活策略声明的额外安全可执行文件白名单（严格模式）。
pub fn run_repo_command_blocking_with_allowlist(
    cwd: &Path,
    args: &[String],
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
    extra_allowed: &[String],
) -> io::Result<RepoCommandOutput> {
    run_repo_command_blocking_with_policy(
        cwd,
        args,
        toolchain_cfg,
        timeout,
        cancel,
        live,
        gitspace_domain::jobs::CommandPolicy::Strict,
        extra_allowed,
    )
}

/// 在指定工作目录内按指定命令校验策略受控执行命令。
#[allow(clippy::too_many_arguments)]
pub fn run_repo_command_blocking_with_policy(
    cwd: &Path,
    args: &[String],
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
    policy: gitspace_domain::jobs::CommandPolicy,
    extra_allowed: &[String],
) -> io::Result<RepoCommandOutput> {
    run_repo_command_with_stdin_and_policy(
        cwd,
        args,
        toolchain_cfg,
        timeout,
        cancel,
        live,
        None,
        policy,
        extra_allowed,
    )
}

/// 在指定工作目录内受控执行命令，同时支持实时日志流与交互式标准输入。
#[allow(clippy::too_many_arguments)]
pub fn run_repo_command_with_stdin(
    cwd: &Path,
    args: &[String],
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
    live_stdin: Option<&Arc<LiveStdinHandle>>,
) -> io::Result<RepoCommandOutput> {
    run_repo_command_with_stdin_and_allowlist(
        cwd,
        args,
        toolchain_cfg,
        timeout,
        cancel,
        live,
        live_stdin,
        &[],
    )
}

/// 在指定工作目录内受控执行命令（支持实时日志、标准输入及已激活策略的额外可执行文件白名单，严格模式）。
#[allow(clippy::too_many_arguments)]
pub fn run_repo_command_with_stdin_and_allowlist(
    cwd: &Path,
    args: &[String],
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
    live_stdin: Option<&Arc<LiveStdinHandle>>,
    extra_allowed: &[String],
) -> io::Result<RepoCommandOutput> {
    run_repo_command_with_stdin_and_policy(
        cwd,
        args,
        toolchain_cfg,
        timeout,
        cancel,
        live,
        live_stdin,
        gitspace_domain::jobs::CommandPolicy::Strict,
        extra_allowed,
    )
}

/// 在指定工作目录内按指定命令校验策略受控执行命令（支持实时日志与标准输入）。
#[allow(clippy::too_many_arguments)]
pub fn run_repo_command_with_stdin_and_policy(
    cwd: &Path,
    args: &[String],
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
    live_stdin: Option<&Arc<LiveStdinHandle>>,
    policy: gitspace_domain::jobs::CommandPolicy,
    extra_allowed: &[String],
) -> io::Result<RepoCommandOutput> {
    run_repo_command_with_stdin_and_policy_and_limit(
        cwd,
        args,
        toolchain_cfg,
        timeout,
        cancel,
        live,
        live_stdin,
        policy,
        extra_allowed,
        crate::OpsPrefs::default().max_log_lines,
    )
}

/// 在指定工作目录内按指定策略与日志行数上限受控执行命令（支持实时日志、标准输入与额外环境变量）。
#[allow(clippy::too_many_arguments)]
pub fn run_repo_command_with_stdin_and_policy_and_limit(
    cwd: &Path,
    args: &[String],
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
    live_stdin: Option<&Arc<LiveStdinHandle>>,
    policy: gitspace_domain::jobs::CommandPolicy,
    extra_allowed: &[String],
    max_log_lines: usize,
) -> io::Result<RepoCommandOutput> {
    run_repo_command_full(
        cwd,
        args,
        toolchain_cfg,
        None,
        timeout,
        cancel,
        live,
        live_stdin,
        policy,
        extra_allowed,
        max_log_lines,
    )
}

/// 完整参数受控执行命令（支持附加环境变量校验、命令策略、白名单及可配置日志行数上限）。
#[allow(clippy::too_many_arguments)]
pub fn run_repo_command_full(
    cwd: &Path,
    args: &[String],
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    extra_env: Option<&BTreeMap<String, String>>,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
    live_stdin: Option<&Arc<LiveStdinHandle>>,
    policy: gitspace_domain::jobs::CommandPolicy,
    extra_allowed: &[String],
    max_log_lines: usize,
) -> io::Result<RepoCommandOutput> {
    gitspace_domain::jobs::validate_command_with_policy(args, policy, extra_allowed)
        .map_err(|reason| io::Error::new(io::ErrorKind::InvalidInput, reason))?;
    if !cwd.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("工作目录不存在 · {}", cwd.display()),
        ));
    }
    let Some((prog, rest)) = args.split_first() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "命令为空"));
    };
    let (effective_path, env_map) =
        toolchain::build_effective_toolchain_env_for_dir(toolchain_cfg, &[], Some(cwd));
    if let Some(extras) = extra_env {
        for (k, v) in extras {
            validate_env_entry(k, v).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        }
    }
    let resolved_prog = toolchain::resolve_executable_in_path(prog, &effective_path);
    if let Some(sink) = live
        && matches!(prog.as_str(), "mvn" | "java" | "javac" | "gradle")
        && let Some(jh) = env_map.get("JAVA_HOME")
    {
        sink.push(format!("# JAVA_HOME={jh}"));
    }

    let started = Instant::now();
    let (child, child_stdin) = spawn_streaming_command(
        &resolved_prog,
        rest,
        cwd,
        &env_map,
        extra_env,
        live.is_some(),
    )?;
    collect_streaming_child(
        child,
        child_stdin,
        cwd,
        started,
        timeout,
        cancel,
        live,
        live_stdin,
        max_log_lines,
    )
}

/// 在指定工作目录内通过用户 Shell 流式执行单仓终端命令，继承目录级工具链环境。
pub fn run_shell_command_streaming(
    cwd: &Path,
    script: &str,
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
) -> io::Result<RepoCommandOutput> {
    run_shell_command_with_stdin(cwd, script, toolchain_cfg, cancel, live, None)
}

/// 在指定工作目录内通过用户 Shell 执行终端命令，同时支持实时日志流与交互式标准输入。
pub fn run_shell_command_with_stdin(
    cwd: &Path,
    script: &str,
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
    live_stdin: Option<&Arc<LiveStdinHandle>>,
) -> io::Result<RepoCommandOutput> {
    run_shell_command_with_stdin_and_limit(
        cwd,
        script,
        toolchain_cfg,
        cancel,
        live,
        live_stdin,
        crate::OpsPrefs::default().max_log_lines,
    )
}

/// 在指定工作目录内通过用户 Shell 执行终端命令并指定日志行数上限。
pub fn run_shell_command_with_stdin_and_limit(
    cwd: &Path,
    script: &str,
    toolchain_cfg: &toolchain::CicdToolchainConfig,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
    live_stdin: Option<&Arc<LiveStdinHandle>>,
    max_log_lines: usize,
) -> io::Result<RepoCommandOutput> {
    if !cwd.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("工作目录不存在 · {}", cwd.display()),
        ));
    }
    let trimmed = script.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "命令为空"));
    }
    let (_, env_map) =
        toolchain::build_effective_toolchain_env_for_dir(toolchain_cfg, &[], Some(cwd));
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty() && Path::new(s).is_file())
        .or_else(|| {
            ["/bin/zsh", "/bin/bash", "/bin/sh"]
                .into_iter()
                .find(|p| Path::new(p).is_file())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "/bin/sh".into());
    let started = Instant::now();
    let shell_args = ["-c".to_owned(), trimmed.to_owned()];
    let (child, child_stdin) =
        spawn_streaming_command(&shell, &shell_args, cwd, &env_map, None, live.is_some())?;
    collect_streaming_child(
        child,
        child_stdin,
        cwd,
        started,
        None,
        cancel,
        live,
        live_stdin,
        max_log_lines,
    )
}

/// 共用子进程流式采集、取消与超时回收逻辑。
#[allow(clippy::too_many_arguments)]
fn collect_streaming_child(
    mut child: std::process::Child,
    mut child_stdin: Option<std::process::ChildStdin>,
    cwd: &Path,
    started: Instant,
    timeout: Option<Duration>,
    cancel: Option<&Arc<AtomicBool>>,
    live: Option<&Arc<LiveLogBuffer>>,
    live_stdin: Option<&Arc<LiveStdinHandle>>,
    max_log_lines: usize,
) -> io::Result<RepoCommandOutput> {
    if let Some(handle) = live_stdin
        && let Some(stdin) = child_stdin.take()
    {
        handle.attach(stdin);
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let max_log_lines = max_log_lines.clamp(200, 5000);
    let stderr_cap = (max_log_lines / 2).max(200);
    let live_out = live.cloned();
    let t_out = std::thread::spawn(move || match stdout {
        Some(s) => drain_stream_to_live(s, max_log_lines, live_out),
        None => (Vec::new(), false),
    });
    let live_err = live.cloned();
    let t_err = std::thread::spawn(move || match stderr {
        Some(s) => drain_stream_to_live(s, stderr_cap, live_err),
        None => (Vec::new(), false),
    });
    let mut cancelled = false;
    let mut timed_out = false;
    let status = loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            cancelled = true;
            let stdin = child_stdin
                .take()
                .or_else(|| live_stdin.and_then(|h| h.take()));
            terminate_process_group(&mut child, stdin);
            break child.try_wait().and_then(|opt| match opt {
                Some(st) => Ok(st),
                None => child.wait(),
            });
        }
        if timeout.is_some_and(|limit| started.elapsed() >= limit) {
            timed_out = true;
            let stdin = child_stdin
                .take()
                .or_else(|| live_stdin.and_then(|h| h.take()));
            terminate_process_group(&mut child, stdin);
            break child.try_wait().and_then(|opt| match opt {
                Some(st) => Ok(st),
                None => child.wait(),
            });
        }
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => break Err(e),
        }
    };
    drop(child_stdin);
    drop(live_stdin.and_then(|h| h.take()));
    let (mut lines, out_clipped) = t_out.join().unwrap_or_default();
    let (err_lines, err_clipped) = t_err.join().unwrap_or_default();
    let mut truncated = out_clipped || err_clipped;
    if !err_lines.is_empty() {
        if !lines.is_empty() {
            lines.push("--- stderr ---".into());
        }
        lines.extend(err_lines);
    }
    if lines.len() > max_log_lines {
        let drop_n = lines.len() - max_log_lines;
        lines.drain(..drop_n);
        truncated = true;
    }
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let exit_code = status.ok().and_then(|s| s.code());
    let diagnostics = parse_diagnostic_locations(cwd, &lines, 8);
    Ok(RepoCommandOutput {
        lines,
        exit_code,
        elapsed_ms,
        cancelled,
        timed_out,
        truncated,
        diagnostics,
    })
}

/// 从命令输出行中提取最多 `limit` 个位于 `cwd` 内且真实存在的 `路径:行号` 定位。
pub fn parse_diagnostic_locations(
    cwd: &Path,
    lines: &[String],
    limit: usize,
) -> Vec<(String, PathBuf, usize)> {
    let cwd_canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    for line in lines {
        if found.len() >= limit {
            break;
        }
        for token in line.split_whitespace() {
            if found.len() >= limit {
                break;
            }
            let cleaned = token
                .trim_start_matches(['(', '[', '"', '\''])
                .trim_end_matches([')', ']', ',', ';', '"', '\'']);
            let mut parts = cleaned.split(':');
            let Some(path_part) = parts.next() else {
                continue;
            };
            let Some(line_part) = parts.next() else {
                continue;
            };
            if path_part.is_empty()
                || path_part.starts_with("http")
                || !path_part.contains('.')
                || !line_part.bytes().all(|b| b.is_ascii_digit())
            {
                continue;
            }
            let Ok(line_no) = line_part.parse::<usize>() else {
                continue;
            };
            if line_no == 0 {
                continue;
            }
            let candidate = Path::new(path_part);
            let abs = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                cwd_canon.join(candidate)
            };
            if let Ok(canon) = abs.canonicalize()
                && canon.is_file()
                && canon.starts_with(&cwd_canon)
                && seen.insert((canon.clone(), line_no))
            {
                let rel = canon
                    .strip_prefix(&cwd_canon)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| path_part.to_owned());
                found.push((rel, canon, line_no));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证 `LiveLogBuffer` 有界滚动、版本递增与快照读取。
    #[test]
    fn live_log_buffer_is_bounded_and_tracks_revision() {
        let buf = LiveLogBuffer::new(16);
        assert_eq!(buf.revision(), 0);
        for i in 0..20 {
            buf.push(format!("line-{i}"));
        }
        assert_eq!(buf.revision(), 20);
        let (lines, clipped) = buf.snapshot();
        assert!(clipped);
        assert_eq!(lines.len(), 16);
        assert_eq!(lines.first().map(String::as_str), Some("line-4"));
        assert_eq!(lines.last().map(String::as_str), Some("line-19"));
    }

    /// 验证 `run_shell_command_streaming` 能在进程运行过程中实时写入日志缓冲并返回退出码。
    #[test]
    fn shell_streaming_pushes_lines_and_returns_output() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let live = LiveLogBuffer::new(32);
        let cfg = toolchain::CicdToolchainConfig {
            inherit_login_shell_env: false,
            mise_bin_override: None,
            use_mise: false,
            extra_path_dirs: vec![],
            env_overrides: BTreeMap::new(),
        };
        let out = run_shell_command_streaming(
            tmp.path(),
            "echo alpha && echo beta >&2",
            &cfg,
            None,
            Some(&live),
        )?;
        assert_eq!(out.exit_code, Some(0));
        let (streamed, _) = live.snapshot();
        assert!(streamed.iter().any(|l| l == "alpha"));
        assert!(streamed.iter().any(|l| l == "beta"));
        Ok(())
    }

    /// 验证 `strip_ansi_and_control` 移除 CSI/OSC 与控制符，并保留中文 UTF-8 与制表符。
    #[test]
    fn strip_ansi_preserves_utf8_and_removes_sequences() {
        let raw = "\x1b[32m✓\x1b[0m\t服务已就绪\x1b]0;title\x07\x08\x00 http://localhost:5173";
        assert_eq!(
            strip_ansi_and_control(raw),
            "✓\t服务已就绪 http://localhost:5173"
        );
    }

    /// 验证原始字节流切分能处理 `\r` 进度行、非法 UTF-8 字节与非零退出码。
    #[test]
    fn shell_streaming_handles_cr_invalid_utf8_and_exit_code() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let live = LiveLogBuffer::new(64);
        let cfg = toolchain::CicdToolchainConfig {
            inherit_login_shell_env: false,
            mise_bin_override: None,
            use_mise: false,
            extra_path_dirs: vec![],
            env_overrides: BTreeMap::new(),
        };
        let out = run_shell_command_streaming(
            tmp.path(),
            "printf 'step1\\rstep2\\nraw\\377end\\n'; exit 7",
            &cfg,
            None,
            Some(&live),
        )?;
        assert_eq!(out.exit_code, Some(7));
        let (streamed, _) = live.snapshot();
        assert!(streamed.iter().any(|l| l.contains("step1")));
        assert!(streamed.iter().any(|l| l.contains("step2")));
        assert!(
            streamed
                .iter()
                .any(|l| l.contains("raw") && l.contains("end"))
        );
        Ok(())
    }

    /// 验证取消令牌能够通过 `Ctrl-C` / 进程组信号及时终止运行中的子进程。
    #[test]
    fn shell_streaming_cancels_cleanly() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let live = LiveLogBuffer::new(32);
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let cfg = toolchain::CicdToolchainConfig {
            inherit_login_shell_env: false,
            mise_bin_override: None,
            use_mise: false,
            extra_path_dirs: vec![],
            env_overrides: BTreeMap::new(),
        };
        let timer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            cancel_bg.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let out = run_shell_command_streaming(
            tmp.path(),
            "echo started-ok; sleep 30",
            &cfg,
            Some(&cancel),
            Some(&live),
        )?;
        let _ = timer.join();
        assert!(out.cancelled);
        assert!(started.elapsed() < Duration::from_secs(5));
        let (streamed, _) = live.snapshot();
        assert!(streamed.iter().any(|l| l.contains("started-ok")));
        Ok(())
    }

    /// 验证 `LiveStdinHandle` 能向运行中的交互式命令写入输入并收到回显结果。
    #[test]
    fn shell_streaming_accepts_live_stdin() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let live = LiveLogBuffer::new(32);
        let stdin = LiveStdinHandle::new();
        let stdin_writer = stdin.clone();
        let cfg = toolchain::CicdToolchainConfig {
            inherit_login_shell_env: false,
            mise_bin_override: None,
            use_mise: false,
            extra_path_dirs: vec![],
            env_overrides: BTreeMap::new(),
        };
        let feeder = std::thread::spawn(move || {
            for _ in 0..40 {
                if stdin_writer.is_open() {
                    let _ = stdin_writer.write_bytes(b"hello-pty\r");
                    return;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        });
        let out = run_shell_command_with_stdin(
            tmp.path(),
            "IFS= read -r line && printf 'got:%s\\n' \"$line\"",
            &cfg,
            None,
            Some(&live),
            Some(&stdin),
        )?;
        let _ = feeder.join();
        assert_eq!(out.exit_code, Some(0));
        let (streamed, _) = live.snapshot();
        assert!(streamed.iter().any(|l| l.contains("got:hello-pty")));
        Ok(())
    }

    /// 构造默认可见的自动检测命令，排序和来源测试仅覆写所关注的字段。
    fn test_command(key: &str) -> RepoCommand {
        RepoCommand {
            key: key.to_owned(),
            name: key.split_once('.').map_or(key, |(_, n)| n).to_owned(),
            display_name: None,
            kind_key: "check".into(),
            args: vec!["echo".into(), key.to_owned()],
            cwd: None,
            env: BTreeMap::new(),
            timeout_secs: None,
            source: "测试".into(),
            origin: CommandOrigin::Auto,
            disabled: false,
            hidden: false,
            show_in_shortcuts: true,
            temporary: false,
            requirement_id: None,
            worktree_path: None,
            notes: None,
            repo_override: false,
            ws_override: false,
            has_auto_default: true,
            auto_origin_file: None,
        }
    }

    /// 验证自定义命令顺序按已知键稳定置前，未收录的新增命令保持原顺序追加在后，空顺序不改动列表。
    #[test]
    fn apply_repo_command_order_sorts_known_and_appends_new() {
        let mk = test_command;
        let mut cmds = vec![
            mk("job.build"),
            mk("service.dev"),
            mk("job.lint"),
            mk("job.test"),
            mk("job.extra"),
        ];
        apply_repo_command_order(&mut cmds, &[]);
        let keys: Vec<&str> = cmds.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "job.build",
                "service.dev",
                "job.lint",
                "job.test",
                "job.extra"
            ]
        );

        let order = vec![
            "job.test".to_owned(),
            "job.missing".to_owned(),
            "service.dev".to_owned(),
        ];
        apply_repo_command_order(&mut cmds, &order);
        let keys: Vec<&str> = cmds.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "job.test",
                "service.dev",
                "job.build",
                "job.lint",
                "job.extra"
            ]
        );
    }

    /// 验证来源标记识别单仓/工作区作用域并将 AI 新增命令默认排在非 AI 命令之后。
    #[test]
    fn apply_command_origins_classifies_and_defers_ai_commands() {
        let mk = |key: &str, repo_override: bool, ws_override: bool, origin: CommandOrigin| {
            RepoCommand {
                source: origin.label().into(),
                origin,
                repo_override,
                ws_override,
                ..test_command(key)
            }
        };
        let mut cmds = vec![
            mk("job.ai-check", true, false, CommandOrigin::Repo),
            mk("job.manual-build", true, false, CommandOrigin::Repo),
            mk("job.ws-lint", false, true, CommandOrigin::Workspace),
            mk("job.auto-test", false, false, CommandOrigin::Auto),
        ];
        let mut origins = CommandOrigins::new();
        origins.insert(
            "frontend".into(),
            BTreeMap::from([
                ("job.ai-check".into(), CommandOrigin::Ai),
                ("job.manual-build".into(), CommandOrigin::Manual),
            ]),
        );
        origins.insert(
            "".into(),
            BTreeMap::from([("job.ws-lint".into(), CommandOrigin::Manual)]),
        );
        apply_command_origins(&mut cmds, "frontend", &origins);

        let keys: Vec<&str> = cmds.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "job.manual-build",
                "job.ws-lint",
                "job.auto-test",
                "job.ai-check"
            ]
        );
        assert_eq!(cmds[0].origin, CommandOrigin::Manual);
        assert_eq!(cmds[0].source, "手动维护（单仓）");
        assert_eq!(cmds[1].origin, CommandOrigin::Manual);
        assert_eq!(cmds[1].source, "手动维护（工作区）");
        assert_eq!(cmds[2].origin, CommandOrigin::Auto);
        assert_eq!(cmds[3].origin, CommandOrigin::Ai);
        assert_eq!(cmds[3].source, "AI 新增（单仓）");
    }

    /// 验证工作区级命令按目标仓技术栈自动过滤，后端 Maven 仓不混入前端 pnpm 命令。
    #[test]
    fn workspace_commands_filter_by_repo_stack() {
        let maven_markers = vec!["pom.xml".to_owned()];
        let node_markers = vec!["package.json".to_owned()];
        assert!(!command_matches_repo_stack(
            &["pnpm".into(), "install".into()],
            &maven_markers
        ));
        assert!(!command_matches_repo_stack(
            &["rtk".into(), "proxy".into(), "pnpm".into(), "dev".into()],
            &maven_markers
        ));
        assert!(command_matches_repo_stack(
            &["mvn".into(), "test".into()],
            &maven_markers
        ));
        assert!(command_matches_repo_stack(
            &["pnpm".into(), "install".into()],
            &node_markers
        ));
        assert!(!command_matches_repo_stack(
            &["mvn".into(), "compile".into()],
            &node_markers
        ));
        assert!(command_matches_repo_stack(
            &["echo".into(), "hello".into()],
            &maven_markers
        ));
    }

    /// 验证用户显式配置的 `DATABASE_URL` / `AUTH_MODE` 在过滤宿主环境后仍透传，而敏感宿主变量不继承。
    #[test]
    fn run_repo_command_full_preserves_explicit_extra_env() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let extras = BTreeMap::from([
            ("DATABASE_URL".into(), "postgres://demo/db".into()),
            ("AUTH_MODE".into(), "local".into()),
        ]);
        let out = run_repo_command_full(
            tmp.path(),
            &[
                "python3".into(),
                "-c".into(),
                "import os; print(os.environ.get('DATABASE_URL',''), os.environ.get('AUTH_MODE',''), os.environ.get('OPENAI_API_KEY','MISSING'))".into(),
            ],
            &toolchain::CicdToolchainConfig::default(),
            Some(&extras),
            Some(Duration::from_secs(10)),
            None,
            None,
            None,
            gitspace_domain::jobs::CommandPolicy::Dev,
            &[],
            200,
        )?;
        assert_eq!(out.exit_code, Some(0), "stderr/lines: {:?}", out.lines);
        let joined = out.lines.join("\n");
        assert!(
            joined.contains("postgres://demo/db local MISSING"),
            "unexpected env output: {joined}"
        );
        Ok(())
    }
}
