use memfd::MemfdOptions;
use std::borrow::Cow;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xfixes::{self, ConnectionExt as XfixesConnectionExt, SelectionEventMask};
use x11rb::protocol::xproto::ConnectionExt as XprotoConnectionExt;
use x11rb::rust_connection::RustConnection;
use xxhash_rust::xxh3::xxh3_128;

struct SyncState {
    last_dir: Option<SyncDir>,
    last_time: i64,
    last_sync_hash: u128,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessMode {
    UriList,
    Text,
    Raw,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncDir {
    X2W,
    W2X,
}

#[derive(Clone, Copy)]
struct X11ClipboardSpec {
    source_mime: &'static str,
    sync_mime: &'static str,
    process_mode: ProcessMode,
}

#[derive(Clone, Copy)]
struct WaylandClipboardSpec {
    sync_mime: &'static str,
    process_mode: ProcessMode,
}

const EMPTY_HASH: u128 = 0;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
// xclip/wl-copy 每次读写都会新建一个进程去当“选区所有者”，旧进程退出与新进程
// 接管之间存在几毫秒到上百毫秒的空档；此时 xclip -t TARGETS -o 会以退出码 1
// 失败（cannot convert CLIPBOARD selection to target 'TARGETS'）。这不是服务故障，
// 但只读一次就放弃会漏掉这次剪贴板变化，因此这里做短间隔重试。
const READ_ATTEMPTS: u32 = 5;
const READ_RETRY_DELAY: Duration = Duration::from_millis(40);
// 自写回声保护窗口：只用于阻断“写 A→A 回读自身内容”的往返循环。
// 原来的 1000ms 会把用户在同步后 1 秒内的复制直接吞掉，这里收窄到 200ms。
const ECHO_GUARD_MS: i64 = 200;
// GNOME（mutter 51）的 Xwayland 选择桥接会在 Wayland 剪贴板变化约 150ms 后接管
// X11 的 CLIPBOARD，但它的窗口只声明 `_WL_SELECTION = TARGETS, UTF8_STRING`，
// 却不响应任何转换请求。结果是：工具写 Wayland 之后 X11 侧反而无法粘贴，下一次
// 读取 TARGETS 也会失败。因此写 Wayland 后等一会儿，再把同一份内容写回 X11。
const X11_REASSERT_DELAY: Duration = Duration::from_millis(300);
// 注意顺序：图片目标必须排在 text/uri-list 之前。
// QQ/浏览器等应用复制图片时，往往同时提供 image/png 和指向临时文件的 text/uri-list；
// 如果先匹配 uri-list，图片就会被降级成“文件路径”，对端只能拿到路径，图片和 GIF 都会丢。
// 注意顺序：图片目标必须排在 x-special/gnome-copied-files 和 text/uri-list 之前。
// QQ/浏览器复制图片时，会同时提供 image/png 和指向临时文件的路径列表；若先匹配路径，
// 图片就被降级成“文件路径”，对端只剩路径，图片/GIF 全丢。
const X11_CLIPBOARD_RULES: &[(&str, X11ClipboardSpec)] = &[
    (
        "image/gif",
        X11ClipboardSpec {
            source_mime: "image/gif",
            sync_mime: "image/gif",
            process_mode: ProcessMode::Raw,
        },
    ),
    (
        "image/png",
        X11ClipboardSpec {
            source_mime: "image/png",
            sync_mime: "image/png",
            process_mode: ProcessMode::Raw,
        },
    ),
    (
        "image/jpeg",
        X11ClipboardSpec {
            source_mime: "image/jpeg",
            sync_mime: "image/jpeg",
            process_mode: ProcessMode::Raw,
        },
    ),
    (
        "image/webp",
        X11ClipboardSpec {
            source_mime: "image/webp",
            sync_mime: "image/webp",
            process_mode: ProcessMode::Raw,
        },
    ),
    (
        "image/bmp",
        X11ClipboardSpec {
            source_mime: "image/bmp",
            sync_mime: "image/bmp",
            process_mode: ProcessMode::Raw,
        },
    ),
    (
        "x-special/gnome-copied-files",
        X11ClipboardSpec {
            source_mime: "x-special/gnome-copied-files",
            sync_mime: "text/uri-list",
            process_mode: ProcessMode::UriList,
        },
    ),
    (
        "application/x-qt-image",
        X11ClipboardSpec {
            source_mime: "text/uri-list",
            sync_mime: "text/uri-list",
            process_mode: ProcessMode::UriList,
        },
    ),
    (
        "text/uri-list",
        X11ClipboardSpec {
            source_mime: "text/uri-list",
            sync_mime: "text/uri-list",
            process_mode: ProcessMode::UriList,
        },
    ),
    (
        "text/plain;charset=utf-8",
        X11ClipboardSpec {
            source_mime: "text/plain;charset=utf-8",
            sync_mime: "text/plain",
            process_mode: ProcessMode::Text,
        },
    ),
    (
        "UTF8_STRING",
        X11ClipboardSpec {
            source_mime: "UTF8_STRING",
            sync_mime: "text/plain",
            process_mode: ProcessMode::Text,
        },
    ),
    (
        "STRING",
        X11ClipboardSpec {
            source_mime: "STRING",
            sync_mime: "text/plain",
            process_mode: ProcessMode::Text,
        },
    ),
    (
        "text/plain",
        X11ClipboardSpec {
            source_mime: "text/plain",
            sync_mime: "text/plain",
            process_mode: ProcessMode::Text,
        },
    ),
    (
        "text/html",
        X11ClipboardSpec {
            source_mime: "text/html",
            sync_mime: "text/html",
            process_mode: ProcessMode::Raw,
        },
    ),
];
// Wayland 侧同样优先图片，避免把图片同步成路径。
// QQ/浏览器复制图片时，会同时提供 image/png 和指向临时文件的路径列表；若先匹配路径，
// 图片就被降级成“文件路径”，对端只剩路径，图片/GIF 全丢。
const WAYLAND_CLIPBOARD_RULES: &[(&str, WaylandClipboardSpec)] = &[
    (
        "image/gif",
        WaylandClipboardSpec {
            sync_mime: "image/gif",
            process_mode: ProcessMode::Raw,
        },
    ),
    (
        "image/png",
        WaylandClipboardSpec {
            sync_mime: "image/png",
            process_mode: ProcessMode::Raw,
        },
    ),
    (
        "image/jpeg",
        WaylandClipboardSpec {
            sync_mime: "image/jpeg",
            process_mode: ProcessMode::Raw,
        },
    ),
    (
        "image/webp",
        WaylandClipboardSpec {
            sync_mime: "image/webp",
            process_mode: ProcessMode::Raw,
        },
    ),
    (
        "image/bmp",
        WaylandClipboardSpec {
            sync_mime: "image/bmp",
            process_mode: ProcessMode::Raw,
        },
    ),
    (
        "application/x-qt-image",
        WaylandClipboardSpec {
            sync_mime: "application/x-qt-image",
            process_mode: ProcessMode::UriList,
        },
    ),
    (
        "text/uri-list",
        WaylandClipboardSpec {
            sync_mime: "text/uri-list",
            process_mode: ProcessMode::UriList,
        },
    ),
    (
        "text/plain;charset=utf-8",
        WaylandClipboardSpec {
            sync_mime: "text/plain;charset=utf-8",
            process_mode: ProcessMode::Text,
        },
    ),
    (
        "UTF8_STRING",
        WaylandClipboardSpec {
            sync_mime: "UTF8_STRING",
            process_mode: ProcessMode::Text,
        },
    ),
    (
        "STRING",
        WaylandClipboardSpec {
            sync_mime: "STRING",
            process_mode: ProcessMode::Text,
        },
    ),
    (
        "text/plain",
        WaylandClipboardSpec {
            sync_mime: "text/plain",
            process_mode: ProcessMode::Text,
        },
    ),
    (
        "text/html",
        WaylandClipboardSpec {
            sync_mime: "text/html",
            process_mode: ProcessMode::Raw,
        },
    ),
];

fn log(level: &str, msg: &str) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() % 86_400)
        .unwrap_or(0);
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    println!("[{h:02}:{m:02}:{s:02}] [{level}] {msg}");
}

