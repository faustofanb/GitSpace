//! 零依赖轻量词法高亮器。按扩展名识别语言，严格基于 UTF-8 字节边界，超长行自动跳过以保障滚动流畅。
use gpui_kit::{HighlightStyle, Hsla, rgb};
use std::{ops::Range, path::Path};

/// 单行超过此字节数时跳过词法分析，避免压缩文件阻塞渲染线程。
const MAX_LINE_BYTES: usize = 4096;

/// 支持的常用编程语言与配置格式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::preview) enum Lang {
    #[default]
    Plain,
    Java,
    Rust,
    JsTs,
    Python,
    Go,
    Sql,
    Json,
    Yaml,
    Toml,
    Markup,
    Css,
    Shell,
    Markdown,
    CFamily,
}

impl Lang {
    /// 根据文件路径扩展名推导高亮语言，未知扩展名退回纯文本。
    pub(in crate::preview) fn from_path(path: &Path) -> Self {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return Self::Plain;
        };
        match ext.to_ascii_lowercase().as_str() {
            "java" | "kt" | "kts" => Self::Java,
            "rs" => Self::Rust,
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "vue" => Self::JsTs,
            "py" | "pyi" => Self::Python,
            "go" => Self::Go,
            "sql" => Self::Sql,
            "json" | "jsonc" => Self::Json,
            "yml" | "yaml" => Self::Yaml,
            "toml" => Self::Toml,
            "html" | "htm" | "xml" | "svg" => Self::Markup,
            "css" | "scss" | "less" => Self::Css,
            "sh" | "bash" | "zsh" => Self::Shell,
            "md" | "mdx" | "markdown" => Self::Markdown,
            "c" | "h" | "cc" | "cpp" | "hpp" | "cxx" => Self::CFamily,
            _ => Self::Plain,
        }
    }
}

/// 亮/暗双主题协调的语义前景色板。
struct Palette {
    keyword: Hsla,
    string: Hsla,
    comment: Hsla,
    number: Hsla,
    kind: Hsla,
    attr: Hsla,
}

impl Palette {
    /// 依据当前主题明暗选择高对比度且柔和的前景色。
    fn for_theme(dark: bool) -> Self {
        if dark {
            Self {
                keyword: rgb(0xc678dd).into(),
                string: rgb(0x98c379).into(),
                comment: rgb(0x7f848e).into(),
                number: rgb(0xd19a66).into(),
                kind: rgb(0xe5c07b).into(),
                attr: rgb(0x61afef).into(),
            }
        } else {
            Self {
                keyword: rgb(0xa626a4).into(),
                string: rgb(0x50a14f).into(),
                comment: rgb(0x8c929c).into(),
                number: rgb(0x986801).into(),
                kind: rgb(0xc18401).into(),
                attr: rgb(0x4078f2).into(),
            }
        }
    }
}

/// 构造仅带前景色的样式区间。
fn fg(color: Hsla) -> HighlightStyle {
    HighlightStyle {
        color: Some(color),
        ..Default::default()
    }
}

