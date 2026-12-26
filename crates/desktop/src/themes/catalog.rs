//! 外部 `themes/*.json` 动态加载、校验诊断、背景图片路径守卫与模板导出。

use super::builtin::{
    MAX_THEME_FILE_BYTES, MAX_THEME_IMAGE_BYTES, ThemeBackdropSpec, ThemeCatalog,
    ThemeControlStyle, ThemeIndicatorStyle, ThemeLoadDiagnostic, ThemeModeKind, ThemeSource,
    ThemeSpec, ThemeSurfaceStyle, ThemeSyntaxColors, builtin_themes,
};
use gitspace_workspace::{
    is_valid_theme_id, read_regular_file as read_regular, write_atomic_json as write_json,
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

/// 外部 JSON 文件的顶层结构：既支持主题包，也支持单主题对象。
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum ThemeFileDocument {
    Pack(ThemePackFile),
    Single(Box<ThemeFileEntry>),
}

/// 主题包 JSON 文件格式。
#[derive(Debug, Serialize, Deserialize)]
struct ThemePackFile {
    #[serde(default = "default_theme_schema")]
    schema_version: u32,
    themes: Vec<ThemeFileEntry>,
}

/// 单条主题 JSON 配置对象。
#[derive(Debug, Serialize, Deserialize)]
struct ThemeFileEntry {
    #[serde(default = "default_theme_schema")]
    schema_version: u32,
    id: String,
    name: String,
    #[serde(default)]
    subtitle: String,
    #[serde(default)]
    poem: String,
    #[serde(default)]
    pair_id: Option<String>,
    mode: ThemeModeKind,
    colors: ThemeFileColors,
    #[serde(default)]
    syntax: Option<ThemeFileSyntax>,
    #[serde(default)]
    graph: Option<Vec<String>>,
    #[serde(default)]
    seal: String,
    #[serde(default)]
    quote: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    style: Option<ThemeFileStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backdrop: Option<ThemeFileBackdrop>,
}

/// 可选控件风格 JSON 对象。
#[derive(Debug, Serialize, Deserialize)]
struct ThemeFileStyle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    surface: Option<ThemeSurfaceStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    indicator: Option<ThemeIndicatorStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    radius: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    radius_lg: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shadow: Option<bool>,
}

/// 可选艺术底图 JSON 对象。
#[derive(Debug, Serialize, Deserialize)]
struct ThemeFileBackdrop {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    builtin_art: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opacity: Option<f64>,
}

/// 核心色板 JSON 对象：仅 `bg`、`fg`、`primary` 必填，其余 14 色自动推导。
#[derive(Debug, Serialize, Deserialize)]
struct ThemeFileColors {
    bg: String,
    fg: String,
    primary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sidebar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    muted: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    popover: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    border: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    muted_fg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    primary_fg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    list_active: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    list_active_unfocused: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    list_hover: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    info: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    success: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    danger: Option<String>,
}

/// 可选词法高亮 6 色 JSON 对象。
#[derive(Debug, Serialize, Deserialize)]
struct ThemeFileSyntax {
    keyword: String,
    string: String,
    comment: String,
    number: String,
    kind: String,
    attr: String,
}

fn default_theme_schema() -> u32 {
    1
}

/// 解析 `#RRGGBB` 或 `RRGGBB` 为 24 位 RGB 数值。
fn parse_hex_color(raw: &str, field: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        u32::from_str_radix(digits, 16).map_err(|_| format!("字段 `{field}` 色值无效：{trimmed}"))
    } else {
        Err(format!(
            "字段 `{field}` 须为 6 位十六进制色值（如 #2b6cb0）：{trimmed}"
        ))
    }
}

/// 将可选色值字段解析为 `u32`；缺失时使用派生默认值，存在但非法时返回明确错误。
fn parse_opt_color(raw: Option<&str>, field: &str, fallback: u32) -> Result<u32, String> {
    match raw {
        Some(s) if !s.trim().is_empty() => parse_hex_color(s, field),
        _ => Ok(fallback),
    }
}

/// 在 RGB 空间线性混合两个 `0xRRGGBB` 颜色。
fn mix_rgb(a: u32, b: u32, t: f32) -> u32 {
    let mix_c = |shift: u32| -> u32 {
        let ca = ((a >> shift) & 0xff) as f32;
        let cb = ((b >> shift) & 0xff) as f32;
        (ca + (cb - ca) * t).round().clamp(0.0, 255.0) as u32
    };
    (mix_c(16) << 16) | (mix_c(8) << 8) | mix_c(0)
}

