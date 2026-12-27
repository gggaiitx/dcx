//! Platform window layer for `dcx-box.exe`.
//!
//! # Why this file exists
//!
//! The previous implementation drew the tile in the main eframe window and the
//! panel in a **deferred viewport**. That split is the root cause of "界面不能
//! 拖动": the panel's `update()` ran in a second window whose position was
//! moved every frame through an asynchronous `ViewportCommand`, so egui's local
//! pointer positions fed back into themselves, `drag_started()` was unreliable,
//! and the whole gesture had to be re-implemented from raw OS cursor polling in
//! a frame loop that winit was free to throttle. It also inherited the known
//! "`clicked()` never arrives in a deferred viewport" problem documented in
//! the platform README.
//!
//! The app uses **one** window and **one** egui context:
//!
//! * the OS window is resized/moved synchronously with `SetWindowPos` (no
//!   async viewport commands, no one-frame lag, no rubber-banding while a drag
//!   is in flight);
//! * the window rectangle equals the panel rectangle (the old taskbar tile and
//!   its union/hit-test machinery were removed when the box became a normal
//!   taskbar application); closed means minimized, which keeps the shell's
//!   taskbar button;
//! * all pointer gestures are read from one place, in the one frame loop.
//!
//! # Units
//!
//! Everything in this module that is called a "point" is an egui point. Under
//! per-monitor-v2 DPI awareness with `pixels_per_point() == 1.0` (forced in
//! `app.rs`), one point is one Win32 *logical* pixel, i.e.
//! `physical_px / scale`. Win32 APIs speak physical pixels;
//! every crossing is explicit. Conflating the two was a historical bug that
//! made the tile disappear at 125 %.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use egui::{Pos2, Rect, Vec2};

const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;

pub const VK_LBUTTON: i32 = 0x01;
pub const VK_SHIFT: i32 = 0x10;
pub const VK_CONTROL: i32 = 0x11;
pub const VK_ESCAPE: i32 = 0x1B;

#[link(name = "user32")]
extern "system" {
    fn GetPhysicalCursorPos(pt: *mut dcx_win32::POINT) -> i32;
}

/// Cursor in **physical** pixels. `GetPhysicalCursorPos` is immune to the
/// process's DPI-awareness mode and to multi-monitor virtual origins.
pub fn cursor_px() -> Option<Pos2> {
    let mut pt = dcx_win32::POINT::default();
    if unsafe { GetPhysicalCursorPos(&mut pt) } == 0
        && unsafe { dcx_win32::GetCursorPos(&mut pt) } == 0
    {
        return None;
    }
    Some(Pos2::new(pt.x as f32, pt.y as f32))
}

pub fn key_down(vk: i32) -> bool {
    unsafe { dcx_win32::GetAsyncKeyState(vk) & 0x8000u16 as i16 != 0 }
}

pub fn shift_down() -> bool {
    key_down(VK_SHIFT)
}
pub fn ctrl_down() -> bool {
    key_down(VK_CONTROL)
}

/// System DPI scale (1.0 at 100 %, 1.25 at 125 %).
///
/// `scale_for` is called from the frame loop *and* from the drag-ghost
/// viewport; both want the same answer.
pub fn scale_for(hwnd: isize) -> f32 {
    let window = if hwnd != 0 {
        unsafe { dcx_win32::GetDpiForWindow(hwnd) }
    } else {
        0
    } as f32;
    let system = unsafe { dcx_win32::GetDpiForSystem() } as f32;
    // A minimized / off-screen window has no monitor association and reports 96
    // even on a 125 % display. Taking the larger keeps the panel at the right
    // scale the moment it opens.
    let dpi = window.max(system).max(96.0);
    (dpi / 96.0).max(1.0)
}

/// Work area in points (excludes the taskbar).
pub fn work_area(scale: f32) -> Rect {
    let w = unsafe { dcx_win32::GetSystemMetrics(0) } as f32 / scale;
    let h = unsafe { dcx_win32::GetSystemMetrics(1) } as f32 / scale;
    Rect::from_min_size(Pos2::ZERO, Vec2::new(w, h))
}

/// Physical screen size, for the auto-hide test.
fn screen_h_px() -> i32 {
    unsafe { dcx_win32::GetSystemMetrics(1) }
}

/// Whole primary screen in points (includes the taskbar band), used to clamp
/// a resize so a panel edge cannot be dragged off-screen.
pub fn screen_rect(scale: f32) -> Rect {
    work_area(scale)
}

