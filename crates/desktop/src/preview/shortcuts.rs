//! 工作区级自定义快捷键注册表、语法校验、冲突检测与运行时热重绑。
//!
//! 绑定格式采用 GPUI 键位语法（小写连字符分隔，如 `cmd-shift-k`、`ctrl-alt-p`）。
//! 每个可重绑动作至少要求一个非 `shift` 修饰键（`cmd` / `ctrl` / `alt` / `secondary`），
//! 避免误劫持普通文本输入。覆写旧键位时通过绑定 `UnboundShortcut` 阻止默认动作触发。

use super::*;
use std::collections::BTreeSet;
use std::sync::Mutex;

/// 单条可自定义快捷键元数据。
#[derive(Clone, Copy, Debug)]
pub(super) struct ShortcutSpec {
    /// 持久化至 `WorkspaceUiState::custom_shortcuts` 的稳定键。
    pub(super) id: &'static str,
    /// 设置页分组名称。
    pub(super) group: &'static str,
    /// 中文动作说明。
    pub(super) label: &'static str,
    /// 默认 GPUI 键位表达式（如 `cmd-shift-k`）。
    pub(super) default_key: &'static str,
}

/// 全部支持自定义重绑的快捷键清单（共 19 项）。
pub(super) const SHORTCUT_SPECS: &[ShortcutSpec] = &[
    ShortcutSpec {
        id: "open_command_center",
        group: "工作区与窗口",
        label: "打开全局悬浮命令中心",
        default_key: "cmd-k",
    },
    ShortcutSpec {
        id: "toggle_overview",
        group: "工作区与窗口",
        label: "切换多仓空间总览卡片墙",
        default_key: "cmd-0",
    },
    ShortcutSpec {
        id: "toggle_sidebar",
        group: "工作区与窗口",
        label: "收起或展开当前侧栏 / CI/CD 战情态",
        default_key: "cmd-b",
    },
    ShortcutSpec {
        id: "new_workspace_tab",
        group: "工作区与窗口",
        label: "快速切换或打开工作区",
        default_key: "cmd-t",
    },
    ShortcutSpec {
        id: "choose_root",
        group: "工作区与窗口",
        label: "选择目录登记新工作区",
        default_key: "cmd-o",
    },
    ShortcutSpec {
        id: "close_workspace_tab",
        group: "工作区与窗口",
        label: "关闭当前工作区标签",
        default_key: "cmd-w",
    },
    ShortcutSpec {
        id: "open_settings",
        group: "工作区与窗口",
        label: "打开设置页面",
        default_key: "cmd-,",
    },
    ShortcutSpec {
        id: "change_theme",
        group: "工作区与窗口",
        label: "切换浅色 / 深色主题",
        default_key: "cmd-shift-l",
    },
    ShortcutSpec {
        id: "refresh_workspace",
        group: "Git 视图",
        label: "刷新当前视图与 Git 状态",
        default_key: "cmd-r",
    },
    ShortcutSpec {
        id: "toggle_details",
        group: "Git 视图",
        label: "显示或收起详情面板",
        default_key: "cmd-shift-d",
    },
    ShortcutSpec {
        id: "git_commands",
        group: "Git 视图",
        label: "查找 Git 命令",
        default_key: "cmd-shift-k",
    },
    ShortcutSpec {
        id: "git_files",
        group: "Git 视图",
        label: "定位当前变更文件 / 文档快速切换",
        default_key: "cmd-p",
    },
    ShortcutSpec {
        id: "find_repository",
        group: "Git 视图",
        label: "搜索提交、作者、分支或提交号",
        default_key: "cmd-f",
    },
    ShortcutSpec {
        id: "doc_toggle_split",
        group: "文档与知识库",
        label: "切换阅读与分屏模式",
        default_key: "cmd-e",
    },
    ShortcutSpec {
        id: "doc_cycle_mode",
        group: "文档与知识库",
        label: "循环切换阅读 / 分屏 / 源码三态",
        default_key: "cmd-shift-e",
    },
    ShortcutSpec {
        id: "doc_save",
        group: "文档与知识库",
        label: "显式保存当前文档到磁盘",
        default_key: "cmd-s",
    },
    ShortcutSpec {
        id: "doc_new",
        group: "文档与知识库",
        label: "新建知识文档",
        default_key: "cmd-n",
    },
    ShortcutSpec {
        id: "doc_nav_back",
        group: "文档与知识库",
        label: "文档阅读历史后退",
        default_key: "cmd-[",
    },
    ShortcutSpec {
        id: "doc_nav_forward",
        group: "文档与知识库",
        label: "文档阅读历史前进",
        default_key: "cmd-]",
    },
];

