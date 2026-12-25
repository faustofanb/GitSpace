//! 原生 GPUI 嵌入式终端视图（基于 `alacritty_terminal` + `portable-pty`）。
//! 支持持久交互式 Shell、直接运行快捷命令、ANSI 16/256/真彩色、
//! TUI 全屏程序、鼠标拖拽选择复制、滚轮回滚、中文 IME 组合输入与整棵子进程树安全回收。

use alacritty_terminal::{
    Term,
    event::{Event as TermEvent, EventListener},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point as TermPoint, Side as TermSide},
    selection::{Selection, SelectionType},
    term::{Config as TermConfig, TermMode, cell::Flags as CellFlags},
    vte::ansi::{Color as AnsiColor, CursorShape, NamedColor, Processor, Rgb},
};
use gitspace_workspace::{
    CicdToolchainConfig, build_effective_toolchain_env_for_dir, collect_descendant_tree,
    resolve_executable_in_path,
};
use gpui_kit::{component::ActiveTheme, prelude::FluentBuilder, *};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// 终端回滚缓冲行数（适配 16 GB 本机多会话内存预算）。
const SCROLLBACK_LINES: usize = 2_000;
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
/// 终端行高倍率。
const TERM_LINE_HEIGHT_RATIO: f32 = 1.48;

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

/// 终端事件监听器：实时转发 DSR/DA 响应到 PTY 写入端，防止交互 Shell 与 TUI 阻塞。
struct TermEventProxy {
    writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    rev: Arc<AtomicU64>,
    title: Arc<Mutex<Option<String>>>,
}

