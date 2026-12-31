//! 本机第三方软件与终端目录。支持纯文件系统只读探测、用户自定义登记、
//! 按仓库技术栈自动装配与四级策略覆写，并通过结构化参数安全启动（不拼接 shell）。

use crate::registry::{LocalRegistry, read_json, require_directory, write_json};
use gitspace_domain::{discovery::Override, policy::Policy};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

/// 本机已安装外部软件探测缓存有效期（60 秒）。
const DETECT_APPS_TTL: Duration = Duration::from_secs(60);

type InstalledAppsCache = Mutex<Option<(Instant, Vec<ExternalApp>)>>;

fn detected_apps_cache() -> &'static InstalledAppsCache {
    static CACHE: OnceLock<InstalledAppsCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// 主动失效本机已安装外部软件探测缓存（保存设置或用户触发重新探测时调用）。
pub fn invalidate_installed_apps_cache() {
    if let Ok(mut guard) = detected_apps_cache().lock() {
        *guard = None;
    }
}

/// 外部软件分类。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalAppKind {
    /// 终端应用（如 Terminal、iTerm2、Ghostty、Warp、WezTerm）。
    Terminal,
    /// 编辑器或 IDE（如 IntelliJ IDEA、WebStorm、Cursor、VS Code、Zed、HBuilderX）。
    #[default]
    Editor,
    /// 其他辅助工具（如访达或自定义程序）。
    Other,
}

impl ExternalAppKind {
    /// 中文分类标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Terminal => "终端",
            Self::Editor => "编辑器",
            Self::Other => "其他",
        }
    }
}

/// 单个可启动的第三方软件或终端条目。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalApp {
    /// 稳定标识（如 `terminal`、`intellij-idea`、`custom-my-ide`）。
    pub id: String,
    /// 界面显示名称。
    pub name: String,
    /// 分类。
    #[serde(default)]
    pub kind: ExternalAppKind,
    /// `.app` 路径、macOS 应用名或绝对可执行路径。
    pub target: String,
    /// 额外参数模板，支持 `{dir}`、`{repo}`、`{branch}`。留空时直接传入目标目录。
    #[serde(default)]
    pub args: Vec<String>,
    /// 是否由用户手工新增。
    #[serde(default)]
    pub custom: bool,
}

/// 应用全局共享的第三方软件与默认打开偏好配置（`external-apps.json`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalAppsConfig {
    /// 结构版本。
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 用户自定义或覆写的外部软件列表。
    #[serde(default)]
    pub apps: Vec<ExternalApp>,
    /// 全局首选终端 ID。
    #[serde(default)]
    pub default_terminal: Option<String>,
    /// 全局首选编辑器 ID。
    #[serde(default)]
    pub default_editor: Option<String>,
}

fn default_schema_version() -> u32 {
    1
}

impl Default for ExternalAppsConfig {
    /// 返回默认空自定义配置（运行时自动合并本机只读探测结果）。
    fn default() -> Self {
        Self {
            schema_version: 1,
            apps: Vec::new(),
            default_terminal: None,
            default_editor: None,
        }
    }
}

/// 某个仓库最终解析得到的外部打开方式及来源说明。
#[derive(Clone, Debug, Default)]
pub struct ResolvedOpeners {
    /// 生效的默认编辑器或 IDE（显式禁用时为 `None`）。
    pub editor: Option<ExternalApp>,
    /// 编辑器来源描述。
    pub editor_source: String,
    /// 生效的默认终端（显式禁用时为 `None`）。
    pub terminal: Option<ExternalApp>,
    /// 终端来源描述。
    pub terminal_source: String,
    /// 本机已探测与用户自定义合并后的全部可用软件。
    pub available: Vec<ExternalApp>,
}

impl LocalRegistry {
    /// 全局外部软件配置文件路径（不绑定单一客户工作区）。
    pub fn external_apps_path(&self) -> PathBuf {
        self.directory().join("external-apps.json")
    }

    /// 读取全局第三方软件与终端配置；缺失返回默认值，损坏或版本不符时先备份再回退默认值。
    pub fn load_external_apps(&self) -> io::Result<ExternalAppsConfig> {
        let path = self.external_apps_path();
        if require_directory(self.directory()).is_err() {
            return Ok(ExternalAppsConfig::default());
        }
        match read_json::<ExternalAppsConfig>(&path) {
            Ok(cfg) if cfg.schema_version == 1 => Ok(cfg),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(ExternalAppsConfig::default()),
            Ok(_) | Err(_) => {
                crate::registry::backup_corrupt_json(&path);
                Ok(ExternalAppsConfig::default())
            }
        }
    }