/// 进程级有界键位字符串驻留上限（仅用于满足 `KeyBinding::new` 的 `&'static str` 生命周期，零 `unsafe`）。
const MAX_INTERNED_KEYS: usize = 256;

/// 有界安全的快捷键字符串驻留表，避免重复泄漏。
static KEY_INTERN: Mutex<BTreeMap<String, &'static str>> = Mutex::new(BTreeMap::new());

/// 将规范化快捷键字符串有界驻留为 `&'static str`；超出上限时拒绝继续驻留。
fn intern_shortcut_key(key: &str) -> Option<&'static str> {
    let mut guard = KEY_INTERN.lock().ok()?;
    if let Some(&existing) = guard.get(key) {
        return Some(existing);
    }
    if guard.len() >= MAX_INTERNED_KEYS {
        return None;
    }
    let leaked: &'static str = Box::leak(key.to_owned().into_boxed_str());
    guard.insert(key.to_owned(), leaked);
    Some(leaked)
}

/// 按动作 ID 构造对应的 `KeyBinding`。
fn bind_spec_action(id: &str, key: &'static str) -> Option<KeyBinding> {
    let ctx = Some("GitSpace");
    Some(match id {
        "open_command_center" => KeyBinding::new(key, OpenCommandCenter, ctx),
        "toggle_overview" => KeyBinding::new(key, ToggleOverview, ctx),
        "toggle_sidebar" => KeyBinding::new(key, ToggleSidebar, ctx),
        "new_workspace_tab" => KeyBinding::new(key, NewWorkspaceTab, ctx),
        "choose_root" => KeyBinding::new(key, ChooseRoot, ctx),
        "close_workspace_tab" => KeyBinding::new(key, CloseWorkspaceTab, ctx),
        "open_settings" => KeyBinding::new(key, OpenSettings, ctx),
        "change_theme" => KeyBinding::new(key, ChangeTheme, ctx),
        "refresh_workspace" => KeyBinding::new(key, RefreshWorkspace, ctx),
        "toggle_details" => KeyBinding::new(key, ToggleDetails, ctx),
        "git_commands" => KeyBinding::new(key, GitCommands, ctx),
        "git_files" => KeyBinding::new(key, GitFiles, ctx),
        "find_repository" => KeyBinding::new(key, FindRepository, ctx),
        "doc_toggle_split" => KeyBinding::new(key, DocToggleSplit, ctx),
        "doc_cycle_mode" => KeyBinding::new(key, DocCycleMode, ctx),
        "doc_save" => KeyBinding::new(key, DocSave, ctx),
        "doc_new" => KeyBinding::new(key, DocNew, ctx),
        "doc_nav_back" => KeyBinding::new(key, DocNavBack, ctx),
        "doc_nav_forward" => KeyBinding::new(key, DocNavForward, ctx),
        _ => return None,
    })
}

