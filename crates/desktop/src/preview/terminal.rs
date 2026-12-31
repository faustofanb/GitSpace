//! 原生 GPUI 嵌入式终端视图（基于 `alacritty_terminal` + `portable-pty`）。
//! 支持持久交互式 Shell、直接运行快捷命令、ANSI 16/256/真彩色、
//! TUI 全屏程序、鼠标拖拽选择复制、滚轮回滚、中文 IME 组合输入与整棵子进程树安全回收。

use alacritty_terminal::{
    Term,
    event::{Event as TermEvent, EventListener},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point as TermPoint, Side as TermSide},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{Config as TermConfig, TermMode, cell::Flags as CellFlags},
    vte::ansi::{Color as AnsiColor, CursorShape, NamedColor, Processor, Rgb},
};
use gitspace_workspace::{
    CicdToolchainConfig, build_effective_toolchain_env_for_dir, collect_descendant_tree,
    resolve_executable_in_path,
};
use gpui_kit::{
    component::{
        ActiveTheme,
        menu::{ContextMenuExt, PopupMenuItem},
    },
    prelude::FluentBuilder,
    *,
};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    collections::BTreeSet,
    collections::hash_map::DefaultHasher,
    future::Future,
    hash::{Hash, Hasher},
    io::{Read, Write},
    ops::Range,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    task::{Context as TaskContext, Poll, Waker},
    time::{Duration, Instant},
};

/// 零额外依赖异步唤醒信号（原子序号 + 单槽 `Waker`），消除空闲轮询定时器 CPU 占用。
pub(super) struct AsyncWakeSignal {
    seq: AtomicU64,
    waker: Mutex<Option<Waker>>,
}

impl AsyncWakeSignal {
    /// 构造初始序号为 0 的唤醒信号。
    pub(super) fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            waker: Mutex::new(None),
        }
    }

    /// 递增序号并立即唤醒当前等待者。
    pub(super) fn notify(&self) {
        self.seq.fetch_add(1, Ordering::Release);
        if let Ok(mut w) = self.waker.lock()
            && let Some(waker) = w.take()
        {
            waker.wake();
        }
    }

    /// 读取当前最新序号。
    pub(super) fn current(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    /// 异步等待直到信号序号严格大于 `seen`。
    pub(super) fn wait_since(&self, seen: u64) -> WakeFuture<'_> {
        WakeFuture { signal: self, seen }
    }
}

/// `AsyncWakeSignal::wait_since` 返回的轻量 Future。
pub(super) struct WakeFuture<'a> {
    signal: &'a AsyncWakeSignal,
    seen: u64,
}

impl Future for WakeFuture<'_> {
    type Output = u64;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let cur = self.signal.seq.load(Ordering::Acquire);
        if cur > self.seen {
            return Poll::Ready(cur);
        }
        if let Ok(mut slot) = self.signal.waker.lock() {
            *slot = Some(cx.waker().clone());
        }
        let recheck = self.signal.seq.load(Ordering::Acquire);
        if recheck > self.seen {
            Poll::Ready(recheck)
        } else {
            Poll::Pending
        }
    }
}

/// 行级 `ShapedLine` 缓存（按字体、字号与列数失效）。
struct RowShapeCache {
    font_family: SharedString,
    font_size_bits: u32,
    cols: usize,
    rows: Vec<Option<(u64, ShapedLine)>>,
}

impl RowShapeCache {
    fn new(font_family: SharedString, font_size_bits: u32, cols: usize, row_count: usize) -> Self {
        Self {
            font_family,
            font_size_bits,
            cols,
            rows: vec![None; row_count],
        }
    }

    fn ensure_meta(
        &mut self,
        font_family: &SharedString,
        font_size_bits: u32,
        cols: usize,
        row_count: usize,
    ) {
        if self.font_family != *font_family
            || self.font_size_bits != font_size_bits
            || self.cols != cols
            || self.rows.len() != row_count
        {
            self.font_family = font_family.clone();
            self.font_size_bits = font_size_bits;
            self.cols = cols;
            self.rows = vec![None; row_count];
        }
    }
}

type PtyWriteTx = Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>>;

/// 默认初始终端行数。
const DEFAULT_ROWS: u16 = 24;
/// 默认初始终端列数。
const DEFAULT_COLS: u16 = 100;
/// 终端水平内边距（像素）。
const TERM_PAD_X: f32 = 14.0;
/// 终端垂直内边距（像素）。
const TERM_PAD_Y: f32 = 10.0;
/// 终端默认字号（像素）。
const TERM_FONT_SIZE: f32 = 12.0;

/// 终端网格尺寸实现，供 `Term::new` 与 `Term::resize` 使用。
#[derive(Clone, Copy, Debug)]
struct TermDims {
    cols: usize,
    rows: usize,
}

impl Dimensions for TermDims {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// 终端事件监听器：通过异步写通道转发 DSR/DA 响应，防止持有 `Term` 锁期间阻塞或死锁。
struct TermEventProxy {
    writer_tx: PtyWriteTx,
    rev: Arc<AtomicU64>,
    wake: Arc<AsyncWakeSignal>,
}

impl EventListener for TermEventProxy {
    fn send_event(&self, event: TermEvent) {
        match event {
            TermEvent::PtyWrite(text) => {
                if let Ok(guard) = self.writer_tx.lock()
                    && let Some(tx) = guard.as_ref()
                {
                    let _ = tx.send(text.into_bytes());
                }
            }
            TermEvent::Title(_)
            | TermEvent::ResetTitle
            | TermEvent::Wakeup
            | TermEvent::CursorBlinkingChange => {
                self.rev.fetch_add(1, Ordering::Relaxed);
                self.wake.notify();
            }
            _ => {}
        }
    }
}

/// 当前主题配色板（为浅色与深色主题分别提供高对比度 ANSI 16 色）。
struct TermPalette {
    bg: Hsla,
    fg: Hsla,
    cursor: Hsla,
    selection: Hsla,
    dim_factor: f32,
    ansi: [Rgba; 16],
}

impl TermPalette {
    /// 从全局诗词金石主题语义 Token 生成终端配色板。
    fn from_theme(cx: &App) -> Self {
        let p = crate::themes::terminal_palette(cx);
        Self {
            bg: p.bg,
            fg: p.fg,
            cursor: p.cursor,
            selection: p.selection,
            dim_factor: p.dim_factor,
            ansi: p.ansi,
        }
    }

    /// 将 `alacritty_terminal` 语义色转换为 GPUI `Hsla`。
    fn resolve(
        &self,
        color: AnsiColor,
        custom: &alacritty_terminal::term::color::Colors,
        bold: bool,
    ) -> Hsla {
        let to_hsla = |c: Rgb| -> Hsla {
            Rgba {
                r: c.r as f32 / 255.0,
                g: c.g as f32 / 255.0,
                b: c.b as f32 / 255.0,
                a: 1.0,
            }
            .into()
        };
        match color {
            AnsiColor::Spec(rgb) => to_hsla(rgb),
            AnsiColor::Indexed(idx) => {
                if let Some(rgb) = custom[usize::from(idx)] {
                    return to_hsla(rgb);
                }
                if idx < 16 {
                    self.ansi[usize::from(idx)].into()
                } else if idx < 232 {
                    let n = idx - 16;
                    let r = n / 36;
                    let g = (n % 36) / 6;
                    let b = n % 6;
                    let level = |v: u8| -> u8 { if v == 0 { 0 } else { 55 + v * 40 } };
                    to_hsla(Rgb {
                        r: level(r),
                        g: level(g),
                        b: level(b),
                    })
                } else {
                    let v = 8 + (idx - 232) * 10;
                    to_hsla(Rgb { r: v, g: v, b: v })
                }
            }
            AnsiColor::Named(named) => {
                if let Some(rgb) = custom[named] {
                    return to_hsla(rgb);
                }
                match named {
                    NamedColor::Foreground | NamedColor::BrightForeground => self.fg,
                    NamedColor::DimForeground => self.fg.opacity(self.dim_factor),
                    NamedColor::Background => self.bg,
                    NamedColor::Cursor => self.cursor,
                    NamedColor::Black => {
                        if bold {
                            self.ansi[8].into()
                        } else {
                            self.ansi[0].into()
                        }
                    }
                    NamedColor::Red => {
                        if bold {
                            self.ansi[9].into()
                        } else {
                            self.ansi[1].into()
                        }
                    }
                    NamedColor::Green => {
                        if bold {
                            self.ansi[10].into()
                        } else {
                            self.ansi[2].into()
                        }
                    }
                    NamedColor::Yellow => {
                        if bold {
                            self.ansi[11].into()
                        } else {
                            self.ansi[3].into()
                        }
                    }
                    NamedColor::Blue => {
                        if bold {
                            self.ansi[12].into()
                        } else {
                            self.ansi[4].into()
                        }
                    }
                    NamedColor::Magenta => {
                        if bold {
                            self.ansi[13].into()
                        } else {
                            self.ansi[5].into()
                        }
                    }
                    NamedColor::Cyan => {
                        if bold {
                            self.ansi[14].into()
                        } else {
                            self.ansi[6].into()
                        }
                    }
                    NamedColor::White => {
                        if bold {
                            self.ansi[15].into()
                        } else {
                            self.ansi[7].into()
                        }
                    }
                    NamedColor::BrightBlack => self.ansi[8].into(),
                    NamedColor::BrightRed => self.ansi[9].into(),
                    NamedColor::BrightGreen => self.ansi[10].into(),
                    NamedColor::BrightYellow => self.ansi[11].into(),
                    NamedColor::BrightBlue => self.ansi[12].into(),
                    NamedColor::BrightMagenta => self.ansi[13].into(),
                    NamedColor::BrightCyan => self.ansi[14].into(),
                    NamedColor::BrightWhite => self.ansi[15].into(),
                    NamedColor::DimBlack => Hsla::from(self.ansi[0]).opacity(self.dim_factor),
                    NamedColor::DimRed => Hsla::from(self.ansi[1]).opacity(self.dim_factor),
                    NamedColor::DimGreen => Hsla::from(self.ansi[2]).opacity(self.dim_factor),
                    NamedColor::DimYellow => Hsla::from(self.ansi[3]).opacity(self.dim_factor),
                    NamedColor::DimBlue => Hsla::from(self.ansi[4]).opacity(self.dim_factor),
                    NamedColor::DimMagenta => Hsla::from(self.ansi[5]).opacity(self.dim_factor),
                    NamedColor::DimCyan => Hsla::from(self.ansi[6]).opacity(self.dim_factor),
                    NamedColor::DimWhite => Hsla::from(self.ansi[7]).opacity(self.dim_factor),
                }
            }
        }
    }
}

/// 缓存的预渲染几何参数，用于鼠标定位与输入法候选框锚点。
#[derive(Clone, Copy, Debug)]
struct CellMetrics {
    cell_w: f32,
    cell_h: f32,
    origin_x: f32,
    origin_y: f32,
    rows: u16,
    cols: u16,
}

impl Default for CellMetrics {
    fn default() -> Self {
        Self {
            cell_w: 7.4,
            cell_h: TERM_FONT_SIZE
                * (gitspace_workspace::TerminalPrefs::default().line_height_x100 as f32 / 100.0),
            origin_x: TERM_PAD_X,
            origin_y: TERM_PAD_Y,
            rows: DEFAULT_ROWS,
            cols: DEFAULT_COLS,
        }
    }
}

/// 在后台安全终止 PTY 进程及其整个后代进程树（无 `unsafe`，通过 `/bin/kill` 派发信号；`wait_for_kill == false` 时整段在后台线程执行，不阻塞 UI 线程）。
#[cfg(unix)]
fn terminate_pty_tree(
    root_pid: Option<u32>,
    pgid: Option<i32>,
    writer_tx: PtyWriteTx,
    killer: Arc<Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>>,
    wait_for_kill: bool,
) {
    let run = move || {
        // 先收集子孙树并发送 Ctrl-C 与 SIGTERM。
        let (desc_pids, desc_pgids) = root_pid.map(collect_descendant_tree).unwrap_or_default();
        let ps_bin = ["/bin/ps", "/usr/bin/ps"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .unwrap_or("/bin/ps");
        let own_pgid = std::process::Command::new(ps_bin)
            .args(["-o", "pgid=", "-p", &std::process::id().to_string()])
            .output()
            .ok()
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .parse::<u32>()
                    .ok()
            });
        let mut pgids: BTreeSet<u32> = desc_pgids;
        if let Some(g) = pgid.and_then(|v| u32::try_from(v).ok())
            && g > 1
        {
            pgids.insert(g);
        }
        if let Some(self_g) = own_pgid {
            pgids.remove(&self_g);
        }
        if let Ok(mut guard) = writer_tx.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(b"\x03".to_vec());
        }
        let send_sig = |sig: &str, target: &str| {
            let _ = std::process::Command::new("/bin/kill")
                .args([sig, target])
                .status();
        };
        for g in &pgids {
            send_sig("-TERM", &format!("-{g}"));
        }
        for p in &desc_pids {
            send_sig("-TERM", &p.to_string());
        }
        if let Some(root) = root_pid {
            send_sig("-TERM", &root.to_string());
        }
        // 最多等待 200ms（4 × 50ms），若根进程已退出则提前结束。
        for _ in 0..4 {
            let alive = root_pid.is_some_and(|root| {
                std::process::Command::new("/bin/kill")
                    .args(["-0", &root.to_string()])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
            });
            if !alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let send_kill = |target: &str| {
            let _ = std::process::Command::new("/bin/kill")
                .args(["-KILL", target])
                .status();
        };
        for g in &pgids {
            send_kill(&format!("-{g}"));
        }
        for p in &desc_pids {
            send_kill(&p.to_string());
        }
        if let Some(root) = root_pid {
            send_kill(&root.to_string());
        }
        if let Ok(mut guard) = killer.lock()
            && let Some(mut k) = guard.take()
        {
            let _ = k.kill();
        }
    };