/// 判断字节是否为 ASCII 标识符字符。
fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// 判断单词是否属于对应语言的关键字。
fn is_keyword(lang: Lang, word: &str) -> bool {
    match lang {
        Lang::Java => matches!(
            word,
            "package"
                | "import"
                | "public"
                | "private"
                | "protected"
                | "class"
                | "interface"
                | "enum"
                | "record"
                | "extends"
                | "implements"
                | "static"
                | "final"
                | "abstract"
                | "void"
                | "boolean"
                | "int"
                | "long"
                | "double"
                | "float"
                | "short"
                | "byte"
                | "char"
                | "return"
                | "new"
                | "if"
                | "else"
                | "for"
                | "while"
                | "do"
                | "switch"
                | "case"
                | "default"
                | "break"
                | "continue"
                | "try"
                | "catch"
                | "finally"
                | "throw"
                | "throws"
                | "this"
                | "super"
                | "null"
                | "true"
                | "false"
                | "var"
        ),
        Lang::Rust => matches!(
            word,
            "fn" | "let"
                | "mut"
                | "pub"
                | "struct"
                | "enum"
                | "impl"
                | "trait"
                | "use"
                | "mod"
                | "crate"
                | "super"
                | "self"
                | "Self"
                | "where"
                | "match"
                | "if"
                | "else"
                | "for"
                | "in"
                | "while"
                | "loop"
                | "return"
                | "break"
                | "continue"
                | "async"
                | "await"
                | "move"
                | "ref"
                | "const"
                | "static"
                | "type"
                | "as"
                | "true"
                | "false"
                | "Some"
                | "None"
                | "Ok"
                | "Err"
        ),
        Lang::JsTs => matches!(
            word,
            "import"
                | "export"
                | "from"
                | "default"
                | "const"
                | "let"
                | "var"
                | "function"
                | "return"
                | "if"
                | "else"
                | "for"
                | "of"
                | "in"
                | "while"
                | "switch"
                | "case"
                | "break"
                | "continue"
                | "try"
                | "catch"
                | "finally"
                | "throw"
                | "new"
                | "class"
                | "extends"
                | "implements"
                | "interface"
                | "type"
                | "async"
                | "await"
                | "true"
                | "false"
                | "null"
                | "undefined"
                | "this"
                | "as"
                | "typeof"
        ),
        Lang::Python => matches!(
            word,
            "def"
                | "class"
                | "import"
                | "from"
                | "as"
                | "return"
                | "if"
                | "elif"
                | "else"
                | "for"
                | "in"
                | "while"
                | "try"
                | "except"
                | "finally"
                | "raise"
                | "with"
                | "pass"
                | "break"
                | "continue"
                | "and"
                | "or"
                | "not"
                | "is"
                | "None"
                | "True"
                | "False"
                | "async"
                | "await"
                | "lambda"
        ),
        Lang::Go => matches!(
            word,
            "package"
                | "import"
                | "func"
                | "type"
                | "struct"
                | "interface"
                | "map"
                | "chan"
                | "var"
                | "const"
                | "return"
                | "if"
                | "else"
                | "for"
                | "range"
                | "switch"
                | "case"
                | "default"
                | "break"
                | "continue"
                | "go"
                | "defer"
                | "select"
                | "true"
                | "false"
                | "nil"
        ),
        Lang::Sql => matches!(
            word.to_ascii_lowercase().as_str(),
            "select"
                | "from"
                | "where"
                | "insert"
                | "into"
                | "values"
                | "update"
                | "set"
                | "delete"
                | "create"
                | "table"
                | "alter"
                | "drop"
                | "join"
                | "left"
                | "right"
                | "inner"
                | "on"
                | "and"
                | "or"
                | "not"
                | "null"
                | "as"
                | "order"
                | "by"
                | "group"
                | "having"
                | "limit"
                | "offset"
                | "distinct"
                | "union"
                | "all"
                | "case"
                | "when"
                | "then"
                | "else"
                | "end"
                | "true"
                | "false"
        ),
        Lang::Json | Lang::Yaml | Lang::Toml => {
            matches!(word, "true" | "false" | "null" | "yes" | "no")
        }
        Lang::Shell => matches!(
            word,
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "for"
                | "in"
                | "do"
                | "done"
                | "while"
                | "case"
                | "esac"
                | "export"
                | "local"
                | "return"
                | "exit"
                | "true"
                | "false"
        ),
        Lang::CFamily => matches!(
            word,
            "if" | "else"
                | "for"
                | "while"
                | "do"
                | "switch"
                | "case"
                | "default"
                | "break"
                | "continue"
                | "return"
                | "struct"
                | "class"
                | "enum"
                | "typedef"
                | "const"
                | "static"
                | "extern"
                | "void"
                | "int"
                | "long"
                | "char"
                | "float"
                | "double"
                | "bool"
                | "auto"
                | "namespace"
                | "using"
                | "template"
                | "nullptr"
                | "true"
                | "false"
        ),
        _ => false,
    }
}