fn get_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// 优化 1：零拷贝 Hash，拒绝为大图片分配多余内存
fn calc_hash(data: &[u8], process_mode: ProcessMode) -> u128 {
    if data.is_empty() {
        return EMPTY_HASH;
    }

    match process_mode {
        ProcessMode::UriList => {
            let s = String::from_utf8_lossy(data);
            let mut result = String::new();
            for line in s.lines() {
                let trimmed = line.trim();
                if trimmed == "copy" || trimmed == "cut" {
                    continue;
                }
                result.push_str(trimmed.trim_start_matches("file://"));
            }
            let processed = result.replace("\n", "").replace("\r", "").into_bytes();
            if processed.is_empty() {
                EMPTY_HASH
            } else {
                xxh3_128(&processed)
            }
        }
        ProcessMode::Text => {
            let s = String::from_utf8_lossy(data);
            let result: String = s
                .chars()
                .filter(|c| *c != '\0' && *c != '\n' && *c != '\r' && *c != ' ' && *c != '\t')
                .collect();
            let processed = result.into_bytes();
            if processed.is_empty() {
                EMPTY_HASH
            } else {
                xxh3_128(&processed)
            }
        }
        ProcessMode::Raw => xxh3_128(data),
    }
}

fn detect_x11_clipboard_spec(types_str: &str) -> Option<X11ClipboardSpec> {
    X11_CLIPBOARD_RULES
        .iter()
        .find_map(|(needle, spec)| types_str.contains(needle).then_some(*spec))
}