/// 规范化并校验快捷键表达式（要求小写连字符语法且含至少一个非 `shift` 修饰键）。
pub(super) fn validate_shortcut_spec(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Err("快捷键不能为空".into());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("请使用连字符分隔，不要包含空格（例如 cmd-shift-k）".into());
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    // 兼容 `cmd--` 表示减号键
    let (mods, key_token) = if trimmed.ends_with("--") && parts.len() >= 3 {
        (&parts[..parts.len() - 2], "-")
    } else {
        if parts.len() < 2 {
            return Err(
                "至少需要一个修饰键（cmd / ctrl / alt / secondary），例如 cmd-shift-k".into(),
            );
        }
        (&parts[..parts.len() - 1], parts[parts.len() - 1])
    };
    if key_token.is_empty() {
        return Err("缺少主键名称（如 k、p、f5、tab）".into());
    }
    let mut has_primary_mod = false;
    let mut norm_mods: Vec<&'static str> = Vec::new();
    let mut seen_mods = BTreeSet::new();
    for m in mods {
        let canon = match *m {
            "secondary" => {
                has_primary_mod = true;
                "secondary"
            }
            "cmd" | "super" | "meta" => {
                has_primary_mod = true;
                "cmd"
            }
            "ctrl" | "control" => {
                has_primary_mod = true;
                "ctrl"
            }
            "alt" | "option" | "opt" => {
                has_primary_mod = true;
                "alt"
            }
            "shift" => "shift",
            other => {
                return Err(format!(
                    "不支持的修饰键：{other}（仅支持 cmd / ctrl / alt / shift / secondary）"
                ));
            }
        };
        if seen_mods.insert(canon) {
            norm_mods.push(canon);
        }
    }
    if seen_mods.contains("secondary") && (seen_mods.contains("cmd") || seen_mods.contains("ctrl"))
    {
        return Err("secondary 不可与 cmd 或 ctrl 同时使用，请只保留其一".into());
    }
    if !has_primary_mod {
        return Err("必须包含 cmd、ctrl、alt 或 secondary 修饰键，以免劫持正常输入".into());
    }
    let valid_key = (key_token.len() == 1
        && key_token
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_graphic()))
        || matches!(
            key_token,
            "tab"
                | "enter"
                | "escape"
                | "space"
                | "backspace"
                | "delete"
                | "left"
                | "right"
                | "up"
                | "down"
                | "home"
                | "end"
                | "pageup"
                | "pagedown"
                | "f1"
                | "f2"
                | "f3"
                | "f4"
                | "f5"
                | "f6"
                | "f7"
                | "f8"
                | "f9"
                | "f10"
                | "f11"
                | "f12"
        );
    if !valid_key {
        return Err(format!("不支持的主键：{key_token}"));
    }
    norm_mods.sort_by_key(|m| match *m {
        "ctrl" => 0,
        "alt" => 1,
        "shift" => 2,
        "cmd" => 3,
        _ => 4,
    });
    Ok(format!("{}-{key_token}", norm_mods.join("-")))
}

/// 将规范化快捷键解析为当前平台的等效修饰键集合（用于跨 `secondary`/`cmd`/`ctrl` 冲突检测与解绑）。
fn platform_canonical_key(norm: &str) -> String {
    let (mods_str, key_token) = if let Some(prefix) = norm.strip_suffix("--") {
        (prefix, "-")
    } else if let Some((prefix, last)) = norm.rsplit_once('-') {
        (prefix, last)
    } else {
        return norm.to_owned();
    };
    let mut seen = BTreeSet::new();
    let mut mods: Vec<&'static str> = Vec::new();
    for m in mods_str.split('-').filter(|s| !s.is_empty()) {
        let resolved = match m {
            "secondary" => {
                if cfg!(target_os = "macos") {
                    "cmd"
                } else {
                    "ctrl"
                }
            }
            "ctrl" | "control" => "ctrl",
            "alt" | "option" | "opt" => "alt",
            "shift" => "shift",
            "cmd" | "super" | "meta" => "cmd",
            _ => continue,
        };
        if seen.insert(resolved) {
            mods.push(resolved);
        }
    }
    mods.sort_by_key(|m| match *m {
        "ctrl" => 0,
        "alt" => 1,
        "shift" => 2,
        "cmd" => 3,
        _ => 4,
    });
    format!("{}-{key_token}", mods.join("-"))
}

/// 将 GPUI 键位字符串格式化为当前平台可读徽章文本（macOS 为 `⌘⇧K`，非 macOS 为 `Ctrl+Shift+K`）。
pub(super) fn format_shortcut_display(gpui_key: &str) -> String {
    let trimmed = gpui_key.trim().to_ascii_lowercase();
    let (mods_str, key_token) = if let Some(prefix) = trimmed.strip_suffix("--") {
        (prefix, "-")
    } else if let Some((prefix, last)) = trimmed.rsplit_once('-') {
        (prefix, last)
    } else {
        ("", trimmed.as_str())
    };
    let mut out = String::new();
    for m in mods_str.split('-').filter(|s| !s.is_empty()) {
        #[cfg(target_os = "macos")]
        match m {
            "ctrl" | "control" => out.push('⌃'),
            "alt" | "option" | "opt" => out.push('⌥'),
            "shift" => out.push('⇧'),
            "cmd" | "super" | "meta" | "secondary" => out.push('⌘'),
            _ => {}
        }
        #[cfg(not(target_os = "macos"))]
        match m {
            "ctrl" | "control" | "secondary" => out.push_str("Ctrl+"),
            "alt" | "option" | "opt" => out.push_str("Alt+"),
            "shift" => out.push_str("Shift+"),
            "cmd" | "super" | "meta" => out.push_str("Super+"),
            _ => {}
        }
    }
    let key_disp = match key_token {
        "tab" => "Tab".to_owned(),
        "enter" => "↩".to_owned(),
        "escape" => "Esc".to_owned(),
        "space" => "Space".to_owned(),
        "backspace" => "⌫".to_owned(),
        "delete" => "⌦".to_owned(),
        "left" => "←".to_owned(),
        "right" => "→".to_owned(),
        "up" => "↑".to_owned(),
        "down" => "↓".to_owned(),
        other if other.len() == 1 => other.to_ascii_uppercase(),
        other => other.to_ascii_uppercase(),
    };
    out.push_str(&key_disp);
    out
}

