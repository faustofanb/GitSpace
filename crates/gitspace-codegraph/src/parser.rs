//! Fast, resilient multi-language symbol & edge extractor for GitSpace CodeGraph.
//!
//! Tuned for multi-repo full-stack projects (Java/Spring/MyBatis, Vue/TS/JS/UniApp,
//! SQL/Flyway, Rust, Python) while staying lightweight and tolerant of in-progress edits.

use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Java,
    TypeScript,
    JavaScript,
    Vue,
    Sql,
    Xml,
    Rust,
    Python,
    Markdown,
    Config,
}

impl Language {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Java => "java",
            Self::TypeScript => "typescript",
            Self::JavaScript => "javascript",
            Self::Vue => "vue",
            Self::Sql => "sql",
            Self::Xml => "xml",
            Self::Rust => "rust",
            Self::Python => "python",
            Self::Markdown => "markdown",
            Self::Config => "config",
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "java" => Some(Self::Java),
            "ts" | "tsx" | "mts" | "cts" => Some(Self::TypeScript),
            "js" | "jsx" | "mjs" | "cjs" => Some(Self::JavaScript),
            "vue" => Some(Self::Vue),
            "sql" => Some(Self::Sql),
            "xml" => {
                // Only index MyBatis / Spring / Maven relevant XMLs, skip huge boilerplate if needed
                let s = path.to_string_lossy().to_ascii_lowercase();
                if s.contains("mapper") || s.contains("mybatis") || s.ends_with("pom.xml") {
                    Some(Self::Xml)
                } else {
                    None
                }
            }
            "rs" => Some(Self::Rust),
            "py" => Some(Self::Python),
            "md" => Some(Self::Markdown),
            "yml" | "yaml" | "toml" | "properties" => Some(Self::Config),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedSymbol {
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
    pub route_path: Option<String>,
    pub doc: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedEdge {
    pub src_symbol: String,
    pub dst_name: String,
    pub kind: String,
    pub line: usize,
}

#[derive(Debug, Default)]
pub struct FileExtraction {
    pub line_count: usize,
    pub module_hint: String,
    pub symbols: Vec<ExtractedSymbol>,
    pub edges: Vec<ExtractedEdge>,
}

pub fn extract_file(rel_path: &str, language: Language, content: &str) -> FileExtraction {
    let lines: Vec<&str> = content.lines().collect();
    let line_count = lines.len();
    let module_hint = infer_module_hint(rel_path);
    let mut out = FileExtraction {
        line_count,
        module_hint,
        symbols: Vec::new(),
        edges: Vec::new(),
    };

    match language {
        Language::Java => extract_java(rel_path, &lines, &mut out),
        Language::TypeScript | Language::JavaScript => {
            extract_ts_js(rel_path, &lines, 0, &mut out)
        }
        Language::Vue => extract_vue(rel_path, &lines, &mut out),
        Language::Sql => extract_sql(rel_path, &lines, &mut out),
        Language::Xml => extract_xml(rel_path, &lines, &mut out),
        Language::Rust => extract_rust(rel_path, &lines, &mut out),
        Language::Python => extract_python(rel_path, &lines, &mut out),
        Language::Markdown => extract_markdown(rel_path, &lines, &mut out),
        Language::Config => {}
    }

    out
}

fn infer_module_hint(rel_path: &str) -> String {
    let parts: Vec<&str> = rel_path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() >= 2 {
        if parts[0] == "src" || parts[0] == "apps" || parts[0] == "packages" || parts[0] == "crates" {
            return format!("{}/{}", parts[0], parts[1]);
        }
        return parts[0].to_string();
    }
    parts.first().copied().unwrap_or("root").to_string()
}

fn normalize_route(base: &str, sub: &str) -> String {
    let b = base.trim().trim_matches('"').trim_matches('\'');
    let s = sub.trim().trim_matches('"').trim_matches('\'');
    let combined = match (b.is_empty(), s.is_empty()) {
        (true, true) => String::new(),
        (false, true) => b.to_string(),
        (true, false) => s.to_string(),
        (false, false) => format!("{}/{}", b.trim_end_matches('/'), s.trim_start_matches('/')),
    };
    if combined.is_empty() {
        String::new()
    } else if combined.starts_with('/') {
        combined.replace("//", "/")
    } else {
        format!("/{}", combined.replace("//", "/"))
    }
}

fn extract_quoted_route(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let q = bytes[i];
        if q == b'"' || q == b'\'' || q == b'`' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && bytes[j] != q {
                if bytes[j] == b'\\' {
                    j += 1;
                }
                j += 1;
            }
            if j < bytes.len() {
                let candidate = &line[start..j];
                if !candidate.is_empty() && candidate.len() <= 160 {
                    return Some(candidate.to_string());
                }
            }
            i = j + 1;
        } else {
            i += 1;
        }
    }
    None
}

