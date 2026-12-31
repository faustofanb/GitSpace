//! 共享图片识别、Git 对象落盘缓存与 macOS 安全 WebKit SVG 栅格化辅助模块。
//! 所有磁盘 I/O 与子进程调用均须在后台线程执行，严禁阻塞 GPUI 渲染线程。

use gitspace_application::policy::Fingerprint;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// 桌面端支持预览的图片扩展名（小写、无点）。
pub(in crate::preview) const PREVIEW_IMAGE_EXTS: &[&str] =
    &["png", "jpg", "jpeg", "webp", "gif", "bmp", "ico", "svg"];

/// 单张预览图片允许读取或缓存的最大字节数（16 MiB）。
pub(in crate::preview) const MAX_PREVIEW_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

/// 临时文件唯一序号计数器，避免同进程并发写同一缓存项冲突。
#[cfg(any(target_os = "macos", test))]
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
#[cfg(not(target_os = "macos"))]
static GIT_IMG_SEQ: AtomicU64 = AtomicU64::new(1);

/// 格式化图片字节大小为简短可读字符串（B / KB / MB）。
pub(in crate::preview) fn format_image_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// 判断路径扩展名是否属于受支持的预览图片格式。
pub(in crate::preview) fn is_preview_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| {
            let lower = ext.to_ascii_lowercase();
            PREVIEW_IMAGE_EXTS.contains(&lower.as_str())
        })
}

/// 判断路径是否为 SVG 矢量图（大小写无关）。
pub(in crate::preview) fn is_svg_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
}

/// 从 `<svg ...>` 起始标签提取属性值（支持单/双引号，大小写不敏感）。
fn find_svg_attr(tag: &str, name: &str) -> Option<String> {
    let lower_tag = tag.to_ascii_lowercase();
    let needle = name.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower_tag[pos..].find(&needle) {
        let start = pos + rel;
        let before_ok = start == 0
            || lower_tag
                .as_bytes()
                .get(start - 1)
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'<');
        let after_idx = start + needle.len();
        if before_ok && let Some(rest) = tag.get(after_idx..) {
            let trimmed = rest.trim_start();
            if let Some(after_eq) = trimmed.strip_prefix('=') {
                let val_start = after_eq.trim_start();
                let quote = val_start.chars().next()?;
                if quote == '"' || quote == '\'' {
                    let inner = &val_start[quote.len_utf8()..];
                    let end = inner.find(quote)?;
                    return Some(inner[..end].trim().to_owned());
                }
            }
        }
        pos = after_idx;
    }
    None
}

/// 解析单个 SVG 长度数值（剥离 `px`/`pt`，忽略 `%` 与非法值）。
fn parse_svg_len(raw: &str) -> Option<f64> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s.ends_with('%') {
        return None;
    }
    let num_str = s
        .strip_suffix("px")
        .or_else(|| s.strip_suffix("pt"))
        .unwrap_or(&s)
        .trim();
    let val = num_str.parse::<f64>().ok()?;
    (val.is_finite() && val > 0.0).then_some(val)
}

/// 解析 SVG 文档的逻辑展示尺寸（优先 `viewBox`，回退 `width`/`height`，默认 `960×640` 并保比例缩放）。
pub(in crate::preview) fn parse_svg_logical_size(svg_text: &str) -> (u32, u32) {
    let lower = svg_text.to_ascii_lowercase();
    let raw_dims = lower.find("<svg").and_then(|start| {
        let rest = &svg_text[start..];
        let tag_end = rest.find('>')?;
        let tag = &rest[..tag_end];
        if let Some(vb) = find_svg_attr(tag, "viewBox") {
            let nums: Vec<f64> = vb
                .split(|c: char| c.is_ascii_whitespace() || c == ',')
                .filter(|p| !p.is_empty())
                .filter_map(|p| p.parse::<f64>().ok())
                .collect();
            if nums.len() == 4
                && nums[2].is_finite()
                && nums[3].is_finite()
                && nums[2] > 0.0
                && nums[3] > 0.0
            {
                return Some((nums[2], nums[3]));
            }
        }
        let w = find_svg_attr(tag, "width").and_then(|v| parse_svg_len(&v))?;
        let h = find_svg_attr(tag, "height").and_then(|v| parse_svg_len(&v))?;
        Some((w, h))
    });
    let (mut w, mut h) = raw_dims.unwrap_or((960.0, 640.0));
    let max_side = w.max(h);
    if max_side > 1400.0 {
        let scale = 1400.0 / max_side;
        w *= scale;
        h *= scale;
    } else if max_side < 400.0 && max_side > 0.0 {
        let scale = 600.0 / max_side;
        w *= scale;
        h *= scale;
    }
    (
        (w.round() as i64).clamp(32, 1600) as u32,
        (h.round() as i64).clamp(32, 1600) as u32,
    )
}