    /// 原子保存全局第三方软件与终端配置（持登记锁，禁止受限句柄写入）。
    pub fn save_external_apps(&self, cfg: &ExternalAppsConfig) -> io::Result<()> {
        if self.pinned.is_some() {
            return Err(io::Error::other("受限工作区句柄不可修改全局外部软件配置"));
        }
        self.ensure_registry_initialized()?;
        let _guard = self.lock_registry()?;
        let mut clean = cfg.clone();
        clean.schema_version = 1;
        invalidate_installed_apps_cache();
        write_json(&self.external_apps_path(), &clean, true)
    }
}

/// 只读探测常见已安装终端、编辑器/IDE 与访达（绝不启动外部进程，进程内缓存 60 秒）。
pub fn detect_installed_apps() -> Vec<ExternalApp> {
    if let Ok(guard) = detected_apps_cache().lock()
        && let Some((ts, cached)) = guard.as_ref()
        && ts.elapsed() < DETECT_APPS_TTL
    {
        return cached.clone();
    }
    let candidates: &[(&str, &str, ExternalAppKind, &[&str])] = &[
        // 终端
        (
            "terminal",
            "Terminal",
            ExternalAppKind::Terminal,
            &["/System/Applications/Utilities/Terminal.app"],
        ),
        (
            "iterm2",
            "iTerm2",
            ExternalAppKind::Terminal,
            &["/Applications/iTerm.app", "iTerm.app"],
        ),
        (
            "ghostty",
            "Ghostty",
            ExternalAppKind::Terminal,
            &["/Applications/Ghostty.app", "Ghostty.app"],
        ),
        (
            "warp",
            "Warp",
            ExternalAppKind::Terminal,
            &["/Applications/Warp.app", "Warp.app"],
        ),
        (
            "wezterm",
            "WezTerm",
            ExternalAppKind::Terminal,
            &["/Applications/WezTerm.app", "WezTerm.app"],
        ),
        (
            "alacritty",
            "Alacritty",
            ExternalAppKind::Terminal,
            &["/Applications/Alacritty.app", "Alacritty.app"],
        ),
        (
            "kitty",
            "kitty",
            ExternalAppKind::Terminal,
            &["/Applications/kitty.app", "kitty.app"],
        ),
        (
            "tabby",
            "Tabby",
            ExternalAppKind::Terminal,
            &["/Applications/Tabby.app", "Tabby.app"],
        ),
        (
            "hyper",
            "Hyper",
            ExternalAppKind::Terminal,
            &["/Applications/Hyper.app", "Hyper.app"],
        ),
        // IDE 与编辑器
        (
            "intellij-idea",
            "IntelliJ IDEA",
            ExternalAppKind::Editor,
            &["/Applications/IntelliJ IDEA.app", "IntelliJ IDEA.app"],
        ),
        (
            "intellij-idea-ce",
            "IntelliJ IDEA CE",
            ExternalAppKind::Editor,
            &["/Applications/IntelliJ IDEA CE.app", "IntelliJ IDEA CE.app"],
        ),
        (
            "webstorm",
            "WebStorm",
            ExternalAppKind::Editor,
            &["/Applications/WebStorm.app", "WebStorm.app"],
        ),
        (
            "rustrover",
            "RustRover",
            ExternalAppKind::Editor,
            &["/Applications/RustRover.app", "RustRover.app"],
        ),
        (
            "goland",
            "GoLand",
            ExternalAppKind::Editor,
            &["/Applications/GoLand.app", "GoLand.app"],
        ),
        (
            "hbuilderx",
            "HBuilderX",
            ExternalAppKind::Editor,
            &["/Applications/HBuilderX.app", "HBuilderX.app"],
        ),
        (
            "cursor",
            "Cursor",
            ExternalAppKind::Editor,
            &["/Applications/Cursor.app", "Cursor.app"],
        ),
        (
            "vscode",
            "VS Code",
            ExternalAppKind::Editor,
            &[
                "/Applications/Visual Studio Code.app",
                "Visual Studio Code.app",
            ],
        ),
        (
            "zed",
            "Zed",
            ExternalAppKind::Editor,
            &["/Applications/Zed.app", "Zed.app"],
        ),
        (
            "trae",
            "Trae",
            ExternalAppKind::Editor,
            &["/Applications/Trae.app", "Trae.app"],
        ),
        (
            "windsurf",
            "Windsurf",
            ExternalAppKind::Editor,
            &["/Applications/Windsurf.app", "Windsurf.app"],
        ),
        (
            "antigravity",
            "Antigravity",
            ExternalAppKind::Editor,
            &["/Applications/Antigravity.app", "Antigravity.app"],
        ),
        (
            "sublime-text",
            "Sublime Text",
            ExternalAppKind::Editor,
            &["/Applications/Sublime Text.app", "Sublime Text.app"],
        ),
        (
            "fleet",
            "Fleet",
            ExternalAppKind::Editor,
            &["/Applications/Fleet.app", "Fleet.app"],
        ),
        (
            "pycharm",
            "PyCharm",
            ExternalAppKind::Editor,
            &["/Applications/PyCharm.app", "PyCharm.app"],
        ),
        (
            "pycharm-ce",
            "PyCharm CE",
            ExternalAppKind::Editor,
            &["/Applications/PyCharm CE.app", "PyCharm CE.app"],
        ),
        (
            "datagrip",
            "DataGrip",
            ExternalAppKind::Editor,
            &["/Applications/DataGrip.app", "DataGrip.app"],
        ),
        (
            "xcode",
            "Xcode",
            ExternalAppKind::Editor,
            &["/Applications/Xcode.app", "Xcode.app"],
        ),
        (
            "nova",
            "Nova",
            ExternalAppKind::Editor,
            &["/Applications/Nova.app", "Nova.app"],
        ),
        // 系统工具
        (
            "finder",
            "访达",
            ExternalAppKind::Other,
            &["/System/Library/CoreServices/Finder.app"],
        ),
    ];
    let home_apps = dirs::home_dir().map(|h| h.join("Applications"));
    let mut found = Vec::new();
    for (id, name, kind, paths) in candidates {
        let mut hit = None;
        for p in *paths {
            let path = PathBuf::from(p);
            if path.is_absolute() {
                if path.exists() {
                    hit = Some(path.display().to_string());
                    break;
                }
            } else if let Some(h) = &home_apps {
                let candidate = h.join(p);
                if candidate.exists() {
                    hit = Some(candidate.display().to_string());
                    break;
                }
            }
        }
        if let Some(target) = hit {
            found.push(ExternalApp {
                id: (*id).to_owned(),
                name: (*name).to_owned(),
                kind: *kind,
                target,
                args: Vec::new(),
                custom: false,
            });
        }
    }
    if let Ok(mut guard) = detected_apps_cache().lock() {
        *guard = Some((Instant::now(), found.clone()));
    }
    found
}