/// 对单行文本生成有序且互不重叠的语法前景色高亮区间。
pub(in crate::preview) fn highlight_line(
    lang: Lang,
    text: &str,
    dark: bool,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if lang == Lang::Plain || text.is_empty() || text.len() > MAX_LINE_BYTES {
        return vec![];
    }
    let pal = Palette::for_theme(dark);
    let trimmed = text.trim_start();
    let lead = text.len() - trimmed.len();
    let mut out = vec![];

    if lang == Lang::Markdown {
        if trimmed.starts_with('#') {
            out.push((lead..text.len(), fg(pal.keyword)));
        } else if trimmed.starts_with('>') {
            out.push((lead..text.len(), fg(pal.comment)));
        }
        return out;
    }

    // 识别常见的块注释续行（如 Javadoc 中的 ` * ...` 或 ` */`）。
    if matches!(
        lang,
        Lang::Java | Lang::Rust | Lang::JsTs | Lang::Go | Lang::CFamily | Lang::Css
    ) && (trimmed.starts_with("/*")
        || trimmed.starts_with("/**")
        || trimmed.starts_with("*/")
        || trimmed.starts_with("* ")
        || trimmed == "*")
    {
        if let Some(end_rel) = trimmed.find("*/").filter(|_| !trimmed.starts_with("*/")) {
            let end = lead + end_rel + 2;
            out.push((lead..end, fg(pal.comment)));
            if end >= text.len() {
                return out;
            }
            return out;
        }
        out.push((lead..text.len(), fg(pal.comment)));
        return out;
    }

    // YAML/TOML 键名快速着色。
    if matches!(lang, Lang::Yaml | Lang::Toml) {
        if trimmed.starts_with('#') {
            out.push((lead..text.len(), fg(pal.comment)));
            return out;
        }
        if lang == Lang::Toml && trimmed.starts_with('[') && trimmed.ends_with(']') {
            out.push((lead..text.len(), fg(pal.kind)));
            return out;
        }
        let sep = if lang == Lang::Yaml { ':' } else { '=' };
        if let Some(pos) = trimmed.find(sep) {
            let key = &trimmed[..pos];
            if !key.is_empty() && !key.starts_with(['"', '\'']) && !key.contains("  ") {
                out.push((lead..lead + pos, fg(pal.attr)));
            }
        }
    }

    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        // 行注释。
        if matches!(
            lang,
            Lang::Java | Lang::Rust | Lang::JsTs | Lang::Go | Lang::CFamily | Lang::Json
        ) && b == b'/'
            && bytes.get(i + 1) == Some(&b'/')
        {
            out.push((i..bytes.len(), fg(pal.comment)));
            break;
        }
        if matches!(lang, Lang::Python | Lang::Shell | Lang::Yaml | Lang::Toml) && b == b'#' {
            out.push((i..bytes.len(), fg(pal.comment)));
            break;
        }
        if lang == Lang::Sql && b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            out.push((i..bytes.len(), fg(pal.comment)));
            break;
        }
        // 字符串与字符字面量。
        if b == b'"' || b == b'\'' || (b == b'`' && matches!(lang, Lang::JsTs | Lang::Go | Lang::Sql))
        {
            let quote = b;
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            if lang == Lang::Json && quote == b'"' && bytes[i..].trim_ascii_start().starts_with(b":")
            {
                out.push((start..i, fg(pal.attr)));
            } else {
                out.push((start..i, fg(pal.string)));
            }
            continue;
        }
        // 注解 / 属性（Java @Override / Rust #[...] / CSS @media）。
        if b == b'@' && matches!(lang, Lang::Java | Lang::JsTs | Lang::Python | Lang::Css) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident(bytes[i]) {
                i += 1;
            }
            if i > start + 1 {
                out.push((start..i, fg(pal.attr)));
                continue;
            }
        }
        if lang == Lang::Markup && (b == b'<' || b == b'>' || b == b'/') {
            let start = i;
            if b == b'<' {
                i += 1;
                if bytes.get(i) == Some(&b'/') {
                    i += 1;
                }
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b':'))
                {
                    i += 1;
                }
                out.push((start..i, fg(pal.keyword)));
                continue;
            }
        }
        // 数字字面量。
        if b.is_ascii_digit() && (i == 0 || !is_ident(bytes[i - 1])) {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_hexdigit() || matches!(bytes[i], b'.' | b'_' | b'x' | b'X'))
            {
                i += 1;
            }
            out.push((start..i, fg(pal.number)));
            continue;
        }
        // 标识符与关键字 / 类型。
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && is_ident(bytes[i]) {
                i += 1;
            }
            let word = &text[start..i];
            if is_keyword(lang, word) {
                out.push((start..i, fg(pal.keyword)));
            } else if matches!(
                lang,
                Lang::Java | Lang::Rust | Lang::JsTs | Lang::Go | Lang::CFamily | Lang::Python
            ) && b.is_ascii_uppercase()
                && word.len() >= 2
                && word.bytes().any(|c| c.is_ascii_lowercase())
            {
                out.push((start..i, fg(pal.kind)));
            }
            continue;
        }
        // 安全跳过多字节 UTF-8 字符。
        let ch_len = text[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
    out
}