/// 大小写不敏感剔除 `<script>` 标签及其正文（配合 WebKit CSP 做纵深防御）。
fn strip_svg_scripts(svg_text: &str) -> String {
    let mut out = String::with_capacity(svg_text.len());
    let mut cursor = 0usize;
    while cursor < svg_text.len() {
        let rest = &svg_text[cursor..];
        let lower_rest = rest.to_ascii_lowercase();
        let Some(rel) = lower_rest.find("<script") else {
            out.push_str(rest);
            break;
        };
        let next_byte = lower_rest.as_bytes().get(rel + 7).copied();
        let is_script_tag = matches!(
            next_byte,
            None | Some(b'>') | Some(b'/') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r')
        );
        if !is_script_tag {
            let advance = rel + 7;
            out.push_str(&rest[..advance]);
            cursor += advance;
            continue;
        }
        out.push_str(&rest[..rel]);
        let after_open = &rest[rel..];
        let Some(gt_rel) = after_open.find('>') else {
            // 未闭合的 <script 标签，丢弃剩余内容。
            break;
        };
        let open_tag = &after_open[..gt_rel];
        let after_gt = rel + gt_rel + 1;
        if open_tag.trim_end().ends_with('/') {
            cursor += after_gt;
            continue;
        }
        let body_lower = rest[after_gt..].to_ascii_lowercase();
        if let Some(close_rel) = body_lower.find("</script") {
            let close_tail = &rest[after_gt + close_rel..];
            if let Some(close_gt) = close_tail.find('>') {
                cursor += after_gt + close_rel + close_gt + 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    out
}

/// 临时缓存目录最大文件数与总字节预算（128 文件 / 64 MiB，按修改时间 LRU 淘汰）。
const MAX_CACHE_FILES: usize = 128;
const MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// 创建私有缓存目录（Unix 上强制 `0700` 且拒绝符号链接）。
fn ensure_private_cache_dir(dir: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if !meta.file_type().is_dir() {
                return Err(std::io::Error::other(
                    "图片缓存路径不是普通目录（已拒绝符号链接）",
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(dir)?;
        }
        Err(e) => return Err(e),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// 对临时图片缓存目录执行有界 LRU 清理（最多保留 128 个文件且总体积不超过 64 MiB，永远保留 `keep_path`）。
fn prune_cache_dir(dir: &Path, keep_path: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut keep_bytes = keep_path.metadata().map(|m| m.len()).unwrap_or(0);
    let mut rows: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path == keep_path {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let ts = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        rows.push((ts, meta.len(), path));
    }
    rows.sort_unstable_by_key(|r| std::cmp::Reverse(r.0));
    let other_budget = MAX_CACHE_FILES.saturating_sub(1);
    for (idx, (_, len, path)) in rows.into_iter().enumerate() {
        if idx >= other_budget || keep_bytes.saturating_add(len) > MAX_CACHE_BYTES {
            let _ = fs::remove_file(path);
        } else {
            keep_bytes = keep_bytes.saturating_add(len);
        }
    }
}

/// 在 macOS 上通过禁用 JS 且附带严格 CSP 的原生 `WKWebView` 将 SVG 离屏栅格化为高清 PNG。
#[cfg(target_os = "macos")]
fn rasterize_svg_with_webkit(svg_path: &Path, out_png: &Path, width: u32, height: u32) -> bool {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    const JXA_RASTER_SCRIPT: &str = r#"
ObjC.import("Cocoa");
ObjC.import("WebKit");
function run(argv) {
  const svgPath = argv[0];
  const outPath = argv[1];
  const w = Math.max(32, Math.min(1600, parseInt(argv[2], 10) || 960));
  const h = Math.max(32, Math.min(1600, parseInt(argv[3], 10) || 640));
  const app = $.NSApplication.sharedApplication;
  app.setActivationPolicy($.NSApplicationActivationPolicyProhibited);
  const svgData = $.NSString.stringWithContentsOfFileEncodingError(svgPath, $.NSUTF8StringEncoding, $());
  if (!svgData || svgData.isNil()) return "ERR:read";
  const cfg = $.WKWebViewConfiguration.alloc.init;
  cfg.defaultWebpagePreferences.allowsContentJavaScript = false;
  const wv = $.WKWebView.alloc.initWithFrameConfiguration($.NSMakeRect(0, 0, w, h), cfg);
  wv.setValueForKey(false, "drawsBackground");
  const csp = "default-src 'none'; style-src 'unsafe-inline'; font-src data:; img-src data:;";
  const html = '<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="' + csp + '"><style>html,body{margin:0;padding:0;background:transparent;overflow:hidden;width:100%;height:100%;}body>svg{display:block;width:100%!important;height:100%!important;}</style></head><body>' + ObjC.unwrap(svgData) + '</body></html>';
  let done = false;
  let status = "OK";
  ObjC.registerSubclass({
    name: "GsSvgNavDelegate",
    protocols: ["WKNavigationDelegate"],
    methods: {
      "webView:didFinishNavigation:": {
        types: ["void", ["id", "id"]],
        implementation: function(view, nav) {
          const snapCfg = $.WKSnapshotConfiguration.alloc.init;
          snapCfg.rect = $.NSMakeRect(0, 0, w, h);
          view.takeSnapshotWithConfigurationCompletionHandler(snapCfg, function(img, err) {
            if (!img || img.isNil()) {
              status = "ERR:snap";
            } else {
              const tiff = img.TIFFRepresentation;
              const rep = $.NSBitmapImageRep.imageRepWithData(tiff);
              const png = rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $({}));
              if (!png || png.isNil() || !png.writeToFileAtomically(outPath, true)) {
                status = "ERR:write";
              }
            }
            done = true;
          });
        }
      },
      "webView:didFailNavigation:withError:": {
        types: ["void", ["id", "id", "id"]],
        implementation: function() { status = "ERR:nav"; done = true; }
      },
      "webView:didFailProvisionalNavigation:withError:": {
        types: ["void", ["id", "id", "id"]],
        implementation: function() { status = "ERR:prov"; done = true; }
      }
    }
  });
  const del = $.GsSvgNavDelegate.alloc.init;
  wv.navigationDelegate = del;
  wv.loadHTMLStringBaseURL(html, $.NSURL.URLWithString("about:blank"));
  const deadline = Date.now() + 4500;
  while (!done && Date.now() < deadline) {
    $.NSRunLoop.currentRunLoop.runModeBeforeDate($.NSDefaultRunLoopMode, $.NSDate.dateWithTimeIntervalSinceNow(0.02));
  }
  return done ? status : "ERR:timeout";
}
"#;
    let Ok(mut child) = Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", JXA_RASTER_SCRIPT, "--"])
        .arg(svg_path)
        .arg(out_png)
        .arg(width.to_string())
        .arg(height.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() < Duration::from_secs(5) => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    };
    status.success()
        && out_png
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// 为本地图片准备适合 GPUI `img(...)` 渲染的显示路径（macOS 上将 `.svg` 预栅格化并缓存为 PNG）。
pub(in crate::preview) fn prepare_display_image_path(abs_path: &Path) -> PathBuf {
    if !is_svg_path(abs_path) {
        return abs_path.to_path_buf();
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(meta) = abs_path.symlink_metadata() else {
            return abs_path.to_path_buf();
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_PREVIEW_IMAGE_BYTES {
            return abs_path.to_path_buf();
        }
        let canon = abs_path
            .canonicalize()
            .unwrap_or_else(|_| abs_path.to_path_buf());
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        let key =
            Fingerprint::bytes(format!("{}:{}:{mtime_ns}", canon.display(), meta.len()).as_bytes())
                .0;
        let cache_dir = std::env::temp_dir().join("gitspace-svg-preview-v1");
        if ensure_private_cache_dir(&cache_dir).is_err() {
            return abs_path.to_path_buf();
        }
        let target_png = cache_dir.join(format!("{key}.png"));
        if target_png
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() > 0)
        {
            return target_png;
        }
        let Ok(svg_text) = fs::read_to_string(&canon) else {
            return abs_path.to_path_buf();
        };
        let (w, h) = parse_svg_logical_size(&svg_text);
        let cleaned = strip_svg_scripts(&svg_text);
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let tmp_svg = cache_dir.join(format!("{key}.tmp-{pid}-{seq}.svg"));
        let tmp_png = cache_dir.join(format!("{key}.tmp-{pid}-{seq}.png"));
        if fs::write(&tmp_svg, cleaned.as_bytes()).is_err() {
            return abs_path.to_path_buf();
        }
        let ok = rasterize_svg_with_webkit(&tmp_svg, &tmp_png, w, h);
        let _ = fs::remove_file(&tmp_svg);
        if ok && fs::rename(&tmp_png, &target_png).is_ok() {
            prune_cache_dir(&cache_dir, &target_png);
            return target_png;
        }
        let _ = fs::remove_file(&tmp_png);
        abs_path.to_path_buf()
    }
    #[cfg(not(target_os = "macos"))]
    {
        abs_path.to_path_buf()
    }
}

/// 将 Git 对象字节安全落盘到私有临时缓存目录（按内容摘要寻址，防止同尺寸原地修改命中旧缓存）；若为 SVG 则继续栅格化为高清 PNG。
pub(in crate::preview) fn prepare_git_blob_image(
    _seed: &str,
    ext: &str,
    bytes: &[u8],
) -> Option<PathBuf> {
    let clean_ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if bytes.is_empty()
        || bytes.len() as u64 > MAX_PREVIEW_IMAGE_BYTES
        || !PREVIEW_IMAGE_EXTS.contains(&clean_ext.as_str())
    {
        return None;
    }
    let cache_dir = std::env::temp_dir().join("gitspace-git-img-v1");
    ensure_private_cache_dir(&cache_dir).ok()?;
    let hash = Fingerprint::bytes(bytes).0;
    let target = cache_dir.join(format!("{hash}.{clean_ext}"));
    if !target
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
    {
        #[cfg(target_os = "macos")]
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        #[cfg(not(target_os = "macos"))]
        let seq = GIT_IMG_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = cache_dir.join(format!(
            "{hash}.tmp-{}-{seq}.{clean_ext}",
            std::process::id()
        ));
        fs::write(&tmp, bytes).ok()?;
        if fs::rename(&tmp, &target).is_err() {
            let _ = fs::remove_file(&tmp);
            return None;
        }
        prune_cache_dir(&cache_dir, &target);
    }
    if clean_ext == "svg" {
        Some(prepare_display_image_path(&target))
    } else {
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_preview_image_and_svg_extensions_case_insensitive() {
        assert!(is_preview_image_path(Path::new("assets/diagram.SVG")));
        assert!(is_preview_image_path(Path::new("pic.Png")));
        assert!(is_preview_image_path(Path::new("icon.ICO")));
        assert!(is_preview_image_path(Path::new("bitmap.bmp")));
        assert!(!is_preview_image_path(Path::new("src/main.rs")));
        assert!(is_svg_path(Path::new("docs/arch.svg")));
        assert!(is_svg_path(Path::new("docs/arch.SVG")));
        assert!(!is_svg_path(Path::new("docs/arch.png")));
    }

    #[test]
    fn parse_svg_logical_size_prefers_viewbox_and_scales_bounds() {
        assert_eq!(
            parse_svg_logical_size(r#"<svg viewBox="0 0 783 408" width="100%" height="100%">"#),
            (783, 408)
        );
        assert_eq!(
            parse_svg_logical_size(r#"<svg viewBox="-10, -20, 300, 900">"#),
            (300, 900)
        );
        assert_eq!(
            parse_svg_logical_size(r#"<svg width="2800px" height="1400px">"#),
            (1400, 700)
        );
        assert_eq!(
            parse_svg_logical_size(r#"<svg width="100" height="50">"#),
            (600, 300)
        );
        assert_eq!(
            parse_svg_logical_size(r#"<svg width="100%" height="100%">"#),
            (960, 640)
        );
        assert_eq!(parse_svg_logical_size("<svg></svg>"), (960, 640));
    }

    #[test]
    fn strip_svg_scripts_removes_script_elements_and_keeps_styles() {
        let input = r#"<svg viewBox="0 0 100 100"><style>.a{fill:red}</style><SCRIPT type="text/javascript">alert(1)</SCRIPT><script src="x.js"/><rect width="10" height="10"/></svg>"#;
        let out = strip_svg_scripts(input);
        assert!(out.contains("<style>.a{fill:red}</style>"));
        assert!(out.contains(r#"<rect width="10" height="10"/>"#));
        assert!(!out.to_ascii_lowercase().contains("<script"));
        assert!(!out.contains("alert(1)"));
    }

    #[test]
    fn prepare_git_blob_image_uses_content_hash_for_same_size_updates() {
        let img_a = b"PNG-SAME-SIZE-AAAA";
        let img_b = b"PNG-SAME-SIZE-BBBB";
        assert_eq!(img_a.len(), img_b.len());
        let p_a = prepare_git_blob_image("same-seed", "png", img_a);
        let p_b = prepare_git_blob_image("same-seed", "png", img_b);
        assert!(p_a.is_some());
        assert!(p_b.is_some());
        assert_ne!(p_a, p_b);
        if let Some(ref pa) = p_a {
            assert_eq!(fs::read(pa).ok().as_deref(), Some(img_a.as_slice()));
            let _ = fs::remove_file(pa);
        }
        if let Some(ref pb) = p_b {
            assert_eq!(fs::read(pb).ok().as_deref(), Some(img_b.as_slice()));
            let _ = fs::remove_file(pb);
        }
    }

    #[test]
    fn ensure_private_cache_dir_rejects_symlink_and_prune_caps_files() -> std::io::Result<()> {
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("gitspace-img-test-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        let _guard = TempDirGuard(root.clone());
        let real_dir = root.join("real-cache");
        ensure_private_cache_dir(&real_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&real_dir)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
            let link_dir = root.join("link-cache");
            std::os::unix::fs::symlink(&real_dir, &link_dir)?;
            assert!(ensure_private_cache_dir(&link_dir).is_err());
        }

        // 写入超过 MAX_CACHE_FILES 的文件，验证裁剪后不超过上限且永远保留 keep_path。
        let keep = real_dir.join("keep.png");
        fs::write(&keep, b"keep")?;
        for i in 0..(MAX_CACHE_FILES + 12) {
            fs::write(real_dir.join(format!("item-{i:04}.png")), b"x")?;
        }
        prune_cache_dir(&real_dir, &keep);
        let remaining: usize = fs::read_dir(&real_dir)?.flatten().count();
        assert!(keep.is_file());
        assert!(remaining <= MAX_CACHE_FILES);
        Ok(())
    }
}
