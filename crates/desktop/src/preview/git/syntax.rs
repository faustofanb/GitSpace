//! 零依赖状态化词法高亮器。支持跨行状态缓存、嵌套块注释、生命周期/字符区分与软换行零重算切片，严格基于 UTF-8 字节边界。
use gpui_kit::{HighlightStyle, Hsla};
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

/// 主题无关的语义词法分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::preview) enum TokenKind {
    Keyword,
    String,
    Comment,
    Number,
    Kind,
    Attr,
}

/// 跨行词法状态机（保证多行注释、原始字符串与模板字符串跨行不断裂）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::preview) enum LexState {
    #[default]
    Normal,
    BlockComment {
        depth: u8,
    },
    RustRawString {
        hashes: u8,
    },
    MultiString {
        delim: u8,
        triple: bool,
    },
}

/// 单行主题无关 Token 列表（严格有序且互不重叠）。
pub(in crate::preview) type LineTokens = Vec<(Range<usize>, TokenKind)>;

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
    /// 由主题词法色板构造内部高亮色表。
    fn from_poetic(p: crate::themes::PoeticSyntaxPalette) -> Self {
        Self {
            keyword: p.keyword,
            string: p.string,
            comment: p.comment,
            number: p.number,
            kind: p.kind,
            attr: p.attr,
        }
    }

    /// 映射语义 Token 到当前主题前景色。
    fn color(&self, kind: TokenKind) -> Hsla {
        match kind {
            TokenKind::Keyword => self.keyword,
            TokenKind::String => self.string,
            TokenKind::Comment => self.comment,
            TokenKind::Number => self.number,
            TokenKind::Kind => self.kind,
            TokenKind::Attr => self.attr,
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

/// 是否支持 `/* ... */` 块注释。
fn has_block_comment(lang: Lang) -> bool {
    matches!(
        lang,
        Lang::Java | Lang::Rust | Lang::JsTs | Lang::Go | Lang::CFamily | Lang::Css
    )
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
                | "unsafe"
                | "extern"
                | "dyn"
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

/// 匹配 Rust 原始字符串前缀（如 `r"`、`r#"`、`br##"`），返回 `(前缀长度, '#' 数量)`。
fn match_rust_raw_prefix(bytes: &[u8], i: usize) -> Option<(usize, u8)> {
    if i > 0 && is_ident(bytes[i - 1]) {
        return None;
    }
    let mut p = i;
    if bytes.get(p) == Some(&b'b') && bytes.get(p + 1) == Some(&b'r') {
        p += 2;
    } else if bytes.get(p) == Some(&b'r') {
        p += 1;
    } else {
        return None;
    }
    let mut hashes: u8 = 0;
    while bytes.get(p) == Some(&b'#') {
        hashes = hashes.saturating_add(1);
        p += 1;
        if hashes == 64 {
            return None;
        }
    }
    if bytes.get(p) == Some(&b'"') {
        Some((p + 1 - i, hashes))
    } else {
        None
    }
}

/// 在 Rust 原始字符串中查找闭合 `"` 后接 `hashes` 个 `#` 的结尾位置（返回闭合后一字节偏移）。
fn find_rust_raw_end(bytes: &[u8], start: usize, hashes: u8) -> Option<usize> {
    let h = hashes as usize;
    let mut j = start;
    while j < bytes.len() {
        if bytes[j] == b'"'
            && j + 1 + h <= bytes.len()
            && (h == 0 || bytes[j + 1..j + 1 + h].iter().all(|&c| c == b'#'))
        {
            return Some(j + 1 + h);
        }
        j += 1;
    }
    None
}

/// 识别 Rust 字符字面量 `'c'` 或 `'\...'`，若不是合法字符字面量则返回 `None`（交给生命周期解析）。
fn match_rust_char_literal(text: &str, start: usize) -> Option<usize> {
    let rest = &text[start + 1..];
    let mut chars = rest.chars();
    let first = chars.next()?;
    if first == '\\' {
        // 转义字符字面量上限 12 字节（兼容 `\u{10ffff}`），遇未闭合换行/引号不吞行。
        let bytes = rest.as_bytes();
        let limit = bytes.len().min(12);
        let mut j = 1usize;
        while j < limit {
            if bytes[j] == b'\'' {
                return Some(start + 1 + j + 1);
            }
            j += 1;
        }
        None
    } else {
        (chars.next() == Some('\'')).then_some(start + 1 + first.len_utf8() + 1)
    }
}

/// 推进块注释，返回 `(是否已闭合, 消耗到的字节偏移)`；Rust 支持嵌套 `/* /* */ */`。
fn scan_block_comment(
    lang: Lang,
    bytes: &[u8],
    mut i: usize,
    mut depth: u8,
) -> (Option<u8>, usize) {
    let nested = lang == Lang::Rust;
    while i < bytes.len() {
        if nested && bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth = depth.saturating_add(1);
            i += 2;
            continue;
        }
        if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            depth = depth.saturating_sub(1);
            i += 2;
            if depth == 0 {
                return (None, i);
            }
            continue;
        }
        i += 1;
    }
    (Some(depth), bytes.len())
}

/// 推进多行字符串（Python 三引号或 JS/Go 反引号），返回 `(未闭合时的新状态, 结束偏移)`。
fn scan_multi_string(
    bytes: &[u8],
    mut i: usize,
    delim: u8,
    triple: bool,
) -> (Option<(u8, bool)>, usize) {
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if triple {
            if bytes[i] == delim
                && bytes.get(i + 1) == Some(&delim)
                && bytes.get(i + 2) == Some(&delim)
            {
                return (None, i + 3);
            }
        } else if bytes[i] == delim {
            return (None, i + 1);
        }
        i += 1;
    }
    (Some((delim, triple)), bytes.len())
}