pub fn pt_rect(rc: &dcx_win32::RECT, scale: f32) -> Rect {
    Rect::from_min_max(
        Pos2::new(rc.left as f32 / scale, rc.top as f32 / scale),
        Pos2::new(rc.right as f32 / scale, rc.bottom as f32 / scale),
    )
}

fn to_px(r: Rect, scale: f32) -> [i32; 4] {
    [
        (r.min.x * scale).round() as i32,
        (r.min.y * scale).round() as i32,
        (r.max.x * scale).round() as i32,
        (r.max.y * scale).round() as i32,
    ]
}

/// Taskbar geometry for one frame. All rectangles are in points.
#[derive(Clone, Copy, Debug)]
pub struct Taskbar {
    pub rect: Rect,
    /// Auto-hide parks the bar off-screen with only a ~2 px sliver left on the
    /// desktop edge.
    pub parked: bool,
}

pub fn taskbar(scale: f32) -> Option<Taskbar> {
    let cls = dcx_win32::wide("Shell_TrayWnd");
    let bar = unsafe { dcx_win32::FindWindowW(cls.as_ptr(), core::ptr::null()) };
    if bar == 0 {
        return None;
    }
    let mut rc = dcx_win32::RECT::default();
    if unsafe { dcx_win32::GetWindowRect(bar, &mut rc) } == 0 || rc.right <= rc.left {
        return None;
    }
    // Auto-hide slides the whole window down (top = screen bottom - 2 px), it
    // does not resize it: the visible sliver is what tells the two resting
    // positions apart.
    let sliver_px = screen_h_px() - rc.top;
    let parked = sliver_px <= 3;
    Some(Taskbar {
        rect: pt_rect(&rc, scale),
        parked,
    })
}

// --- what is in front of the bar -------------------------------------------

#[link(name = "shell32")]
extern "system" {
    fn SHQueryUserNotificationState(state: *mut i32) -> i32;
}

/// The shell says "nothing of yours belongs on top": a full-screen app (D3D or
/// borderless) or presentation mode.
///
/// `QUNS_BUSY` (2), `QUNS_RUNNING_D3D_FULL_SCREEN` (3) and
/// `QUNS_PRESENTATION_MODE` (4) qualify. `QUNS_APP` (7) does **not**: it only
/// means a Store app owns the foreground, and the Start menu reports it while
/// open — the button lives on the bar and has to stay put. A failed query reads
/// as "not busy": the button must not disappear because one HRESULT came back
/// negative.
pub fn shell_busy() -> bool {
    let mut state: i32 = 0;
    let hr = unsafe { SHQueryUserNotificationState(&mut state) };
    hr >= 0 && matches!(state, 2 | 3 | 4)
}

/// dcx-snip's capture overlay is up.
///
/// Its frozen frame was grabbed **before** the overlay appeared and already
/// contains the button. The tile is topmost with a guard that re-raises it when
/// another process covers its pixels, so it would be painted a second time
/// above the dimmed frame — and the anchor can have moved since the freeze, so
/// the live copy lands next to the frozen one: "the icon sticks out and is
/// misaligned".
pub fn snip_overlay_open() -> bool {
    let cls = dcx_win32::wide("DCX.Snip.Overlay");
    let h = unsafe { dcx_win32::FindWindowW(cls.as_ptr(), core::ptr::null()) };
    h != 0 && unsafe { dcx_win32::IsWindowVisible(h) } != 0
}

/// Owned OS window handle plus the small amount of Win32 state the box needs.
pub struct Window {
    pub hwnd: isize,
    installed: bool,
    applied: Option<[i32; 4]>,
    place_frames: u32,
    frame_fix_at: std::time::Instant,
}

impl Window {
    pub fn new() -> Self {
        Window {
            hwnd: 0,
            installed: false,
            applied: None,
            place_frames: 0,
            frame_fix_at: std::time::Instant::now() - Duration::from_secs(10),
        }
    }

    /// winit creates the window a few frames after `run_native` starts. Find it
    /// by title (eframe 0.29 does not expose the HWND), then install everything
    /// that needs a real HWND exactly once.
    pub fn ensure(&mut self, title: &str) -> bool {
        if self.hwnd != 0 && self.installed {
            return true;
        }
        if self.hwnd == 0 {
            let t = dcx_win32::wide(title);
            let hwnd = unsafe { dcx_win32::FindWindowW(core::ptr::null(), t.as_ptr()) };
            if hwnd == 0 {
                return false;
            }
            self.hwnd = hwnd;
        }
        let hwnd = self.hwnd;
        unsafe {
            // A normal taskbar application window: no tool-window style, so
            // the shell gives it a regular taskbar button next to every other
            // running app. Never force WS_EX_TOOLWINDOW back on.
            self.fix_dwm(hwnd);
        }
        self.installed = true;
        true
    }