fn find_brace_block_end(lines: &[&str], start_idx: usize, max_span: usize) -> usize {
    let mut depth: i32 = 0;
    let mut saw_open = false;
    let limit = (start_idx + max_span).min(lines.len());
    for (idx, line) in lines.iter().enumerate().take(limit).skip(start_idx) {
        let mut in_str: Option<u8> = None;
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = in_str {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    in_str = None;
                }
            } else {
                if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    break;
                }
                if b == b'"' || b == b'\'' || b == b'`' {
                    in_str = Some(b);
                } else if b == b'{' {
                    depth += 1;
                    saw_open = true;
                } else if b == b'}' {
                    depth -= 1;
                    if saw_open && depth <= 0 {
                        return idx + 1;
                    }
                } else if b == b';' && !saw_open {
                    return idx + 1;
                }
            }
            i += 1;
        }
    }
    (start_idx + 1).min(lines.len())
}

fn collect_doc_comment(lines: &[&str], idx: usize) -> Option<String> {
    if idx == 0 {
        return None;
    }
    let mut doc_lines = Vec::new();
    let mut i = idx;
    let mut scanned = 0;
    while i > 0 && scanned < 8 {
        i -= 1;
        let t = lines[i].trim();
        if t.is_empty() || t.starts_with('@') || t.starts_with("#[") {
            scanned += 1;
            continue;
        }
        if t.starts_with("//") || t.starts_with('*') || t.starts_with("/**") || t.starts_with("*/") || t.starts_with('#') {
            let clean = t
                .trim_start_matches("/**")
                .trim_start_matches("*/")
                .trim_start_matches("///")
                .trim_start_matches("//")
                .trim_start_matches('*')
                .trim_start_matches('#')
                .trim();
            if !clean.is_empty() && !clean.starts_with('@') {
                doc_lines.push(clean.to_string());
            }
            scanned += 1;
        } else {
            break;
        }
    }
    if doc_lines.is_empty() {
        return None;
    }
    doc_lines.reverse();
    let joined = doc_lines.join(" ");
    Some(joined.chars().take(180).collect())
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn first_ident_after(s: &str, keyword: &str) -> Option<String> {
    let pos = s.find(keyword)?;
    let rest = &s[pos + keyword.len()..];
    // Ensure keyword boundary
    if pos > 0 {
        let prev = s[..pos].chars().next_back()?;
        if is_ident_char(prev) {
            return None;
        }
    }
    let rest = rest.trim_start();
    let ident: String = rest.chars().take_while(|&c| is_ident_char(c)).collect();
    if ident.is_empty() {
        None
    } else {
        Some(ident)
    }
}

fn extract_call_targets(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '(' && i > 0 {
            let mut end = i;
            while end > 0 && chars[end - 1].is_whitespace() {
                end -= 1;
            }
            let mut start = end;
            while start > 0 && is_ident_char(chars[start - 1]) {
                start -= 1;
            }
            if start < end {
                let name: String = chars[start..end].iter().collect();
                if name.len() >= 3 && !is_keyword(&name) {
                    out.push(name);
                }
            }
        }
        i += 1;
    }
    out
}

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "if" | "for"
            | "while"
            | "switch"
            | "catch"
            | "return"
            | "new"
            | "super"
            | "this"
            | "synchronized"
            | "assert"
            | "match"
            | "Some"
            | "None"
            | "Ok"
            | "Err"
            | "Vec"
            | "String"
            | "println"
            | "format"
            | "log"
            | "info"
            | "warn"
            | "debug"
            | "error"
            | "equals"
            | "toString"
            | "valueOf"
            | "get"
            | "set"
            | "add"
            | "put"
            | "map"
            | "filter"
            | "collect"
            | "stream"
            | "isEmpty"
            | "size"
            | "length"
            | "push"
            | "trim"
            | "split"
            | "join"
            | "then"
            | "console"
            | "ref"
            | "computed"
            | "watch"
            | "reactive"
            | "defineProps"
            | "defineEmits"
            | "onMounted"
    )
}