fn detect_wayland_clipboard_spec(types_str: &str) -> Option<WaylandClipboardSpec> {
    WAYLAND_CLIPBOARD_RULES
        .iter()
        .find_map(|(needle, spec)| types_str.contains(needle).then_some(*spec))
}

fn normalize_uri_list(data: &[u8]) -> Vec<u8> {
    let s = String::from_utf8_lossy(data);
    let mut res = String::new();
    for line in s.lines() {
        if line == "copy" || line == "cut" {
            continue;
        }
        if line.starts_with('/') {
            res.push_str("file:///");
            res.push_str(&line[1..]);
        } else {
            res.push_str(line);
        }
        res.push('\n');
    }
    res.into_bytes()
}

fn needs_uri_normalization(mode: ProcessMode) -> bool {
    mode == ProcessMode::UriList
}

fn should_skip_recent(state: &SyncState, dir: SyncDir, now: i64) -> bool {
    state.last_dir
        == Some(match dir {
            SyncDir::X2W => SyncDir::W2X,
            SyncDir::W2X => SyncDir::X2W,
        })
        && now - state.last_time < ECHO_GUARD_MS
}

fn precheck_sync(state: &Arc<Mutex<SyncState>>, dir: SyncDir) -> bool {
    let state = state.lock().unwrap();
    should_skip_recent(&state, dir, get_ms())
}

fn begin_sync(state: &Arc<Mutex<SyncState>>, dir: SyncDir, hash: u128) -> bool {
    let mut state = state.lock().unwrap();
    let now = get_ms();
    if should_skip_recent(&state, dir, now) || state.last_sync_hash == hash {
        return false;
    }
    state.last_dir = Some(dir);
    state.last_time = now;
    // 在写入触发对向事件前记录 hash，避免大图片写入期间回读同一份数据。
    state.last_sync_hash = hash;
    true
}