    unsafe fn fix_dwm(&self, hwnd: isize) {
        // DWM otherwise composites a 1 px *black* border on borderless windows
        // with its default corner preference — the four black corners in the
        // old screenshots. Also stops Win11 from rounding our rounded panel.
        dcx_win32::set_border_color(hwnd, dcx_win32::DWMWA_COLOR_NONE);
        dcx_win32::set_corner_preference(hwnd, dcx_win32::DWMWCP_DONOTROUND);
    }

    /// Re-apply DWM attributes to every top-level window this process owns
    /// (the deferred drag ghost is recreated on demand). Once a second.
    pub fn housekeeping(&mut self) {
        if self.frame_fix_at.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.frame_fix_at = std::time::Instant::now();
        unsafe { dcx_win32::EnumWindows(Some(clear_frame_cb), 0) };
    }

    /// Move and resize the OS window **synchronously**. This is the single most
    /// important difference from the old deferred-viewport design: egui starts
    /// the next frame with the window already where the layout expects it.
    ///
    /// `move_only` keeps the previous width/height. Dragging the panel changes
    /// the union rectangle every frame; resizing a per-pixel-alpha surface that
    /// often reallocates it and flashes. During a drag the window keeps one
    /// size and only translates, and the tile is not painted — zero resize for
    /// the whole gesture.
    pub fn place(&mut self, rect: Rect, scale: f32, move_only: bool) {
        if self.hwnd == 0 {
            return;
        }
        let px = to_px(rect, scale);
        let final_px = if move_only {
            match self.applied {
                Some(prev) => [
                    px[0],
                    px[1],
                    px[0] + (prev[2] - prev[0]),
                    px[1] + (prev[3] - prev[1]),
                ],
                None => px,
            }
        } else {
            px
        };
        self.place_frames = self.place_frames.wrapping_add(1);
        if self.applied == Some(final_px) {
            // Once a second, verify the OS actually kept what we asked for.
            // DPI changes, `set_pixels_per_point` and shell animations can all
            // resize the window behind our back; without this check the
            // `applied` cache would leave it at the wrong size forever.
            let periodic = self.place_frames % 60 == 0;
            if !periodic {
                return;
            }
            let mut rc = dcx_win32::RECT::default();
            let ok = unsafe { dcx_win32::GetWindowRect(self.hwnd, &mut rc) } != 0;
            if ok
                && (rc.left - final_px[0]).abs() <= 2
                && (rc.top - final_px[1]).abs() <= 2
                && (rc.right - final_px[2]).abs() <= 2
                && (rc.bottom - final_px[3]).abs() <= 2
            {
                return;
            }
        }
        self.applied = Some(final_px);
        let (w, h) = (final_px[2] - final_px[0], final_px[3] - final_px[1]);
        unsafe {
            dcx_win32::SetWindowPos(
                self.hwnd,
                0,
                final_px[0],
                final_px[1],
                w.max(1),
                h.max(1),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Re-assert topmost when another process owns the panel's pixels.
    ///
    /// The panel is topmost, but so are the shell's bar, flyouts and whatever
    /// else installs an always-on-top overlay; any of them can be raised above
    /// us. `place()` deliberately never touches the z-order (it would fight the
    /// shell), so nothing put the panel back — it was simply buried until it
    /// closed. Same rule as the taskbar button: raise only on a real conflict.
    pub fn ensure_raised(&self) {
        if self.hwnd == 0 {
            return;
        }
        let mut rc = dcx_win32::RECT::default();
        if unsafe { dcx_win32::GetWindowRect(self.hwnd, &mut rc) } == 0 {
            return;
        }
        // Parked at -32000 while the panel is closed.
        if rc.left < -30000 {
            return;
        }
        let pt = dcx_win32::POINT {
            x: (rc.left + rc.right) / 2,
            y: (rc.top + rc.bottom) / 2,
        };
        let hit = unsafe { dcx_win32::WindowFromPoint(pt) };
        if hit == 0 || hit == self.hwnd {
            return;
        }
        let root = unsafe { dcx_win32::GetAncestor(hit, dcx_win32::GA_ROOT) };
        if root == self.hwnd {
            return;
        }
        // Our own windows (the drag ghost, a popup spawned as its own window)
        // may legitimately sit on top.
        let mut pid: u32 = 0;
        unsafe { dcx_win32::GetWindowThreadProcessId(root, &mut pid) };
        if pid == unsafe { dcx_win32::GetCurrentProcessId() } {
            return;
        }
        unsafe {
            dcx_win32::SetWindowPos(
                self.hwnd,
                dcx_win32::HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    /// Window's true on-screen origin in points. `SetWindowPos` is synchronous,
    /// so this equals the requested origin — reading it back keeps the drawing
    /// correct even if DWM or the shell adjusted the rectangle.
    pub fn origin(&self, scale: f32) -> Option<Pos2> {
        if self.hwnd == 0 {
            return None;
        }
        let mut rc = dcx_win32::RECT::default();
        if unsafe { dcx_win32::GetWindowRect(self.hwnd, &mut rc) } == 0 {
            return None;
        }
        Some(Pos2::new(rc.left as f32 / scale, rc.top as f32 / scale))
    }

}

unsafe extern "system" fn clear_frame_cb(hwnd: isize, _: isize) -> i32 {
    // Each window gets these attributes **once**. `housekeeping` runs every
    // second to catch windows that appear later (the drag ghost), but
    // re-applying them to windows that already have them made DWM re-composite
    // the panel's rounded corners for a frame — visible as the window
    // flickering while it was being clicked.
    static SEEN: Mutex<Vec<isize>> = Mutex::new(Vec::new());
    let mut pid: u32 = 0;
    dcx_win32::GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == unsafe { dcx_win32::GetCurrentProcessId() } {
        let fresh = match SEEN.lock() {
            Ok(mut seen) => {
                if seen.contains(&hwnd) {
                    false
                } else {
                    // Hwnds are reused after a window dies; a bounded list is
                    // enough to avoid unbounded growth without missing a live
                    // window for long.
                    if seen.len() >= 32 {
                        seen.clear();
                    }
                    seen.push(hwnd);
                    true
                }
            }
            Err(_) => false,
        };
        if !fresh {
            return 1;
        }
        dcx_win32::set_border_color(hwnd, dcx_win32::DWMWA_COLOR_NONE);
        dcx_win32::set_corner_preference(hwnd, dcx_win32::DWMWCP_DONOTROUND);
    }
    1
}

/// Snap a rectangle to whole device pixels so borders do not smear at 125 %.
pub fn snap(r: Rect, scale: f32) -> Rect {
    let q = |v: f32| (v * scale).round() / scale;
    Rect::from_min_max(
        Pos2::new(q(r.min.x), q(r.min.y)),
        Pos2::new(q(r.max.x), q(r.max.y)),
    )
}

/// The runtime state file: panel position/size and the tile's last screen
/// position. The settings centre reads `tile_x`/`tile_y` to implement
/// 「锁定当前位置」 without any new IPC channel.
pub fn ui_state_file() -> std::path::PathBuf {
    let mut p = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    p.push("dcx");
    p.push("box_ui.txt");
    p
}

pub fn read_ui_state() -> std::collections::HashMap<String, f32> {
    let mut out = std::collections::HashMap::new();
    if let Ok(text) = std::fs::read_to_string(ui_state_file()) {
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                if let Ok(n) = v.trim().parse::<f32>() {
                    out.insert(k.trim().to_string(), n);
                }
            }
        }
    }
    out
}

pub fn write_ui_state(panel: Option<Pos2>) {
    let path = ui_state_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut text = String::from("# dcx — 收纳盒界面状态（屏幕坐标：逻辑像素）\n");
    match panel {
        Some(p) => text.push_str(&format!("panel_x={:.1}\npanel_y={:.1}\n", p.x, p.y)),
        None => text.push_str("# 面板默认位于任务栏上方居中\n"),
    }
    let tmp = path.with_extension("txt.tmp");
    if std::fs::write(&tmp, text.as_bytes()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

const SW_MINIMIZE: i32 = 6;

/// A minimized window keeps its taskbar button: that is the box's icon while
/// the panel is closed, so the shell assigns it a normal position among the
/// installed applications instead of a fixed slot.
pub fn minimize(hwnd: isize) {
    if hwnd != 0 && unsafe { dcx_win32::IsIconic(hwnd) } == 0 {
        unsafe {
            dcx_win32::ShowWindow(hwnd, SW_MINIMIZE);
        }
    }
}

pub fn is_minimized(hwnd: isize) -> bool {
    hwnd != 0 && unsafe { dcx_win32::IsIconic(hwnd) } != 0
}

pub fn restore(hwnd: isize) {
    if hwnd != 0 && unsafe { dcx_win32::IsIconic(hwnd) } != 0 {
        unsafe {
            dcx_win32::ShowWindow(hwnd, dcx_win32::SW_RESTORE);
        }
    }
}

pub fn hide(hwnd: isize) {
    if hwnd != 0 {
        unsafe {
            dcx_win32::ShowWindow(hwnd, dcx_win32::SW_HIDE);
        }
    }
}

/// Diagnostic trace. A GUI-subsystem build has no console, so `println!` is
/// lost; this file is the only way to see the drag/anchor state machine.
pub fn trace(line: &str) {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    let ms = START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis();
    let mut p = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    p.push("dcx");
    p.push("box_trace.log");
    let truncate = p.metadata().map(|m| m.len() >= 128 * 1024).unwrap_or(false);
    // `truncate` needs write access; the old `.append(!truncate)` form opened
    // read-only once the log crossed 128 KiB, so tracing died silently.
    let opened = if truncate {
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&p)
    } else {
        std::fs::OpenOptions::new().create(true).append(true).open(&p)
    };
    if let Ok(mut f) = opened {
        use std::io::Write;
        let _ = writeln!(f, "[dcx-box +{ms}ms] {line}");
    }
}

static PROCESS_START: OnceLock<SystemTime> = OnceLock::new();

/// Call once in `main`, before the window exists: the host can touch
/// `box_show` before this process finishes starting, and the comparison
/// against this timestamp is how the app tells "start closed" from "the
/// hotkey just launched me".
pub fn mark_process_start() {
    let _ = PROCESS_START.set(SystemTime::now());
}

pub fn process_started() -> SystemTime {
    *PROCESS_START.get_or_init(SystemTime::now)
}

pub fn show_marker_stamp() -> u128 {
    std::fs::metadata(dcx_win32::dcx_state_file("box_show"))
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub fn show_marker_time() -> Option<SystemTime> {
    std::fs::metadata(dcx_win32::dcx_state_file("box_show"))
        .ok()
        .and_then(|m| m.modified().ok())
}

#[repr(C)]
struct BrowseInfoW {
    hwnd_owner: isize,
    pidl_root: *const core::ffi::c_void,
    display_name: *mut u16,
    title: *const u16,
    flags: u32,
    callback: *const core::ffi::c_void,
    l_param: isize,
    image: i32,
}

#[link(name = "shell32")]
extern "system" {
    fn SHBrowseForFolderW(info: *mut BrowseInfoW) -> *mut core::ffi::c_void;
    fn SHGetPathFromIDListW(pidl: *const core::ffi::c_void, path: *mut u16) -> i32;
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *mut core::ffi::c_void, coinit: u32) -> i32;
    fn CoTaskMemFree(p: *mut core::ffi::c_void);
}

/// Native folder picker for「移入文件夹 → 选择文件夹…」. Owned by the panel so
/// the topmost flyout cannot bury it.
pub fn pick_folder(owner: isize) -> Option<String> {
    const BIF_RETURNONLYFSDIRS: u32 = 0x0001;
    const BIF_EDITBOX: u32 = 0x0010;
    const BIF_NEWDIALOGSTYLE: u32 = 0x0040;
    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    unsafe {
        CoInitializeEx(core::ptr::null_mut(), COINIT_APARTMENTTHREADED);
    }
    let title = dcx_win32::wide("选择要移入的文件夹");
    let mut display = [0u16; 260];
    let mut info = BrowseInfoW {
        hwnd_owner: owner,
        pidl_root: core::ptr::null(),
        display_name: display.as_mut_ptr(),
        title: title.as_ptr(),
        flags: BIF_RETURNONLYFSDIRS | BIF_EDITBOX | BIF_NEWDIALOGSTYLE,
        callback: core::ptr::null(),
        l_param: 0,
        image: 0,
    };
    let pidl = unsafe { SHBrowseForFolderW(&mut info) };
    if pidl.is_null() {
        return None;
    }
    let mut buf = [0u16; 32_768];
    let ok = unsafe { SHGetPathFromIDListW(pidl, buf.as_mut_ptr()) };
    unsafe { CoTaskMemFree(pidl) };
    if ok == 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
    let path = String::from_utf16_lossy(&buf[..end]);
    (!path.is_empty()).then_some(path)
}