impl EventListener for TermEventProxy {
    fn send_event(&self, event: TermEvent) {
        match event {
            TermEvent::PtyWrite(text) => {
                if let Ok(mut guard) = self.writer.lock()
                    && let Some(w) = guard.as_mut()
                {
                    let _ = w.write_all(text.as_bytes());
                    let _ = w.flush();
                }
            }
            TermEvent::Title(t) => {
                if let Ok(mut guard) = self.title.lock() {
                    *guard = Some(t);
                }
                self.rev.fetch_add(1, Ordering::Relaxed);
            }
            TermEvent::ResetTitle => {
                if let Ok(mut guard) = self.title.lock() {
                    *guard = None;
                }
                self.rev.fetch_add(1, Ordering::Relaxed);
            }
            TermEvent::Wakeup | TermEvent::CursorBlinkingChange => {
                self.rev.fetch_add(1, Ordering::Relaxed);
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
            cell_h: TERM_FONT_SIZE * TERM_LINE_HEIGHT_RATIO,
            origin_x: TERM_PAD_X,
            origin_y: TERM_PAD_Y,
            rows: DEFAULT_ROWS,
            cols: DEFAULT_COLS,
        }
    }
}

/// 在后台安全终止 PTY 进程及其整个后代进程树（无 `unsafe`，通过 `/bin/kill` 派发信号）。
#[cfg(unix)]
fn terminate_pty_tree(
    root_pid: Option<u32>,
    pgid: Option<i32>,
    writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    killer: Arc<Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>>,
) {
    std::thread::spawn(move || {
        // 先收集子孙进程树，防止 root 退出后孤儿进程脱离 PPID 链。
        let (desc_pids, desc_pgids) = root_pid.map(collect_descendant_tree).unwrap_or_default();
        let own_pgid = std::process::Command::new("/bin/ps")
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

        if let Ok(mut guard) = writer.lock()
            && let Some(w) = guard.as_mut()
        {
            let _ = w.write_all(b"\x03");
            let _ = w.flush();
        }
        std::thread::sleep(Duration::from_millis(120));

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
        std::thread::sleep(Duration::from_millis(260));
        for g in &pgids {
            send_sig("-KILL", &format!("-{g}"));
        }
        for p in &desc_pids {
            send_sig("-KILL", &p.to_string());
        }
        if let Ok(mut guard) = killer.lock()
            && let Some(mut k) = guard.take()
        {
            let _ = k.kill();
        }
    });
}

#[cfg(not(unix))]
fn terminate_pty_tree(
    _root_pid: Option<u32>,
    _pgid: Option<i32>,
    writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    killer: Arc<Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>>,
) {
    std::thread::spawn(move || {
        if let Ok(mut guard) = writer.lock()
            && let Some(w) = guard.as_mut()
        {
            let _ = w.write_all(b"\x03");
            let _ = w.flush();
        }
        if let Ok(mut guard) = killer.lock()
            && let Some(mut k) = guard.take()
        {
            let _ = k.kill();
        }
    });
}

/// 将 `gitspace_workspace::build_effective_toolchain_env_for_dir` 结果装配进 PTY `CommandBuilder`。
fn build_pty_command(
    cwd: &Path,
    argv: Option<&[String]>,
    toolchain: &CicdToolchainConfig,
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
            let shell = std::env::var("SHELL")
                .ok()
                .filter(|s| Path::new(s).is_file())
                .unwrap_or_else(|| "/bin/zsh".to_owned());
            let mut b = CommandBuilder::new(&shell);
            b.arg("-i");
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
    cmd.env("LANG", "zh_CN.UTF-8");
    cmd.env_remove("CI");
    cmd.env_remove("CLAUDECODE");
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
}

/// 构建生成文件基线采集规格。
pub(super) type TerminalGenFilesSpec = (
    gitspace_workspace::LocalRegistry,
    gitspace_domain::WorkspaceKey,
    String,
    Arc<Mutex<Option<(PathBuf, Vec<String>, BTreeSet<String>)>>>,
);

/// 单次 PTY 终端会话实体：持有 `alacritty_terminal::Term`、PTY 句柄、IME 状态与选区。
pub(super) struct TerminalView {
    focus_handle: FocusHandle,
    term: Arc<Mutex<Term<TermEventProxy>>>,
    writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    killer: Arc<Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>>,
    child_pid: Arc<Mutex<Option<u32>>>,
    pgid: Arc<Mutex<Option<i32>>>,
    desired_size: Arc<Mutex<PtySize>>,
    rev: Arc<AtomicU64>,
    last_seen_rev: u64,
    running: Arc<AtomicBool>,
    last_seen_running: bool,
    exit_code: Arc<Mutex<Option<i32>>>,
    ended_elapsed_ms: Arc<Mutex<Option<u64>>>,
    started: Instant,
    cancelled: Arc<AtomicBool>,
    title: Arc<Mutex<Option<String>>>,
    error: Arc<Mutex<Option<String>>>,
    cwd: PathBuf,
    metrics: CellMetrics,
    last_bounds: Bounds<Pixels>,
    marked_text: Option<String>,
    dragging: bool,
    _poller: Task<()>,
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
        } = config;
        let focus_handle = cx.focus_handle();
        let rev = Arc::new(AtomicU64::new(1));
        let running = Arc::new(AtomicBool::new(true));
        let exit_code = Arc::new(Mutex::new(None));
        let ended_elapsed_ms = Arc::new(Mutex::new(None));
        let cancelled = Arc::new(AtomicBool::new(false));
        let title = Arc::new(Mutex::new(None));
        let error = Arc::new(Mutex::new(None));
        let writer: Arc<Mutex<Option<Box<dyn Write + Send>>>> = Arc::new(Mutex::new(None));
        let master_arc: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>> = Arc::new(Mutex::new(None));
        let killer_arc: Arc<Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>> =
            Arc::new(Mutex::new(None));
        let child_pid: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        let pgid: Arc<Mutex<Option<i32>>> = Arc::new(Mutex::new(None));
        let desired_size = Arc::new(Mutex::new(PtySize {
            rows: DEFAULT_ROWS,
            cols: DEFAULT_COLS,
            pixel_width: 0,
            pixel_height: 0,
        }));
        let started = Instant::now();

        let term_cfg = TermConfig {
            scrolling_history: SCROLLBACK_LINES,
            ..TermConfig::default()
        };
        let dims = TermDims {
            cols: usize::from(DEFAULT_COLS),
            rows: usize::from(DEFAULT_ROWS),
        };
        let proxy = TermEventProxy {
            writer: Arc::clone(&writer),
            rev: Arc::clone(&rev),
            title: Arc::clone(&title),
        };
        let term = Arc::new(Mutex::new(Term::new(term_cfg, &dims, proxy)));