fn read_clipboard_retry(cmd: &str, args: &[&str], attempts: u32) -> Result<Vec<u8>, String> {
    let attempts = attempts.max(1);
    let mut last_err = String::new();
    for attempt in 1..=attempts {
        match read_clipboard(cmd, args) {
            Ok(data) => return Ok(data),
            Err(err) => {
                // 超时代表对端不响应，重试只会把等待时间成倍拉长，直接放弃。
                if err.contains("超时") {
                    return Err(err);
                }
                last_err = err;
                if attempt < attempts {
                    thread::sleep(READ_RETRY_DELAY);
                }
            }
        }
    }
    Err(last_err)
}

fn read_or_log(cmd: &str, args: &[&str], context: &str, attempts: u32) -> Option<Vec<u8>> {
    match read_clipboard_retry(cmd, args, attempts) {
        Ok(data) => Some(data),
        Err(err) => {
            log("WARN", &format!("{context}: {err}"));
            None
        }
    }
}

fn debug_log(msg: &str) {
    if env::var_os("CLIPSYNC_DEBUG").is_some() {
        log("DEBUG", msg);
    }
}

fn x11_clipboard_serves() -> bool {
    read_clipboard_retry(
        "xclip",
        &["-selection", "clipboard", "-t", "TARGETS", "-o"],
        2,
    )
    .is_ok()
}

fn gif_path_from_uri_text(text: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line == "copy" || line == "cut" {
            continue;
        }
        let path = line.strip_prefix("file://").unwrap_or(line);
        if path.to_ascii_lowercase().ends_with(".gif") {
            return Some(path.to_string());
        }
    }
    None
}

// QQ 复制 GIF 时同样只给 image/png（静态首帧）和指向 .gif 的路径；
// 路径指向真实 GIF 文件时改按 image/gif 同步，保留动画。
fn read_gif_file_from_uri_list(types_str: &str) -> Option<Vec<u8>> {
    let mime = if types_str.contains("x-special/gnome-copied-files") {
        "x-special/gnome-copied-files"
    } else if types_str.contains("text/uri-list") {
        "text/uri-list"
    } else {
        return None;
    };
    let raw = read_clipboard_retry("xclip", &["-sel", "clip", "-o", "-t", mime], 3)
        .map_err(|err| debug_log(&format!("读取 GIF 路径失败: {err}")))
        .ok()?;
    let text = String::from_utf8_lossy(&raw);
    let path = gif_path_from_uri_text(&text)?;
    let data = fs::read(&path).ok()?;
    if data.starts_with(b"GIF8") {
        Some(data)
    } else {
        None
    }
}

fn reassert_x11_clipboard(
    state: &Arc<Mutex<SyncState>>,
    mime: &str,
    data: &[u8],
    process_mode: ProcessMode,
    force: bool,
) {
    thread::sleep(X11_REASSERT_DELAY);
    // force 用于 GIF：X11 侧原来只有静态 PNG，必须主动改成 GIF，
    // 这样 mutter 的 X11→Wayland 桥接才会把带动画的数据镜像到 Wayland。
    if !force && x11_clipboard_serves() {
        return;
    }
    if !write_or_log(
        "xclip",
        &["-sel", "clip", "-i", "-t", mime],
        data,
        "回写 X11 剪贴板失败",
    ) {
        return;
    }
    // 回写的是 X11 侧的原始表示（GIF 场景下仍是 PNG），把状态同步成它，
    // 避免这次回写被当成新的 X11 复制，反过来把 Wayland 上的 GIF 覆盖成静态图。
    let hash = calc_hash(data, process_mode);
    let mut state = state.lock().unwrap();
    state.last_dir = Some(SyncDir::W2X);
    state.last_time = get_ms();
    state.last_sync_hash = hash;
}

fn write_or_log(cmd: &str, args: &[&str], data: &[u8], context: &str) -> bool {
    match write_clipboard(cmd, args, data) {
        Ok(()) => true,
        Err(err) => {
            log("WARN", &format!("{context}: {err}"));
            false
        }
    }
}