fn extract_java(rel_path: &str, lines: &[&str], out: &mut FileExtraction) {
    let mut package_name = String::new();
    let mut current_class: Option<String> = None;
    let mut class_route = String::new();
    let mut pending_route: Option<String> = None;
    let mut current_method: Option<String> = None;
    let mut current_method_end: usize = 0;

    for (idx, raw) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let t = raw.trim();
        if t.is_empty() || t.starts_with("//") || t.starts_with('*') || t.starts_with("/*") {
            continue;
        }
        if line_no > current_method_end {
            current_method = None;
        }

        if let Some(rest) = t.strip_prefix("package ") {
            package_name = rest.trim_end_matches(';').trim().to_string();
            continue;
        }
        if let Some(rest) = t.strip_prefix("import ") {
            let imp = rest
                .trim_start_matches("static ")
                .trim_end_matches(';')
                .trim();
            if let Some(last) = imp.rsplit('.').next() {
                if last != "*" && !last.is_empty() {
                    out.edges.push(ExtractedEdge {
                        src_symbol: current_class
                            .clone()
                            .unwrap_or_else(|| rel_path.to_string()),
                        dst_name: last.to_string(),
                        kind: "imports".to_string(),
                        line: line_no,
                    });
                }
            }
            continue;
        }

        // Spring REST mappings
        if t.starts_with("@RequestMapping")
            || t.starts_with("@GetMapping")
            || t.starts_with("@PostMapping")
            || t.starts_with("@PutMapping")
            || t.starts_with("@DeleteMapping")
            || t.starts_with("@PatchMapping")
        {
            let route = extract_quoted_route(t).unwrap_or_default();
            if current_class.is_none() {
                class_route = route;
            } else {
                pending_route = Some(route);
            }
            continue;
        }

        // Type declarations
        for (kw, kind) in [
            ("class ", "class"),
            ("interface ", "interface"),
            ("enum ", "enum"),
            ("record ", "class"),
        ] {
            if !t.starts_with("return ") && !t.contains(".class") {
                if let Some(name) = first_ident_after(t, kw) {
                    if name.chars().next().is_some_and(|c| c.is_uppercase()) {
                        let end_line = find_brace_block_end(lines, idx, 800);
                        let qname = if package_name.is_empty() {
                            name.clone()
                        } else {
                            format!("{package_name}.{name}")
                        };
                        let sym_kind = if name.ends_with("Controller") {
                            "controller"
                        } else if name.ends_with("Service") || name.ends_with("ServiceImpl") {
                            "service"
                        } else if name.ends_with("Mapper") || name.ends_with("Dao") {
                            "mapper"
                        } else {
                            kind
                        };
                        out.symbols.push(ExtractedSymbol {
                            name: name.clone(),
                            qualified_name: qname,
                            kind: sym_kind.to_string(),
                            start_line: line_no,
                            end_line,
                            signature: t.chars().take(160).collect(),
                            route_path: (!class_route.is_empty()).then(|| normalize_route(&class_route, "")),
                            doc: collect_doc_comment(lines, idx),
                        });
                        if let Some(parent) = first_ident_after(t, "extends ") {
                            out.edges.push(ExtractedEdge {
                                src_symbol: name.clone(),
                                dst_name: parent,
                                kind: "extends".to_string(),
                                line: line_no,
                            });
                        }
                        if let Some(pos) = t.find("implements ") {
                            let rest = &t[pos + "implements ".len()..];
                            let list = rest.split('{').next().unwrap_or("");
                            for iface in list.split(',') {
                                let clean: String = iface
                                    .trim()
                                    .chars()
                                    .take_while(|&c| is_ident_char(c))
                                    .collect();
                                if !clean.is_empty() {
                                    out.edges.push(ExtractedEdge {
                                        src_symbol: name.clone(),
                                        dst_name: clean,
                                        kind: "implements".to_string(),
                                        line: line_no,
                                    });
                                }
                            }
                        }
                        current_class = Some(name);
                        break;
                    }
                }
            }
        }

        // Method declarations inside a class/interface
        if let Some(ref cls) = current_class {
            if let Some(method_name) = parse_java_method_name(t) {
                let end_line = find_brace_block_end(lines, idx, 260);
                let full_route = pending_route
                    .take()
                    .map(|sub| normalize_route(&class_route, &sub))
                    .filter(|r| !r.is_empty());
                let kind = if full_route.is_some() {
                    "endpoint"
                } else {
                    "method"
                };
                let qname = format!("{cls}.{method_name}");
                out.symbols.push(ExtractedSymbol {
                    name: method_name.clone(),
                    qualified_name: qname.clone(),
                    kind: kind.to_string(),
                    start_line: line_no,
                    end_line,
                    signature: t.chars().take(160).collect(),
                    route_path: full_route,
                    doc: collect_doc_comment(lines, idx),
                });
                current_method = Some(qname);
                current_method_end = end_line;
                continue;
            }
        }

        // Calls & SQL table hints inside methods
        if let Some(ref caller) = current_method {
            for target in extract_call_targets(t) {
                if target.len() >= 4 {
                    out.edges.push(ExtractedEdge {
                        src_symbol: caller.clone(),
                        dst_name: target,
                        kind: "calls".to_string(),
                        line: line_no,
                    });
                }
            }
        }
        if t.contains("@TableName(") {
            if let Some(tbl) = extract_quoted_route(t) {
                out.edges.push(ExtractedEdge {
                    src_symbol: current_class
                        .clone()
                        .unwrap_or_else(|| rel_path.to_string()),
                    dst_name: tbl.to_ascii_lowercase(),
                    kind: "sql_table".to_string(),
                    line: line_no,
                });
            }
        }
    }
}