/// 将语法前景色、词级 diff 背景标记与文本选区背景叠加合并（背景优先级：`selection > diff_mark`）。
pub(super) fn merge_highlights(
    syntax: Vec<(Range<usize>, HighlightStyle)>,
    diff_mark: Option<(Range<usize>, Hsla)>,
    selection_mark: Option<(Range<usize>, Hsla)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    merge_highlights_with_search(syntax, diff_mark, &[], selection_mark)
}

/// 将语法前景色、词级 diff 背景、页内搜索命中背景与文本选区背景叠加合并
///（背景优先级：`selection > search > diff_mark`）。
pub(super) fn merge_highlights_with_search(
    syntax: Vec<(Range<usize>, HighlightStyle)>,
    diff_mark: Option<(Range<usize>, Hsla)>,
    search_marks: &[(Range<usize>, Hsla)],
    selection_mark: Option<(Range<usize>, Hsla)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let diff_mark = diff_mark.filter(|(r, _)| r.start < r.end);
    let selection_mark = selection_mark.filter(|(r, _)| r.start < r.end);
    if diff_mark.is_none() && selection_mark.is_none() && search_marks.is_empty() {
        return syntax;
    }
    if syntax.is_empty()
        && selection_mark.is_none()
        && search_marks.is_empty()
        && let Some((mr, bg)) = diff_mark
    {
        return vec![(
            mr,
            HighlightStyle {
                background_color: Some(bg),
                ..Default::default()
            },
        )];
    }
    if syntax.is_empty()
        && diff_mark.is_none()
        && search_marks.is_empty()
        && let Some((sr, bg)) = selection_mark
    {
        return vec![(
            sr,
            HighlightStyle {
                background_color: Some(bg),
                ..Default::default()
            },
        )];
    }
    let mut points = Vec::with_capacity(syntax.len() * 2 + search_marks.len() * 2 + 4);
    if let Some((r, _)) = &diff_mark {
        points.push(r.start);
        points.push(r.end);
    }
    for (r, _) in search_marks {
        if r.start < r.end {
            points.push(r.start);
            points.push(r.end);
        }
    }
    if let Some((r, _)) = &selection_mark {
        points.push(r.start);
        points.push(r.end);
    }
    for (r, _) in &syntax {
        points.push(r.start);
        points.push(r.end);
    }
    points.sort_unstable();
    points.dedup();
    let mut out = Vec::new();
    for win in points.windows(2) {
        let (a, b) = (win[0], win[1]);
        if a >= b {
            continue;
        }
        let color = syntax
            .iter()
            .find(|(r, _)| r.start <= a && r.end >= b)
            .and_then(|(_, s)| s.color);
        let sel_bg = selection_mark
            .as_ref()
            .filter(|(r, _)| r.start <= a && r.end >= b)
            .map(|(_, c)| *c);
        let search_bg = search_marks
            .iter()
            .rev()
            .find(|(r, _)| r.start <= a && r.end >= b)
            .map(|(_, c)| *c);
        let diff_bg = diff_mark
            .as_ref()
            .filter(|(r, _)| r.start <= a && r.end >= b)
            .map(|(_, c)| *c);
        let background_color = sel_bg.or(search_bg).or(diff_bg);
        if color.is_some() || background_color.is_some() {
            out.push((
                a..b,
                HighlightStyle {
                    color,
                    background_color,
                    ..Default::default()
                },
            ));
        }
    }
    out
}