/// 对单行文本执行状态化词法分析，返回有序不重叠的 `(Range<usize>, TokenKind)` 与行尾状态。
pub(in crate::preview) fn lex_line(
    lang: Lang,
    text: &str,
    mut state: LexState,
) -> (LineTokens, LexState) {
    if lang == Lang::Plain || text.is_empty() || text.len() > MAX_LINE_BYTES {
        return (vec![], state);
    }
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;

    // 延续跨行状态，若本行内闭合则继续扫描本行剩余代码。
    match state {
        LexState::Normal => {}
        LexState::BlockComment { depth } => {
            let (rem, end) = scan_block_comment(lang, bytes, 0, depth);
            out.push((0..end, TokenKind::Comment));
            match rem {
                Some(d) => return (out, LexState::BlockComment { depth: d }),
                None => {
                    state = LexState::Normal;
                    i = end;
                }
            }
        }
        LexState::RustRawString { hashes } => {
            if let Some(end) = find_rust_raw_end(bytes, 0, hashes) {
                out.push((0..end, TokenKind::String));
                state = LexState::Normal;
                i = end;
            } else {
                out.push((0..bytes.len(), TokenKind::String));
                return (out, state);
            }
        }
        LexState::MultiString { delim, triple } => {
            let (rem, end) = scan_multi_string(bytes, 0, delim, triple);
            out.push((0..end, TokenKind::String));
            match rem {
                Some((d, t)) => {
                    return (
                        out,
                        LexState::MultiString {
                            delim: d,
                            triple: t,
                        },
                    );
                }
                None => {
                    state = LexState::Normal;
                    i = end;
                }
            }
        }
    }

    if i == 0 && lang == Lang::Markdown {
        let trimmed = text.trim_start();
        let lead = text.len() - trimmed.len();
        if trimmed.starts_with('#') {
            out.push((lead..text.len(), TokenKind::Keyword));
        } else if trimmed.starts_with('>') {
            out.push((lead..text.len(), TokenKind::Comment));
        }
        return (out, LexState::Normal);
    }

    // YAML/TOML 键名与节头：识别后从分隔符后继续主循环，避免与行尾注释/字符串重叠。
    if i == 0 && matches!(lang, Lang::Yaml | Lang::Toml) {
        let trimmed = text.trim_start();
        let lead = text.len() - trimmed.len();
        if trimmed.starts_with('#') {
            out.push((lead..text.len(), TokenKind::Comment));
            return (out, LexState::Normal);
        }
        if lang == Lang::Toml && trimmed.starts_with('[') && trimmed.ends_with(']') {
            out.push((lead..text.len(), TokenKind::Kind));
            return (out, LexState::Normal);
        }
        let sep = if lang == Lang::Yaml { ':' } else { '=' };
        if let Some(pos) = trimmed.find(sep) {
            let key = &trimmed[..pos];
            if !key.is_empty() && !key.starts_with(['"', '\'']) && !key.contains("  ") {
                out.push((lead..lead + pos, TokenKind::Attr));
                i = lead + pos + 1;
            }
        }
    }

    while i < bytes.len() {
        let b = bytes[i];
        // 行注释。
        if matches!(
            lang,
            Lang::Java | Lang::Rust | Lang::JsTs | Lang::Go | Lang::CFamily | Lang::Json
        ) && b == b'/'
            && bytes.get(i + 1) == Some(&b'/')
        {
            out.push((i..bytes.len(), TokenKind::Comment));
            break;
        }
        // 块注释起始（支持行内闭合后继续扫描剩余代码）。
        if has_block_comment(lang) && b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            let (rem, end) = scan_block_comment(lang, bytes, i + 2, 1);
            out.push((start..end, TokenKind::Comment));
            if let Some(d) = rem {
                return (out, LexState::BlockComment { depth: d });
            }
            i = end;
            continue;
        }
        if matches!(lang, Lang::Python | Lang::Shell | Lang::Yaml | Lang::Toml) && b == b'#' {
            out.push((i..bytes.len(), TokenKind::Comment));
            break;
        }
        if lang == Lang::Sql && b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            out.push((i..bytes.len(), TokenKind::Comment));
            break;
        }
        // Rust 属性 `#[...]` / `#![...]`。
        if lang == Lang::Rust && b == b'#' {
            let mut p = i + 1;
            if bytes.get(p) == Some(&b'!') {
                p += 1;
            }
            if bytes.get(p) == Some(&b'[') {
                let start = i;
                let mut depth = 1usize;
                p += 1;
                let mut in_str = false;
                while p < bytes.len() && depth > 0 {
                    let ch = bytes[p];
                    if in_str {
                        if ch == b'\\' && p + 1 < bytes.len() {
                            p += 2;
                            continue;
                        }
                        if ch == b'"' {
                            in_str = false;
                        }
                    } else if ch == b'"' {
                        in_str = true;
                    } else if ch == b'[' {
                        depth += 1;
                    } else if ch == b']' {
                        depth -= 1;
                    }
                    p += 1;
                }
                out.push((start..p, TokenKind::Attr));
                i = p;
                continue;
            }
        }
        // Rust 原始字符串 `r"..."` / `r#"..."#` / `br#"..."#`。
        if lang == Lang::Rust
            && let Some((prefix_len, hashes)) = match_rust_raw_prefix(bytes, i)
        {
            let start = i;
            if let Some(end) = find_rust_raw_end(bytes, i + prefix_len, hashes) {
                out.push((start..end, TokenKind::String));
                i = end;
                continue;
            }
            out.push((start..bytes.len(), TokenKind::String));
            return (out, LexState::RustRawString { hashes });
        }
        // Python 三引号多行字符串。
        if lang == Lang::Python
            && (b == b'"' || b == b'\'')
            && bytes.get(i + 1) == Some(&b)
            && bytes.get(i + 2) == Some(&b)
        {
            let start = i;
            let (rem, end) = scan_multi_string(bytes, i + 3, b, true);
            out.push((start..end, TokenKind::String));
            if let Some((d, t)) = rem {
                return (
                    out,
                    LexState::MultiString {
                        delim: d,
                        triple: t,
                    },
                );
            }
            i = end;
            continue;
        }
        // JS/Go 反引号多行模板字符串。
        if b == b'`' && matches!(lang, Lang::JsTs | Lang::Go) {
            let start = i;
            let (rem, end) = scan_multi_string(bytes, i + 1, b'`', false);
            out.push((start..end, TokenKind::String));
            if let Some((d, t)) = rem {
                return (
                    out,
                    LexState::MultiString {
                        delim: d,
                        triple: t,
                    },
                );
            }
            i = end;
            continue;
        }
        // Rust 字符字面量 vs 生命周期 `'a` / `'static`。
        if lang == Lang::Rust && b == b'\'' {
            if let Some(end) = match_rust_char_literal(text, i) {
                out.push((i..end, TokenKind::String));
                i = end;
                continue;
            }
            if bytes
                .get(i + 1)
                .is_some_and(|&c| c.is_ascii_alphabetic() || c == b'_')
            {
                let start = i;
                i += 1;
                while i < bytes.len() && is_ident(bytes[i]) {
                    i += 1;
                }
                out.push((start..i, TokenKind::Attr));
                continue;
            }
        }
        // 普通字符串与字符字面量。
        if b == b'"' || b == b'\'' || (b == b'`' && lang == Lang::Sql) {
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
            if lang == Lang::Json
                && quote == b'"'
                && bytes[i..].trim_ascii_start().starts_with(b":")
            {
                out.push((start..i, TokenKind::Attr));
            } else {
                out.push((start..i, TokenKind::String));
            }
            continue;
        }
        // 注解 / 装饰器（Java @Override / JS / Python / CSS）。
        if b == b'@' && matches!(lang, Lang::Java | Lang::JsTs | Lang::Python | Lang::Css) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident(bytes[i]) {
                i += 1;
            }
            if i > start + 1 {
                out.push((start..i, TokenKind::Attr));
                continue;
            }
        }
        if lang == Lang::Markup && b == b'<' {
            let start = i;
            i += 1;
            if bytes.get(i) == Some(&b'/') {
                i += 1;
            }
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b':'))
            {
                i += 1;
            }
            out.push((start..i, TokenKind::Keyword));
            continue;
        }
        // 数字字面量。
        if b.is_ascii_digit() && (i == 0 || !is_ident(bytes[i - 1])) {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_hexdigit() || matches!(bytes[i], b'.' | b'_' | b'x' | b'X'))
            {
                i += 1;
            }
            out.push((start..i, TokenKind::Number));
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
                out.push((start..i, TokenKind::Keyword));
            } else if matches!(
                lang,
                Lang::Java | Lang::Rust | Lang::JsTs | Lang::Go | Lang::CFamily | Lang::Python
            ) && b.is_ascii_uppercase()
                && word.len() >= 2
                && word.bytes().any(|c| c.is_ascii_lowercase())
            {
                out.push((start..i, TokenKind::Kind));
            }
            continue;
        }
        // 安全跳过多字节 UTF-8 字符。
        let ch_len = text[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
    (out, state)
}