fn parse_java_method_name(t: &str) -> Option<String> {
    if t.starts_with('@')
        || t.starts_with("if ")
        || t.starts_with("if(")
        || t.starts_with("for ")
        || t.starts_with("for(")
        || t.starts_with("while ")
        || t.starts_with("while(")
        || t.starts_with("switch ")
        || t.starts_with("catch ")
        || t.starts_with("return ")
        || t.contains(" class ")
        || t.contains(" interface ")
        || t.contains(" enum ")
        || t.contains(" new ")
        || t.contains('=')
    {
        return None;
    }
    let has_mod = t.starts_with("public ")
        || t.starts_with("protected ")
        || t.starts_with("private ")
        || t.starts_with("default ")
        || t.starts_with("static ")
        || t.ends_with(");");
    if !has_mod {
        return None;
    }
    let paren = t.find('(')?;
    let before = t[..paren].trim_end();
    let name: String = before
        .chars()
        .rev()
        .take_while(|&c| is_ident_char(c))
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    if name.len() < 2 || is_keyword(&name) {
        return None;
    }
    // Must have a return type or modifier token before the name
    let prefix = before[..before.len() - name.len()].trim();
    if prefix.is_empty() {
        return None;
    }
    Some(name)
}

fn extract_vue(rel_path: &str, lines: &[&str], out: &mut FileExtraction) {
    let stem = Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("VueComponent")
        .to_string();
    out.symbols.push(ExtractedSymbol {
        name: stem.clone(),
        qualified_name: rel_path.to_string(),
        kind: "component".to_string(),
        start_line: 1,
        end_line: lines.len().max(1),
        signature: format!("<vue component {stem}>"),
        route_path: None,
        doc: None,
    });

    let mut script_start: Option<usize> = None;
    for (idx, raw) in lines.iter().enumerate() {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.starts_with("<script") {
            script_start = Some(idx + 1);
        } else if lower.starts_with("</script") {
            if let Some(start) = script_start.take() {
                if start < idx {
                    extract_ts_js(rel_path, &lines[start..idx], start, out);
                }
            }
        }
    }
}