/// 计算 sRGB 通道相对亮度（WCAG 2.1）。
pub(crate) fn relative_luminance(hex: u32) -> f32 {
    let lin = |shift: u32| -> f32 {
        let v = ((hex >> shift) & 0xff) as f32 / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(16) + 0.7152 * lin(8) + 0.0722 * lin(0)
}

/// 计算两色 WCAG 2.1 对比度。
pub(crate) fn contrast_ratio(a: u32, b: u32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// 为主按钮底色在浅白与深墨中择取 WCAG 对比度更高者。
fn pick_on_color(surface: u32) -> u32 {
    let light_fg = 0xfafbfc;
    let dark_fg = 0x101418;
    if contrast_ratio(surface, light_fg) >= contrast_ratio(surface, dark_fg) {
        light_fg
    } else {
        dark_fg
    }
}

/// 将 24 位 RGB 格式化为小写 `#rrggbb`。
fn fmt_hex(hex: u32) -> String {
    format!("#{:06x}", hex & 0xffffff)
}

/// 校验并解析外部主题 JSON 引用的相对背景图片路径，严禁越界、绝对路径、符号链接及非法格式。
fn resolve_backdrop_image(themes_dir: &Path, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("backdrop.image 不可为空字符串".to_owned());
    }
    let rel = Path::new(trimmed);
    if rel.is_absolute() {
        return Err(format!(
            "backdrop.image 须为 themes 目录内的相对路径：{trimmed}"
        ));
    }
    let mut cur = themes_dir.to_path_buf();
    let mut has_normal = false;
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                has_normal = true;
                cur.push(seg);
                let meta = cur
                    .symlink_metadata()
                    .map_err(|e| format!("backdrop.image 无法访问 `{trimmed}`：{e}"))?;
                if meta.file_type().is_symlink() {
                    return Err(format!("backdrop.image 禁止引用符号链接：{trimmed}"));
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("backdrop.image 禁止使用越界路径：{trimmed}"));
            }
        }
    }
    if !has_normal {
        return Err(format!("backdrop.image 路径无效：{trimmed}"));
    }
    let ext_ok = cur.extension().and_then(|s| s.to_str()).is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "webp" | "png" | "jpg" | "jpeg"
        )
    });
    if !ext_ok {
        return Err(format!(
            "backdrop.image 仅支持 .webp/.png/.jpg/.jpeg 格式：{trimmed}"
        ));
    }
    let meta = cur
        .symlink_metadata()
        .map_err(|e| format!("backdrop.image 读取失败 `{trimmed}`：{e}"))?;
    if !meta.is_file() {
        return Err(format!("backdrop.image 须为普通文件：{trimmed}"));
    }
    if meta.len() == 0 {
        return Err(format!("backdrop.image 文件为空：{trimmed}"));
    }
    if meta.len() > MAX_THEME_IMAGE_BYTES {
        return Err(format!("backdrop.image 超过 8 MiB 大小限制：{trimmed}"));
    }
    let canon_dir = themes_dir
        .canonicalize()
        .map_err(|e| format!("无法规范化主题目录：{e}"))?;
    let canon_file = cur
        .canonicalize()
        .map_err(|e| format!("无法规范化背景图片路径 `{trimmed}`：{e}"))?;
    if !canon_file.starts_with(&canon_dir) {
        return Err(format!("backdrop.image 超出主题目录范围：{trimmed}"));
    }
    Ok(canon_file)
}