/// 批量词法分析多行源码，供「仓库文件」预览离线缓存。
pub(in crate::preview) fn lex_lines(lang: Lang, lines: &[String]) -> Vec<LineTokens> {
    if lang == Lang::Plain {
        return Vec::new();
    }
    let mut state = LexState::Normal;
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let (tokens, next) = lex_line(lang, line, state);
        state = next;
        out.push(tokens);
    }
    out
}

/// 对 `Comparison` 两侧维护独立词法状态机，避免旧侧未闭合注释污染新侧高亮。
pub(in crate::preview) fn lex_comparison(
    lang: Lang,
    diff: &gitspace_domain::review::Comparison,
) -> Vec<LineTokens> {
    if lang == Lang::Plain {
        return Vec::new();
    }
    let mut old_state = LexState::Normal;
    let mut new_state = LexState::Normal;
    let mut out = Vec::with_capacity(diff.0.len());
    for line in &diff.0 {
        match line.sign() {
            '-' => {
                let (tokens, next) = lex_line(lang, &line.text, old_state);
                old_state = next;
                out.push(tokens);
            }
            '+' => {
                let (tokens, next) = lex_line(lang, &line.text, new_state);
                new_state = next;
                out.push(tokens);
            }
            _ => {
                let (tokens, next_new) = lex_line(lang, &line.text, new_state);
                if old_state != new_state {
                    let (_, next_old) = lex_line(lang, &line.text, old_state);
                    old_state = next_old;
                } else {
                    old_state = next_new;
                }
                new_state = next_new;
                out.push(tokens);
            }
        }
    }
    out
}