fn extract_ts_js(rel_path: &str, lines: &[&str], line_offset: usize, out: &mut FileExtraction) {
    let file_stem = Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_path)
        .to_string();
    let mut current_fn: Option<String> = None;
    let mut current_fn_end: usize = 0;
    let mut local_consts: std::collections::HashMap<String, String> = std::collections::HashMap::new();

    for (idx, raw) in lines.iter().enumerate() {
        let line_no = line_offset + idx + 1;
        let t = raw.trim();
        if t.is_empty() || t.starts_with("//") || t.starts_with('*') || t.starts_with("/*") {
            continue;
        }
        if line_no > current_fn_end {
            current_fn = None;
        }

        // Track simple module-level string constants like `const MODULAR = 'wms/stocktakingTask';`
        if (t.starts_with("const ") || t.starts_with("export const ")) && t.contains('=') {
            if let Some((lhs, rhs)) = t.split_once('=') {
                if let Some(cname) = lhs.split_whitespace().last() {
                    let cname = cname.trim_end_matches(':');
                    if !cname.is_empty() && cname.chars().all(is_ident_char) {
                        if let Some(val) = extract_quoted_route(rhs) {
                            if !val.contains("${") && val.len() <= 120 {
                                local_consts.insert(cname.to_string(), val);
                            }
                        }
                    }
                }
            }
        }

        // ES imports
        if t.starts_with("import ") && t.contains(" from ") {
            if let Some(target) = extract_quoted_route(t.split(" from ").nth(1).unwrap_or("")) {
                let leaf = target.rsplit('/').next().unwrap_or(&target);
                let clean = leaf
                    .trim_end_matches(".ts")
                    .trim_end_matches(".js")
                    .trim_end_matches(".vue");
                if !clean.is_empty() {
                    out.edges.push(ExtractedEdge {
                        src_symbol: file_stem.clone(),
                        dst_name: clean.to_string(),
                        kind: "imports".to_string(),
                        line: line_no,
                    });
                }
            }
            continue;
        }

        // Exported / top-level functions, classes, interfaces, types, const arrow functions
        if let Some((kind, name)) = parse_ts_declaration(t) {
            let end_line = line_offset + find_brace_block_end(lines, idx, 220);
            let qname = format!("{file_stem}.{name}");
            out.symbols.push(ExtractedSymbol {
                name: name.clone(),
                qualified_name: qname.clone(),
                kind: kind.to_string(),
                start_line: line_no,
                end_line,
                signature: t.chars().take(160).collect(),
                route_path: None,
                doc: collect_doc_comment(lines, idx),
            });
            if kind == "function" || kind == "store" {
                current_fn = Some(qname);
                current_fn_end = end_line;
            }
        }

        // Detect frontend REST API URLs (quoted strings OR Vben/IFC template literals like `${ServicePrefixEnum.MES}/${MODULAR}/audit`)
        if t.contains("url:")
            || t.contains("url :")
            || t.contains("request.")
            || t.contains("defHttp.")
            || t.contains("axios.")
            || t.contains("http.")
            || t.contains("uni.request")
        {
            if let Some(resolved) = extract_ts_api_url(t, &local_consts) {
                let src = current_fn.clone().unwrap_or_else(|| file_stem.clone());
                out.edges.push(ExtractedEdge {
                    src_symbol: src,
                    dst_name: resolved,
                    kind: "api_call".to_string(),
                    line: line_no,
                });
            }
        }

        if let Some(ref caller) = current_fn {
            for target in extract_call_targets(t) {
                if target.len() >= 4 {
                    out.edges.push(ExtractedEdge {
                        src_symbol: caller.clone(),
                        dst_name: target,
                        kind: "calls".to_string(),
                        line: line_no,
                    });
                }
            }
        }
    }
}

fn extract_ts_api_url(
    line: &str,
    local_consts: &std::collections::HashMap<String, String>,
) -> Option<String> {
    let raw = extract_quoted_route(line)?;
    let mut expanded = raw;
    for (k, v) in local_consts {
        let needle = format!("${{{k}}}");
        if expanded.contains(&needle) {
            expanded = expanded.replace(&needle, v);
        }
    }
    // Strip leading gateway prefix placeholders like `${ServicePrefixEnum.MES}` or `${API_PREFIX}`
    while let Some(start) = expanded.find("${") {
        let Some(end_rel) = expanded[start + 2..].find('}') else {
            break;
        };
        let expr = &expanded[start + 2..start + 2 + end_rel];
        let replacement = if expr.contains("ServicePrefix") || expr.contains("PREFIX") || expr.contains("Prefix") {
            ""
        } else {
            "{param}"
        };
        expanded.replace_range(start..start + 2 + end_rel + 1, replacement);
    }
    let clean = expanded.split('?').next().unwrap_or(&expanded).trim();
    if clean.len() < 3 || clean.starts_with("http://") || clean.starts_with("https://") || clean.starts_with("//") {
        return None;
    }
    if !clean.starts_with('/') && !clean.contains('/') {
        return None;
    }
    let norm = normalize_route("", clean);
    (norm.len() >= 3 && norm != "/").then_some(norm)
}