/// 校验并转换单条 JSON 主题定义，缺失的可选字段按明暗模式自动线性派生。
fn compile_entry(
    entry: ThemeFileEntry,
    source_path: &Path,
    themes_dir: &Path,
) -> Result<ThemeSpec, String> {
    if entry.schema_version != 1 {
        return Err(format!(
            "不支持的 schema_version={}（当前仅支持 1）",
            entry.schema_version
        ));
    }
    let id = entry.id.trim().to_ascii_lowercase();
    if !is_valid_theme_id(&id) {
        return Err(format!(
            "主题 id 无效（仅允许字母/数字/-/_，长度 1..=64）：{}",
            entry.id.trim()
        ));
    }
    let name = entry.name.trim().to_owned();
    if name.is_empty() {
        return Err(format!("主题 `{id}` 缺少非空 name 字段"));
    }
    let dark = entry.mode.is_dark();
    let bg = parse_hex_color(&entry.colors.bg, "colors.bg")?;
    let fg = parse_hex_color(&entry.colors.fg, "colors.fg")?;
    let primary = parse_hex_color(&entry.colors.primary, "colors.primary")?;

    let (
        d_sidebar,
        d_muted,
        d_popover,
        d_border,
        d_muted_fg,
        d_info,
        d_success,
        d_warning,
        d_danger,
    ) = if dark {
        (
            mix_rgb(bg, fg, 0.04),
            mix_rgb(bg, fg, 0.08),
            mix_rgb(bg, fg, 0.05),
            mix_rgb(bg, fg, 0.14),
            mix_rgb(bg, fg, 0.60),
            0x4db6c7,
            0x4eb891,
            0xd99b43,
            0xe06058,
        )
    } else {
        (
            mix_rgb(bg, fg, 0.04),
            mix_rgb(bg, fg, 0.08),
            0xffffff,
            mix_rgb(bg, fg, 0.13),
            mix_rgb(bg, fg, 0.66),
            0x1f7a8c,
            0x2a7f62,
            0xb86b14,
            0xb3342e,
        )
    };

    let sidebar = parse_opt_color(entry.colors.sidebar.as_deref(), "colors.sidebar", d_sidebar)?;
    let muted = parse_opt_color(entry.colors.muted.as_deref(), "colors.muted", d_muted)?;
    let popover = parse_opt_color(entry.colors.popover.as_deref(), "colors.popover", d_popover)?;
    let border = parse_opt_color(entry.colors.border.as_deref(), "colors.border", d_border)?;
    let muted_fg = parse_opt_color(
        entry.colors.muted_fg.as_deref(),
        "colors.muted_fg",
        d_muted_fg,
    )?;
    let primary_fg = parse_opt_color(
        entry.colors.primary_fg.as_deref(),
        "colors.primary_fg",
        pick_on_color(primary),
    )?;
    let accent = parse_opt_color(entry.colors.accent.as_deref(), "colors.accent", primary)?;
    let list_active = parse_opt_color(
        entry.colors.list_active.as_deref(),
        "colors.list_active",
        mix_rgb(bg, accent, if dark { 0.18 } else { 0.12 }),
    )?;
    let list_active_unfocused = parse_opt_color(
        entry.colors.list_active_unfocused.as_deref(),
        "colors.list_active_unfocused",
        mix_rgb(bg, fg, if dark { 0.09 } else { 0.07 }),
    )?;
    let list_hover = parse_opt_color(
        entry.colors.list_hover.as_deref(),
        "colors.list_hover",
        mix_rgb(bg, fg, if dark { 0.06 } else { 0.045 }),
    )?;
    let info = parse_opt_color(entry.colors.info.as_deref(), "colors.info", d_info)?;
    let success = parse_opt_color(entry.colors.success.as_deref(), "colors.success", d_success)?;
    let warning = parse_opt_color(entry.colors.warning.as_deref(), "colors.warning", d_warning)?;
    let danger = parse_opt_color(entry.colors.danger.as_deref(), "colors.danger", d_danger)?;

    let syntax = match entry.syntax {
        Some(syn) => Some(ThemeSyntaxColors {
            keyword: parse_hex_color(&syn.keyword, "syntax.keyword")?,
            string: parse_hex_color(&syn.string, "syntax.string")?,
            comment: parse_hex_color(&syn.comment, "syntax.comment")?,
            number: parse_hex_color(&syn.number, "syntax.number")?,
            kind: parse_hex_color(&syn.kind, "syntax.kind")?,
            attr: parse_hex_color(&syn.attr, "syntax.attr")?,
        }),
        None => None,
    };

    let graph = match entry.graph {
        Some(items) => {
            if items.len() != 8 {
                return Err(format!("主题 `{id}` 的 graph 数组须恰好包含 8 个色值"));
            }
            let mut arr = [0u32; 8];
            for (i, item) in items.iter().enumerate() {
                arr[i] = parse_hex_color(item, &format!("graph[{i}]"))?;
            }
            Some(arr)
        }
        None => None,
    };

    let pair_id = entry
        .pair_id
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_valid_theme_id(s));

    let raw_seal: String = entry
        .seal
        .trim()
        .chars()
        .filter(|c| !c.is_whitespace())
        .take(2)
        .collect();
    let seal = if raw_seal.is_empty() {
        name.chars()
            .filter(|c| !c.is_whitespace())
            .take(2)
            .collect()
    } else {
        raw_seal
    };
    let quote = entry.quote.trim().to_owned();

    let style = match entry.style {
        Some(st) => {
            let surface = st.surface.unwrap_or_default();
            let indicator = st.indicator.unwrap_or_default();
            ThemeControlStyle {
                surface,
                indicator,
                radius: st.radius.unwrap_or(6),
                radius_lg: st.radius_lg.unwrap_or(10),
                shadow: st.shadow.unwrap_or(surface != ThemeSurfaceStyle::Engraved),
            }
            .normalized()
        }
        None => ThemeControlStyle::default(),
    };

    let backdrop = match entry.backdrop {
        Some(bd) => {
            let builtin_art = bd
                .builtin_art
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            if let Some(ref art_key) = builtin_art
                && !is_valid_theme_id(art_key)
            {
                return Err(format!("backdrop.builtin_art 键无效：{art_key}"));
            }
            let image_path = match bd.image.as_deref() {
                Some(raw) if !raw.trim().is_empty() => {
                    Some(resolve_backdrop_image(themes_dir, raw)?)
                }
                _ => None,
            };
            let opacity = match bd.opacity {
                Some(v) => {
                    if !v.is_finite() || !(0.0..=0.60).contains(&v) {
                        return Err(format!("backdrop.opacity 须在 0.0..=0.6 范围内：{v}"));
                    }
                    (v * 100.0).round() as u8
                }
                None => ThemeBackdropSpec::default().opacity,
            };
            ThemeBackdropSpec {
                builtin_art,
                image_path,
                opacity,
            }
        }
        None => ThemeBackdropSpec::default(),
    };

    Ok(ThemeSpec {
        id,
        name,
        subtitle: entry.subtitle.trim().to_owned(),
        poem: entry.poem.trim().to_owned(),
        pair_id,
        mode: entry.mode,
        source: ThemeSource::UserFile(source_path.to_owned()),
        overrides_builtin: false,
        bg,
        sidebar,
        muted,
        popover,
        border,
        fg,
        muted_fg,
        primary,
        primary_fg,
        accent,
        list_active,
        list_active_unfocused,
        list_hover,
        info,
        success,
        warning,
        danger,
        syntax,
        graph,
        seal,
        quote,
        style,
        backdrop,
    })
}