/// 将整行缓存的语义 Token 按软换行分段 `seg` 裁剪平移，并套用指定诗词词法色板。
pub(in crate::preview) fn slice_tokens_with_palette(
    tokens: &[(Range<usize>, TokenKind)],
    seg: Range<usize>,
    palette: crate::themes::PoeticSyntaxPalette,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if tokens.is_empty() || seg.start >= seg.end {
        return vec![];
    }
    let pal = Palette::from_poetic(palette);
    let mut out = Vec::new();
    let start_idx = tokens.partition_point(|(r, _)| r.end <= seg.start);
    for (r, kind) in &tokens[start_idx..] {
        if r.start >= seg.end {
            break;
        }
        let s = r.start.max(seg.start) - seg.start;
        let e = r.end.min(seg.end) - seg.start;
        if s < e {
            out.push((s..e, fg(pal.color(*kind))));
        }
    }
    out
}

/// 将整行缓存的语义 Token 按软换行分段 `seg` 裁剪平移，并套用当前明暗主题色板（供单测兼容调用）。
#[cfg(test)]
pub(in crate::preview) fn slice_tokens(
    tokens: &[(Range<usize>, TokenKind)],
    seg: Range<usize>,
    dark: bool,
) -> Vec<(Range<usize>, HighlightStyle)> {
    slice_tokens_with_palette(tokens, seg, crate::themes::syntax_palette(dark))
}