    if wait_for_kill {
        run();
    } else {
        std::thread::spawn(run);
    }
}

#[cfg(not(unix))]
fn terminate_pty_tree(
    _root_pid: Option<u32>,
    _pgid: Option<i32>,
    writer_tx: PtyWriteTx,
    killer: Arc<Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>>,
    _wait_for_kill: bool,
) {
    std::thread::spawn(move || {
        if let Ok(mut guard) = writer_tx.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(b"\x03".to_vec());
        }
        if let Ok(mut guard) = killer.lock()
            && let Some(mut k) = guard.take()
        {
            let _ = k.kill();
        }
    });
}

/// 将 `gitspace_workspace::build_effective_toolchain_env_for_dir` 结果与全局终端偏好装配进 PTY `CommandBuilder`。
fn build_pty_command(
    cwd: &Path,
    argv: Option<&[String]>,
    toolchain: &CicdToolchainConfig,
    prefs: &gitspace_workspace::TerminalPrefs,
) -> (CommandBuilder, String) {
    let (effective_path, env_map) =
        build_effective_toolchain_env_for_dir(toolchain, &[], cwd.is_dir().then_some(cwd));
    let (mut cmd, display) = match argv {
        Some(args) if !args.is_empty() => {
            let resolved = resolve_executable_in_path(&args[0], &effective_path);
            let mut b = CommandBuilder::new(&resolved);
            if args.len() > 1 {
                b.args(&args[1..]);
            }
            (b, args.join(" "))
        }
        _ => {
            let custom_shell = prefs.shell_path.trim();
            let valid_custom = !custom_shell.is_empty() && {
                let p = Path::new(custom_shell);
                p.is_absolute() && p.is_file() && {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        std::fs::metadata(p).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
                    }
                    #[cfg(not(unix))]
                    {
                        true
                    }
                }
            };
            let shell = if valid_custom {
                custom_shell.to_owned()
            } else {
                std::env::var("SHELL")
                    .ok()
                    .filter(|s| Path::new(s).is_file())
                    .unwrap_or_else(|| {
                        #[cfg(target_os = "macos")]
                        {
                            "/bin/zsh".to_owned()
                        }
                        #[cfg(all(unix, not(target_os = "macos")))]
                        {
                            "/bin/sh".to_owned()
                        }
                        #[cfg(windows)]
                        {
                            "cmd.exe".to_owned()
                        }
                    })
            };
            let mut b = CommandBuilder::new(&shell);
            #[cfg(windows)]
            {
                let is_cmd = Path::new(&shell)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("cmd.exe"));
                if !is_cmd {
                    if prefs.login_shell {
                        b.arg("-l");
                    }
                    b.arg("-i");
                }
            }
            #[cfg(not(windows))]
            {
                if prefs.login_shell {
                    b.arg("-l");
                }
                b.arg("-i");
            }
            (b, shell)
        }
    };
    cmd.cwd(cwd);
    cmd.env_clear();
    for (k, v) in env_map {
        cmd.env(k, v);
    }
    cmd.env("PATH", &effective_path);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env("TERM_PROGRAM", "GitSpace");
    let lang = prefs.lang.trim();
    cmd.env("LANG", if lang.is_empty() { "zh_CN.UTF-8" } else { lang });
    if prefs.strip_ci_env {
        cmd.env_remove("CI");
        cmd.env_remove("CLAUDECODE");
    }
    for (k, v) in &prefs.extra_env {
        let key = k.trim();
        if !key.is_empty()
            && !v.is_empty()
            && gitspace_workspace::repo_ops::validate_env_entry(key, v).is_ok()
        {
            cmd.env(key, v);
        }
    }
    (cmd, display)
}

/// 终端异步启动配置：工具链与生成文件基线快照均在后台线程准备，避免阻塞 UI 线程。
pub(super) struct TerminalSpawnConfig {
    /// 目标工作目录。
    pub(super) cwd: PathBuf,
    /// 可选命令参数；`None` 时启动交互式用户 Shell。
    pub(super) argv: Option<Vec<String>>,
    /// 工作区工具链配置来源（在后台线程读取 `cicd-config`）。
    pub(super) toolchain_source: Option<(
        gitspace_workspace::LocalRegistry,
        gitspace_domain::WorkspaceKey,
    )>,
    /// 非 Shell 命令的构建生成文件基线采集参数（在子进程启动前于后台线程执行）。
    pub(super) gen_files_spec: Option<TerminalGenFilesSpec>,
    /// 是否启用不换行水平滚动模式。
    pub(super) nowrap: bool,
    /// 全局内置终端偏好快照。
    pub(super) prefs: gitspace_workspace::TerminalPrefs,
}

/// 构建生成文件基线采集规格。
pub(super) type TerminalGenFilesSpec = (
    gitspace_workspace::LocalRegistry,
    gitspace_domain::WorkspaceKey,
    String,
    Arc<Mutex<Option<(PathBuf, Vec<String>, BTreeSet<String>)>>>,
);

/// 单次 PTY 终端会话实体：持有 `FairMutex<Term>`、异步写通道、事件唤醒信号、IME 状态与选区。
pub(super) struct TerminalView {
    focus_handle: FocusHandle,
    term: Arc<FairMutex<Term<TermEventProxy>>>,
    writer_tx: PtyWriteTx,
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    killer: Arc<Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>>,
    child_pid: Arc<Mutex<Option<u32>>>,
    pgid: Arc<Mutex<Option<i32>>>,
    desired_size: Arc<Mutex<PtySize>>,
    resize_seq: Arc<AtomicU64>,
    rev: Arc<AtomicU64>,
    wake: Arc<AsyncWakeSignal>,
    exit_wake: Arc<AsyncWakeSignal>,
    last_seen_rev: u64,
    running: Arc<AtomicBool>,
    last_seen_running: bool,
    exit_code: Arc<Mutex<Option<i32>>>,
    ended_elapsed_ms: Arc<Mutex<Option<u64>>>,
    started: Instant,
    cancelled: Arc<AtomicBool>,
    terminating: Arc<AtomicBool>,
    metrics: CellMetrics,
    cached_cell_w: Option<(SharedString, u32, f32)>,
    row_shape_cache: Arc<Mutex<RowShapeCache>>,
    last_bounds: Bounds<Pixels>,
    nowrap: bool,
    scroll_x: f32,
    viewport_w: f32,
    max_content_cols: Arc<std::sync::atomic::AtomicUsize>,
    marked_text: Option<String>,
    dragging: bool,
    prefs: gitspace_workspace::TerminalPrefs,
    _poller: Task<()>,
}

/// 对终端缓冲区执行全选：普通主屏覆盖完整回滚历史至屏幕末行，`ALT_SCREEN` 仅选当前可见屏幕。
fn select_all_in_term<T>(term: &mut Term<T>) {
    if term.columns() == 0 || term.screen_lines() == 0 {
        return;
    }
    let start_line = if term.mode().contains(TermMode::ALT_SCREEN) {
        Line(0)
    } else {
        term.topmost_line()
    };
    let end_line = term.bottommost_line();
    let last_col = term.last_column();
    let mut sel = Selection::new(
        SelectionType::Simple,
        TermPoint::new(start_line, Column(0)),
        TermSide::Left,
    );
    sel.update(TermPoint::new(end_line, last_col), TermSide::Right);
    term.selection = Some(sel);
}