// ==========================================
// 核心机制：无管道读取与写入 (基于 memfd)
// ==========================================

fn wait_child_with_timeout(child: &mut std::process::Child, cmd: &str) -> Result<(), String> {
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                return Err(format!("{cmd} 退出失败: {status}"));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{cmd} 执行超时"));
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => return Err(format!("{cmd} 等待失败: {err}")),
        }
    }
}

fn read_clipboard(cmd: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let Ok(mfd) = MemfdOptions::default().create("clip_read") else {
        return Err("创建 memfd 失败".to_string());
    };
    let file = mfd.into_file();
    let Ok(file_out) = file.try_clone() else {
        return Err("复制 memfd 句柄失败".to_string());
    };

    let mut child = Command::new(cmd)
        .args(args)
        .stdout(Stdio::from(file_out))
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("启动 {cmd} 失败: {e}"))?;
    wait_child_with_timeout(&mut child, cmd)?;

    let mut data = Vec::new();
    let mut file_read = file;
    file_read
        .seek(SeekFrom::Start(0))
        .map_err(|e| format!("重置 {cmd} 输出游标失败: {e}"))?;
    file_read
        .read_to_end(&mut data)
        .map_err(|e| format!("读取 {cmd} 输出失败: {e}"))?;
    Ok(data)
}

fn write_clipboard(cmd: &str, args: &[&str], data: &[u8]) -> Result<(), String> {
    let Ok(mfd) = MemfdOptions::default().create("clip_write") else {
        return Err("创建 memfd 失败".to_string());
    };
    let mut file = mfd.into_file();
    file.write_all(data)
        .map_err(|e| format!("写入 {cmd} 输入失败: {e}"))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("重置 {cmd} 输入游标失败: {e}"))?;

    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::from(file))
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("启动 {cmd} 失败: {e}"))?;
    wait_child_with_timeout(&mut child, cmd)
}

fn get_xdg_runtime_dir() -> String {
    if let Ok(dir) = env::var("XDG_RUNTIME_DIR") {
        return dir;
    }
    format!("/run/user/{}", unsafe { libc::getuid() })
}

fn connect_x11_clipboard_watcher(display: &str) -> Result<RustConnection, String> {
    let (conn, screen_num) =
        x11rb::connect(Some(display)).map_err(|e| format!("X11 连接失败: {e}"))?;
    init_xfixes_clipboard_watch(&conn, screen_num)?;
    Ok(conn)
}

fn wait_for_x11_clipboard_event(conn: &RustConnection) -> Result<(), String> {
    loop {
        let event = conn
            .wait_for_event()
            .map_err(|e| format!("等待 X11 事件失败: {e}"))?;

        if let x11rb::protocol::Event::XfixesSelectionNotify(_) = event {
            return Ok(());
        }
    }
}

fn init_xfixes_clipboard_watch(conn: &RustConnection, screen_num: usize) -> Result<(), String> {
    conn.extension_information(xfixes::X11_EXTENSION_NAME)
        .map_err(|e| format!("查询 XFixes 扩展失败: {e}"))?
        .ok_or_else(|| "X11 服务器未提供 XFixes 扩展".to_string())?;

    conn.xfixes_query_version(5, 0)
        .map_err(|e| format!("XFixes 版本协商失败: {e}"))?
        .reply()
        .map_err(|e| format!("获取 XFixes 版本回复失败: {e}"))?;

    let clipboard = conn
        .intern_atom(false, b"CLIPBOARD")
        .map_err(|e| format!("查询 CLIPBOARD atom 失败: {e}"))?
        .reply()
        .map_err(|e| format!("获取 CLIPBOARD atom 回复失败: {e}"))?
        .atom;

    let screen = &conn.setup().roots[screen_num];
    conn.xfixes_select_selection_input(
        screen.root,
        clipboard,
        SelectionEventMask::SET_SELECTION_OWNER
            | SelectionEventMask::SELECTION_WINDOW_DESTROY
            | SelectionEventMask::SELECTION_CLIENT_CLOSE,
    )
    .map_err(|e| format!("注册 X11 剪贴板监听失败: {e}"))?;

    conn.flush()
        .map_err(|e| format!("刷新 X11 请求失败: {e}"))?;
    Ok(())
}