/// 从指定目录加载 `*.json` 外部主题并与 12 套内置毛诗词主题合并。
/// 目录不存在时静默返回内置主题；单个损坏文件仅记录诊断，不影响其余合法主题。
pub fn load_theme_catalog_from_dir(dir: &Path) -> ThemeCatalog {
    let mut catalog = ThemeCatalog {
        themes: builtin_themes(),
        diagnostics: Vec::new(),
        themes_dir: Some(dir.to_owned()),
    };
    if !dir.exists() {
        return catalog;
    }
    let dir_meta = match dir.symlink_metadata() {
        Ok(m) => m,
        Err(e) => {
            catalog.diagnostics.push(ThemeLoadDiagnostic {
                file_name: dir
                    .file_name()
                    .map_or_else(|| "themes".into(), |s| s.to_string_lossy().into_owned()),
                path: dir.to_owned(),
                message: format!("无法读取主题目录：{e}"),
            });
            return catalog;
        }
    };
    if !dir_meta.is_dir() {
        catalog.diagnostics.push(ThemeLoadDiagnostic {
            file_name: dir
                .file_name()
                .map_or_else(|| "themes".into(), |s| s.to_string_lossy().into_owned()),
            path: dir.to_owned(),
            message: "主题路径不是普通目录（或为符号链接）".into(),
        });
        return catalog;
    }

    let entries = match fs::read_dir(dir) {
        Ok(it) => it,
        Err(e) => {
            catalog.diagnostics.push(ThemeLoadDiagnostic {
                file_name: "themes".into(),
                path: dir.to_owned(),
                message: format!("扫描主题目录失败：{e}"),
            });
            return catalog;
        }
    };

    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let is_json = path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
        if !is_json {
            continue;
        }
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if meta.len() > MAX_THEME_FILE_BYTES {
            catalog.diagnostics.push(ThemeLoadDiagnostic {
                file_name: name,
                path,
                message: "主题文件超过 256 KiB 上限，已跳过".into(),
            });
            continue;
        }
        files.push((name, path));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    for (file_name, path) in files {
        let bytes = match read_regular(&path, MAX_THEME_FILE_BYTES) {
            Ok(b) => b,
            Err(e) => {
                catalog.diagnostics.push(ThemeLoadDiagnostic {
                    file_name,
                    path,
                    message: format!("读取失败：{e}"),
                });
                continue;
            }
        };
        let doc: ThemeFileDocument = match serde_json::from_slice(&bytes) {
            Ok(d) => d,
            Err(e) => {
                catalog.diagnostics.push(ThemeLoadDiagnostic {
                    file_name,
                    path,
                    message: format!("JSON 格式错误（第 {} 行第 {} 列）", e.line(), e.column()),
                });
                continue;
            }
        };
        let items = match doc {
            ThemeFileDocument::Pack(pack) => {
                if pack.schema_version != 1 {
                    catalog.diagnostics.push(ThemeLoadDiagnostic {
                        file_name,
                        path,
                        message: format!(
                            "不支持的主题包 schema_version={}（仅支持 1）",
                            pack.schema_version
                        ),
                    });
                    continue;
                }
                pack.themes
            }
            ThemeFileDocument::Single(single) => vec![*single],
        };
        for (idx, item) in items.into_iter().enumerate() {
            let has_explicit_backdrop = item.backdrop.is_some();
            match compile_entry(item, &path, dir) {
                Ok(mut spec) => {
                    if let Some(pos) = catalog.themes.iter().position(|t| t.id == spec.id) {
                        let was_builtin = !catalog.themes[pos].source.is_user();
                        if was_builtin && !has_explicit_backdrop {
                            spec.backdrop.builtin_art =
                                catalog.themes[pos].backdrop.builtin_art.clone();
                        }
                        spec.overrides_builtin =
                            was_builtin || catalog.themes[pos].overrides_builtin;
                        catalog.themes[pos] = spec;
                    } else {
                        catalog.themes.push(spec);
                    }
                }
                Err(msg) => {
                    catalog.diagnostics.push(ThemeLoadDiagnostic {
                        file_name: file_name.clone(),
                        path: path.clone(),
                        message: format!("第 {} 项：{msg}", idx + 1),
                    });
                }
            }
        }
    }

    catalog
}