/// 返回指定动作当前生效的 GPUI 键位字符串。
pub(super) fn effective_shortcut_key<'a>(
    spec: &'a ShortcutSpec,
    overrides: &'a BTreeMap<String, String>,
) -> &'a str {
    overrides
        .get(spec.id)
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(spec.default_key)
}

/// 检查 `candidate_key` 是否与其他动作的当前生效键位冲突（按平台等效修饰键比对）。
pub(super) fn check_shortcut_conflict(
    action_id: &str,
    candidate_key: &str,
    overrides: &BTreeMap<String, String>,
) -> Option<&'static str> {
    let norm = validate_shortcut_spec(candidate_key).ok()?;
    let target = platform_canonical_key(&norm);
    for spec in SHORTCUT_SPECS {
        if spec.id == action_id {
            continue;
        }
        let eff = effective_shortcut_key(spec, overrides);
        let eff_norm = validate_shortcut_spec(eff).unwrap_or_else(|_| eff.to_owned());
        if platform_canonical_key(&eff_norm) == target {
            return Some(spec.label);
        }
    }
    const FIXED_NAV_KEYS: &[(&str, &str)] = &[
        ("cmd-1", "固定导航：切换工作区 1"),
        ("cmd-2", "固定导航：切换工作区 2"),
        ("cmd-3", "固定导航：切换工作区 3"),
        ("cmd-4", "固定导航：切换工作区 4"),
        ("cmd-5", "固定导航：切换工作区 5"),
        ("cmd-6", "固定导航：切换工作区 6"),
        ("cmd-7", "固定导航：切换工作区 7"),
        ("cmd-8", "固定导航：切换工作区 8"),
        ("cmd-9", "固定导航：切换工作区 9"),
        ("ctrl-tab", "固定导航：下一个工作区"),
        ("ctrl-shift-tab", "固定导航：上一个工作区"),
        ("cmd-alt-right", "固定导航：下一个工作区"),
        ("cmd-alt-left", "固定导航：上一个工作区"),
        ("[", "固定导航：上一处变更块"),
        ("]", "固定导航：下一处变更块"),
        ("space", "固定导航：预览暂存/取消暂存"),
    ];
    for &(fixed_key, fixed_label) in FIXED_NAV_KEYS {
        let fixed_norm = validate_shortcut_spec(fixed_key).unwrap_or_else(|_| fixed_key.to_owned());
        if platform_canonical_key(&fixed_norm) == target {
            return Some(fixed_label);
        }
    }
    None
}