fn parse_ts_declaration(t: &str) -> Option<(&'static str, String)> {
    let stripped = t
        .strip_prefix("export default ")
        .or_else(|| t.strip_prefix("export "))
        .unwrap_or(t)
        .trim_start();
    let stripped = stripped.strip_prefix("async ").unwrap_or(stripped);
    if let Some(name) = first_ident_after(stripped, "function ") {
        return Some(("function", name));
    }
    if let Some(name) = first_ident_after(stripped, "class ") {
        return Some(("class", name));
    }
    if let Some(name) = first_ident_after(stripped, "interface ") {
        return Some(("interface", name));
    }
    if let Some(name) = first_ident_after(stripped, "type ") {
        return Some(("type", name));
    }
    if (t.starts_with("export const ") || t.starts_with("const "))
        && (t.contains("=>") || t.contains("defineStore("))
    {
        if let Some(name) = first_ident_after(stripped, "const ") {
            let kind = if t.contains("defineStore(") {
                "store"
            } else {
                "function"
            };
            return Some((kind, name));
        }
    }
    None
}

fn extract_sql(rel_path: &str, lines: &[&str], out: &mut FileExtraction) {
    let file_stem = Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_path)
        .to_string();
    for (idx, raw) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let t = raw.trim();
        let upper = t.to_ascii_uppercase();
        if upper.starts_with("CREATE TABLE") || upper.starts_with("ALTER TABLE") {
            let tokens: Vec<&str> = t.split_whitespace().collect();
            for w in tokens.iter().skip(2) {
                let u = w.to_ascii_uppercase();
                if matches!(u.as_str(), "IF" | "NOT" | "EXISTS" | "ONLY") {
                    continue;
                }
                let tbl = w
                    .trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '.')
                    .rsplit('.')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if tbl.len() >= 2 {
                    let kind = if upper.starts_with("CREATE") {
                        "table"
                    } else {
                        "table_alter"
                    };
                    out.symbols.push(ExtractedSymbol {
                        name: tbl.clone(),
                        qualified_name: format!("sql.{tbl}"),
                        kind: kind.to_string(),
                        start_line: line_no,
                        end_line: (line_no + 25).min(lines.len()),
                        signature: t.chars().take(160).collect(),
                        route_path: None,
                        doc: Some(format!("SQL migration: {file_stem}")),
                    });
                    out.edges.push(ExtractedEdge {
                        src_symbol: file_stem.clone(),
                        dst_name: tbl,
                        kind: "sql_table".to_string(),
                        line: line_no,
                    });
                    break;
                }
            }
        }
    }
}

fn extract_xml(rel_path: &str, lines: &[&str], out: &mut FileExtraction) {
    let mut namespace = Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_path)
        .to_string();
    let mut current_stmt: Option<String> = None;

    for (idx, raw) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let t = raw.trim();
        if t.contains("<mapper") && t.contains("namespace=") {
            if let Some(ns) = extract_xml_attr(t, "namespace") {
                namespace = ns.rsplit('.').next().unwrap_or(&ns).to_string();
                out.edges.push(ExtractedEdge {
                    src_symbol: rel_path.to_string(),
                    dst_name: namespace.clone(),
                    kind: "mybatis_mapper".to_string(),
                    line: line_no,
                });
            }
        }
        for tag in ["<select ", "<insert ", "<update ", "<delete "] {
            if t.starts_with(tag) {
                if let Some(id) = extract_xml_attr(t, "id") {
                    let end_tag = format!("</{}", &tag[1..tag.len() - 1]);
                    let end_line = lines
                        .iter()
                        .enumerate()
                        .skip(idx)
                        .take(200)
                        .find(|(_, l)| l.contains(&end_tag))
                        .map(|(i, _)| i + 1)
                        .unwrap_or(line_no);
                    let qname = format!("{namespace}.{id}");
                    out.symbols.push(ExtractedSymbol {
                        name: id.clone(),
                        qualified_name: qname.clone(),
                        kind: "mapper_query".to_string(),
                        start_line: line_no,
                        end_line,
                        signature: t.chars().take(160).collect(),
                        route_path: None,
                        doc: None,
                    });
                    current_stmt = Some(qname);
                }
            }
        }
        if let Some(ref stmt) = current_stmt {
            for kw in ["FROM ", "JOIN ", "INTO ", "UPDATE ", "from ", "join ", "into ", "update "] {
                if let Some(pos) = t.find(kw) {
                    let rest = t[pos + kw.len()..].trim_start();
                    let tbl: String = rest
                        .chars()
                        .take_while(|&c| c.is_alphanumeric() || c == '_')
                        .collect();
                    if tbl.len() >= 3 && tbl.contains('_') {
                        out.edges.push(ExtractedEdge {
                            src_symbol: stmt.clone(),
                            dst_name: tbl.to_ascii_lowercase(),
                            kind: "sql_table".to_string(),
                            line: line_no,
                        });
                    }
                }
            }
            if t.contains("</select>")
                || t.contains("</insert>")
                || t.contains("</update>")
                || t.contains("</delete>")
            {
                current_stmt = None;
            }
        }
    }
}