        {
            let cwd_bg = cwd.clone();
            let term_bg = Arc::clone(&term);
            let writer_bg = Arc::clone(&writer);
            let master_bg = Arc::clone(&master_arc);
            let killer_bg = Arc::clone(&killer_arc);
            let pid_bg = Arc::clone(&child_pid);
            let pgid_bg = Arc::clone(&pgid);
            let size_bg = Arc::clone(&desired_size);
            let rev_bg = Arc::clone(&rev);
            let running_bg = Arc::clone(&running);
            let exit_bg = Arc::clone(&exit_code);
            let elapsed_bg = Arc::clone(&ended_elapsed_ms);
            let cancelled_bg = Arc::clone(&cancelled);
            let error_bg = Arc::clone(&error);
            std::thread::spawn(move || {
                let fail_with = |msg_prefix: &str, err_text: String| {
                    running_bg.store(false, Ordering::Release);
                    let full = format!("{msg_prefix} · {err_text}");
                    if let Ok(mut g) = error_bg.lock() {
                        *g = Some(full.clone());
                    }
                    if let Ok(mut g) = exit_bg.lock() {
                        *g = Some(-1);
                    }
                    if let Ok(mut g) = elapsed_bg.lock() {
                        *g = Some(started.elapsed().as_millis() as u64);
                    }
                    if let Ok(mut t) = term_bg.lock() {
                        let mut parser: Processor = Processor::new();
                        parser.advance(&mut *t, format!("{full}\r\n").as_bytes());
                    }
                    rev_bg.fetch_add(1, Ordering::Relaxed);
                };

                if cancelled_bg.load(Ordering::Acquire) {
                    running_bg.store(false, Ordering::Release);
                    rev_bg.fetch_add(1, Ordering::Relaxed);
                    return;
                }

                let toolchain = toolchain_source
                    .and_then(|(db, key)| db.load_cicd_config(key).ok())
                    .map(|c| c.toolchain)
                    .unwrap_or_default();

                if let Some((db, key, rel, gen_slot)) = gen_files_spec {
                    let patterns = db
                        .load_effective_policy_checked(key)
                        .map(|policy| {
                            gitspace_domain::policy::resolved_generated_files(&policy, &rel)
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
                    return;
                }

                let (cmd, _display) = build_pty_command(&cwd_bg, argv.as_deref(), &toolchain);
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
                                        Arc::clone(&writer_bg),
                                        Arc::clone(&killer_bg),
                                    );
                                    running_bg.store(false, Ordering::Release);
                                    rev_bg.fetch_add(1, Ordering::Relaxed);
                                    return;
                                }
                                match pair.master.take_writer() {
                                    Ok(w) => {
                                        if let Ok(mut g) = writer_bg.lock() {
                                            *g = Some(w);
                                        }
                                    }
                                    Err(e) => {
                                        if let Ok(mut g) = error_bg.lock() {
                                            *g = Some(format!("打开终端写入端失败 · {e}"));
                                        }
                                    }
                                }
                                match pair.master.try_clone_reader() {
                                    Ok(mut reader) => {
                                        let term_r = Arc::clone(&term_bg);
                                        let rev_r = Arc::clone(&rev_bg);
                                        std::thread::spawn(move || {
                                            let mut parser: Processor = Processor::new();
                                            let mut buf = [0u8; 8192];
                                            loop {
                                                match reader.read(&mut buf) {
                                                    Ok(0) => break,
                                                    Ok(n) => {
                                                        if let Ok(mut t) = term_r.lock() {
                                                            parser.advance(&mut *t, &buf[..n]);
                                                        }
                                                        rev_r.fetch_add(1, Ordering::Relaxed);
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
                                        });
                                    }
                                    Err(e) => {
                                        if let Ok(mut g) = error_bg.lock() {
                                            *g = Some(format!("打开终端读取端失败 · {e}"));
                                        }
                                    }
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
                                });
                            }
                            Err(e) => fail_with("启动终端进程失败", e.to_string()),
                        }
                    }
                    Err(e) => fail_with("初始化伪终端失败", e.to_string()),
                }
            });
        }

        // 自适应空闲退避轮询：活跃输出保持 33ms 流畅响应，空闲 >1s 降为 120ms，>5s 降为 250ms。
        let poller = cx.spawn(async move |owner, cx| {
            let mut idle_since: Option<Instant> = None;
            let mut interval = Duration::from_millis(33);
            loop {
                cx.background_executor().timer(interval).await;
                let state = owner.update(cx, |v, cx| {
                    let r = v.rev.load(Ordering::Relaxed);
                    let run = v.running.load(Ordering::Acquire);
                    let changed = r != v.last_seen_rev || run != v.last_seen_running;
                    if changed {
                        v.last_seen_rev = r;
                        v.last_seen_running = run;
                        cx.notify();
                    }
                    (changed, run || r != v.last_seen_rev)
                });
                match state {
                    Ok((changed, true)) => {
                        if changed {
                            idle_since = None;
                            interval = Duration::from_millis(33);
                        } else {
                            let elapsed = idle_since.get_or_insert_with(Instant::now).elapsed();
                            interval = if elapsed < Duration::from_secs(1) {
                                Duration::from_millis(33)
                            } else if elapsed < Duration::from_secs(5) {
                                Duration::from_millis(120)
                            } else {
                                Duration::from_millis(250)
                            };
                        }
                    }
                    _ => break,
                }
            }
        });

        Self {
            focus_handle,
            term,
            writer,
            master: master_arc,
            killer: killer_arc,
            child_pid,
            pgid,
            desired_size,
            rev,
            last_seen_rev: 0,
            running,
            last_seen_running: true,
            exit_code,
            ended_elapsed_ms,
            started,
            cancelled,
            title,
            error,
            cwd,
            metrics: CellMetrics::default(),
            last_bounds: Bounds::default(),
            marked_text: None,
            dragging: false,
            _poller: poller,
        }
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

    /// 启动错误信息（若存在）。
    #[allow(dead_code)]
    pub(super) fn error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|g| g.clone())
    }

    /// 获取最近由 OSC 标题转义序列设置的标题。
    #[allow(dead_code)]
    pub(super) fn title(&self) -> Option<String> {
        self.title.lock().ok().and_then(|g| g.clone())
    }

    /// 工作目录。
    #[allow(dead_code)]
    pub(super) fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// 向 PTY 写入原始字节。
    pub(super) fn write_bytes(&self, bytes: &[u8]) {
        if bytes.is_empty() || !self.is_running() {
            return;
        }
        if let Ok(mut guard) = self.writer.lock()
            && let Some(w) = guard.as_mut()
        {
            let _ = w.write_all(bytes);
            let _ = w.flush();
        }
    }

    /// 粘贴文本（若程序开启了 `BRACKETED_PASTE` 则自动包裹转义序列）。
    fn paste_text(&self, text: &str) {
        if text.is_empty() || !self.is_running() {
            return;
        }
        let bracketed = self
            .term
            .lock()
            .ok()
            .is_some_and(|t| t.mode().contains(TermMode::BRACKETED_PASTE));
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

    /// 复制当前选区文本；若无选区则回退复制当前屏幕可见文本。
    pub(super) fn copy_selection_or_screen(&self) -> String {
        let Ok(t) = self.term.lock() else {
            return String::new();
        };
        if let Some(sel) = t.selection_to_string()
            && !sel.is_empty()
        {
            return sel;
        }
        let content = t.renderable_content();
        let rows = usize::from(self.metrics.rows);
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

    /// 返回当前回滚偏移行数（0 表示位于底部最新输出）。
    pub(super) fn scroll_offset(&self) -> usize {
        self.term
            .lock()
            .ok()
            .map_or(0, |t| t.grid().display_offset())
    }

    /// 一键回滚到终端底部最新输出。
    pub(super) fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        if let Ok(mut t) = self.term.lock() {
            t.scroll_display(Scroll::Bottom);
        }
        self.rev.fetch_add(1, Ordering::Relaxed);
        cx.notify();
    }

    /// 清空回滚与屏幕缓冲（等效于 `Cmd+K` / `clear`）。
    pub(super) fn clear_screen(&mut self, cx: &mut Context<Self>) {
        if let Ok(mut t) = self.term.lock() {
            t.grid_mut().clear_history();
            t.grid_mut().reset_region(..);
            t.selection = None;
            t.scroll_display(Scroll::Bottom);
        }
        self.write_bytes(b"\x0c");
        self.rev.fetch_add(1, Ordering::Relaxed);
        cx.notify();
    }

    /// 请求安全中止终端进程及其所有子孙进程组。
    pub(super) fn terminate(&mut self, cx: &mut Context<Self>) {
        if !self.running.load(Ordering::Acquire) {
            return;
        }
        self.cancelled.store(true, Ordering::Relaxed);
        let pid_val = self.child_pid.lock().ok().and_then(|g| *g);
        let pgid_val = self.pgid.lock().ok().and_then(|g| *g);
        terminate_pty_tree(
            pid_val,
            pgid_val,
            Arc::clone(&self.writer),
            Arc::clone(&self.killer),
        );
        self.rev.fetch_add(1, Ordering::Relaxed);
        cx.notify();
    }

    /// 根据当前画布像素尺寸动态调整 PTY 与 `Term` 行列数（触发 `SIGWINCH`）。
    fn resize_to_bounds(&mut self, bounds: Bounds<Pixels>, cell_w: f32, cell_h: f32) {
        let usable_w = (f32::from(bounds.size.width) - TERM_PAD_X * 2.0).max(cell_w * 20.0);
        let usable_h = (f32::from(bounds.size.height) - TERM_PAD_Y * 2.0).max(cell_h * 4.0);
        let new_cols = (usable_w / cell_w).floor().clamp(20.0, 500.0) as u16;
        let new_rows = (usable_h / cell_h).floor().clamp(4.0, 200.0) as u16;
        self.last_bounds = bounds;
        self.metrics.cell_w = cell_w;
        self.metrics.cell_h = cell_h;
        self.metrics.origin_x = f32::from(bounds.origin.x) + TERM_PAD_X;
        self.metrics.origin_y = f32::from(bounds.origin.y) + TERM_PAD_Y;

        if new_cols != self.metrics.cols || new_rows != self.metrics.rows {
            self.metrics.cols = new_cols;
            self.metrics.rows = new_rows;
            if let Ok(mut t) = self.term.lock() {
                t.resize(TermDims {
                    cols: usize::from(new_cols),
                    rows: usize::from(new_rows),
                });
            }
            let pty_size = PtySize {
                rows: new_rows,
                cols: new_cols,
                pixel_width: 0,
                pixel_height: 0,
            };
            if let Ok(mut ds) = self.desired_size.lock() {
                *ds = pty_size;
            }
            if let Ok(m_guard) = self.master.lock()
                && let Some(m) = m_guard.as_ref()
            {
                let _ = m.resize(pty_size);
            }
        }
    }

    /// 将屏幕像素坐标换算为终端网格点与左右半格侧。
    fn pixel_to_point(&self, pos: Point<Pixels>) -> (TermPoint, TermSide) {
        let rel_x = (f32::from(pos.x) - self.metrics.origin_x).max(0.0);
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
        let display_offset = self
            .term
            .lock()
            .ok()
            .map(|t| t.grid().display_offset() as i32)
            .unwrap_or(0);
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

        if mods.platform {
            match key {
                "c" => {
                    let text = self.copy_selection_or_screen();
                    if !text.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                    cx.stop_propagation();
                    return;
                }
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|it| it.text()) {
                        self.paste_text(&text);
                    }
                    cx.stop_propagation();
                    return;
                }
                "k" => {
                    self.clear_screen(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => return,
            }
        }

        if mods.control && !mods.alt {
            if key.len() == 1 {
                let b = key.as_bytes()[0].to_ascii_lowercase();
                if b.is_ascii_lowercase() {
                    self.write_bytes(&[b - b'a' + 1]);
                    cx.stop_propagation();
                    return;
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
                    self.write_bytes(&[code]);
                    cx.stop_propagation();
                    return;
                }
            } else if key == "space" {
                self.write_bytes(&[0]);
                cx.stop_propagation();
                return;
            }
        }

        let app_cursor = self
            .term
            .lock()
            .ok()
            .is_some_and(|t| t.mode().contains(TermMode::APP_CURSOR));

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
            if let Ok(mut t) = self.term.lock() {
                t.scroll_display(Scroll::Bottom);
            }
            cx.stop_propagation();
            return;
        }

        if mods.alt && !mods.control && key.len() == 1 && key.is_ascii() {
            let ch = key.as_bytes()[0];
            self.write_bytes(&[0x1b, ch]);
            cx.stop_propagation();
        }
        // 普通可打印字符不 stop_propagation，交由 ElementInputHandler -> EntityInputHandler 处理。
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        if self.running.load(Ordering::Acquire) {
            self.cancelled.store(true, Ordering::Relaxed);
            let pid_val = self.child_pid.lock().ok().and_then(|g| *g);
            let pgid_val = self.pgid.lock().ok().and_then(|g| *g);
            terminate_pty_tree(
                pid_val,
                pgid_val,
                Arc::clone(&self.writer),
                Arc::clone(&self.killer),
            );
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
            if let Ok(mut t) = self.term.lock() {
                t.scroll_display(Scroll::Bottom);
            }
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
        let (col, row) = self
            .term
            .lock()
            .ok()
            .map(|t| {
                let c = t.renderable_content();
                let r = c.cursor.point.line.0 + c.display_offset as i32;
                (c.cursor.point.column.0 as f32, r.max(0) as f32)
            })
            .unwrap_or((0.0, 0.0));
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
        let font_family = cx.theme().mono_font_family.clone();
        let term_px = f32::from(cx.theme().mono_font_size).clamp(10.0, 20.0);
        let font_size = px(term_px);
        let line_height = px(term_px * TERM_LINE_HEIGHT_RATIO);
        let view_entity = cx.entity().clone();
        let focus_handle = self.focus_handle.clone();
        let is_focused = self.focus_handle.is_focused(window);
        let term_arc = Arc::clone(&self.term);
        let marked_text = self.marked_text.clone();
        let bg = palette.bg;
        let is_running = self.is_running();
        let scroll_off = self.scroll_offset();
        let border_col = cx.theme().border;
        let fg_col_btn = cx.theme().foreground;
        let bg_col_btn = cx.theme().background;
        let muted_fg = cx.theme().muted_foreground;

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
                    if let Ok(mut t) = v.term.lock() {
                        t.selection = Some(Selection::new(ty, pt, side));
                    }
                    v.dragging = true;
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                if !v.dragging {
                    return;
                }
                let (pt, side) = v.pixel_to_point(ev.position);
                if let Ok(mut t) = v.term.lock()
                    && let Some(sel) = t.selection.as_mut()
                {
                    sel.update(pt, side);
                }
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| {
                    if v.dragging {
                        v.dragging = false;
                        cx.notify();
                    }
                }),
            )
            .on_scroll(cx.listener(|v, ev: &ScrollEvent, _, cx| {
                let delta_lines = match ev.delta {
                    ScrollDelta::Lines(p) => p.y.round() as i32,
                    ScrollDelta::Pixels(p) => {
                        (f32::from(p.y) / v.metrics.cell_h.max(1.0)).round() as i32
                    }
                };
                if delta_lines != 0 {
                    if let Ok(mut t) = v.term.lock() {
                        t.scroll_display(Scroll::Delta(delta_lines));
                    }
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
                            let cell_w = f32::from(shaped_m.width).max(6.0);
                            let cell_h = term_px * TERM_LINE_HEIGHT_RATIO;
                            view_pre.update(cx, |v, _| {
                                v.resize_to_bounds(bounds, cell_w, cell_h);
                            });
                            (cell_w, cell_h)
                        }
                    },
                    move |bounds, (cell_w, cell_h), window, cx| {
                        let input_handler = ElementInputHandler::new(bounds, view_entity.clone());
                        window.handle_input(&focus_handle, input_handler, cx);

                        let origin_x = f32::from(bounds.origin.x) + TERM_PAD_X;
                        let origin_y = f32::from(bounds.origin.y) + TERM_PAD_Y;

                        // 终端背景底色
                        window.paint_quad(fill(bounds, palette.bg));

                        let (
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
                            let Ok(term) = term_arc.lock() else {
                                return;
                            };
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
                                    sel_quads.push((
                                        origin_x + c as f32 * cell_w,
                                        origin_y + r as f32 * cell_h,
                                        cell_w * w_mul,
                                    ));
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
                                    bg_quads.push((
                                        origin_x + c as f32 * cell_w,
                                        origin_y + r as f32 * cell_h,
                                        cell_w * w_mul,
                                        bg_col,
                                    ));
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
                                let underline = flags.contains(CellFlags::UNDERLINE).then_some(
                                    UnderlineStyle {
                                        thickness: px(1.0),
                                        color: Some(fg_col),
                                        wavy: false,
                                    },
                                );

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

                        // 先画单元格背景色与选区高亮，再画文字
                        for (x, y, w, color) in bg_quads {
                            window.paint_quad(fill(
                                Bounds::new(point(px(x), px(y)), size(px(w + 0.5), px(cell_h))),
                                color,
                            ));
                        }
                        for (x, y, w) in sel_quads {
                            window.paint_quad(fill(
                                Bounds::new(point(px(x), px(y)), size(px(w + 0.5), px(cell_h))),
                                palette.selection,
                            ));
                        }

                        for (r, (text, runs)) in row_texts.into_iter().zip(row_runs).enumerate() {
                            if text.is_empty() || runs.is_empty() {
                                continue;
                            }
                            let shaped = window.text_system().shape_line(
                                SharedString::from(text),
                                font_size,
                                &runs,
                                None,
                            );
                            let _ = shaped.paint(
                                point(px(origin_x), px(origin_y + r as f32 * cell_h)),
                                line_height,
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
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
                                window.paint_quad(fill(cur_bounds, palette.cursor.opacity(0.45)));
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
            .when(scroll_off > 0, |root| {
                root.child(
                    gpui_kit::component::h_flex()
                        .id("tm-scroll-bottom")
                        .absolute()
                        .bottom_2()
                        .right_3()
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
            })
    }
}