/// 从终端提取选区文本（裁除全选下方空白行产生的多余尾部 `\n`）；若无选区则回退复制当前屏幕可见文本。
fn copy_selection_or_screen_from_term<T: EventListener>(
    term: &Term<T>,
    fallback_rows: usize,
) -> String {
    if let Some(sel) = term.selection_to_string() {
        let trimmed = sel.trim_end_matches('\n');
        if !trimmed.is_empty() {
            return trimmed
                .split('\n')
                .map(str::trim_end)
                .collect::<Vec<_>>()
                .join("\n");
        }
        if !sel.is_empty() {
            return String::new();
        }
    }
    let content = term.renderable_content();
    let rows = fallback_rows.max(term.screen_lines());
    let mut lines: Vec<String> = vec![String::new(); rows];
    for indexed in content.display_iter {
        let r = indexed.point.line.0 + content.display_offset as i32;
        if r >= 0 && (r as usize) < rows {
            if indexed.cell.flags.contains(CellFlags::WIDE_CHAR_SPACER) {
                continue;
            }
            lines[r as usize].push(indexed.cell.c);
        }
    }
    for line in &mut lines {
        let trimmed_len = line.trim_end().len();
        line.truncate(trimmed_len);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

/// 终端按键快捷键分类结果（用于无窗口单元测试覆盖 `Cmd+A` / `Ctrl+A` / IME 保护边界）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalShortcutAction {
    SelectAll,
    Copy,
    Paste,
    Clear,
    CtrlByte(u8),
    None,
}

/// 判定终端按键对应的快捷键或控制字节；IME 组合输入期间一律返回 `None`。
fn classify_terminal_shortcut(
    key: &str,
    mods: &Modifiers,
    ime_composing: bool,
) -> TerminalShortcutAction {
    if ime_composing {
        return TerminalShortcutAction::None;
    }
    if mods.platform {
        if !mods.control && !mods.alt && !mods.shift {
            if key.eq_ignore_ascii_case("a") {
                return TerminalShortcutAction::SelectAll;
            }
            if key.eq_ignore_ascii_case("c") {
                return TerminalShortcutAction::Copy;
            }
            if key.eq_ignore_ascii_case("v") {
                return TerminalShortcutAction::Paste;
            }
            if key.eq_ignore_ascii_case("k") {
                return TerminalShortcutAction::Clear;
            }
        }
        return TerminalShortcutAction::None;
    }
    if mods.control && !mods.alt {
        if key.len() == 1 {
            let b = key.as_bytes()[0].to_ascii_lowercase();
            if b.is_ascii_lowercase() {
                return TerminalShortcutAction::CtrlByte(b - b'a' + 1);
            }
            let ctrl = match b {
                b'@' | b' ' => Some(0u8),
                b'[' => Some(27),
                b'\\' => Some(28),
                b']' => Some(29),
                b'^' => Some(30),
                b'_' => Some(31),
                _ => None,
            };
            if let Some(code) = ctrl {
                return TerminalShortcutAction::CtrlByte(code);
            }
        } else if key == "space" {
            return TerminalShortcutAction::CtrlByte(0);
        }
    }
    TerminalShortcutAction::None
}

impl TerminalView {
    /// 启动新的 PTY 终端会话。`argv == None` 时启动交互式用户 Shell；`Some(args)` 时直接执行目标命令。
    /// 所有工具链读取、生成文件基线采集与 PTY 子进程拉起均在后台线程异步完成。
    pub(super) fn spawn(config: TerminalSpawnConfig, cx: &mut Context<Self>) -> Self {
        let TerminalSpawnConfig {
            cwd,
            argv,
            toolchain_source,
            gen_files_spec,
            nowrap,
            prefs,
        } = config;
        let focus_handle = cx.focus_handle();
        let rev = Arc::new(AtomicU64::new(1));
        let wake = Arc::new(AsyncWakeSignal::new());
        let exit_wake = Arc::new(AsyncWakeSignal::new());
        let running = Arc::new(AtomicBool::new(true));
        let exit_code = Arc::new(Mutex::new(None));
        let ended_elapsed_ms = Arc::new(Mutex::new(None));
        let cancelled = Arc::new(AtomicBool::new(false));
        let terminating = Arc::new(AtomicBool::new(false));
        let writer_tx: PtyWriteTx = Arc::new(Mutex::new(None));
        let master_arc: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>> = Arc::new(Mutex::new(None));
        let killer_arc: Arc<Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>> =
            Arc::new(Mutex::new(None));
        let child_pid: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        let pgid: Arc<Mutex<Option<i32>>> = Arc::new(Mutex::new(None));
        let resize_seq = Arc::new(AtomicU64::new(0));
        let nowrap_cols = prefs.nowrap_cols.clamp(160, 1024);
        let initial_cols = if nowrap { nowrap_cols } else { DEFAULT_COLS };
        let desired_size = Arc::new(Mutex::new(PtySize {
            rows: DEFAULT_ROWS,
            cols: initial_cols,
            pixel_width: 0,
            pixel_height: 0,
        }));
        let started = Instant::now();

        let term_cfg = TermConfig {
            scrolling_history: prefs.scrollback_lines.clamp(500, 20_000),
            ..TermConfig::default()
        };
        let dims = TermDims {
            cols: usize::from(initial_cols),
            rows: usize::from(DEFAULT_ROWS),
        };
        let proxy = TermEventProxy {
            writer_tx: Arc::clone(&writer_tx),
            rev: Arc::clone(&rev),
            wake: Arc::clone(&wake),
        };
        let term = Arc::new(FairMutex::new(Term::new(term_cfg, &dims, proxy)));

        {
            let cwd_bg = cwd.clone();
            let term_bg = Arc::clone(&term);
            let writer_tx_bg = Arc::clone(&writer_tx);
            let master_bg = Arc::clone(&master_arc);
            let killer_bg = Arc::clone(&killer_arc);
            let pid_bg = Arc::clone(&child_pid);
            let pgid_bg = Arc::clone(&pgid);
            let size_bg = Arc::clone(&desired_size);
            let rev_bg = Arc::clone(&rev);
            let wake_bg = Arc::clone(&wake);
            let exit_wake_bg = Arc::clone(&exit_wake);
            let running_bg = Arc::clone(&running);
            let exit_bg = Arc::clone(&exit_code);
            let elapsed_bg = Arc::clone(&ended_elapsed_ms);
            let cancelled_bg = Arc::clone(&cancelled);
            let prefs_bg = prefs.clone();
            std::thread::spawn(move || {
                let fail_with = |msg_prefix: &str, err_text: String| {
                    running_bg.store(false, Ordering::Release);
                    let full = format!("{msg_prefix} · {err_text}");
                    if let Ok(mut g) = exit_bg.lock() {
                        *g = Some(-1);
                    }
                    if let Ok(mut g) = elapsed_bg.lock() {
                        *g = Some(started.elapsed().as_millis() as u64);
                    }
                    {
                        let mut t = term_bg.lock_unfair();
                        let mut parser: Processor = Processor::new();
                        parser.advance(&mut *t, format!("{full}\r\n").as_bytes());
                    }
                    rev_bg.fetch_add(1, Ordering::Relaxed);
                    wake_bg.notify();
                    exit_wake_bg.notify();
                };

                if cancelled_bg.load(Ordering::Acquire) {
                    running_bg.store(false, Ordering::Release);
                    rev_bg.fetch_add(1, Ordering::Relaxed);
                    wake_bg.notify();
                    exit_wake_bg.notify();
                    return;
                }

                let toolchain = toolchain_source
                    .and_then(|(db, key)| db.load_cicd_config(key).ok())
                    .map(|c| c.toolchain)
                    .unwrap_or_default();

                if let Some((db, key, rel, gen_slot)) = gen_files_spec {
                    let global = db.load_global_policy_layer().ok();
                    let patterns = db
                        .load_active_policy_checked(key)
                        .map(|policy| {
                            gitspace_domain::policy::resolved_generated_files_with_global(
                                &policy,
                                global.as_ref(),
                                &rel,
                            )
                        })
                        .unwrap_or_default();
                    if !patterns.is_empty() {
                        let pre_dirty = gitspace_workspace::cicd::snapshot_dirty_generated_paths(
                            &cwd_bg, &patterns,
                        );
                        if let Ok(mut g) = gen_slot.lock() {
                            *g = Some((cwd_bg.clone(), patterns, pre_dirty));
                        }
                    }
                }

                if cancelled_bg.load(Ordering::Acquire) {
                    running_bg.store(false, Ordering::Release);
                    rev_bg.fetch_add(1, Ordering::Relaxed);
                    wake_bg.notify();
                    exit_wake_bg.notify();
                    return;
                }

                let (cmd, _display) =
                    build_pty_command(&cwd_bg, argv.as_deref(), &toolchain, &prefs_bg);
                let initial_size = size_bg.lock().ok().map(|g| *g).unwrap_or(PtySize {
                    rows: DEFAULT_ROWS,
                    cols: DEFAULT_COLS,
                    pixel_width: 0,
                    pixel_height: 0,
                });

                let pty_system = native_pty_system();
                match pty_system.openpty(initial_size) {
                    Ok(pair) => {
                        if cancelled_bg.load(Ordering::Acquire) {
                            running_bg.store(false, Ordering::Release);
                            rev_bg.fetch_add(1, Ordering::Relaxed);
                            wake_bg.notify();
                            exit_wake_bg.notify();
                            return;
                        }
                        match pair.slave.spawn_command(cmd) {
                            Ok(mut child) => {
                                let pid_val = child.process_id();
                                #[cfg(unix)]
                                let pgid_val = pair.master.process_group_leader();
                                #[cfg(not(unix))]
                                let pgid_val: Option<i32> = None;

                                if let Ok(mut g) = pid_bg.lock() {
                                    *g = pid_val;
                                }
                                if let Ok(mut g) = pgid_bg.lock() {
                                    *g = pgid_val;
                                }
                                if let Ok(mut k) = killer_bg.lock() {
                                    *k = Some(child.clone_killer());
                                }
                                if cancelled_bg.load(Ordering::Acquire) {
                                    terminate_pty_tree(
                                        pid_val,
                                        pgid_val,
                                        Arc::clone(&writer_tx_bg),
                                        Arc::clone(&killer_bg),
                                        false,
                                    );
                                    running_bg.store(false, Ordering::Release);
                                    rev_bg.fetch_add(1, Ordering::Relaxed);
                                    wake_bg.notify();
                                    exit_wake_bg.notify();
                                    return;
                                }
                                if let Ok(mut w) = pair.master.take_writer() {
                                    let (tx, rx) = mpsc::channel::<Vec<u8>>();
                                    if let Ok(mut g) = writer_tx_bg.lock() {
                                        *g = Some(tx);
                                    }
                                    std::thread::spawn(move || {
                                        while let Ok(bytes) = rx.recv() {
                                            if w.write_all(&bytes).is_err() {
                                                break;
                                            }
                                            // 合并队列中紧随的写入后再一次性 flush。
                                            while let Ok(more) = rx.try_recv() {
                                                if w.write_all(&more).is_err() {
                                                    return;
                                                }
                                            }
                                            if w.flush().is_err() {
                                                break;
                                            }
                                        }
                                    });
                                }
                                if let Ok(mut reader) = pair.master.try_clone_reader() {
                                    let term_r = Arc::clone(&term_bg);
                                    let rev_r = Arc::clone(&rev_bg);
                                    let wake_r = Arc::clone(&wake_bg);
                                    std::thread::spawn(move || {
                                        let mut parser: Processor = Processor::new();
                                        let mut buf = vec![0u8; 65536];
                                        loop {
                                            match reader.read(&mut buf) {
                                                Ok(0) => break,
                                                Ok(n) => {
                                                    {
                                                        let mut t = term_r.lock_unfair();
                                                        parser.advance(&mut *t, &buf[..n]);
                                                    }
                                                    rev_r.fetch_add(1, Ordering::Relaxed);
                                                    wake_r.notify();
                                                }
                                                Err(e)
                                                    if e.kind()
                                                        == std::io::ErrorKind::Interrupted =>
                                                {
                                                    continue;
                                                }
                                                Err(_) => break,
                                            }
                                        }
                                        rev_r.fetch_add(1, Ordering::Relaxed);
                                        wake_r.notify();
                                    });
                                }
                                if let Ok(latest) = size_bg.lock()
                                    && (latest.rows != initial_size.rows
                                        || latest.cols != initial_size.cols)
                                {
                                    let _ = pair.master.resize(*latest);
                                }
                                if let Ok(mut m) = master_bg.lock() {
                                    *m = Some(pair.master);
                                }
                                let running_w = Arc::clone(&running_bg);
                                let exit_w = Arc::clone(&exit_bg);
                                let elapsed_w = Arc::clone(&elapsed_bg);
                                let rev_w = Arc::clone(&rev_bg);
                                let wake_w = Arc::clone(&wake_bg);
                                let exit_wake_w = Arc::clone(&exit_wake_bg);
                                std::thread::spawn(move || {
                                    let status = child.wait();
                                    let code = match status {
                                        Ok(s) => i32::try_from(s.exit_code()).unwrap_or(-1),
                                        Err(_) => -1,
                                    };
                                    if let Ok(mut g) = exit_w.lock() {
                                        *g = Some(code);
                                    }
                                    if let Ok(mut g) = elapsed_w.lock() {
                                        *g = Some(started.elapsed().as_millis() as u64);
                                    }
                                    running_w.store(false, Ordering::Release);
                                    rev_w.fetch_add(1, Ordering::Relaxed);
                                    wake_w.notify();
                                    exit_wake_w.notify();
                                });
                            }
                            Err(e) => fail_with("启动终端进程失败", e.to_string()),
                        }
                    }
                    Err(e) => fail_with("初始化伪终端失败", e.to_string()),
                }
            });
        }

        // 事件驱动刷新：空闲时零定时器 CPU 唤醒，输出到达时按 16ms 帧合并推送。
        let wake_poll = Arc::clone(&wake);
        let poller = cx.spawn(async move |owner, cx| {
            let mut seen_seq = 0u64;
            loop {
                let _ = wake_poll.wait_since(seen_seq).await;
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                seen_seq = wake_poll.current();
                let keep_going = owner.update(cx, |v, cx| {
                    let r = v.rev.load(Ordering::Relaxed);
                    let run = v.running.load(Ordering::Acquire);
                    let changed = r != v.last_seen_rev || run != v.last_seen_running;
                    if changed {
                        v.last_seen_rev = r;
                        v.last_seen_running = run;
                        cx.notify();
                    }
                    run || r != v.last_seen_rev
                });
                if !matches!(keep_going, Ok(true)) {
                    break;
                }
            }
        });

        Self {
            focus_handle,
            term,
            prefs,
            writer_tx,
            master: master_arc,
            killer: killer_arc,
            child_pid,
            pgid,
            desired_size,
            resize_seq,
            rev,
            wake,
            exit_wake,
            last_seen_rev: 0,
            running,
            last_seen_running: true,
            exit_code,
            ended_elapsed_ms,
            started,
            cancelled,
            terminating,
            metrics: CellMetrics::default(),
            cached_cell_w: None,
            row_shape_cache: Arc::new(Mutex::new(RowShapeCache::new(
                SharedString::default(),
                0,
                usize::from(DEFAULT_COLS),
                usize::from(DEFAULT_ROWS),
            ))),
            last_bounds: Bounds::default(),
            nowrap,
            scroll_x: 0.0,
            viewport_w: 0.0,
            max_content_cols: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            marked_text: None,
            dragging: false,
            _poller: poller,
        }
    }

    /// 进程退出异步唤醒信号（供 `bg_jobs` 替代定时轮询）。
    pub(super) fn exit_wake(&self) -> Arc<AsyncWakeSignal> {
        Arc::clone(&self.exit_wake)
    }

    /// 返回终端焦点句柄。
    pub(super) fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    /// 共享运行态标志（供 `BackgroundRun` 零锁读取）。
    pub(super) fn running_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.running)
    }

    /// 是否仍在运行。
    pub(super) fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// 是否被用户手动中止。
    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// 退出码（运行中时为 `None`）。
    pub(super) fn exit_code(&self) -> Option<i32> {
        self.exit_code.lock().ok().and_then(|g| *g)
    }

    /// 会话已耗时或总耗时（毫秒）。
    pub(super) fn elapsed_ms(&self) -> u64 {
        self.ended_elapsed_ms
            .lock()
            .ok()
            .and_then(|g| *g)
            .unwrap_or_else(|| self.started.elapsed().as_millis() as u64)
    }

    /// 向 PTY 异步写通道投递原始字节并唤醒事件驱动刷新。
    pub(super) fn write_bytes(&self, bytes: &[u8]) {
        if bytes.is_empty() || !self.is_running() {
            return;
        }
        if let Ok(guard) = self.writer_tx.lock()
            && let Some(tx) = guard.as_ref()
        {
            let _ = tx.send(bytes.to_vec());
            self.wake.notify();
        }
    }

    /// 粘贴文本（若程序开启了 `BRACKETED_PASTE` 则自动包裹转义序列）。
    fn paste_text(&self, text: &str) {
        if text.is_empty() || !self.is_running() {
            return;
        }
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        if bracketed {
            let mut buf = Vec::with_capacity(text.len() + 12);
            buf.extend_from_slice(b"\x1b[200~");
            buf.extend_from_slice(text.as_bytes());
            buf.extend_from_slice(b"\x1b[201~");
            self.write_bytes(&buf);
        } else {
            self.write_bytes(text.as_bytes());
        }
    }

    /// 全选终端输出（普通主屏覆盖完整回滚历史至末行，`ALT_SCREEN` 仅选当前可见屏），不静默覆写系统剪贴板。
    pub(super) fn select_all(&mut self, cx: &mut Context<Self>) {
        {
            let mut t = self.term.lock();
            select_all_in_term(&mut t);
        }
        self.rev.fetch_add(1, Ordering::Relaxed);
        self.wake.notify();
        cx.notify();
    }

    /// 复制当前选区文本；若无选区则回退复制当前屏幕可见文本。
    pub(super) fn copy_selection_or_screen(&self) -> String {
        copy_selection_or_screen_from_term(&self.term.lock(), usize::from(self.metrics.rows))
    }

    /// 返回当前回滚偏移行数（0 表示位于底部最新输出）。
    pub(super) fn scroll_offset(&self) -> usize {
        self.term.lock().grid().display_offset()
    }

    /// 一键回滚到终端底部最新输出。
    pub(super) fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.term.lock().scroll_display(Scroll::Bottom);
        self.rev.fetch_add(1, Ordering::Relaxed);
        self.wake.notify();
        cx.notify();
    }

    /// 清空回滚与屏幕缓冲（等效于 `Cmd+K` / `clear`）。
    pub(super) fn clear_screen(&mut self, cx: &mut Context<Self>) {
        {
            let mut t = self.term.lock();
            t.grid_mut().clear_history();
            t.grid_mut().reset_region(..);
            t.selection = None;
            t.scroll_display(Scroll::Bottom);
        }
        self.write_bytes(b"\x0c");
        self.rev.fetch_add(1, Ordering::Relaxed);
        self.wake.notify();
        cx.notify();
    }

    /// 切换不换行水平滚动模式；关闭时自动复位水平偏移并按视口宽度重排。
    pub(super) fn set_nowrap(&mut self, nowrap: bool, cx: &mut Context<Self>) {
        if self.nowrap == nowrap {
            return;
        }
        self.nowrap = nowrap;
        self.scroll_x = 0.0;
        if f32::from(self.last_bounds.size.width) > 1.0 && self.metrics.cell_w > 0.5 {
            self.resize_to_bounds(
                self.last_bounds,
                self.metrics.cell_w,
                self.metrics.cell_h,
                cx,
            );
        }
        self.rev.fetch_add(1, Ordering::Relaxed);
        self.wake.notify();
        cx.notify();
    }

    /// 计算当前不换行模式下允许的最大水平滚动像素偏移。
    fn max_scroll_x(&self) -> f32 {
        if !self.nowrap {
            return 0.0;
        }
        let max_cols = self.max_content_cols.load(Ordering::Relaxed);
        let content_w = max_cols as f32 * self.metrics.cell_w.max(6.0) + TERM_PAD_X * 2.0;
        (content_w - self.viewport_w).max(0.0)
    }

    /// 提取一次性同步终止闭包（供退出应用/关闭标签时并发等待子进程树回收，与 `Drop` 去重）。
    pub(super) fn take_terminate_task(&self) -> Option<Box<dyn FnOnce() + Send>> {
        if !self.running.load(Ordering::Acquire) {
            return None;
        }
        if self.terminating.swap(true, Ordering::AcqRel) {
            return None;
        }
        self.cancelled.store(true, Ordering::Relaxed);
        let pid_val = self.child_pid.lock().ok().and_then(|g| *g);
        let pgid_val = self.pgid.lock().ok().and_then(|g| *g);
        let writer_tx = Arc::clone(&self.writer_tx);
        let killer = Arc::clone(&self.killer);
        Some(Box::new(move || {
            terminate_pty_tree(pid_val, pgid_val, writer_tx, killer, true);
        }))
    }

    /// 请求安全中止终端进程及其所有子孙进程组（与 `Drop` 去重，避免重复杀进程）。
    pub(super) fn terminate(&mut self, cx: &mut Context<Self>) {
        if !self.running.load(Ordering::Acquire) {
            return;
        }
        if self.terminating.swap(true, Ordering::AcqRel) {
            return;
        }
        self.cancelled.store(true, Ordering::Relaxed);
        let pid_val = self.child_pid.lock().ok().and_then(|g| *g);
        let pgid_val = self.pgid.lock().ok().and_then(|g| *g);
        terminate_pty_tree(
            pid_val,
            pgid_val,
            Arc::clone(&self.writer_tx),
            Arc::clone(&self.killer),
            false,
        );
        self.rev.fetch_add(1, Ordering::Relaxed);
        self.wake.notify();
        self.exit_wake.notify();
        cx.notify();
    }

    /// 根据当前画布像素尺寸动态调整 `Term` 行列数，并对 PTY `SIGWINCH` 做 80ms 防抖。
    fn resize_to_bounds(
        &mut self,
        bounds: Bounds<Pixels>,
        cell_w: f32,
        cell_h: f32,
        cx: &mut Context<Self>,
    ) {
        let usable_w = (f32::from(bounds.size.width) - TERM_PAD_X * 2.0).max(cell_w * 20.0);
        let usable_h = (f32::from(bounds.size.height) - TERM_PAD_Y * 2.0).max(cell_h * 4.0);
        let viewport_cols = (usable_w / cell_w).floor().clamp(20.0, 500.0) as u16;
        let new_cols = if self.nowrap {
            viewport_cols.max(self.prefs.nowrap_cols.clamp(160, 1024))
        } else {
            viewport_cols
        };
        let new_rows = (usable_h / cell_h).floor().clamp(4.0, 200.0) as u16;
        self.last_bounds = bounds;
        self.viewport_w = f32::from(bounds.size.width);
        if !self.nowrap {
            self.scroll_x = 0.0;
        } else {
            let max_sx = self.max_scroll_x();
            if self.scroll_x > max_sx {
                self.scroll_x = max_sx;
            }
        }
        self.metrics.cell_w = cell_w;
        self.metrics.cell_h = cell_h;
        self.metrics.origin_x = f32::from(bounds.origin.x) + TERM_PAD_X;
        self.metrics.origin_y = f32::from(bounds.origin.y) + TERM_PAD_Y;

        if new_cols != self.metrics.cols || new_rows != self.metrics.rows {
            self.metrics.cols = new_cols;
            self.metrics.rows = new_rows;
            self.term.lock().resize(TermDims {
                cols: usize::from(new_cols),
                rows: usize::from(new_rows),
            });
            let pty_size = PtySize {
                rows: new_rows,
                cols: new_cols,
                pixel_width: 0,
                pixel_height: 0,
            };
            if let Ok(mut ds) = self.desired_size.lock() {
                *ds = pty_size;
            }
            let seq = self
                .resize_seq
                .fetch_add(1, Ordering::AcqRel)
                .wrapping_add(1);
            let resize_seq = Arc::clone(&self.resize_seq);
            let desired_size = Arc::clone(&self.desired_size);
            let master = Arc::clone(&self.master);
            let timer = cx.background_executor().timer(Duration::from_millis(80));
            cx.background_executor()
                .spawn(async move {
                    timer.await;
                    if resize_seq.load(Ordering::Acquire) != seq {
                        return;
                    }
                    let size_opt = desired_size.lock().ok().map(|g| *g);
                    if let Some(sz) = size_opt
                        && let Ok(m_guard) = master.lock()
                        && let Some(m) = m_guard.as_ref()
                    {
                        let _ = m.resize(sz);
                    }
                })
                .detach();
        }
    }

    /// 将屏幕像素坐标换算为终端网格点与左右半格侧。
    fn pixel_to_point(&self, pos: Point<Pixels>) -> (TermPoint, TermSide) {
        let rel_x = (f32::from(pos.x) - self.metrics.origin_x + self.scroll_x).max(0.0);
        let rel_y = (f32::from(pos.y) - self.metrics.origin_y).max(0.0);
        let max_col = usize::from(self.metrics.cols.saturating_sub(1));
        let max_row = i32::from(self.metrics.rows.saturating_sub(1));
        let col_f = rel_x / self.metrics.cell_w.max(1.0);
        let col = (col_f.floor() as usize).min(max_col);
        let side = if col_f.fract() < 0.5 {
            TermSide::Left
        } else {
            TermSide::Right
        };
        let row = (rel_y / self.metrics.cell_h.max(1.0)).floor() as i32;
        let row = row.clamp(0, max_row);
        let display_offset = self.term.lock().grid().display_offset() as i32;
        (
            TermPoint::new(Line(row - display_offset), Column(col)),
            side,
        )
    }

    /// 处理控制键、功能键与快捷键；普通可打印字符留给 `EntityInputHandler`（支持中文 IME）。
    fn handle_key_down(&mut self, ev: &KeyDownEvent, _w: &mut Window, cx: &mut Context<Self>) {
        // IME 组合期间交由系统输入法处理，不抢占回车/方向键/退格。
        if self.marked_text.is_some() {
            return;
        }
        let key = ev.keystroke.key.as_str();
        let mods = &ev.keystroke.modifiers;

        match classify_terminal_shortcut(key, mods, false) {
            TerminalShortcutAction::SelectAll => {
                self.select_all(cx);
                cx.stop_propagation();
                return;
            }
            TerminalShortcutAction::Copy => {
                let text = self.copy_selection_or_screen();
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                cx.stop_propagation();
                return;
            }
            TerminalShortcutAction::Paste => {
                if let Some(text) = cx.read_from_clipboard().and_then(|it| it.text()) {
                    self.paste_text(&text);
                }
                cx.stop_propagation();
                return;
            }
            TerminalShortcutAction::Clear => {
                self.clear_screen(cx);
                cx.stop_propagation();
                return;
            }
            TerminalShortcutAction::CtrlByte(code) => {
                self.write_bytes(&[code]);
                cx.stop_propagation();
                return;
            }
            TerminalShortcutAction::None => {
                if mods.platform {
                    return;
                }
            }
        }

        let app_cursor = self.term.lock().mode().contains(TermMode::APP_CURSOR);

        let seq: Option<&[u8]> = match key {
            "enter" => Some(b"\r"),
            "backspace" => Some(b"\x7f"),
            "tab" => {
                if mods.shift {
                    Some(b"\x1b[Z")
                } else {
                    Some(b"\t")
                }
            }
            "escape" => Some(b"\x1b"),
            "up" => Some(if app_cursor { b"\x1bOA" } else { b"\x1b[A" }),
            "down" => Some(if app_cursor { b"\x1bOB" } else { b"\x1b[B" }),
            "right" => Some(if app_cursor { b"\x1bOC" } else { b"\x1b[C" }),
            "left" => Some(if app_cursor { b"\x1bOD" } else { b"\x1b[D" }),
            "home" => Some(if app_cursor { b"\x1bOH" } else { b"\x1b[H" }),
            "end" => Some(if app_cursor { b"\x1bOF" } else { b"\x1b[F" }),
            "pageup" => Some(b"\x1b[5~"),
            "pagedown" => Some(b"\x1b[6~"),
            "delete" => Some(b"\x1b[3~"),
            "insert" => Some(b"\x1b[2~"),
            "f1" => Some(b"\x1bOP"),
            "f2" => Some(b"\x1bOQ"),
            "f3" => Some(b"\x1bOR"),
            "f4" => Some(b"\x1bOS"),
            "f5" => Some(b"\x1b[15~"),
            "f6" => Some(b"\x1b[17~"),
            "f7" => Some(b"\x1b[18~"),
            "f8" => Some(b"\x1b[19~"),
            "f9" => Some(b"\x1b[20~"),
            "f10" => Some(b"\x1b[21~"),
            "f11" => Some(b"\x1b[23~"),
            "f12" => Some(b"\x1b[24~"),
            _ => None,
        };
        if let Some(bytes) = seq {
            self.write_bytes(bytes);
            self.term.lock().scroll_display(Scroll::Bottom);
            cx.stop_propagation();
            return;
        }

        if self.prefs.option_as_meta
            && mods.alt
            && !mods.control
            && key.len() == 1
            && key.is_ascii()
        {
            let ch = key.as_bytes()[0];
            self.write_bytes(&[0x1b, ch]);
            cx.stop_propagation();
        }
        // 普通可打印字符不 stop_propagation，交由 ElementInputHandler -> EntityInputHandler 处理。
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        if self.running.load(Ordering::Acquire) && !self.terminating.swap(true, Ordering::AcqRel) {
            self.cancelled.store(true, Ordering::Release);
            let pid_val = self.child_pid.lock().ok().and_then(|g| *g);
            let pgid_val = self.pgid.lock().ok().and_then(|g| *g);
            let writer_tx = Arc::clone(&self.writer_tx);
            let killer = Arc::clone(&self.killer);
            // 在独立后台线程回收 PTY 子进程树，避免关闭终端或标签时阻塞 UI 主线程 200ms+。
            std::thread::spawn(move || {
                terminate_pty_tree(pid_val, pgid_val, writer_tx, killer, true);
            });
        }
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let marked = self.marked_text.as_deref()?;
        let utf16: Vec<u16> = marked.encode_utf16().collect();
        let start = range.start.min(utf16.len());
        let end = range.end.min(utf16.len()).max(start);
        *adjusted_range = Some(start..end);
        Some(String::from_utf16_lossy(&utf16[start..end]))
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let len = self
            .marked_text
            .as_deref()
            .map(|s| s.encode_utf16().count())
            .unwrap_or(0);
        Some(UTF16Selection {
            range: len..len,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_text
            .as_deref()
            .map(|s| 0..s.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.marked_text.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = None;
        if !text.is_empty() {
            self.write_bytes(text.as_bytes());
            self.term.lock().scroll_display(Scroll::Bottom);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = if new_text.is_empty() {
            None
        } else {
            Some(new_text.to_owned())
        };
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (col, row) = {
            let t = self.term.lock();
            let c = t.renderable_content();
            let r = c.cursor.point.line.0 + c.display_offset as i32;
            (c.cursor.point.column.0 as f32, r.max(0) as f32)
        };
        let x = self.metrics.origin_x + col * self.metrics.cell_w;
        let y = self.metrics.origin_y + row * self.metrics.cell_h;
        Some(Bounds::new(
            point(px(x), px(y)),
            size(px(self.metrics.cell_w), px(self.metrics.cell_h)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = TermPalette::from_theme(cx);
        let custom_font = self.prefs.font_family.trim();
        let font_family = if custom_font.is_empty() {
            cx.theme().mono_font_family.clone()
        } else {
            SharedString::from(custom_font.to_owned())
        };
        let term_px = if self.prefs.font_size == 0 {
            f32::from(cx.theme().mono_font_size).clamp(10.0, 20.0)
        } else {
            f32::from(self.prefs.font_size.clamp(10, 24))
        };
        let font_size = px(term_px);
        let line_ratio = f32::from(self.prefs.line_height_x100.clamp(110, 200)) / 100.0;
        let line_height = px(term_px * line_ratio);
        let view_entity = cx.entity().clone();
        let focus_handle = self.focus_handle.clone();
        let is_focused = self.focus_handle.is_focused(window);
        let term_arc = Arc::clone(&self.term);
        let row_shape_cache = Arc::clone(&self.row_shape_cache);
        let font_size_bits = term_px.to_bits();
        let marked_text = self.marked_text.clone();
        let bg = palette.bg;
        let is_running = self.is_running();
        let scroll_off = self.scroll_offset();
        let nowrap = self.nowrap;
        let scroll_x = if nowrap { self.scroll_x } else { 0.0 };
        let max_content_cols = Arc::clone(&self.max_content_cols);
        let border_col = cx.theme().border;
        let fg_col_btn = cx.theme().foreground;
        let bg_col_btn = cx.theme().background;
        let muted_fg = cx.theme().muted_foreground;
        let menu_owner = cx.weak_entity();
        let menu_running = is_running;

        div()
            .id("native-pty-terminal")
            .relative()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .cursor_text()
            .bg(bg)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, ev: &MouseDownEvent, w, cx| {
                    w.focus(&v.focus_handle, cx);
                    let (pt, side) = v.pixel_to_point(ev.position);
                    let ty = match ev.click_count {
                        2 => SelectionType::Semantic,
                        3.. => SelectionType::Lines,
                        _ => SelectionType::Simple,
                    };
                    v.term.lock().selection = Some(Selection::new(ty, pt, side));
                    v.dragging = true;
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                if !v.dragging {
                    return;
                }
                let (pt, side) = v.pixel_to_point(ev.position);
                if let Some(sel) = v.term.lock().selection.as_mut() {
                    sel.update(pt, side);
                }
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| {
                    if v.dragging {
                        v.dragging = false;
                        if v.prefs.copy_on_select {
                            let selected = v.term.lock().selection_to_string();
                            if let Some(text) = selected
                                && !text.is_empty()
                            {
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                            }
                        }
                        cx.notify();
                    }
                }),
            )
            .on_scroll(cx.listener(|v, ev: &ScrollEvent, _, cx| {
                let cell_w = v.metrics.cell_w.max(6.0);
                let cell_h = v.metrics.cell_h.max(1.0);
                let shift = ev.modifiers.shift;
                if v.nowrap {
                    let dx_px = match ev.delta {
                        ScrollDelta::Pixels(p) => {
                            let x = f32::from(p.x);
                            if shift && x.abs() < 0.01 {
                                f32::from(p.y)
                            } else {
                                x
                            }
                        }
                        ScrollDelta::Lines(p) => {
                            if shift && p.x.abs() < 0.01 {
                                p.y * cell_w * 3.0
                            } else {
                                p.x * cell_w * 3.0
                            }
                        }
                    };
                    if dx_px.abs() > 0.1 {
                        let max_sx = v.max_scroll_x();
                        let next_sx = (v.scroll_x - dx_px).clamp(0.0, max_sx);
                        if (next_sx - v.scroll_x).abs() > 0.1 {
                            v.scroll_x = next_sx;
                            cx.notify();
                        }
                        cx.stop_propagation();
                        if shift {
                            return;
                        }
                    }
                }
                let delta_lines = match ev.delta {
                    ScrollDelta::Lines(p) => p.y.round() as i32,
                    ScrollDelta::Pixels(p) => (f32::from(p.y) / cell_h).round() as i32,
                };
                if !shift && delta_lines != 0 {
                    v.term.lock().scroll_display(Scroll::Delta(delta_lines));
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .child(
                canvas(
                    {
                        let view_pre = view_entity.clone();
                        let font_fam = font_family.clone();
                        move |bounds, window, cx| {
                            let cell_w = view_pre
                                .read(cx)
                                .cached_cell_w
                                .as_ref()
                                .filter(|(fam, sz, _)| *fam == font_fam && *sz == font_size_bits)
                                .map(|(_, _, w)| *w)
                                .unwrap_or_else(|| {
                                    let sample_run = TextRun {
                                        len: 1,
                                        font: Font {
                                            family: font_fam.clone(),
                                            features: Default::default(),
                                            fallbacks: None,
                                            weight: FontWeight::NORMAL,
                                            style: FontStyle::Normal,
                                        },
                                        color: Hsla::default(),
                                        background_color: None,
                                        underline: None,
                                        strikethrough: None,
                                    };
                                    let shaped_m = window.text_system().shape_line(
                                        SharedString::from("M"),
                                        font_size,
                                        &[sample_run],
                                        None,
                                    );
                                    f32::from(shaped_m.width).max(6.0)
                                });
                            let cell_h = term_px * line_ratio;
                            view_pre.update(cx, |v, cx| {
                                if v.cached_cell_w.as_ref().is_none_or(|(fam, sz, _)| {
                                    *fam != font_fam || *sz != font_size_bits
                                }) {
                                    v.cached_cell_w =
                                        Some((font_fam.clone(), font_size_bits, cell_w));
                                }
                                v.resize_to_bounds(bounds, cell_w, cell_h, cx);
                            });
                            (cell_w, cell_h)
                        }
                    },
                    move |bounds, (cell_w, cell_h), window, cx| {
                        let input_handler = ElementInputHandler::new(bounds, view_entity.clone());
                        window.handle_input(&focus_handle, input_handler, cx);

                        let origin_x = f32::from(bounds.origin.x) + TERM_PAD_X - scroll_x;
                        let origin_y = f32::from(bounds.origin.y) + TERM_PAD_Y;

                        // 终端背景底色
                        window.paint_quad(fill(bounds, palette.bg));

                        let (max_trimmed_cols, rows, display_offset_usize, history_size) = window
                            .with_content_mask(Some(ContentMask { bounds }), |window| {
                                let (
                                    cols,
                                    rows,
                                    display_offset,
                                    display_offset_usize,
                                    history_size,
                                    cursor,
                                    row_texts,
                                    row_runs,
                                    bg_quads,
                                    sel_quads,
                                ) = {
                                    let term = term_arc.lock();
                                    let content = term.renderable_content();
                                    let cols = term.columns();
                                    let rows = term.screen_lines();
                                    let display_offset_usize = content.display_offset;
                                    let display_offset = display_offset_usize as i32;
                                    let history_size = term.grid().history_size();
                                    let selection = content.selection;
                                    let cursor = content.cursor;
                                    let colors = content.colors;

                                    let mut row_texts = vec![String::with_capacity(cols); rows];
                                    let mut row_runs: Vec<Vec<TextRun>> = vec![Vec::new(); rows];

                                    let mut bg_quads: Vec<(f32, f32, f32, Hsla)> = Vec::new();
                                    let mut sel_quads: Vec<(f32, f32, f32)> = Vec::new();

                                    for indexed in content.display_iter {
                                        let r_i32 = indexed.point.line.0 + display_offset;
                                        if r_i32 < 0 || (r_i32 as usize) >= rows {
                                            continue;
                                        }
                                        let r = r_i32 as usize;
                                        let c = indexed.point.column.0;
                                        let cell = indexed.cell;
                                        let flags = cell.flags;

                                        if selection.is_some_and(|s| s.contains(indexed.point)) {
                                            let w_mul = if flags.contains(CellFlags::WIDE_CHAR) {
                                                2.0
                                            } else {
                                                1.0
                                            };
                                            let qx = origin_x + c as f32 * cell_w;
                                            let qy = origin_y + r as f32 * cell_h;
                                            let qw = cell_w * w_mul;
                                            if let Some(last) = sel_quads.last_mut()
                                                && (last.1 - qy).abs() < 0.1
                                                && (last.0 + last.2 - qx).abs() < 0.5
                                            {
                                                last.2 += qw;
                                            } else {
                                                sel_quads.push((qx, qy, qw));
                                            }
                                        }

                                        let is_bold = flags.contains(CellFlags::BOLD);
                                        let mut fg_col = palette.resolve(cell.fg, colors, is_bold);
                                        let mut bg_col = palette.resolve(cell.bg, colors, false);
                                        if flags.contains(CellFlags::INVERSE) {
                                            std::mem::swap(&mut fg_col, &mut bg_col);
                                        }
                                        if flags.contains(CellFlags::DIM) {
                                            fg_col = fg_col.opacity(palette.dim_factor);
                                        }

                                        let has_bg = bg_col != palette.bg;
                                        if has_bg {
                                            let w_mul = if flags.contains(CellFlags::WIDE_CHAR) {
                                                2.0
                                            } else {
                                                1.0
                                            };
                                            let qx = origin_x + c as f32 * cell_w;
                                            let qy = origin_y + r as f32 * cell_h;
                                            let qw = cell_w * w_mul;
                                            if let Some(last) = bg_quads.last_mut()
                                                && (last.1 - qy).abs() < 0.1
                                                && (last.0 + last.2 - qx).abs() < 0.5
                                                && last.3 == bg_col
                                            {
                                                last.2 += qw;
                                            } else {
                                                bg_quads.push((qx, qy, qw, bg_col));
                                            }
                                        }

                                        if flags.contains(CellFlags::WIDE_CHAR_SPACER) {
                                            continue;
                                        }

                                        let ch = if flags.contains(CellFlags::HIDDEN) {
                                            ' '
                                        } else {
                                            cell.c
                                        };
                                        let byte_len = ch.len_utf8();
                                        row_texts[r].push(ch);

                                        let style = if flags.contains(CellFlags::ITALIC) {
                                            FontStyle::Italic
                                        } else {
                                            FontStyle::Normal
                                        };
                                        let weight = if is_bold {
                                            FontWeight::BOLD
                                        } else {
                                            FontWeight::NORMAL
                                        };
                                        let underline = flags
                                            .contains(CellFlags::UNDERLINE)
                                            .then_some(UnderlineStyle {
                                                thickness: px(1.0),
                                                color: Some(fg_col),
                                                wavy: false,
                                            });

                                        let runs = &mut row_runs[r];
                                        if let Some(last) = runs.last_mut()
                                            && last.color == fg_col
                                            && last.font.weight == weight
                                            && last.font.style == style
                                            && last.underline == underline
                                        {
                                            last.len += byte_len;
                                        } else {
                                            runs.push(TextRun {
                                                len: byte_len,
                                                font: Font {
                                                    family: font_family.clone(),
                                                    features: Default::default(),
                                                    fallbacks: None,
                                                    weight,
                                                    style,
                                                },
                                                color: fg_col,
                                                background_color: None,
                                                underline,
                                                strikethrough: None,
                                            });
                                        }
                                    }
                                    drop(term);
                                    (
                                        cols,
                                        rows,
                                        display_offset,
                                        display_offset_usize,
                                        history_size,
                                        cursor,
                                        row_texts,
                                        row_runs,
                                        bg_quads,
                                        sel_quads,
                                    )
                                };

                                // 先画已合并的同色背景色块与选区高亮，再画文字
                                for (x, y, w, color) in bg_quads {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(px(x), px(y)),
                                            size(px(w + 0.5), px(cell_h)),
                                        ),
                                        color,
                                    ));
                                }
                                for (x, y, w) in sel_quads {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(px(x), px(y)),
                                            size(px(w + 0.5), px(cell_h)),
                                        ),
                                        palette.selection,
                                    ));
                                }

                                let mut max_trimmed_cols = 0usize;
                                if let Ok(mut cache) = row_shape_cache.lock() {
                                    cache.ensure_meta(&font_family, font_size_bits, cols, rows);
                                    for (r, (mut text, mut runs)) in
                                        row_texts.into_iter().zip(row_runs).enumerate()
                                    {
                                        // 裁掉行尾纯空白，避免对空行或尾随空格调用 `shape_line`。
                                        let trimmed_len = text.trim_end_matches(' ').len();
                                        if trimmed_len == 0 {
                                            cache.rows[r] = None;
                                            continue;
                                        }
                                        let visual_cols = text[..trimmed_len]
                                            .chars()
                                            .map(|ch| if ch.is_ascii() { 1 } else { 2 })
                                            .sum::<usize>();
                                        if visual_cols > max_trimmed_cols {
                                            max_trimmed_cols = visual_cols;
                                        }
                                        if trimmed_len < text.len() {
                                            let mut drop_bytes = text.len() - trimmed_len;
                                            text.truncate(trimmed_len);
                                            while drop_bytes > 0
                                                && let Some(last) = runs.last_mut()
                                            {
                                                if last.len <= drop_bytes {
                                                    drop_bytes -= last.len;
                                                    runs.pop();
                                                } else {
                                                    last.len -= drop_bytes;
                                                    drop_bytes = 0;
                                                }
                                            }
                                        }
                                        if runs.is_empty() {
                                            cache.rows[r] = None;
                                            continue;
                                        }
                                        let mut hasher = DefaultHasher::new();
                                        text.hash(&mut hasher);
                                        for run in &runs {
                                            run.len.hash(&mut hasher);
                                            run.color.h.to_bits().hash(&mut hasher);
                                            run.color.s.to_bits().hash(&mut hasher);
                                            run.color.l.to_bits().hash(&mut hasher);
                                            run.color.a.to_bits().hash(&mut hasher);
                                            run.font.weight.0.to_bits().hash(&mut hasher);
                                            match run.font.style {
                                                FontStyle::Normal => 0u8.hash(&mut hasher),
                                                FontStyle::Italic => 1u8.hash(&mut hasher),
                                                FontStyle::Oblique => 2u8.hash(&mut hasher),
                                            }
                                            run.underline.is_some().hash(&mut hasher);
                                        }
                                        let row_hash = hasher.finish();
                                        let shaped = match cache.rows[r].as_ref() {
                                            Some((h, line)) if *h == row_hash => line.clone(),
                                            _ => {
                                                let built = window.text_system().shape_line(
                                                    SharedString::from(text),
                                                    font_size,
                                                    &runs,
                                                    None,
                                                );
                                                cache.rows[r] = Some((row_hash, built.clone()));
                                                built
                                            }
                                        };
                                        let _ = shaped.paint(
                                            point(px(origin_x), px(origin_y + r as f32 * cell_h)),
                                            line_height,
                                            TextAlign::Left,
                                            None,
                                            window,
                                            cx,
                                        );
                                    }
                                }

                                // 光标渲染（仅运行中会话绘制；聚焦实心/按形状，未聚焦柔和空心框）
                                let cur_r = cursor.point.line.0 + display_offset;
                                if is_running
                                    && cur_r >= 0
                                    && (cur_r as usize) < rows
                                    && cursor.shape != CursorShape::Hidden
                                {
                                    let cur_x = origin_x + cursor.point.column.0 as f32 * cell_w;
                                    let cur_y = origin_y + cur_r as f32 * cell_h;
                                    let cur_bounds = match cursor.shape {
                                        CursorShape::Beam => Bounds::new(
                                            point(px(cur_x), px(cur_y)),
                                            size(px(2.0), px(cell_h)),
                                        ),
                                        CursorShape::Underline => Bounds::new(
                                            point(px(cur_x), px(cur_y + cell_h - 2.0)),
                                            size(px(cell_w), px(2.0)),
                                        ),
                                        _ => Bounds::new(
                                            point(px(cur_x), px(cur_y)),
                                            size(px(cell_w), px(cell_h)),
                                        ),
                                    };
                                    if is_focused {
                                        window.paint_quad(fill(
                                            cur_bounds,
                                            palette.cursor.opacity(0.45),
                                        ));
                                    } else {
                                        window.paint_quad(outline(
                                            cur_bounds,
                                            palette.cursor.opacity(0.40),
                                            BorderStyle::Solid,
                                        ));
                                    }

                                    // 中文 IME 组合输入预编辑下划线浮层
                                    if let Some(preedit) = marked_text
                                        && !preedit.is_empty()
                                    {
                                        let ime_run = TextRun {
                                            len: preedit.len(),
                                            font: Font {
                                                family: font_family.clone(),
                                                features: Default::default(),
                                                fallbacks: None,
                                                weight: FontWeight::NORMAL,
                                                style: FontStyle::Normal,
                                            },
                                            color: palette.fg,
                                            background_color: None,
                                            underline: Some(UnderlineStyle {
                                                thickness: px(1.5),
                                                color: Some(palette.cursor),
                                                wavy: false,
                                            }),
                                            strikethrough: None,
                                        };
                                        let shaped = window.text_system().shape_line(
                                            SharedString::from(preedit),
                                            font_size,
                                            &[ime_run],
                                            None,
                                        );
                                        window.paint_quad(fill(
                                            Bounds::new(
                                                point(px(cur_x), px(cur_y)),
                                                size(shaped.width + px(2.0), px(cell_h)),
                                            ),
                                            palette.bg,
                                        ));
                                        let _ = shaped.paint(
                                            point(px(cur_x), px(cur_y)),
                                            line_height,
                                            TextAlign::Left,
                                            None,
                                            window,
                                            cx,
                                        );
                                    }
                                }
                                (max_trimmed_cols, rows, display_offset_usize, history_size)
                            }); // end with_content_mask

                        max_content_cols.store(max_trimmed_cols, Ordering::Relaxed);
                        if nowrap {
                            let content_w = max_trimmed_cols as f32 * cell_w + TERM_PAD_X * 2.0;
                            let max_sx = (content_w - f32::from(bounds.size.width)).max(0.0);
                            if max_sx > 1.0 && content_w > 1.0 {
                                let track_w = (f32::from(bounds.size.width) - 16.0).max(24.0);
                                let thumb_w = (track_w
                                    * (f32::from(bounds.size.width) / content_w))
                                    .clamp(24.0, track_w);
                                let ratio = (scroll_x / max_sx).clamp(0.0, 1.0);
                                let thumb_x =
                                    f32::from(bounds.origin.x) + 4.0 + (track_w - thumb_w) * ratio;
                                let thumb_y = f32::from(bounds.origin.y)
                                    + f32::from(bounds.size.height)
                                    - 7.0;
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(px(thumb_x), px(thumb_y)),
                                        size(px(thumb_w), px(4.0)),
                                    ),
                                    muted_fg.opacity(if scroll_x > 1.0 { 0.55 } else { 0.28 }),
                                ));
                            }
                        }

                        // 右侧轻量回滚滚动条滑块
                        if history_size > 0 && rows > 0 {
                            let track_h = (f32::from(bounds.size.height) - 8.0).max(24.0);
                            let total_lines = (rows + history_size) as f32;
                            let thumb_h =
                                (track_h * (rows as f32 / total_lines)).clamp(20.0, track_h);
                            let ratio =
                                (display_offset_usize as f32 / history_size as f32).clamp(0.0, 1.0);
                            let thumb_y = f32::from(bounds.origin.y)
                                + 4.0
                                + (track_h - thumb_h) * (1.0 - ratio);
                            let thumb_x =
                                f32::from(bounds.origin.x) + f32::from(bounds.size.width) - 7.0;
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(px(thumb_x), px(thumb_y)),
                                    size(px(3.5), px(thumb_h)),
                                ),
                                muted_fg.opacity(if display_offset_usize > 0 {
                                    0.55
                                } else {
                                    0.28
                                }),
                            ));
                        }
                    },
                )
                .size_full(),
            )
            .when(scroll_off > 0 || (nowrap && scroll_x > 24.0), |root| {
                root.child(
                    gpui_kit::component::h_flex()
                        .absolute()
                        .bottom_2()
                        .right_3()
                        .gap_1p5()
                        .when(nowrap && scroll_x > 24.0, |row| {
                            row.child(
                                gpui_kit::component::h_flex()
                                    .id("tm-scroll-home")
                                    .h(px(24.))
                                    .px_2()
                                    .gap_1()
                                    .items_center()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(border_col)
                                    .bg(bg_col_btn.opacity(0.92))
                                    .shadow_sm()
                                    .cursor_pointer()
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .text_color(fg_col_btn)
                                    .hover(|s| s.opacity(1.0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|v, _, _, cx| {
                                            cx.stop_propagation();
                                            v.scroll_x = 0.0;
                                            cx.notify();
                                        }),
                                    )
                                    .child(crate::shell::icon("arrow-left").size(px(11.)))
                                    .child("回到行首"),
                            )
                        })
                        .when(scroll_off > 0, |row| {
                            row.child(
                                gpui_kit::component::h_flex()
                                    .id("tm-scroll-bottom")
                                    .h(px(24.))
                                    .px_2()
                                    .gap_1()
                                    .items_center()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(border_col)
                                    .bg(bg_col_btn.opacity(0.92))
                                    .shadow_sm()
                                    .cursor_pointer()
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .text_color(fg_col_btn)
                                    .hover(|s| s.opacity(1.0))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|v, _, _, cx| {
                                            cx.stop_propagation();
                                            v.scroll_to_bottom(cx);
                                        }),
                                    )
                                    .child(crate::shell::icon("arrow-down").size(px(11.)))
                                    .child("回到底部"),
                            )
                        }),
                )
            })
            .context_menu(move |menu, _, _| {
                let o_copy = menu_owner.clone();
                let o_paste = menu_owner.clone();
                let o_all = menu_owner.clone();
                let o_clear = menu_owner.clone();
                menu.item(
                    PopupMenuItem::new("复制  ⌘C")
                        .icon(crate::shell::menu_icon("copy"))
                        .on_click(move |_, _, cx| {
                            let _ = o_copy.update(cx, |v, cx| {
                                let text = v.copy_selection_or_screen();
                                if !text.is_empty() {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                                }
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("粘贴  ⌘V")
                        .icon(crate::shell::menu_icon("clipboard-paste"))
                        .disabled(!menu_running)
                        .on_click(move |_, _, cx| {
                            let _ = o_paste.update(cx, |v, cx| {
                                if let Some(text) =
                                    cx.read_from_clipboard().and_then(|it| it.text())
                                {
                                    v.paste_text(&text);
                                }
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("全选  ⌘A")
                        .icon(crate::shell::menu_icon("scan-text"))
                        .on_click(move |_, _, cx| {
                            let _ = o_all.update(cx, |v, cx| {
                                v.select_all(cx);
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("清空画面  ⌘K")
                        .icon(crate::shell::menu_icon("trash"))
                        .on_click(move |_, _, cx| {
                            let _ = o_clear.update(cx, |v, cx| {
                                v.clear_screen(cx);
                            });
                        }),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 压力测试：5 MiB 高密度 ANSI 256 色 + 中文 TUI 输出流下验证 `FairMutex` 读写公平性，
    /// 以及 4 线程 10,000 次 `AsyncWakeSignal::notify` 无丢唤醒。
    #[::core::prelude::v1::test]
    fn terminal_fair_mutex_5mb_ansi_stream_and_async_wake_signal_stress() {
        let rev = Arc::new(AtomicU64::new(0));
        let wake = Arc::new(AsyncWakeSignal::new());
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let writer_tx: PtyWriteTx = Arc::new(Mutex::new(Some(tx)));
        let proxy = TermEventProxy {
            writer_tx,
            rev: Arc::clone(&rev),
            wake: Arc::clone(&wake),
        };
        let cfg = TermConfig {
            scrolling_history: gitspace_workspace::TerminalPrefs::default().scrollback_lines,
            ..TermConfig::default()
        };
        let dims = TermDims {
            cols: 120,
            rows: 40,
        };
        let term = Arc::new(FairMutex::new(Term::new(cfg, &dims, proxy)));

        // 构造 64 KiB ANSI + 中文 TUI 块，共写入 5 MiB（80 块）
        let mut chunk = Vec::with_capacity(65_536);
        let mut line_no = 0usize;
        while chunk.len() < 65_536 {
            let line = format!(
                "\x1b[38;5;{}m[TUI-{line_no:05}]\x1b[0m \x1b[1;32m正常输出\x1b[0m 中文性能压测行 αβγδ\r\n",
                (line_no % 200) + 16
            );
            let remaining = 65_536 - chunk.len();
            let bytes = line.as_bytes();
            if bytes.len() <= remaining {
                chunk.extend_from_slice(bytes);
            } else {
                chunk.extend_from_slice(&bytes[..remaining]);
            }
            line_no += 1;
        }
        let chunk = Arc::new(chunk);
        let done = Arc::new(AtomicBool::new(false));

        let term_w = Arc::clone(&term);
        let chunk_w = Arc::clone(&chunk);
        let done_w = Arc::clone(&done);
        let t_start = Instant::now();
        let writer = std::thread::spawn(move || {
            let mut parser: Processor = Processor::new();
            for _ in 0..80usize {
                let mut t = term_w.lock_unfair();
                parser.advance(&mut *t, &chunk_w);
            }
            done_w.store(true, Ordering::Release);
        });

        let term_r = Arc::clone(&term);
        let done_r = Arc::clone(&done);
        let reader = std::thread::spawn(move || -> Vec<Duration> {
            let mut lats = Vec::with_capacity(100);
            while lats.len() < 100 {
                let t0 = Instant::now();
                let guard = term_r.lock();
                let _cells = guard.renderable_content().display_iter.count();
                drop(guard);
                lats.push(t0.elapsed());
                if done_r.load(Ordering::Acquire) && lats.len() >= 20 {
                    break;
                }
            }
            lats
        });

        assert!(writer.join().is_ok());
        let total_elapsed = t_start.elapsed();
        let mut r_lats: Vec<std::time::Duration> = reader.join().unwrap_or_default();
        assert!(!r_lats.is_empty());
        r_lats.sort();
        let p50_ms = r_lats[r_lats.len() / 2].as_secs_f64() * 1000.0;
        let p95_idx = ((r_lats.len() as f64) * 0.95).ceil() as usize;
        let p95_ms = r_lats[p95_idx.min(r_lats.len()).saturating_sub(1)].as_secs_f64() * 1000.0;
        let mb_per_s = 5.0 / total_elapsed.as_secs_f64().max(0.0001);
        drop(rx);

        // 验证 4 线程 × 2,500 次 AsyncWakeSignal 通知序号零丢失
        let sig = Arc::new(AsyncWakeSignal::new());
        let mut notifiers = Vec::new();
        for _ in 0..4usize {
            let s = Arc::clone(&sig);
            notifiers.push(std::thread::spawn(move || {
                for _ in 0..2_500usize {
                    s.notify();
                }
            }));
        }
        for n in notifiers {
            assert!(n.join().is_ok());
        }
        assert_eq!(sig.current(), 10_000);
        eprintln!(
            "[STRESS][desktop::terminal] 5MiB ANSI throughput={mb_per_s:.1}MiB/s elapsed={total_elapsed:?} \
             ui_reads={} p50={p50_ms:.2}ms p95={p95_ms:.2}ms wake_seq=10000",
            r_lats.len()
        );
    }

    fn test_term(cols: usize, rows: usize, history: usize) -> Term<TermEventProxy> {
        let (tx, _rx) = mpsc::channel::<Vec<u8>>();
        let proxy = TermEventProxy {
            writer_tx: Arc::new(Mutex::new(Some(tx))),
            rev: Arc::new(AtomicU64::new(0)),
            wake: Arc::new(AsyncWakeSignal::new()),
        };
        let cfg = TermConfig {
            scrolling_history: history,
            ..TermConfig::default()
        };
        let dims = TermDims { cols, rows };
        Term::new(cfg, &dims, proxy)
    }

    #[::core::prelude::v1::test]
    fn terminal_select_all_copies_normal_screen_without_trailing_spaces_or_blank_rows() {
        let mut term = test_term(40, 10, 100);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"line-1   \r\nline-2\t  \r\nline-3");
        select_all_in_term(&mut term);
        let copied = copy_selection_or_screen_from_term(&term, 10);
        assert_eq!(copied, "line-1\nline-2\nline-3");
    }

    #[::core::prelude::v1::test]
    fn terminal_select_all_includes_scrollback_history_and_resets_on_click() {
        let mut term = test_term(40, 10, 200);
        let mut parser: Processor = Processor::new();
        for i in 1..=50 {
            parser.advance(&mut term, format!("history-row-{i:02}\r\n").as_bytes());
        }
        assert!(term.grid().history_size() > 0);
        select_all_in_term(&mut term);
        let range = term.selection.as_ref().and_then(|s| s.to_range(&term));
        assert_eq!(range.map(|r| r.start.line), Some(term.topmost_line()));
        assert_eq!(range.map(|r| r.end.line), Some(term.bottommost_line()));
        let copied = copy_selection_or_screen_from_term(&term, 10);
        assert!(copied.contains("history-row-01"), "copied={copied}");
        assert!(copied.contains("history-row-50"), "copied={copied}");
        assert!(!copied.ends_with('\n'));
        // 模拟鼠标左键单击：重置为空选区。
        term.selection = Some(Selection::new(
            SelectionType::Simple,
            TermPoint::new(Line(0), Column(0)),
            TermSide::Left,
        ));
        assert!(
            term.selection
                .as_ref()
                .and_then(|s| s.to_range(&term))
                .is_none()
        );
    }

    #[::core::prelude::v1::test]
    fn terminal_select_all_alt_screen_excludes_primary_scrollback() {
        let mut term = test_term(40, 8, 100);
        let mut parser: Processor = Processor::new();
        for i in 1..=20 {
            parser.advance(&mut term, format!("primary-line-{i:02}\r\n").as_bytes());
        }
        assert!(term.grid().history_size() > 0);
        // 切入备用屏幕（vim/htop/less 等全屏程序）。
        parser.advance(&mut term, b"\x1b[?1049h\x1b[2J\x1b[HALT-SCREEN-CONTENT");
        assert!(term.mode().contains(TermMode::ALT_SCREEN));
        select_all_in_term(&mut term);
        let range = term.selection.as_ref().and_then(|s| s.to_range(&term));
        assert_eq!(range.map(|r| r.start.line), Some(Line(0)));
        assert_eq!(range.map(|r| r.end.line), Some(term.bottommost_line()));
        let copied = copy_selection_or_screen_from_term(&term, 8);
        assert_eq!(copied, "ALT-SCREEN-CONTENT");
        assert!(!copied.contains("primary-line"));
    }

    #[::core::prelude::v1::test]
    fn terminal_select_all_empty_screen_returns_empty_string() {
        let mut term = test_term(40, 10, 100);
        select_all_in_term(&mut term);
        assert_eq!(copy_selection_or_screen_from_term(&term, 10), "");
    }

    #[::core::prelude::v1::test]
    fn terminal_shortcut_cmd_a_ctrl_a_and_ime_guards() {
        let cmd = Modifiers {
            platform: true,
            ..Modifiers::default()
        };
        let cmd_shift = Modifiers {
            platform: true,
            shift: true,
            ..Modifiers::default()
        };
        let cmd_alt = Modifiers {
            platform: true,
            alt: true,
            ..Modifiers::default()
        };
        let cmd_ctrl = Modifiers {
            platform: true,
            control: true,
            ..Modifiers::default()
        };
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        assert_eq!(
            classify_terminal_shortcut("a", &cmd, false),
            TerminalShortcutAction::SelectAll
        );
        assert_eq!(
            classify_terminal_shortcut("A", &cmd, false),
            TerminalShortcutAction::SelectAll
        );
        assert_eq!(
            classify_terminal_shortcut("a", &cmd_shift, false),
            TerminalShortcutAction::None
        );
        assert_eq!(
            classify_terminal_shortcut("a", &cmd_alt, false),
            TerminalShortcutAction::None
        );
        assert_eq!(
            classify_terminal_shortcut("a", &cmd_ctrl, false),
            TerminalShortcutAction::None
        );
        assert_eq!(
            classify_terminal_shortcut("a", &ctrl, false),
            TerminalShortcutAction::CtrlByte(0x01)
        );
        assert_eq!(
            classify_terminal_shortcut("a", &cmd, true),
            TerminalShortcutAction::None
        );
    }
}