fn extract_xml_attr(line: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let pos = line.find(&needle)?;
    let rest = &line[pos + needle.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn extract_rust(rel_path: &str, lines: &[&str], out: &mut FileExtraction) {
    let stem = Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_path)
        .to_string();
    let mut current_fn: Option<String> = None;
    let mut current_fn_end = 0usize;

    for (idx, raw) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let t = raw.trim();
        if t.is_empty() || t.starts_with("//") {
            continue;
        }
        if line_no > current_fn_end {
            current_fn = None;
        }
        if t.starts_with("use ") {
            if let Some(leaf) = t
                .trim_end_matches(';')
                .rsplit("::")
                .next()
                .map(|s| s.trim_matches(|c: char| !is_ident_char(c)))
            {
                if leaf.len() >= 3 {
                    out.edges.push(ExtractedEdge {
                        src_symbol: stem.clone(),
                        dst_name: leaf.to_string(),
                        kind: "imports".to_string(),
                        line: line_no,
                    });
                }
            }
            continue;
        }
        for (kw, kind) in [
            ("fn ", "function"),
            ("struct ", "struct"),
            ("enum ", "enum"),
            ("trait ", "trait"),
        ] {
            if let Some(name) = first_ident_after(t, kw) {
                let end_line = find_brace_block_end(lines, idx, 260);
                let qname = format!("{stem}::{name}");
                out.symbols.push(ExtractedSymbol {
                    name,
                    qualified_name: qname.clone(),
                    kind: kind.to_string(),
                    start_line: line_no,
                    end_line,
                    signature: t.chars().take(160).collect(),
                    route_path: None,
                    doc: collect_doc_comment(lines, idx),
                });
                if kind == "function" {
                    current_fn = Some(qname);
                    current_fn_end = end_line;
                }
                break;
            }
        }
        if let Some(ref caller) = current_fn {
            for target in extract_call_targets(t) {
                if target.len() >= 4 {
                    out.edges.push(ExtractedEdge {
                        src_symbol: caller.clone(),
                        dst_name: target,
                        kind: "calls".to_string(),
                        line: line_no,
                    });
                }
            }
        }
    }
}

fn extract_python(rel_path: &str, lines: &[&str], out: &mut FileExtraction) {
    let stem = Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_path)
        .to_string();
    for (idx, raw) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let t = raw.trim();
        for (kw, kind) in [("def ", "function"), ("class ", "class")] {
            if t.starts_with(kw) || t.starts_with(&format!("async {kw}")) {
                if let Some(name) = first_ident_after(t, kw) {
                    out.symbols.push(ExtractedSymbol {
                        name: name.clone(),
                        qualified_name: format!("{stem}.{name}"),
                        kind: kind.to_string(),
                        start_line: line_no,
                        end_line: (line_no + 40).min(lines.len()),
                        signature: t.chars().take(160).collect(),
                        route_path: None,
                        doc: collect_doc_comment(lines, idx),
                    });
                }
            }
        }
    }
}

fn extract_markdown(rel_path: &str, lines: &[&str], out: &mut FileExtraction) {
    for (idx, raw) in lines.iter().enumerate() {
        let t = raw.trim();
        if t.starts_with("# ") || t.starts_with("## ") {
            let title = t.trim_start_matches('#').trim();
            if !title.is_empty() {
                out.symbols.push(ExtractedSymbol {
                    name: title.chars().take(80).collect(),
                    qualified_name: format!("{rel_path}#{title}"),
                    kind: "doc_section".to_string(),
                    start_line: idx + 1,
                    end_line: (idx + 25).min(lines.len()),
                    signature: t.chars().take(120).collect(),
                    route_path: None,
                    doc: None,
                });
            }
        }
    }
}
