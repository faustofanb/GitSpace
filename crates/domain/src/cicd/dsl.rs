//! 通用 CI/CD 轻量纯文本参数与键值解析器（零 I/O、零 GPUI 依赖）。

use std::collections::BTreeMap;

/// 轻量拆分命令行参数（支持单引号与双引号）。
pub fn split_argv(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in raw.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(ch),
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// 解析多行 `KEY=VALUE` 文本为有序键值表（忽略空行与无效键）。
pub fn parse_kv(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        if let Some((k, v)) = line.trim().split_once('=') {
            let key = k.trim();
            if !key.is_empty() {
                map.insert(key.to_owned(), v.trim().to_owned());
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_argv_and_parse_kv_round_trip() {
        assert_eq!(
            split_argv("cargo build --features \"a b\" 'c d'"),
            vec!["cargo", "build", "--features", "a b", "c d"]
        );
        assert!(split_argv("   \t  ").is_empty());
        let kv = parse_kv("FOO=bar\n  BAZ = qux=1 \nno_eq_line\n=skip\n");
        assert_eq!(kv.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(kv.get("BAZ").map(String::as_str), Some("qux=1"));
        assert_eq!(kv.len(), 2);
    }
}