/// 进程级追踪上一次已应用的自定义键位，用于切换工作区或重置时安全解绑旧键。
static LAST_CUSTOM_SHORTCUTS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// 热重绑当前工作区自定义快捷键（覆盖旧键位为 `UnboundShortcut`，再写入全部生效绑定）。
pub(super) fn apply_workspace_shortcuts(overrides: &BTreeMap<String, String>, cx: &mut App) {
    let prev = LAST_CUSTOM_SHORTCUTS
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    if prev == *overrides {
        return;
    }
    let mut bindings: Vec<KeyBinding> = Vec::new();
    let mut active_keys: BTreeSet<String> = BTreeSet::new();
    for spec in SHORTCUT_SPECS {
        if let Some(raw) = overrides.get(spec.id)
            && let Ok(norm) = validate_shortcut_spec(raw)
        {
            active_keys.insert(platform_canonical_key(&norm));
        } else {
            active_keys.insert(platform_canonical_key(spec.default_key));
        }
    }
    // 先将不再使用的旧自定义键与被覆写的默认键置为 `UnboundShortcut`。
    for old_raw in prev.values() {
        if let Ok(norm) = validate_shortcut_spec(old_raw)
            && !active_keys.contains(&platform_canonical_key(&norm))
            && let Some(static_key) = intern_shortcut_key(&norm)
        {
            bindings.push(KeyBinding::new(
                static_key,
                UnboundShortcut,
                Some("GitSpace"),
            ));
        }
    }
    for spec in SHORTCUT_SPECS {
        if overrides.contains_key(spec.id)
            && !active_keys.contains(&platform_canonical_key(spec.default_key))
        {
            bindings.push(KeyBinding::new(
                spec.default_key,
                UnboundShortcut,
                Some("GitSpace"),
            ));
        }
    }
    // 重新写入全部动作的当前生效绑定。
    for spec in SHORTCUT_SPECS {
        let key: &'static str = match overrides.get(spec.id) {
            Some(raw) => match validate_shortcut_spec(raw) {
                Ok(norm) => intern_shortcut_key(&norm).unwrap_or(spec.default_key),
                Err(_) => spec.default_key,
            },
            None => spec.default_key,
        };
        if let Some(b) = bind_spec_action(spec.id, key) {
            bindings.push(b);
        }
    }
    if !bindings.is_empty() {
        cx.bind_keys(bindings);
    }
    if let Ok(mut g) = LAST_CUSTOM_SHORTCUTS.lock() {
        *g = overrides.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn validate_and_format_shortcuts() {
        assert_eq!(
            validate_shortcut_spec("Cmd-Shift-K"),
            Ok("shift-cmd-k".to_owned())
        );
        assert_eq!(
            validate_shortcut_spec("control-option-p"),
            Ok("ctrl-alt-p".to_owned())
        );
        assert_eq!(validate_shortcut_spec("cmd--"), Ok("cmd--".to_owned()));
        assert!(validate_shortcut_spec("k").is_err());
        assert!(validate_shortcut_spec("shift-k").is_err());
        assert!(validate_shortcut_spec("cmd shift k").is_err());
        assert_eq!(format_shortcut_display("shift-cmd-k"), "⇧⌘K");
        assert_eq!(format_shortcut_display("ctrl-tab"), "⌃Tab");
        assert_eq!(format_shortcut_display("cmd-alt-right"), "⌘⌥→");
        // `secondary` 必须保持独立规范键，不与 `cmd` / `ctrl` 混淆。
        assert_eq!(
            validate_shortcut_spec("Secondary-Shift-P"),
            Ok("shift-secondary-p".to_owned())
        );
        assert_ne!(
            validate_shortcut_spec("secondary-k"),
            validate_shortcut_spec("ctrl-k")
        );
        #[cfg(target_os = "macos")]
        assert_eq!(format_shortcut_display("secondary-k"), "⌘K");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(format_shortcut_display("secondary-k"), "Ctrl+K");
    }

    #[std::prelude::v1::test]
    fn check_shortcut_conflict_detects_default_and_override() {
        let mut ov = BTreeMap::new();
        assert_eq!(
            check_shortcut_conflict("git_files", "cmd-k", &ov),
            Some("打开全局悬浮命令中心")
        );
        assert_eq!(
            check_shortcut_conflict("open_command_center", "cmd-k", &ov),
            None
        );
        ov.insert("open_command_center".into(), "ctrl-alt-k".into());
        assert_eq!(check_shortcut_conflict("git_files", "cmd-k", &ov), None);
        assert_eq!(
            check_shortcut_conflict("git_files", "alt-ctrl-k", &ov),
            Some("打开全局悬浮命令中心")
        );
        // `secondary` 在 macOS 等效 `cmd`、非 macOS 等效 `ctrl`，必须检出跨别名冲突并拒绝冗余组合。
        assert!(validate_shortcut_spec("cmd-secondary-k").is_err());
        assert!(validate_shortcut_spec("ctrl-secondary-k").is_err());
        #[cfg(target_os = "macos")]
        {
            let empty = BTreeMap::new();
            assert_eq!(
                check_shortcut_conflict("git_files", "secondary-k", &empty),
                Some("打开全局悬浮命令中心")
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(
                check_shortcut_conflict("git_files", "secondary-alt-k", &ov),
                Some("打开全局悬浮命令中心")
            );
        }
    }
}