/// 合并探测软件与用户自定义软件，同 ID 时用户自定义优先。
pub fn merge_available_apps(cfg: &ExternalAppsConfig) -> Vec<ExternalApp> {
    let mut apps = detect_installed_apps();
    for custom in &cfg.apps {
        if let Some(pos) = apps.iter().position(|a| a.id == custom.id) {
            apps[pos] = custom.clone();
        } else {
            apps.push(custom.clone());
        }
    }
    apps
}

/// 按 ID 或名称查找可用软件（忽略大小写）。
fn find_app<'a>(apps: &'a [ExternalApp], selector: &str) -> Option<&'a ExternalApp> {
    let sel = selector.trim();
    if sel.is_empty() {
        return None;
    }
    apps.iter()
        .find(|a| a.id.eq_ignore_ascii_case(sel) || a.name.eq_ignore_ascii_case(sel))
}

/// 从策略层读取单仓/工作区/预设/全局层对 `open.editor` 或 `open.terminal` 的覆盖值。
fn policy_override<'a>(
    policy: Option<&'a Policy>,
    global: Option<&'a gitspace_domain::discovery::Layer>,
    repo_rel: &str,
    field: &str,
) -> Option<(&'static str, &'a Override)> {
    if let Some(p) = policy {
        if let Some(ov) = p.repositories.get(repo_rel).and_then(|l| l.get(field))
            && !matches!(ov, Override::Inherit)
        {
            return Some(("单仓覆写", ov));
        }
        if let Some(ov) = p.workspace.get(field)
            && !matches!(ov, Override::Inherit)
        {
            return Some(("工作区覆写", ov));
        }
        if let Some(ov) = p.preset.get(field)
            && !matches!(ov, Override::Inherit)
        {
            return Some(("预设覆写", ov));
        }
    }
    if let Some(ov) = global.and_then(|g| g.get(field))
        && !matches!(ov, Override::Inherit)
    {
        return Some(("全局策略覆写", ov));
    }
    None
}