fn main() {
    let xdg_runtime_dir = get_xdg_runtime_dir();
    env::set_var("XDG_RUNTIME_DIR", &xdg_runtime_dir);

    if env::var("XAUTHORITY").is_err() {
        if let Ok(home) = env::var("HOME") {
            let candidate = format!("{}/.Xauthority", home);
            if std::path::Path::new(&candidate).exists() {
                env::set_var("XAUTHORITY", candidate);
            }
        }
    }

    let mut wayland_display = env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let mut display = env::var("DISPLAY").unwrap_or_default();

    if wayland_display.is_empty() {
        if let Ok(entries) = fs::read_dir(&xdg_runtime_dir) {
            for entry in entries.flatten() {
                let file_name = entry.file_name().into_string().unwrap_or_default();
                if file_name.starts_with("wayland-") && !file_name.contains('.') {
                    if Command::new("wl-paste")
                        .env("WAYLAND_DISPLAY", &file_name)
                        .arg("--list-types")
                        .output()
                        .is_ok()
                    {
                        wayland_display = file_name;
                        break;
                    }
                }
            }
        }
    }

    if display.is_empty() {
        if let Ok(entries) = fs::read_dir("/tmp/.X11-unix") {
            for entry in entries.flatten() {
                let file_name = entry.file_name().into_string().unwrap_or_default();
                if file_name.starts_with('X') {
                    let test_d = format!(":{}", &file_name[1..]);
                    if Command::new("xclip")
                        .env("DISPLAY", &test_d)
                        .args(["-selection", "clipboard", "-t", "TARGETS", "-o"])
                        .output()
                        .is_ok()
                    {
                        display = test_d;
                        break;
                    }
                }
            }
        }
    }

    env::set_var("WAYLAND_DISPLAY", &wayland_display);
    env::set_var("DISPLAY", &display);

    log(
        "INIT",
        &format!(
            "探测结果: DISPLAY={}, WAYLAND_DISPLAY={}",
            display, wayland_display
        ),
    );

    if wayland_display.is_empty() || display.is_empty() {
        log("FATAL", "找不到存活的图形界面，退出...");
        std::process::exit(1);
    }

    let shared_state = Arc::new(Mutex::new(SyncState {
        last_dir: None,
        last_time: 0,
        last_sync_hash: EMPTY_HASH,
    }));

    // ==========================================
    // X2W 线程
    // ==========================================
    let state_x2w = Arc::clone(&shared_state);
    let display_x2w = display.clone();
    thread::spawn(move || {
        log("INFO", "=== [X2W] 线程启动 ===");
        loop {
            let conn = match connect_x11_clipboard_watcher(&display_x2w) {
                Ok(conn) => conn,
                Err(err) => {
                    log("ERROR", &format!("X11 监听初始化失败: {}", err));
                    thread::sleep(Duration::from_secs(1));
                    continue;
                }
            };

            loop {
                if let Err(err) = wait_for_x11_clipboard_event(&conn) {
                    log("ERROR", &format!("X11 监听失败: {}", err));
                    break;
                }
                thread::sleep(Duration::from_millis(30));
                if precheck_sync(&state_x2w, SyncDir::X2W) {
                    continue;
                }

                let types_raw = match read_clipboard_retry(
                    "xclip",
                    &["-selection", "clipboard", "-t", "TARGETS", "-o"],
                    READ_ATTEMPTS,
                ) {
                    Ok(data) => data,
                    Err(err) => {
                        // GNOME 桥接窗口接管 CLIPBOARD 期间读不到 TARGETS 是正常现象，
                        // 内容并没有变化（下一次真实变化会重新读取），不再刷 WARN。
                        debug_log(&format!("读取 X11 TARGETS 失败: {err}"));
                        continue;
                    }
                };
                let types_str = String::from_utf8_lossy(&types_raw);
                debug_log(&format!(
                    "X11 TARGETS: {}",
                    types_str.replace('\n', " ").replace('\r', "")
                ));
                let Some(spec) = detect_x11_clipboard_spec(&types_str) else {
                    continue;
                };
                let Some(x_data) = read_or_log(
                    "xclip",
                    &["-sel", "clip", "-o", "-t", spec.source_mime],
                    "读取 X11 剪贴板失败",
                    READ_ATTEMPTS,
                ) else {
                    continue;
                };
                let gif_bytes = if spec.sync_mime == "image/png" {
                    read_gif_file_from_uri_list(&types_str)
                } else {
                    None
                };
                let (sync_mime, process_mode) = match &gif_bytes {
                    Some(_) => ("image/gif", ProcessMode::Raw),
                    None => (spec.sync_mime, spec.process_mode),
                };
                debug_log(&format!(
                    "X2W 选择: source={} sync={} gif={}",
                    spec.source_mime,
                    sync_mime,
                    gif_bytes.is_some()
                ));
                let write_data: Cow<[u8]> = match &gif_bytes {
                    Some(bytes) => Cow::Borrowed(bytes.as_slice()),
                    None => {
                        if needs_uri_normalization(process_mode) {
                            Cow::Owned(normalize_uri_list(&x_data))
                        } else {
                            Cow::Borrowed(&x_data)
                        }
                    }
                };
                let current_hash = calc_hash(write_data.as_ref(), process_mode);
                if current_hash == EMPTY_HASH || !begin_sync(&state_x2w, SyncDir::X2W, current_hash)
                {
                    continue;
                }

                log(
                    "X2W",
                    &format!(
                        "写入 Wayland... (Hash: {:08x})",
                        (current_hash >> 96) as u32
                    ),
                );
                let wrote = write_or_log(
                    "wl-copy",
                    &["-t", sync_mime],
                    write_data.as_ref(),
                    "写入 Wayland 剪贴板失败",
                );
                if wrote {
                    match &gif_bytes {
                        Some(bytes) => reassert_x11_clipboard(
                            &state_x2w,
                            "image/gif",
                            bytes,
                            ProcessMode::Raw,
                            true,
                        ),
                        None => reassert_x11_clipboard(
                            &state_x2w,
                            spec.source_mime,
                            &x_data,
                            spec.process_mode,
                            false,
                        ),
                    }
                }
            }

            thread::sleep(Duration::from_secs(1));
        }
    });

    log("INFO", "=== [W2X] 线程启动 ===");
    log("SYS", "双向剪贴板同步服务已准备就绪！");

    // ==========================================
    // W2X 主线程
    // ==========================================
    let mut wl_watch = Command::new("wl-paste")
        .args(["--watch", "echo"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("Failed to start wl-paste --watch");

    let stdout = wl_watch.stdout.take().unwrap();
    let reader = BufReader::new(stdout);

    for _line in reader.lines() {
        thread::sleep(Duration::from_millis(30));
        if precheck_sync(&shared_state, SyncDir::W2X) {
            continue;
        }
        let Some(types_raw) = read_or_log(
            "wl-paste",
            &["--list-types"],
            "读取 Wayland TARGETS 失败",
            READ_ATTEMPTS,
        ) else {
            continue;
        };
        let types_str = String::from_utf8_lossy(&types_raw);
        debug_log(&format!(
            "Wayland TARGETS: {}",
            types_str.replace('\n', " ").replace('\r', "")
        ));
        let Some(spec) = detect_wayland_clipboard_spec(&types_str) else {
            continue;
        };
        let Some(w_data) = read_or_log(
            "wl-paste",
            &["-n", "-t", spec.sync_mime],
            "读取 Wayland 剪贴板失败",
            READ_ATTEMPTS,
        ) else {
            continue;
        };
        let current_hash = calc_hash(&w_data, spec.process_mode);
        if current_hash == EMPTY_HASH || !begin_sync(&shared_state, SyncDir::W2X, current_hash) {
            continue;
        }

        log(
            "W2X",
            &format!("写入 X11... (Hash: {:08x})", (current_hash >> 96) as u32),
        );
        let write_data = if needs_uri_normalization(spec.process_mode) {
            normalize_uri_list(&w_data)
        } else {
            w_data
        };

        let target_t = match spec.sync_mime {
            "text/plain;charset=utf-8" | "text/plain" => "UTF8_STRING",
            other => other,
        };
        write_or_log(
            "xclip",
            &["-sel", "clip", "-i", "-t", target_t],
            &write_data,
            "写入 X11 剪贴板失败",
        );
    }

    log("ERROR", "W2X 监听意外终止，触发退出...");
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_recovers_from_transient_failure() {
        let counter =
            std::env::temp_dir().join(format!("linuxqq-clipsync-retry-{}", std::process::id()));
        let _ = std::fs::remove_file(&counter);
        // 前两次尝试模拟“选区所有者交接中”的 xclip 退出码 1，第三次成功。
        let script = format!(
            "n=$(cat '{p}' 2>/dev/null || echo 0); n=$((n + 1)); echo $n > '{p}'; \
             if [ $n -lt 3 ]; then exit 1; fi; printf ok",
            p = counter.display()
        );
        let out = read_clipboard_retry("sh", &["-c", &script], 5).expect("第三次尝试应成功");
        assert_eq!(out, b"ok");
        let _ = std::fs::remove_file(&counter);
    }

    #[test]
    fn retry_reports_last_error() {
        let err = read_clipboard_retry("false", &[], 2).unwrap_err();
        assert!(err.contains("false"), "unexpected error: {err}");
    }

    #[test]
    fn echo_guard_only_covers_short_window() {
        let state = SyncState {
            last_dir: Some(SyncDir::X2W),
            last_time: 1_000,
            last_sync_hash: 7,
        };
        // 对向刚写过，200ms 内的事件视为自写回声。
        assert!(should_skip_recent(&state, SyncDir::W2X, 1_100));
        // 超过 200ms 的用户复制不应被吞掉。
        assert!(!should_skip_recent(&state, SyncDir::W2X, 1_300));
    }

    #[test]
    fn prefers_image_targets_over_uri_list() {
        // 同时提供图片和临时文件路径时，必须选图片，否则只剩路径。
        let targets = "TARGETS\nimage/png\ntext/uri-list\n";
        let spec = detect_x11_clipboard_spec(targets).expect("应识别出图片");
        assert_eq!(spec.source_mime, "image/png");
        assert!(matches!(spec.process_mode, ProcessMode::Raw));

        let wl_targets = "text/uri-list\nimage/gif\n";
        let spec = detect_wayland_clipboard_spec(wl_targets).expect("应识别出 gif");
        assert_eq!(spec.sync_mime, "image/gif");
    }

    #[test]
    fn gif_path_from_uri_list_text() {
        assert_eq!(
            gif_path_from_uri_text("copy\nfile:///tmp/a.gif\n").as_deref(),
            Some("/tmp/a.gif")
        );
        assert_eq!(
            gif_path_from_uri_text("/tmp/b.GIF").as_deref(),
            Some("/tmp/b.GIF")
        );
        assert_eq!(gif_path_from_uri_text("copy\nfile:///tmp/a.png\n"), None);
    }

    #[test]
    fn keeps_file_copies_as_uri_list() {
        // GNOME 文件管理器复制文件时没有图片目标，仍应同步路径列表。
        let targets = "TARGETS\nx-special/gnome-copied-files\ntext/uri-list\n";
        let spec = detect_x11_clipboard_spec(targets).unwrap();
        assert_eq!(spec.sync_mime, "text/uri-list");
    }
}
