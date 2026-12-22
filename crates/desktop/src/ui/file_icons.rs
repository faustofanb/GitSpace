//! 统一 Lucide 图标与克制中性石青灰等宽文件类型微标。

use gpui_kit::{
    component::{ActiveTheme, Icon},
    *,
};

/// Kit 内置 24 单位、2 单位描边的 SVG，按 18 px 展示为 1.5 px 线条。
pub fn icon(name: &'static str) -> Icon {
    Icon::default()
        .path(format!("icons/{name}.svg"))
        .size(px(18.))
}

/// 右键与下拉菜单专用的紧凑图标（14 px），避免默认 18 px 图标造成菜单拥挤。
pub fn menu_icon(name: &'static str) -> Icon {
    Icon::default()
        .path(format!("icons/{name}.svg"))
        .size(px(14.))
}

/// 根据文件路径扩展名返回已验证存在于 `gpui-kit-assets` 的 SVG 图标名。
pub fn file_icon(path: &std::path::Path) -> &'static str {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "cargo.lock" | "pnpm-lock.yaml" | "package-lock.json" | "yarn.lock" | "go.sum"
    ) {
        return "file-cog";
    }
    if name.starts_with(".env") || name == "dockerfile" || name == "makefile" {
        return "file-cog";
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" | "java" | "kt" | "kts" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py"
        | "go" | "c" | "cc" | "cpp" | "h" | "hpp" | "sh" | "zsh" | "bash" | "vue" | "svelte"
        | "html" | "htm" | "css" | "scss" | "less" | "xml" | "gradle" | "groovy" | "swift" => {
            "file-code"
        }
        "sql" => "database",
        "json" | "jsonc" | "toml" | "yaml" | "yml" => "file-braces",
        "md" | "markdown" | "txt" | "rst" | "adoc" => "file-text",
        "lock" | "ini" | "cfg" | "conf" | "env" | "properties" => "file-cog",
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "ico" => "file-image",
        "zip" | "tar" | "gz" | "tgz" | "jar" | "war" => "file-archive",
        _ => "file",
    }
}

/// 根据文件路径渲染克制中性石青灰等宽类型微标（严禁霓虹五彩胶囊；仅删除态以赤焰深绯提示）。
pub fn file_type_icon(path: &std::path::Path, deleted: bool, cx: &App) -> AnyElement {
    let t = cx.theme();
    if deleted {
        return icon("file-minus")
            .size(px(15.))
            .flex_shrink_0()
            .text_color(t.danger)
            .into_any_element();
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let badge = |label: &'static str| -> AnyElement {
        // 16×16 固定图标框内专用超微字号，防止随正文放大撑破方框。
        let font_sz = if label.len() >= 3 { 7.5 } else { 8.5 };
        div()
            .flex_shrink_0()
            .w(px(16.))
            .h(px(16.))
            .rounded(px(4.))
            .bg(t.muted.opacity(0.75))
            .border_1()
            .border_color(t.border.opacity(0.65))
            .text_color(t.foreground.opacity(0.82))
            .text_center()
            .line_height(px(14.))
            .font_family(t.mono_font_family.clone())
            .text_size(px(font_sz))
            .font_weight(FontWeight::MEDIUM)
            .child(label)
            .into_any_element()
    };

    let neutral_svg = |glyph: &'static str| -> AnyElement {
        icon(glyph)
            .size(px(15.))
            .flex_shrink_0()
            .text_color(t.muted_foreground)
            .into_any_element()
    };

    match name.as_str() {
        "dockerfile" | "containerfile" => return badge("DK"),
        "makefile" => return badge("MK"),
        "pom.xml" => return badge("POM"),
        "package.json" => return badge("JS"),
        "cargo.toml" => return badge("RS"),
        "build.gradle" | "build.gradle.kts" | "settings.gradle" | "settings.gradle.kts" => {
            return badge("GR");
        }
        "cargo.lock" | "pnpm-lock.yaml" | "package-lock.json" | "yarn.lock" | "go.sum"
        | ".gitignore" | ".gitattributes" => {
            return neutral_svg("file-cog");
        }
        _ if name.starts_with(".env") => return badge("ENV"),
        _ if name.starts_with("dockerfile.") => return badge("DK"),
        _ => {}
    }

    match ext.as_str() {
        "java" => badge("JV"),
        "kt" | "kts" => badge("KT"),
        "groovy" | "gradle" => badge("GR"),
        "vue" => badge("V"),
        "svelte" => badge("SV"),
        "ts" | "mts" | "cts" => badge("TS"),
        "tsx" => badge("TX"),
        "js" | "mjs" | "cjs" => badge("JS"),
        "jsx" => badge("JX"),
        "rs" => badge("RS"),
        "go" => badge("GO"),
        "py" | "pyi" => badge("PY"),
        "c" | "h" => badge("C"),
        "cc" | "cpp" | "cxx" | "hpp" => badge("C+"),
        "swift" => badge("SW"),
        "xml" | "xsd" | "xsl" => badge("XML"),
        "json" | "jsonc" | "json5" => badge("{}"),
        "yml" | "yaml" => badge("YML"),
        "toml" => badge("TML"),
        "md" | "markdown" | "mdx" => badge("MD"),
        "html" | "htm" => badge("HTM"),
        "css" | "scss" | "sass" | "less" => badge("CSS"),
        "sh" | "zsh" | "bash" | "fish" => badge("SH"),
        "properties" | "ini" | "cfg" | "conf" => badge("CFG"),
        "sql" => neutral_svg("database"),
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "ico" | "bmp" => {
            neutral_svg("file-image")
        }
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "jar" | "war" | "7z" => {
            neutral_svg("file-archive")
        }
        "lock" => neutral_svg("file-cog"),
        "txt" | "log" | "csv" | "rst" | "adoc" => neutral_svg("file-text"),
        _ => neutral_svg("file"),
    }
}