/// 根据仓库特征文件返回首选编辑器候选 ID 顺序。
fn auto_editor_candidates(features: &[String]) -> (&'static [&'static str], &'static str) {
    let has = |needle: &str| features.iter().any(|f| f.contains(needle));
    if has("pom.xml") || has("build.gradle") {
        (
            &[
                "intellij-idea",
                "intellij-idea-ce",
                "cursor",
                "vscode",
                "zed",
            ],
            "自动装配 · JVM",
        )
    } else if has("pages.config") || has("manifest.json") || has("uniapp") {
        (
            &["hbuilderx", "webstorm", "cursor", "vscode", "zed"],
            "自动装配 · UniApp",
        )
    } else if has("Cargo.toml") {
        (&["rustrover", "zed", "cursor", "vscode"], "自动装配 · Rust")
    } else if has("go.mod") {
        (&["goland", "zed", "cursor", "vscode"], "自动装配 · Go")
    } else if has("package.json") {
        (&["webstorm", "cursor", "vscode", "zed"], "自动装配 · Web")
    } else {
        (
            &["cursor", "vscode", "zed", "intellij-idea", "webstorm"],
            "通用默认",
        )
    }
}

/// 解析某个仓库最终生效的默认编辑器、默认终端及其来源追溯（不含全局策略层，兼容既有调用）。
pub fn resolve_repo_openers(
    cfg: &ExternalAppsConfig,
    policy: Option<&Policy>,
    repo_rel: &str,
    detected_features: &[String],
) -> ResolvedOpeners {
    resolve_repo_openers_with_global(cfg, policy, None, repo_rel, detected_features)
}

/// 解析某个仓库最终生效的默认编辑器、默认终端及其来源追溯（按 `单仓 → 工作区 → 预设 → 全局策略 → 自动装配` 合成）。
pub fn resolve_repo_openers_with_global(
    cfg: &ExternalAppsConfig,
    policy: Option<&Policy>,
    global: Option<&gitspace_domain::discovery::Layer>,
    repo_rel: &str,
    detected_features: &[String],
) -> ResolvedOpeners {
    let available = merge_available_apps(cfg);
    let resolve_slot = |field: &str,
                        kind: ExternalAppKind,
                        global_default: Option<&str>,
                        auto: (&[&str], &str)|
     -> (Option<ExternalApp>, String) {
        if let Some((src, ov)) = policy_override(policy, global, repo_rel, field) {
            match ov {
                Override::Disable => return (None, format!("{src} · 已禁用")),
                Override::Clear => return (None, format!("{src} · 已清空")),
                Override::Set(vals) => {
                    if let Some(sel) = vals.first() {
                        if let Some(app) = find_app(&available, sel) {
                            return (Some(app.clone()), src.to_owned());
                        }
                        return (None, format!("{src} · 未找到 {sel}"));
                    }
                    return (None, format!("{src} · 已清空"));
                }
                Override::Use(id) => {
                    if let Some(app) = find_app(&available, id) {
                        return (Some(app.clone()), src.to_owned());
                    }
                    return (None, format!("{src} · 未找到 {id}"));
                }
                Override::Inherit => {}
            }
        }
        if kind == ExternalAppKind::Editor {
            // 优先按仓库技术栈特征自动装配
            let (cands, label) = auto;
            if let Some(app) = cands.iter().find_map(|id| find_app(&available, id))
                && !matches!(label, "通用默认")
            {
                return (Some(app.clone()), label.to_owned());
            }
        }
        if let Some(def_id) = global_default
            && let Some(app) = find_app(&available, def_id)
        {
            return (Some(app.clone()), "全局默认".to_owned());
        }
        if kind == ExternalAppKind::Editor {
            let (cands, label) = auto;
            if let Some(app) = cands.iter().find_map(|id| find_app(&available, id)) {
                return (Some(app.clone()), label.to_owned());
            }
        }
        if let Some(app) = available.iter().find(|a| a.kind == kind) {
            return (Some(app.clone()), "本机探测".to_owned());
        }
        (None, "未配置".to_owned())
    };

    let auto_editor = auto_editor_candidates(detected_features);
    let (editor, editor_source) = resolve_slot(
        "open.editor",
        ExternalAppKind::Editor,
        cfg.default_editor.as_deref(),
        auto_editor,
    );
    let (terminal, terminal_source) = resolve_slot(
        "open.terminal",
        ExternalAppKind::Terminal,
        cfg.default_terminal.as_deref(),
        (
            &["terminal", "iterm2", "ghostty", "warp", "wezterm"],
            "本机探测",
        ),
    );

    ResolvedOpeners {
        editor,
        editor_source,
        terminal,
        terminal_source,
        available,
    }
}