/// 对单行文本生成有序且互不重叠的语法前景色高亮区间（套用指定诗词词法色板）。
pub(in crate::preview) fn highlight_line_with_palette(
    lang: Lang,
    text: &str,
    palette: crate::themes::PoeticSyntaxPalette,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let (tokens, _) = lex_line(lang, text, LexState::Normal);
    slice_tokens_with_palette(&tokens, 0..text.len(), palette)
}

/// 对单行文本生成有序且互不重叠的语法前景色高亮区间（兼容单行调用）。
pub(in crate::preview) fn highlight_line(
    lang: Lang,
    text: &str,
    dark: bool,
) -> Vec<(Range<usize>, HighlightStyle)> {
    highlight_line_with_palette(lang, text, crate::themes::syntax_palette(dark))
}

/// 将语法前景色、多区间词级 diff 背景标记与文本选区背景叠加合并（背景优先级：`selection > diff_marks`）。
pub(super) fn merge_highlights(
    syntax: Vec<(Range<usize>, HighlightStyle)>,
    diff_marks: &[(Range<usize>, Hsla)],
    selection_mark: Option<(Range<usize>, Hsla)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    merge_highlights_with_search(syntax, diff_marks, &[], selection_mark)
}

/// 将语法前景色、多区间词级 diff 背景、页内搜索命中背景与文本选区背景叠加合并
///（背景优先级：`selection > search > diff_marks`）。
pub(super) fn merge_highlights_with_search(
    syntax: Vec<(Range<usize>, HighlightStyle)>,
    diff_marks: &[(Range<usize>, Hsla)],
    search_marks: &[(Range<usize>, Hsla)],
    selection_mark: Option<(Range<usize>, Hsla)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let selection_mark = selection_mark.filter(|(r, _)| r.start < r.end);
    let has_diff = diff_marks.iter().any(|(r, _)| r.start < r.end);
    if !has_diff && selection_mark.is_none() && search_marks.is_empty() {
        return syntax;
    }
    if syntax.is_empty()
        && !has_diff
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
    let mut points =
        Vec::with_capacity(syntax.len() * 2 + diff_marks.len() * 2 + search_marks.len() * 2 + 2);
    for (r, _) in diff_marks {
        if r.start < r.end {
            points.push(r.start);
            points.push(r.end);
        }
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
        let diff_bg = diff_marks
            .iter()
            .find(|(r, _)| r.start <= a && r.end >= b)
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

#[cfg(test)]
mod tests {
    use super::*;
    use gitspace_domain::review::Comparison;

    fn extract<'a>(
        text: &'a str,
        tokens: &[(Range<usize>, TokenKind)],
    ) -> Vec<(&'a str, TokenKind)> {
        tokens.iter().map(|(r, k)| (&text[r.clone()], *k)).collect()
    }

    #[::core::prelude::v1::test]
    fn rust_lifetimes_and_char_literals_are_distinguished() {
        let line = "fn f<'a, 'static>(x: &'a str) -> char { let c = '中'; '\\n' }";
        let (toks, state) = lex_line(Lang::Rust, line, LexState::Normal);
        assert_eq!(state, LexState::Normal);
        let pairs = extract(line, &toks);
        assert!(pairs.contains(&("fn", TokenKind::Keyword)));
        assert!(pairs.contains(&("'a", TokenKind::Attr)));
        assert!(pairs.contains(&("'static", TokenKind::Attr)));
        assert!(pairs.contains(&("'中'", TokenKind::String)));
        assert!(pairs.contains(&("'\\n'", TokenKind::String)));
        assert!(pairs.contains(&("let", TokenKind::Keyword)));
    }

    #[::core::prelude::v1::test]
    fn rust_nested_and_inline_block_comments_continue_lexing() {
        let line = "/* outer /* inner */ still */ let x = 1;";
        let (toks, state) = lex_line(Lang::Rust, line, LexState::Normal);
        assert_eq!(state, LexState::Normal);
        let pairs = extract(line, &toks);
        assert_eq!(
            pairs[0],
            ("/* outer /* inner */ still */", TokenKind::Comment)
        );
        assert!(pairs.contains(&("let", TokenKind::Keyword)));
        assert!(pairs.contains(&("1", TokenKind::Number)));
    }

    #[::core::prelude::v1::test]
    fn rust_raw_strings_and_attributes_span_correctly() {
        let attr_line = "#[derive(Debug, Clone)]";
        let (toks, _) = lex_line(Lang::Rust, attr_line, LexState::Normal);
        assert_eq!(
            extract(attr_line, &toks),
            vec![(attr_line, TokenKind::Attr)]
        );

        let l1 = "let s = r#\"line1";
        let (t1, st1) = lex_line(Lang::Rust, l1, LexState::Normal);
        assert_eq!(st1, LexState::RustRawString { hashes: 1 });
        assert!(extract(l1, &t1).contains(&("r#\"line1", TokenKind::String)));
        let l2 = "line2\"#; let n = 42;";
        let (t2, st2) = lex_line(Lang::Rust, l2, st1);
        assert_eq!(st2, LexState::Normal);
        let pairs2 = extract(l2, &t2);
        assert_eq!(pairs2[0], ("line2\"#", TokenKind::String));
        assert!(pairs2.contains(&("let", TokenKind::Keyword)));
        assert!(pairs2.contains(&("42", TokenKind::Number)));
    }

    #[::core::prelude::v1::test]
    fn python_triple_quotes_and_yaml_comment_have_no_overlap() {
        let (t1, st1) = lex_line(Lang::Python, "doc = \"\"\"hello", LexState::Normal);
        assert_eq!(
            st1,
            LexState::MultiString {
                delim: b'"',
                triple: true
            }
        );
        assert!(t1.iter().any(|(_, k)| *k == TokenKind::String));
        let (t2, st2) = lex_line(Lang::Python, "world\"\"\" # tail", st1);
        assert_eq!(st2, LexState::Normal);
        assert_eq!(t2.len(), 2);
        assert_eq!(t2[0].1, TokenKind::String);
        assert_eq!(t2[1].1, TokenKind::Comment);

        let yml = "name: \"alpha\" # note";
        let (yt, _) = lex_line(Lang::Yaml, yml, LexState::Normal);
        for pair in yt.windows(2) {
            assert!(
                pair[0].0.end <= pair[1].0.start,
                "overlapping yaml tokens: {yt:?}"
            );
        }
        assert_eq!(
            extract(yml, &yt),
            vec![
                ("name", TokenKind::Attr),
                ("\"alpha\"", TokenKind::String),
                ("# note", TokenKind::Comment),
            ]
        );
    }

    #[::core::prelude::v1::test]
    fn lex_comparison_isolates_old_unclosed_comment_from_new_side() {
        let old = b"/* unclosed\nlet a = 1;\n";
        let new = b"let a = 1;\n";
        let cmp = Comparison::text(old, new);
        assert!(cmp.is_some());
        if let Some(cmp) = cmp {
            let toks = lex_comparison(Lang::Rust, &cmp);
            assert_eq!(toks.len(), cmp.0.len());
            let ctx_idx = cmp.0.iter().position(|l| l.sign() == ' ');
            assert!(ctx_idx.is_some());
            if let Some(i) = ctx_idx {
                assert!(toks[i].iter().any(|(_, k)| *k == TokenKind::Keyword));
                assert!(!toks[i].iter().all(|(_, k)| *k == TokenKind::Comment));
            }
        }
    }

    #[::core::prelude::v1::test]
    fn slice_tokens_clips_across_soft_wrap_segments() {
        let tokens = vec![(0..10, TokenKind::String), (11..14, TokenKind::Keyword)];
        let seg = slice_tokens(&tokens, 4..13, true);
        assert_eq!(seg.len(), 2);
        assert_eq!(seg[0].0, 0..6);
        assert_eq!(seg[1].0, 7..9);
    }

    /// 压力测试：5 种语言（Rust/TypeScript/Python/YAML/Shell）各 1,000 行共 5,000 行词法高亮与零重叠校验。
    #[::core::prelude::v1::test]
    fn multi_language_5000_lines_lexing_stress() {
        let cases = [
            (
                Lang::Rust,
                "pub fn compute(n: usize) -> &'static str { /* 注释 */ let x = n + 1; \"ok\" }",
            ),
            (
                Lang::JsTs,
                "export async function fetchData(id: string): Promise<number> { // note\n return id.length; }",
            ),
            (
                Lang::Python,
                "def process_items(items: list[str]) -> int: # 注释\n    return len([x for x in items if x != \"\"])",
            ),
            (
                Lang::Yaml,
                "service_name: \"gitspace-demo\" # 配置项\nretries: 3",
            ),
            (
                Lang::Shell,
                "if [ -n \"$HOME\" ]; then echo \"hello 中文\"; fi # end",
            ),
        ];
        let t0 = std::time::Instant::now();
        let mut total_lines = 0usize;
        let mut total_tokens = 0usize;
        for (lang, sample) in cases {
            let lines: Vec<String> = (0..1_000).map(|i| format!("{sample} // {i}")).collect();
            let toks = lex_lines(lang, &lines);
            assert_eq!(toks.len(), 1_000);
            for (line, row) in lines.iter().zip(&toks) {
                let mut prev_end = 0usize;
                for (range, _) in row {
                    assert!(range.start >= prev_end, "词法区间重叠: {lang:?} {row:?}");
                    assert!(range.end <= line.len(), "词法区间越界: {lang:?}");
                    prev_end = range.end;
                    total_tokens += 1;
                }
            }
            total_lines += lines.len();
        }
        eprintln!(
            "[STRESS][desktop::syntax] lines={total_lines} tokens={total_tokens} elapsed={:?}",
            t0.elapsed()
        );
    }
}
