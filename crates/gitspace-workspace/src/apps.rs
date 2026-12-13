//! Local macOS application discovery and launcher for opening worktrees, repositories, and files.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::settings::GitSpaceSettings;

/// Functional category of an installed local desktop application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalAppCategory {
    Editor,
    GitTool,
    Terminal,
    Other,
}

impl LocalAppCategory {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Editor => "代码编辑器 / IDE",
            Self::GitTool => "Git 客户端",
            Self::Terminal => "终端工具",
            Self::Other => "其他软件",
        }
    }
}

/// Discovered local desktop application bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalApp {
    pub name: String,
    pub bundle_path: PathBuf,
    pub category: LocalAppCategory,
}

const KNOWN_EDITORS: &[&str] = &[
    "IntelliJ IDEA",
    "IntelliJ IDEA CE",
    "IntelliJ IDEA Ultimate",
    "HBuilderX",
    "Cursor",
    "Visual Studio Code",
    "Visual Studio Code - Insiders",
    "Zed",
    "WebStorm",
    "Antigravity",
    "Windsurf",
    "Trae",
    "Sublime Text",
    "PyCharm",
    "RustRover",
    "GoLand",
    "CLion",
    "DataGrip",
    "Fleet",
    "Xcode",
    "Nova",
    "BBEdit",
    "CotEditor",
    "MacVim",
    "TextEdit",
];

const KNOWN_GIT_TOOLS: &[&str] = &[
    "Fork",
    "Sublime Merge",
    "Tower",
    "Sourcetree",
    "GitKraken",
    "GitUp",
    "GitHub Desktop",
];

const KNOWN_TERMINALS: &[&str] = &[
    "cmux",
    "ishellpro",
    "iTerm",
    "Ghostty",
    "Warp",
    "WezTerm",
    "Alacritty",
    "kitty",
    "Terminal",
];

fn classify_app(name: &str) -> (LocalAppCategory, usize) {
    let lower = name.to_lowercase();
    for (idx, &known) in KNOWN_EDITORS.iter().enumerate() {
        if lower == known.to_lowercase() || lower.starts_with(&known.to_lowercase()) {
            return (LocalAppCategory::Editor, idx);
        }
    }
    for (idx, &known) in KNOWN_GIT_TOOLS.iter().enumerate() {
        if lower == known.to_lowercase() {
            return (LocalAppCategory::GitTool, idx);
        }
    }
    for (idx, &known) in KNOWN_TERMINALS.iter().enumerate() {
        if lower == known.to_lowercase() {
            return (LocalAppCategory::Terminal, idx);
        }
    }
    (LocalAppCategory::Other, usize::MAX)
}

/// Discover installed macOS `.app` bundles across standard application directories.
pub fn discover_local_apps() -> Vec<LocalApp> {
    let mut scan_dirs: Vec<PathBuf> = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        let user_apps = PathBuf::from(&home).join("Applications");
        scan_dirs.push(user_apps.clone());
        scan_dirs.push(user_apps.join("JetBrains Toolbox"));
    }
    discover_local_apps_in_dirs(&scan_dirs)
}

/// Discover `.app` bundles in the specified list of directories (testable helper).
pub fn discover_local_apps_in_dirs(dirs: &[PathBuf]) -> Vec<LocalApp> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut found: Vec<(LocalAppCategory, usize, LocalApp)> = Vec::new();

    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("app") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let name = stem.trim().to_string();
            if name.is_empty() {
                continue;
            }
            let key = name.to_lowercase();
            if !seen.insert(key) {
                continue;
            }
            let (category, rank) = classify_app(&name);
            found.push((
                category,
                rank,
                LocalApp {
                    name,
                    bundle_path: path,
                    category,
                },
            ));
        }
    }

    found.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.name.to_lowercase().cmp(&b.2.name.to_lowercase()))
    });

    found.into_iter().map(|(_, _, app)| app).collect()
}

/// Resolve the preferred editor/IDE app name for a repository `kind` (e.g. `java-maven`, `pnpm-uniapp`).
pub fn resolve_editor_for_repo_kind(settings: &GitSpaceSettings, repo_kind: &str) -> String {
    if !repo_kind.trim().is_empty() {
        if let Some(override_app) = settings.repo_kind_editors.get(repo_kind) {
            if !override_app.trim().is_empty() {
                return override_app.trim().to_string();
            }
        }
    }
    if !settings.external_editor_app.trim().is_empty() {
        return settings.external_editor_app.trim().to_string();
    }
    "IntelliJ IDEA".to_string()
}

/// Open a directory or file using a chosen local macOS application (name or `.app` path).
///
/// Passing an empty string or `"Finder"` / `"访达"` reveals/opens the path in Finder.
pub fn open_path_with_app(app_name_or_path: &str, target: &Path) -> std::io::Result<()> {
    let app = app_name_or_path.trim();
    #[cfg(target_os = "macos")]
    {
        if app.is_empty() || app.eq_ignore_ascii_case("finder") || app == "访达" {
            if target.is_file() {
                Command::new("open").arg("-R").arg(target).spawn()?;
            } else {
                Command::new("open").arg(target).spawn()?;
            }
        } else {
            Command::new("open")
                .arg("-a")
                .arg(app)
                .arg(target)
                .spawn()?;
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        if app.is_empty() {
            Command::new("xdg-open").arg(target).spawn()?;
        } else {
            Command::new(app).arg(target).spawn()?;
        }
        Ok(())
    }
}