/// 替换参数模板变量，绝不经过 shell 解析。
fn expand_arg(template: &str, dir: &str, repo_rel: &str, branch: &str) -> String {
    template
        .replace("{dir}", dir)
        .replace("{repo}", repo_rel)
        .replace("{branch}", branch)
}

/// 安全启动外部软件或终端打开指定目录，参数结构化传递，拒绝不存在的目标目录。
pub fn launch_external_app(
    app: &ExternalApp,
    dir: &Path,
    repo_rel: &str,
    branch: Option<&str>,
) -> io::Result<()> {
    if !dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("目标目录不存在 · {}", dir.display()),
        ));
    }
    let dir_str = dir.display().to_string();
    let br = branch.unwrap_or_default();
    let target = app.target.trim();
    if target.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("软件「{}」未配置启动目标", app.name),
        ));
    }
    let expanded: Vec<String> = app
        .args
        .iter()
        .map(|a| expand_arg(a, &dir_str, repo_rel, br))
        .collect();
    let is_mac_bundle = cfg!(target_os = "macos")
        && (target.ends_with(".app") || target.ends_with(".app/") || !target.contains('/'));
    if is_mac_bundle {
        let mut cmd = Command::new("open");
        cmd.args(["-a", target]);
        if expanded.is_empty() {
            cmd.arg(dir);
        } else {
            cmd.arg("--args").args(&expanded);
        }
        cmd.spawn()
            .map_err(|e| io::Error::other(format!("无法启动「{}」· {e}", app.name)))?;
        return Ok(());
    }
    let mut cmd = Command::new(target);
    cmd.current_dir(dir);
    if expanded.is_empty() {
        cmd.arg(dir);
    } else {
        cmd.args(&expanded);
    }
    cmd.spawn()
        .map_err(|e| io::Error::other(format!("无法启动「{}」· {e}", app.name)))?;
    Ok(())
}

/// 使用指定外部软件打开单个普通文件（结构化参数，不经过 shell 拼接）。
pub fn launch_external_file(app: &ExternalApp, file: &Path) -> io::Result<()> {
    if !file.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("目标文件不存在 · {}", file.display()),
        ));
    }
    let target = app.target.trim();
    if target.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("软件「{}」未配置启动目标", app.name),
        ));
    }
    let is_mac_bundle = cfg!(target_os = "macos")
        && (target.ends_with(".app") || target.ends_with(".app/") || !target.contains('/'));
    if is_mac_bundle {
        let mut cmd = Command::new("open");
        cmd.args(["-a", target]).arg(file);
        cmd.spawn()
            .map_err(|e| io::Error::other(format!("无法用「{}」打开文件 · {e}", app.name)))?;
        return Ok(());
    }
    let mut cmd = Command::new(target);
    if let Some(parent) = file.parent()
        && parent.is_dir()
    {
        cmd.current_dir(parent);
    }
    cmd.arg(file);
    cmd.spawn()
        .map_err(|e| io::Error::other(format!("无法用「{}」打开文件 · {e}", app.name)))?;
    Ok(())
}

/// 使用系统默认应用打开单个普通文件（macOS 为 `open`，其他平台回退 `xdg-open`）。
pub fn open_file_with_system_default(file: &Path) -> io::Result<()> {
    if !file.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("目标文件不存在 · {}", file.display()),
        ));
    }
    let mut cmd = if cfg!(target_os = "macos") {
        Command::new("open")
    } else {
        Command::new("xdg-open")
    };
    cmd.arg(file);
    cmd.spawn()
        .map_err(|e| io::Error::other(format!("无法用系统默认应用打开文件 · {e}")))?;
    Ok(())
}