/// 将给定主题导出为易编辑的自定义单主题 JSON 文件，自动生成不冲突 ID 与文件名。
pub fn export_theme_to_dir(dir: &Path, spec: &ThemeSpec) -> io::Result<PathBuf> {
    if !dir.exists() {
        fs::create_dir_all(dir)?;
    }
    let base_id = spec
        .id
        .trim()
        .strip_suffix("-custom")
        .unwrap_or(spec.id.trim());
    let mut seq = 1usize;
    let (custom_id, path) = loop {
        let candidate_id = if seq == 1 {
            format!("{base_id}-custom")
        } else {
            format!("{base_id}-custom-{seq}")
        };
        let candidate_path = dir.join(format!("{candidate_id}.json"));
        if !candidate_path.exists() {
            break (candidate_id, candidate_path);
        }
        seq += 1;
        if seq > 999 {
            return Err(io::Error::other(
                "同名自定义主题模板过多，请先清理 themes 目录",
            ));
        }
    };
    let suffix = if seq == 1 {
        "自定义".to_owned()
    } else {
        format!("自定义 {seq}")
    };
    let entry = ThemeFileEntry {
        schema_version: 1,
        id: custom_id,
        name: format!("{} · {suffix}", spec.name),
        subtitle: spec.subtitle.clone(),
        poem: spec.poem.clone(),
        pair_id: spec.pair_id.clone(),
        mode: spec.mode,
        colors: ThemeFileColors {
            bg: fmt_hex(spec.bg),
            fg: fmt_hex(spec.fg),
            primary: fmt_hex(spec.primary),
            sidebar: Some(fmt_hex(spec.sidebar)),
            muted: Some(fmt_hex(spec.muted)),
            popover: Some(fmt_hex(spec.popover)),
            border: Some(fmt_hex(spec.border)),
            muted_fg: Some(fmt_hex(spec.muted_fg)),
            primary_fg: Some(fmt_hex(spec.primary_fg)),
            accent: Some(fmt_hex(spec.accent)),
            list_active: Some(fmt_hex(spec.list_active)),
            list_active_unfocused: Some(fmt_hex(spec.list_active_unfocused)),
            list_hover: Some(fmt_hex(spec.list_hover)),
            info: Some(fmt_hex(spec.info)),
            success: Some(fmt_hex(spec.success)),
            warning: Some(fmt_hex(spec.warning)),
            danger: Some(fmt_hex(spec.danger)),
        },
        syntax: spec.syntax.map(|s| ThemeFileSyntax {
            keyword: fmt_hex(s.keyword),
            string: fmt_hex(s.string),
            comment: fmt_hex(s.comment),
            number: fmt_hex(s.number),
            kind: fmt_hex(s.kind),
            attr: fmt_hex(s.attr),
        }),
        graph: spec.graph.map(|arr| arr.into_iter().map(fmt_hex).collect()),
        seal: spec.seal.clone(),
        quote: spec.quote.clone(),
        style: Some(ThemeFileStyle {
            surface: Some(spec.style.surface),
            indicator: Some(spec.style.indicator),
            radius: Some(spec.style.radius),
            radius_lg: Some(spec.style.radius_lg),
            shadow: Some(spec.style.shadow),
        }),
        backdrop: Some(ThemeFileBackdrop {
            builtin_art: spec.backdrop.builtin_art.clone(),
            image: None,
            opacity: Some(f64::from(spec.backdrop.opacity.min(60)) / 100.0),
        }),
    };
    write_json(&path, &entry, false)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_THEME_FILE_BYTES, MAX_THEME_IMAGE_BYTES, ThemeCatalog, ThemeIndicatorStyle,
        ThemeModeKind, ThemeSurfaceStyle, builtin_themes, contrast_ratio, export_theme_to_dir,
        is_valid_theme_id, load_theme_catalog_from_dir,
    };
    use gitspace_workspace::normalize_theme_id;
    use std::path::Path;

    /// 供主题目录测试使用的轻量自动清理临时目录（避免在 `desktop` 新增 dev-dependency）。
    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(tag: &str) -> io::Result<Self> {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let p = std::env::temp_dir().join(format!(
                "gitspace-themes-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&p)?;
            Ok(Self(p))
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    use std::{collections::BTreeSet, fs, io};

    fn rgb_distance(a: u32, b: u32) -> f32 {
        let dr = (((a >> 16) & 0xff) as f32) - (((b >> 16) & 0xff) as f32);
        let dg = (((a >> 8) & 0xff) as f32) - (((b >> 8) & 0xff) as f32);
        let db = ((a & 0xff) as f32) - ((b & 0xff) as f32);
        (dr * dr + dg * dg + db * db).sqrt()
    }

    #[test]
    fn twelve_poetic_builtins_meet_wcag_and_pair_invariants() {
        let list = builtin_themes();
        assert_eq!(list.len(), 12);
        let light_count = list
            .iter()
            .filter(|t| t.mode == ThemeModeKind::Light)
            .count();
        let dark_count = list
            .iter()
            .filter(|t| t.mode == ThemeModeKind::Dark)
            .count();
        assert_eq!(light_count, 6);
        assert_eq!(dark_count, 6);

        let catalog = ThemeCatalog::builtin();
        let mut ids = BTreeSet::new();
        for t in &list {
            assert!(is_valid_theme_id(&t.id), "invalid id: {}", t.id);
            assert!(ids.insert(t.id.clone()), "duplicate id: {}", t.id);
            assert!(!t.poem.is_empty(), "missing poem for {}", t.id);
            assert!(!t.subtitle.is_empty(), "missing subtitle for {}", t.id);
            assert!(!t.seal.is_empty(), "missing seal for {}", t.id);
            assert!(!t.quote.is_empty(), "missing quote for {}", t.id);
            assert_eq!(t.backdrop.builtin_art.as_deref(), Some(t.id.as_str()));
            assert!(t.backdrop.opacity >= 24 && t.backdrop.opacity <= 40);
            assert_eq!(
                t.style.shadow,
                t.style.surface != ThemeSurfaceStyle::Engraved
            );
            assert!(
                contrast_ratio(t.fg, t.bg) >= 10.0,
                "preset {} fg/bg contrast too low: {:.2}",
                t.id,
                contrast_ratio(t.fg, t.bg)
            );
            assert!(
                contrast_ratio(t.muted_fg, t.bg) >= 4.5,
                "preset {} muted_fg/bg contrast too low: {:.2}",
                t.id,
                contrast_ratio(t.muted_fg, t.bg)
            );
            assert!(
                contrast_ratio(t.primary_fg, t.primary) >= 4.5,
                "preset {} primary contrast too low: {:.2}",
                t.id,
                contrast_ratio(t.primary_fg, t.primary)
            );
            if t.mode.is_dark() {
                assert_ne!(t.bg, 0x000000);
            }
            assert_ne!(t.list_active, t.list_active_unfocused);
            let pair = catalog.paired_opposite(&t.id);
            assert_ne!(pair, t.id);
            let pair_spec = catalog.find(pair);
            assert_ne!(
                pair_spec.mode, t.mode,
                "pair of {} ({}) must cross light/dark",
                t.id, pair
            );
        }

        for distinct_id in ["snow-vermilion", "changsha-autumn"] {
            let p = catalog.find(distinct_id);
            assert!(
                rgb_distance(p.primary, p.danger) >= 45.0,
                "{distinct_id} primary and danger too close: {:06x} vs {:06x}",
                p.primary,
                p.danger
            );
        }
    }

    #[test]
    fn normalize_theme_id_migrates_legacy_and_keeps_custom_slugs() {
        assert_eq!(normalize_theme_id("tokyo-night"), "youyan-dawn");
        assert_eq!(normalize_theme_id("default-light"), "snow-clear");
        assert_eq!(normalize_theme_id("My-West_Lake"), "my-west_lake");
        assert_eq!(normalize_theme_id("bad/theme name"), "snow-clear");
        assert_eq!(normalize_theme_id(""), "snow-clear");
    }

    #[test]
    fn loads_minimal_pack_override_and_isolates_invalid_files() -> io::Result<()> {
        let dir = TempDir::new("override")?;
        let themes_dir = dir.path().join("themes");
        fs::create_dir_all(&themes_dir)?;

        // 1. 极简 3 色单主题 JSON（自动补全剩余 14 色）
        fs::write(
            themes_dir.join("01-west-lake.json"),
            r##"{
                "id": "west-lake-rain",
                "name": "西湖烟雨",
                "subtitle": "烟柳画桥 · 淡墨天青",
                "poem": "自定义诗意",
                "mode": "light",
                "colors": {
                    "bg": "#f4f7f6",
                    "fg": "#1a2422",
                    "primary": "#2f6e62"
                }
            }"##,
        )?;

        // 2. 主题包：包含 1 条覆写内置 + 1 条带 syntax/graph 的新深色主题 + 1 条坏色值
        fs::write(
            themes_dir.join("02-pack.json"),
            r##"{
                "schema_version": 1,
                "themes": [
                    {
                        "id": "snow-clear",
                        "name": "晴空覆写版",
                        "mode": "light",
                        "colors": {
                            "bg": "#f8fafb",
                            "fg": "#161e24",
                            "primary": "#1f5f9e"
                        }
                    },
                    {
                        "id": "amber-night",
                        "name": "星火夜色",
                        "mode": "dark",
                        "colors": {
                            "bg": "#15171a",
                            "fg": "#e6eaef",
                            "primary": "#d9923b"
                        },
                        "syntax": {
                            "keyword": "#b19cd9",
                            "string": "#5fb892",
                            "comment": "#74828f",
                            "number": "#d99b43",
                            "kind": "#c9b079",
                            "attr": "#5ba2dc"
                        },
                        "graph": ["#5b9bd5", "#55b08f", "#9b8ec4", "#d49a4c", "#4db0bd", "#d46a63", "#7c97c2", "#b89f6d"]
                    },
                    {
                        "id": "broken-color",
                        "name": "坏颜色",
                        "mode": "dark",
                        "colors": {
                            "bg": "not-hex",
                            "fg": "#e6eaef",
                            "primary": "#d9923b"
                        }
                    }
                ]
            }"##,
        )?;

        // 3. 损坏 JSON、隐藏文件、超大文件、符号链接
        fs::write(themes_dir.join("03-bad.json"), "{ invalid json")?;
        fs::write(
            themes_dir.join(".hidden.json"),
            r##"{"id":"hidden","name":"隐藏","mode":"light","colors":{"bg":"#ffffff","fg":"#000000","primary":"#2255aa"}}"##,
        )?;
        let oversized = vec![b' '; (MAX_THEME_FILE_BYTES + 1) as usize];
        fs::write(themes_dir.join("04-huge.json"), oversized)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            themes_dir.join("01-west-lake.json"),
            themes_dir.join("05-link.json"),
        )?;

        let catalog = load_theme_catalog_from_dir(&themes_dir);
        // 12 内置 + 2 新增自定义（west-lake-rain, amber-night）；snow-clear 为原位覆写。
        assert_eq!(catalog.themes.len(), 14);
        assert_eq!(catalog.custom_count(), 3);
        assert_eq!(catalog.themes[0].id, "snow-clear");
        assert_eq!(catalog.themes[0].name, "晴空覆写版");
        assert!(catalog.themes[0].overrides_builtin);
        assert!(catalog.themes[0].source.is_user());

        let lake = catalog.find("west-lake-rain");
        assert_eq!(lake.name, "西湖烟雨");
        assert!(contrast_ratio(lake.primary_fg, lake.primary) >= 4.5);
        assert_ne!(lake.list_active, lake.list_active_unfocused);

        let amber = catalog.find("amber-night");
        assert!(amber.syntax.is_some());
        assert!(amber.graph.is_some());

        // hidden 未加载；损坏项产出诊断（broken-color + 03-bad.json + 04-huge.json）。
        assert_ne!(catalog.find("hidden").id, "hidden");
        assert_eq!(catalog.diagnostics.len(), 3);

        // 导出模板后可再次无损加载且自动去重。
        let exported1 = export_theme_to_dir(&themes_dir, catalog.find("huichang-jade"))?;
        let exported2 = export_theme_to_dir(&themes_dir, catalog.find("huichang-jade"))?;
        assert_ne!(exported1, exported2);
        let reloaded = load_theme_catalog_from_dir(&themes_dir);
        assert_eq!(reloaded.themes.len(), 16);
        assert_eq!(reloaded.custom_count(), 5);
        assert_eq!(reloaded.diagnostics.len(), 3);
        let exported_spec = reloaded.find("huichang-jade-custom");
        assert_eq!(exported_spec.seal, "青山");
        assert_eq!(exported_spec.quote, "踏遍青山人未老，风景这边独好");
        assert_eq!(exported_spec.style.surface, ThemeSurfaceStyle::Mist);
        assert_eq!(
            exported_spec.style.indicator,
            ThemeIndicatorStyle::Underline
        );
        assert_eq!(exported_spec.style.radius, 9);
        assert_eq!(exported_spec.style.radius_lg, 14);
        assert_eq!(
            exported_spec.backdrop.builtin_art.as_deref(),
            Some("huichang-jade")
        );
        assert_eq!(exported_spec.backdrop.opacity, 30);
        // 覆写内置且未显式指定 backdrop 时保留原内置底图键。
        assert_eq!(
            reloaded.find("snow-clear").backdrop.builtin_art.as_deref(),
            Some("snow-clear")
        );
        Ok(())
    }

    #[test]
    fn validates_style_clamping_and_rejects_unsafe_backdrop_images() -> io::Result<()> {
        let dir = TempDir::new("override")?;
        let themes_dir = dir.path().join("themes");
        fs::create_dir_all(themes_dir.join("art"))?;

        let valid_img = themes_dir.join("art/river.webp");
        fs::write(&valid_img, b"RIFF\x10\x00\x00\x00WEBPVP8 ")?;
        let bad_ext = themes_dir.join("art/note.txt");
        fs::write(&bad_ext, b"not an image")?;
        let outside = dir.path().join("outside.webp");
        fs::write(&outside, b"RIFF\x10\x00\x00\x00WEBPVP8 ")?;
        let too_big = themes_dir.join("art/huge.png");
        {
            let f = fs::File::create(&too_big)?;
            f.set_len(MAX_THEME_IMAGE_BYTES + 1)?;
        }
        #[cfg(unix)]
        let symlink_img = {
            let link = themes_dir.join("art/link.webp");
            std::os::unix::fs::symlink(&valid_img, &link)?;
            link
        };
        #[cfg(not(unix))]
        let _ = &valid_img;

        // 1. 合法相对路径 + 越界圆角自动钳制
        fs::write(
            themes_dir.join("01-ok.json"),
            r##"{
                "id": "custom-river",
                "name": "江月夜",
                "mode": "dark",
                "colors": { "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" },
                "style": { "surface": "engraved", "indicator": "underline", "radius": 1, "radius_lg": 99 },
                "backdrop": { "image": "art/river.webp", "opacity": 0.42 }
            }"##,
        )?;
        // 2. 路径穿越
        fs::write(
            themes_dir.join("02-traversal.json"),
            r##"{
                "id": "bad-traversal",
                "name": "穿越",
                "mode": "dark",
                "colors": { "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" },
                "backdrop": { "image": "../outside.webp", "opacity": 0.3 }
            }"##,
        )?;
        // 3. 绝对路径
        let abs_json = format!(
            r##"{{
                "id": "bad-abs",
                "name": "绝对",
                "mode": "dark",
                "colors": {{ "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" }},
                "backdrop": {{ "image": "{}", "opacity": 0.3 }}
            }}"##,
            outside.display()
        );
        fs::write(themes_dir.join("03-abs.json"), abs_json)?;
        // 4. 非法扩展名
        fs::write(
            themes_dir.join("04-ext.json"),
            r##"{
                "id": "bad-ext",
                "name": "扩展名",
                "mode": "dark",
                "colors": { "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" },
                "backdrop": { "image": "art/note.txt" }
            }"##,
        )?;
        // 5. 超出 8 MiB
        fs::write(
            themes_dir.join("05-big.json"),
            r##"{
                "id": "bad-big",
                "name": "超大",
                "mode": "dark",
                "colors": { "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" },
                "backdrop": { "image": "art/huge.png" }
            }"##,
        )?;
        // 6. 不透明度越界
        fs::write(
            themes_dir.join("06-opacity.json"),
            r##"{
                "id": "bad-opacity",
                "name": "透明越界",
                "mode": "dark",
                "colors": { "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" },
                "backdrop": { "opacity": 0.85 }
            }"##,
        )?;
        // 7. 符号链接拒绝
        #[cfg(unix)]
        {
            let _ = symlink_img;
            fs::write(
                themes_dir.join("07-symlink.json"),
                r##"{
                    "id": "bad-link",
                    "name": "软链",
                    "mode": "dark",
                    "colors": { "bg": "#12161c", "fg": "#e8edf2", "primary": "#5a9bd5" },
                    "backdrop": { "image": "art/link.webp" }
                }"##,
            )?;
        }

        let catalog = load_theme_catalog_from_dir(&themes_dir);
        assert_eq!(catalog.themes.len(), 13);
        let river = catalog.find("custom-river");
        assert_eq!(river.id, "custom-river");
        assert_eq!(river.seal, "江月");
        assert_eq!(river.style.surface, ThemeSurfaceStyle::Engraved);
        assert_eq!(river.style.indicator, ThemeIndicatorStyle::Underline);
        assert_eq!(river.style.radius, 2);
        assert_eq!(river.style.radius_lg, 16);
        assert!(!river.style.shadow);
        assert!(river.backdrop.image_path.is_some());
        assert_eq!(river.backdrop.opacity, 42);

        #[cfg(unix)]
        assert_eq!(catalog.diagnostics.len(), 6);
        #[cfg(not(unix))]
        assert_eq!(catalog.diagnostics.len(), 5);
        Ok(())
    }
}