/// 使用系统默认纯文本编辑器打开文件（macOS 为 `open -t`，绝不执行 `.sh` 等脚本）。
pub fn open_file_in_text_editor(file: &Path) -> io::Result<()> {
    if !file.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("目标文件不存在 · {}", file.display()),
        ));
    }
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.arg("-t");
        c
    } else {
        Command::new("xdg-open")
    };
    cmd.arg(file);
    cmd.spawn()
        .map_err(|e| io::Error::other(format!("无法用系统文本编辑器打开文件 · {e}")))?;
    Ok(())
}

/// 在系统文件管理器中显示目标：文件或符号链接高亮定位，目录直接打开。
pub fn reveal_in_file_manager(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("目标路径不存在 · {}", path.display()),
            )
        } else {
            e
        }
    })?;
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        if meta.file_type().is_file() || meta.file_type().is_symlink() {
            c.arg("-R");
        }
        c.arg(path);
        c
    } else {
        let mut c = Command::new("xdg-open");
        if meta.file_type().is_dir() {
            c.arg(path);
        } else if let Some(parent) = path.parent() {
            c.arg(parent);
        } else {
            c.arg(path);
        }
        c
    };
    cmd.spawn()
        .map_err(|e| io::Error::other(format!("无法打开文件管理器 · {e}")))?;
    Ok(())
}

/// 从原生文件弹窗选中的 `.app` 包或可执行文件路径自动推断显示名、分类与稳定 ID。
pub fn infer_app_from_path(path: &Path) -> ExternalApp {
    let raw_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("自定义软件");
    let clean_name = raw_name
        .strip_suffix(".app")
        .or_else(|| raw_name.strip_suffix(".APP"))
        .unwrap_or(raw_name)
        .trim();
    let name = if clean_name.is_empty() {
        "自定义软件".to_owned()
    } else {
        clean_name.to_owned()
    };
    let lower = name.to_ascii_lowercase();
    let kind = if [
        "terminal",
        "iterm",
        "ghostty",
        "warp",
        "wezterm",
        "alacritty",
        "kitty",
        "tabby",
        "hyper",
        "shell",
        "console",
        "tmux",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        ExternalAppKind::Terminal
    } else if [
        "code",
        "cursor",
        "idea",
        "webstorm",
        "rustrover",
        "goland",
        "pycharm",
        "datagrip",
        "zed",
        "trae",
        "windsurf",
        "fleet",
        "sublime",
        "hbuilder",
        "xcode",
        "nova",
        "studio",
        "vim",
        "neovim",
        "emacs",
        "antigravity",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        ExternalAppKind::Editor
    } else {
        ExternalAppKind::Other
    };
    ExternalApp {
        id: make_custom_app_id(&name),
        name,
        kind,
        target: path.display().to_string(),
        args: Vec::new(),
        custom: true,
    }
}

/// 快速构造用户自定义条目的规范 ID（仅保留 ASCII 字母数字与连字符）。
pub fn make_custom_app_id(name: &str) -> String {
    let mut slug = String::from("custom-");
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && slug.len() > 7 {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_end_matches('-');
    if trimmed.len() <= 7 {
        format!(
            "custom-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        )
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证单文件打开、系统默认打开与访达定位均拒绝不存在路径且返回 `NotFound`。
    #[test]
    fn file_openers_reject_missing_paths() {
        let missing = Path::new("/nonexistent-gitspace-test-dir-000/missing-file.txt");
        let app = ExternalApp {
            id: "test-editor".into(),
            name: "TestEditor".into(),
            kind: ExternalAppKind::Editor,
            target: "/Applications/TestEditor.app".into(),
            args: Vec::new(),
            custom: true,
        };
        let e1 = launch_external_file(&app, missing);
        assert_eq!(e1.err().map(|e| e.kind()), Some(io::ErrorKind::NotFound));
        let e2 = open_file_with_system_default(missing);
        assert_eq!(e2.err().map(|e| e.kind()), Some(io::ErrorKind::NotFound));
        let e3 = open_file_in_text_editor(missing);
        assert_eq!(e3.err().map(|e| e.kind()), Some(io::ErrorKind::NotFound));
        let e4 = reveal_in_file_manager(missing);
        assert_eq!(e4.err().map(|e| e.kind()), Some(io::ErrorKind::NotFound));
    }
}
