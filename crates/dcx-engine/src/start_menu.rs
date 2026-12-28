//! Start-menu adaptations that XAML property rules cannot express.
//!
//! * Uninstall shortcuts ("卸载 …", "Uninstall …") and duplicate entries for the
//!   same app (the "most used" strip repeats apps that are also in the A–Z
//!   list) are hidden by moving their `GridViewItem` off-screen.
//! * Folder tiles (shortcuts grouped in a Start Menu folder) are reported to the
//!   host, which copies their contents into the flat Programs root; once the
//!   host reports a folder as expanded the folder tile is hidden too, so only
//!   the individual app tiles remain.
//! * The all-apps `GridView` is grouped alphabetically, and WinUI starts a new
//!   row for every group. The theme hides the group headers, but the grouped
//!   layout still breaks rows; to show every shortcut as one flat tiled page we
//!   give each tile a `CompositeTransform` that translates it from its group
//!   slot into a dense row-major grid. `RenderTransform` participates in hit
//!   testing, so hover and click keep working on the moved tiles. When the
//!   grid is taller than the viewport the wheel scrolls by re-translating the
//!   cached tiles; a CoreWindow subclass reads the wheel in-process so no
//!   global input hook is involved.

#![allow(non_snake_case)]

use core::ffi::c_void;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use dcx_xaml::com::ComPtr as XamlPtr;
use dcx_xaml::xaml;

use crate::xaml::ComPtr;
use crate::ElementRecord;

struct ItemXf {
    handle: u64,
    element: ComPtr,
    xf: ComPtr,
    last: (f64, f64, f64),
    base_tx: f64,
    base_ty: f64,
    follow_scroll: bool,
}

struct Tile {
    handle: u64,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

static ITEMS: Mutex<Vec<ItemXf>> = Mutex::new(Vec::new());
static COLLAPSED: Mutex<Option<HashSet<u64>>> = Mutex::new(None);
static WRITTEN_FOLDERS: Mutex<Option<Vec<String>>> = Mutex::new(None);
static REQUEST_AT: AtomicU64 = AtomicU64::new(0);
static LAST_LOG: Mutex<Option<(usize, usize, usize, i32)>> = Mutex::new(None);
static TEXT_DP: Mutex<Option<usize>> = Mutex::new(None);
static TIMER_STARTED: AtomicBool = AtomicBool::new(false);
static WAS_OPEN: AtomicBool = AtomicBool::new(false);
static RECHECKS: AtomicU32 = AtomicU32::new(0);
static SCROLL_Y: Mutex<f64> = Mutex::new(0.0);
static MAX_SCROLL: Mutex<f64> = Mutex::new(0.0);
static SUBCLASSED: AtomicBool = AtomicBool::new(false);
static ORIG_WNDPROC: AtomicIsize = AtomicIsize::new(0);
static WHEEL_WATCHING: AtomicBool = AtomicBool::new(false);
const TICK_TIMER_ID: usize = 0x0DC0_0012;
const TICK_MS: u32 = 300;
const REQUEST_FILE: &str = "start_folder_tiles.txt";
const EXPANDED_FILE: &str = "start_expanded_labels.txt";
const GWLP_WNDPROC: i32 = -4;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_APP_SCROLL: u32 = 0x8001;
const WH_MOUSE_LL: i32 = 14;
const WHEEL_TIMER_ID: usize = 0x0DC0_0020;

#[derive(Clone, Copy)]
#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct MsllHookStruct {
    pt: Point,
    mouse_data: u32,
    flags: u32,
    time: u32,
    extra: usize,
}

#[repr(C)]
struct Msg {
    hwnd: isize,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt: Point,
    private: u32,
}

#[link(name = "user32")]
extern "system" {
    fn WindowFromPoint(pt: Point) -> isize;
    fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
    fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
    fn CallWindowProcW(proc_: isize, hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize;
    fn SetWindowsHookExW(
        id_hook: i32,
        proc_: Option<unsafe extern "system" fn(i32, usize, isize) -> isize>,
        hmod: isize,
        tid: u32,
    ) -> isize;
    fn CallNextHookEx(hook: isize, code: i32, wp: usize, lp: isize) -> isize;
    fn UnhookWindowsHookEx(hook: isize) -> i32;
    fn PostMessageW(hwnd: isize, msg: u32, wp: usize, lp: isize) -> i32;
    fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn SetTimer(hwnd: isize, id: usize, elapse: u32, proc_: usize) -> usize;
    fn KillTimer(hwnd: isize, id: usize) -> i32;
}

fn point_over_self(pt: Point) -> bool {
    unsafe {
        let hwnd = WindowFromPoint(pt);
        if hwnd == 0 {
            return false;
        }
        let mut pid: u32 = 0;
        dcx_win32::GetWindowThreadProcessId(hwnd, &mut pid);
        pid == dcx_win32::GetCurrentProcessId()
    }
}

unsafe extern "system" fn wheel_proc(code: i32, wp: usize, lp: isize) -> isize {
    if code >= 0 && wp as u32 == WM_MOUSEWHEEL && lp != 0 {
        let info = &*(lp as *const MsllHookStruct);
        if point_over_self(info.pt) {
            let delta = ((info.mouse_data >> 16) as i16) as f64;
            if delta != 0.0 {
                if let Ok(mut scroll) = SCROLL_Y.lock() {
                    *scroll -= delta * 80.0 / 120.0;
                }
                let hwnd = crate::bootstrap::target_hwnd();
                if hwnd != 0 {
                    PostMessageW(hwnd, WM_APP_SCROLL, 0, 0);
                }
                return 1;
            }
        }
    }
    CallNextHookEx(0, code, wp, lp)
}

/// Scroll support: the Start CoreWindow stays subclassed so a posted
/// `WM_APP_SCROLL` runs [`apply_scroll`] on the XAML thread. The low-level
/// wheel hook feeding those messages lives only while the menu is visible and
/// uninstalls itself shortly after the menu closes, so normal desktop hover and
/// drag are never routed through a global hook.
fn start_wheel_watch() {
    if WHEEL_WATCHING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| unsafe {
        let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(wheel_proc), 0, 0);
        if hook == 0 {
            WHEEL_WATCHING.store(false, Ordering::SeqCst);
            crate::log("start wheel hook failed");
            return;
        }
        let timer = SetTimer(0, WHEEL_TIMER_ID, 50, 0);
        let mut msg: Msg = std::mem::zeroed();
        loop {
            let r = GetMessageW(&mut msg, 0, 0, 0);
            if r <= 0 {
                break;
            }
            if msg.message == 0x0113 {
                if !start_menu_visible() {
                    break;
                }
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if timer != 0 {
            KillTimer(0, WHEEL_TIMER_ID);
        }
        UnhookWindowsHookEx(hook);
        if let Ok(mut scroll) = SCROLL_Y.lock() {
            *scroll = 0.0;
        }
        WHEEL_WATCHING.store(false, Ordering::SeqCst);
    });
}

/// Subclass the Start CoreWindow so a posted `WM_APP_SCROLL` reaches our code
/// on the XAML UI thread.
unsafe extern "system" fn start_wndproc(
    hwnd: isize,
    msg: u32,
    wp: usize,
    lp: isize,
) -> isize {
    if msg == WM_APP_SCROLL {
        apply_scroll();
        return 0;
    }
    let orig = ORIG_WNDPROC.load(Ordering::SeqCst);
    if orig != 0 {
        CallWindowProcW(orig, hwnd, msg, wp, lp)
    } else {
        0
    }
}

fn ensure_subclass() {
    if SUBCLASSED.swap(true, Ordering::SeqCst) {
        return;
    }
    let hwnd = crate::bootstrap::target_hwnd();
    if hwnd == 0 {
        SUBCLASSED.store(false, Ordering::SeqCst);
        return;
    }
    unsafe {
        let orig = GetWindowLongPtrW(hwnd, GWLP_WNDPROC);
        if orig == 0 {
            SUBCLASSED.store(false, Ordering::SeqCst);
            return;
        }
        ORIG_WNDPROC.store(orig, Ordering::SeqCst);
        let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, start_wndproc as *const () as usize as isize);
        if prev == 0 {
            ORIG_WNDPROC.store(0, Ordering::SeqCst);
            SUBCLASSED.store(false, Ordering::SeqCst);
            crate::log("start wheel subclass failed");
        }
    }
}

/// Fast path for mouse wheel: shift the cached tile transforms by the new
/// scroll offset without re-reading the XAML tree.
pub fn apply_scroll() {
    let max = MAX_SCROLL.lock().map(|g| *g).unwrap_or(0.0);
    let scroll = match SCROLL_Y.lock() {
        Ok(mut g) => {
            if *g < 0.0 {
                *g = 0.0;
            }
            if *g > max {
                *g = max;
            }
            *g
        }
        Err(_) => return,
    };
    let Ok(mut cache) = ITEMS.lock() else {
        return;
    };
    for it in cache.iter_mut() {
        if !it.follow_scroll {
            continue;
        }
        let ty = it.base_ty - scroll;
        unsafe {
            xaml::composite_transform_frame(
                XamlPtr(it.xf.0),
                1.0,
                it.base_tx,
                ty,
                &mut it.last,
                0.01,
            );
        }
    }
}

fn start_menu_visible() -> bool {
    let hwnd = crate::bootstrap::target_hwnd();
    if hwnd == 0 {
        return false;
    }
    unsafe { dcx_win32::IsWindowVisible(hwnd) != 0 && !dcx_win32::is_cloaked(hwnd) }
}

unsafe extern "system" fn tick_proc(_hwnd: isize, _msg: u32, _id: usize, _time: u32) {
    on_tick();
}

/// The Start tree can be built while the menu is still hidden; the first
/// layout pass then runs on collapsed geometry. Watch for the menu becoming
/// visible and re-run apply + layout once it is on screen, with a couple of
/// quick follow-ups while the opening animation settles.
fn on_tick() {
    let open = start_menu_visible();
    let was = WAS_OPEN.swap(open, Ordering::SeqCst);
    if !open {
        if was {
            if let Ok(mut scroll) = SCROLL_Y.lock() {
                *scroll = 0.0;
            }
        }
        return;
    }
    start_wheel_watch();
    if !was {
        if let Ok(mut scroll) = SCROLL_Y.lock() {
            *scroll = 0.0;
        }
        RECHECKS.store(8, Ordering::SeqCst);
        refresh();
    } else if RECHECKS.load(Ordering::SeqCst) > 0 {
        RECHECKS.fetch_sub(1, Ordering::SeqCst);
        refresh();
    }
}

/// Arm the visibility watchdog on the XAML UI thread (call from a UI-thread
/// pass).
pub fn ensure_timer() {
    if TIMER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    unsafe {
        dcx_win32::SetTimer(0, TICK_TIMER_ID, TICK_MS, tick_proc as *const () as usize);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn short(ty: &str) -> &str {
    ty.rsplit('.').next().unwrap_or(ty)
}

/// Something in the tree changed: schedule a few coalesced refreshes on the UI
/// thread. Building the Start tree fires hundreds of Add events; a 220 ms
/// throttle keeps this to a handful of passes, while the later passes pick up
/// text/icon bindings that arrive after the containers themselves.
pub fn note_change() {
    let now = now_ms();
    let last = REQUEST_AT.load(Ordering::Relaxed);
    if now.saturating_sub(last) < 220 {
        return;
    }
    REQUEST_AT.store(now, Ordering::Relaxed);
    std::thread::spawn(|| {
        for sleep in [160u64, 420] {
            std::thread::sleep(std::time::Duration::from_millis(sleep));
            crate::bootstrap::request_refresh();
        }
    });
}

fn is_uninstall(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    if t.contains("卸载") {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    lower == "uninstall"
        || lower.starts_with("uninstall ")
        || lower.starts_with("uninstall_")
        || lower.ends_with(" uninstall")
}

/// Tiles carry a small badge line ("新增", "系统") next to the app name; pick
/// the first text that is not one of those badges as the display name.
fn pick_label(texts: &[String]) -> String {
    const BADGES: &[&str] = &["新增", "系统", "New", "System"];
    for text in texts {
        let t = text.trim();
        if !t.is_empty() && !BADGES.iter().any(|b| t.eq_ignore_ascii_case(b)) {
            return t.to_string();
        }
    }
    texts
        .iter()
        .find(|t| !t.trim().is_empty())
        .map(|t| t.trim().to_string())
        .unwrap_or_default()
}

fn label_key(label: &str) -> String {
    label.trim().to_lowercase()
}

fn data_file(name: &str) -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("dcx").join(name))
}

fn read_labels(name: &str) -> Vec<String> {
    let Some(path) = data_file(name) else {
        return Vec::new();
    };
    match std::fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Report the folder tiles currently on the all-apps grid so the host can pull
/// their shortcuts out into flat tiles. Only written when the set changes.
fn report_folder_tiles(labels: &[String]) {
    if labels.is_empty() {
        return;
    }
    let mut sorted = labels.to_vec();
    sorted.sort_by_key(|s| s.to_lowercase());
    sorted.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    // Only ever grow the reported set while this Start process lives: the
    // tree churns while opening and a shrinking/oscillating request would make
    // the host restart its settle window over and over.
    let merged = match WRITTEN_FOLDERS.lock() {
        Ok(mut guard) => {
            let mut all = guard.clone().unwrap_or_default();
            all.extend(sorted);
            all.sort_by_key(|s| s.to_lowercase());
            all.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
            if guard.as_ref() == Some(&all) {
                return;
            }
            *guard = Some(all.clone());
            all
        }
        Err(_) => return,
    };
    let Some(path) = data_file(REQUEST_FILE) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text = format!("{}\n", merged.join("\n"));
    let tmp = path.with_extension("txt.tmp");
    if std::fs::write(&tmp, text.as_bytes()).is_ok() {
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    crate::log(&format!("start folder tiles: {}", merged.join(", ")));
}

unsafe fn text_dp() -> Option<XamlPtr> {
    let mut guard = TEXT_DP.lock().ok()?;
    if let Some(raw) = *guard {
        let p = XamlPtr(raw as *mut c_void);
        p.add_ref();
        return Some(p);
    }
    let dp = crate::resolve_dp("Windows.UI.Xaml.Controls.TextBlock", "Text")?;
    let raw = dp.0;
    // Keep one reference in the cache; hand the caller an add_ref copy.
    dp.add_ref();
    *guard = Some(raw as usize);
    Some(dp)
}

unsafe fn read_text(site: *mut c_void, record: &ElementRecord) -> Option<String> {
    let obj = ComPtr(site).get_inspectable(record.handle)?;
    let dp = text_dp();
    let value = dp
        .as_ref()
        .and_then(|dp| xaml::read_local_value_with_workaround(XamlPtr(obj.0), *dp));
    if let Some(dp) = dp {
        dp.release();
    }
    let text = value.and_then(|v| {
        let s = match xaml::unbox_property_value(v) {
            xaml::UnboxedValue::String(s) => Some(s),
            _ => None,
        };
        v.release();
        s
    });
    obj.release();
    text
}

unsafe fn set_visibility(site: *mut c_void, record: &ElementRecord, visible: bool) {
    let Some(element) = ComPtr(site).get_inspectable(record.handle) else {
        return;
    };
    // Direct SetValue (no reapply watch): the filter decides visibility on
    // every refresh, and recycled GridViewItem containers must be able to come
    // back as Visible again.
    let setters = xaml::resolve_style(
        &record.ty,
        &[xaml::StyleSetter {
            property: "Visibility",
            value: xaml::StyleValue::Literal(if visible { "Visible" } else { "Collapsed" }),
        }],
    );
    if let Some(setter) = setters.and_then(|v| v.into_iter().next()) {
        xaml::dependency_object_set_value(XamlPtr(element.0), setter.dp, setter.value);
        setter.dp.release();
        setter.value.release();
    }
    element.release();
}

fn ancestor_of(
    snapshot: &[ElementRecord],
    by_handle: &HashMap<u64, usize>,
    mut handle: u64,
    wanted: &str,
) -> Option<u64> {
    for _ in 0..24 {
        let idx = *by_handle.get(&handle)?;
        let record = &snapshot[idx];
        if short(&record.ty) == wanted {
            return Some(handle);
        }
        if record.parent == 0 || record.parent == handle {
            return None;
        }
        handle = record.parent;
    }
    None
}

fn is_descendant(
    snapshot: &[ElementRecord],
    by_handle: &HashMap<u64, usize>,
    mut handle: u64,
    ancestor: u64,
) -> bool {
    for _ in 0..32 {
        if handle == ancestor {
            return true;
        }
        let Some(&idx) = by_handle.get(&handle) else {
            return false;
        };
        let parent = snapshot[idx].parent;
        if parent == 0 || parent == handle {
            return false;
        }
        handle = parent;
    }
    false
}

/// Re-attach our cached transform when the Start opening transition replaced
/// or cleared the element's RenderTransform; returns true when it is attached.
unsafe fn ensure_transform_attached(it: &mut ItemXf) -> bool {
    let attached = match xaml::ui_element_get_render_transform(XamlPtr(it.element.0)) {
        Some(t) => {
            let same = t.0 == it.xf.0;
            t.release();
            same
        }
        None => false,
    };
    if attached {
        return true;
    }
    let hr = xaml::ui_element_put_render_transform(XamlPtr(it.element.0), XamlPtr(it.xf.0));
    if hr >= 0 {
        it.last = (-1.0, f64::INFINITY, f64::INFINITY);
        true
    } else {
        false
    }
}

unsafe fn fast_offset(
    snapshot: &[ElementRecord],
    by_handle: &HashMap<u64, usize>,
    site: *mut c_void,
    handle: u64,
) -> Option<(f64, f64)> {
    let mut x = 0.0f64;
    let mut y = 0.0f64;
    let mut cur = handle;
    let mut seen = false;
    for _ in 0..64 {
        let Some(&idx) = by_handle.get(&cur) else {
            break;
        };
        let rec = &snapshot[idx];
        if let Some(el) = ComPtr(site).get_inspectable(cur) {
            if let Some(off) = xaml::ui_element_actual_offset(XamlPtr(el.0)) {
                x += off.x as f64;
                y += off.y as f64;
                seen = true;
            }
            el.release();
        }
        if rec.parent == 0 {
            break;
        }
        if let Some(&pidx) = by_handle.get(&rec.parent) {
            if snapshot[pidx].ty.ends_with("DesktopWindowXamlSource") {
                break;
            }
        }
        cur = rec.parent;
    }
    if seen {
        Some((x, y))
    } else {
        None
    }
}

/// True when the element is still attached to a live visual tree; TAP only
/// reports additions, so records for deleted tiles linger in the snapshot and
/// must not take up grid slots.
unsafe fn is_live(site: *mut c_void, handle: u64) -> bool {
    let Some(el) = ComPtr(site).get_inspectable(handle) else {
        return false;
    };
    let parent = xaml::visual_parent(XamlPtr(el.0));
    el.release();
    match parent {
        Some(p) => {
            p.release();
            true
        }
        None => false,
    }
}

/// Hide uninstall/duplicate shortcuts and expanded folder tiles, then repack
/// the all-apps grid into one flat, left-aligned page.
pub fn refresh() {
    ensure_timer();
    ensure_subclass();
    let site = crate::tap::SITE.load(Ordering::SeqCst);
    if site.is_null() {
        return;
    }
    let snapshot = crate::elements_snapshot();
    let mut by_handle: HashMap<u64, usize> = HashMap::with_capacity(snapshot.len());
    for (i, r) in snapshot.iter().enumerate() {
        by_handle.insert(r.handle, i);
    }

    // --- locate the all-apps grid -------------------------------------------
    let Some(grid) = snapshot
        .iter()
        .find(|r| r.name == "AllAppsGrid" && short(&r.ty) == "GridView")
    else {
        return;
    };
    let grid_handle = grid.handle;
    let pinned = snapshot
        .iter()
        .find(|r| r.name == "StartMenuPinnedList")
        .map(|r| r.handle);

    // --- read tile labels + uninstall shortcuts ------------------------------
    let mut item_texts: HashMap<u64, Vec<String>> = HashMap::new();
    let mut uninstall_items: HashSet<u64> = HashSet::new();
    for r in &snapshot {
        if short(&r.ty) != "TextBlock" {
            continue;
        }
        let Some(item) = ancestor_of(&snapshot, &by_handle, r.handle, "GridViewItem") else {
            continue;
        };
        let Some(text) = (unsafe { read_text(site, r) }) else {
            continue;
        };
        if is_uninstall(&text) {
            uninstall_items.insert(item);
        }
        item_texts.entry(item).or_default().push(text);
    }

    // --- folder tiles (AllAppsSuiteLogo) -------------------------------------
    let mut suite_items: HashSet<u64> = HashSet::new();
    for r in &snapshot {
        if r.name != "AllAppsSuiteLogo" {
            continue;
        }
        if let Some(item) = ancestor_of(&snapshot, &by_handle, r.handle, "GridViewItem") {
            suite_items.insert(item);
        }
    }
    let mut suite_labels: Vec<(u64, String)> = Vec::new();
    for r in &snapshot {
        if short(&r.ty) != "GridViewItem" || !suite_items.contains(&r.handle) {
            continue;
        }
        if !is_descendant(&snapshot, &by_handle, r.handle, grid_handle) {
            continue;
        }
        if pinned.is_some_and(|p| is_descendant(&snapshot, &by_handle, r.handle, p)) {
            continue;
        }
        if !(unsafe { is_live(site, r.handle) }) {
            continue;
        }
        let label = item_texts
            .get(&r.handle)
            .map(|texts| pick_label(texts))
            .unwrap_or_default();
        if !label.is_empty() {
            suite_labels.push((r.handle, label));
        }
    }
    let labels: Vec<String> = suite_labels.iter().map(|(_, l)| l.clone()).collect();
    report_folder_tiles(&labels);

    // Folders the host has already pulled out: hide their folder tile so only
    // the individual app tiles show (even if the shell keeps the folder tile).
    let expanded: HashSet<String> = read_labels(EXPANDED_FILE)
        .into_iter()
        .map(|l| label_key(&l))
        .collect();
    let expanded_suite: HashSet<u64> = suite_labels
        .iter()
        .filter(|(_, l)| expanded.contains(&label_key(l)))
        .map(|(h, _)| *h)
        .collect();

    // --- collect the all-apps tiles in the shell's sorted order -------------
    // TAP reports the tile containers in the shell's own item order: the
    // "most used" strip first, then the alphabetical groups. Use that stable
    // order for de-duplication (keep the later A–Z entry, hide the earlier
    // "most used" copy) and for laying the visible tiles out row-major.
    let mut ordered: Vec<(u64, String)> = Vec::new();
    for r in &snapshot {
        if short(&r.ty) != "GridViewItem" {
            continue;
        }
        if !is_descendant(&snapshot, &by_handle, r.handle, grid_handle) {
            continue;
        }
        if pinned.is_some_and(|p| is_descendant(&snapshot, &by_handle, r.handle, p)) {
            continue;
        }
        if uninstall_items.contains(&r.handle) || expanded_suite.contains(&r.handle) {
            continue;
        }
        if !(unsafe { is_live(site, r.handle) }) {
            continue;
        }
        let label = item_texts
            .get(&r.handle)
            .map(|texts| pick_label(texts))
            .unwrap_or_default();
        ordered.push((r.handle, label));
    }
    // TAP's list order follows container creation/recycling, not the on-screen
    // order; with a long list the recycled handles come back scrambled. Sort by
    // the shell's own layout slots (group row, then column) so the flat page
    // keeps the Start menu's alphabetical order.
    let mut positioned: Vec<(u64, String, f64, f64)> = ordered
        .into_iter()
        .map(|(handle, label)| {
            let (x, y) = unsafe { fast_offset(&snapshot, &by_handle, site, handle) }
                .unwrap_or((0.0, 0.0));
            (handle, label, x, y)
        })
        .collect();
    positioned.sort_by(|a, b| {
        let ay = (a.3 * 4.0).round() as i64;
        let by = (b.3 * 4.0).round() as i64;
        ay.cmp(&by)
            .then_with(|| a.2.partial_cmp(&b.2).unwrap_or(core::cmp::Ordering::Equal))
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
    let mut pos: HashMap<u64, (f64, f64)> = HashMap::with_capacity(positioned.len());
    for &(handle, _, x, y) in &positioned {
        pos.insert(handle, (x, y));
    }
    let ordered: Vec<(u64, String)> = positioned
        .into_iter()
        .map(|(handle, label, _, _)| (handle, label))
        .collect();
    let mut seen_from_end: HashSet<String> = HashSet::new();
    let mut duplicate_items: HashSet<u64> = HashSet::new();
    for (handle, label) in ordered.iter().rev() {
        let key = label_key(label);
        if key.is_empty() {
            continue;
        }
        if !seen_from_end.insert(key) {
            duplicate_items.insert(*handle);
        }
    }
    let visible_order: Vec<u64> = ordered
        .iter()
        .filter(|(h, _)| !duplicate_items.contains(h))
        .map(|(h, _)| *h)
        .collect();
    let mut hidden_items = uninstall_items;
    hidden_items.extend(duplicate_items.iter().copied());
    hidden_items.extend(expanded_suite.iter().copied());

    // Grid tiles are hidden by moving them off-screen with RenderTransform:
    // collapsing a GridViewItem inside the grouped Start grid makes WinUI
    // rebuild the containers, which drops our transforms. The folder modal is
    // not part of the transformed grid, so uninstall shortcuts there are still
    // collapsed directly.
    let mut hidden_grid: Vec<(u64, f64, f64)> = Vec::new();
    for r in &snapshot {
        if short(&r.ty) != "GridViewItem" {
            continue;
        }
        if !is_descendant(&snapshot, &by_handle, r.handle, grid_handle) {
            continue;
        }
        if pinned.is_some_and(|p| is_descendant(&snapshot, &by_handle, r.handle, p)) {
            continue;
        }
        if !hidden_items.contains(&r.handle) {
            continue;
        }
        if !(unsafe { is_live(site, r.handle) }) {
            continue;
        }
        let offset = pos
            .get(&r.handle)
            .copied()
            .or_else(|| unsafe { fast_offset(&snapshot, &by_handle, site, r.handle) });
        if let Some((x, y)) = offset {
            hidden_grid.push((r.handle, x, y));
        }
    }
    if let Ok(mut collapsed) = COLLAPSED.lock() {
        let collapsed_set = collapsed.get_or_insert_with(HashSet::new);
        let mut present: HashSet<u64> = HashSet::new();
        for r in &snapshot {
            if short(&r.ty) != "GridViewItem" {
                continue;
            }
            if is_descendant(&snapshot, &by_handle, r.handle, grid_handle) {
                continue;
            }
            if !(unsafe { is_live(site, r.handle) }) {
                continue;
            }
            present.insert(r.handle);
            if hidden_items.contains(&r.handle) {
                if collapsed_set.insert(r.handle) {
                    unsafe { set_visibility(site, r, false) };
                }
            } else if collapsed_set.remove(&r.handle) {
                unsafe { set_visibility(site, r, true) };
            }
        }
        collapsed_set.retain(|h| present.contains(h));
    }

    // --- gather geometry for the visible tiles ------------------------------
    if visible_order.is_empty() {
        return;
    }
    let mut tiles: Vec<Tile> = Vec::with_capacity(visible_order.len());
    let mut wrap_handle: u64 = 0;
    for &handle in &visible_order {
        let Some(&idx) = by_handle.get(&handle) else {
            continue;
        };
        let r = &snapshot[idx];
        let Some(element) = (unsafe { ComPtr(site).get_inspectable(r.handle) }) else {
            continue;
        };
        let w = unsafe { xaml::framework_element_actual_width(XamlPtr(element.0)) };
        let h = unsafe { xaml::framework_element_actual_height(XamlPtr(element.0)) };
        unsafe { element.release() };
        if w < 8.0 || h < 8.0 {
            continue;
        }
        let Some((x, y)) = pos
            .get(&r.handle)
            .copied()
            .or_else(|| unsafe { fast_offset(&snapshot, &by_handle, site, r.handle) })
        else {
            continue;
        };
        if wrap_handle == 0 {
            if let Some(p) = ancestor_of(&snapshot, &by_handle, r.parent, "ItemsWrapGrid") {
                wrap_handle = p;
            }
        }
        tiles.push(Tile {
            handle: r.handle,
            x,
            y,
            w,
            h,
        });
    }
    // A layout pass that catches GridView mid-recycle sees zero-sized items; do
    // not write a partial grid (that is what leaves blank slots), wait for the
    // next scheduled pass to see the full set.
    if tiles.len() != visible_order.len() || tiles.is_empty() || wrap_handle == 0 {
        return;
    }

    // --- flat grid -----------------------------------------------------------
    let Some(wrap_el) = (unsafe { ComPtr(site).get_inspectable(wrap_handle) }) else {
        return;
    };
    let wrap_w = unsafe { xaml::framework_element_actual_width(XamlPtr(wrap_el.0)) };
    unsafe { wrap_el.release() };
    let Some((grid_x, _wrap_y)) =
        (unsafe { fast_offset(&snapshot, &by_handle, site, wrap_handle) })
    else {
        return;
    };
    // Top-left of the all-apps viewport, plus a small breathing gap below the
    // search bar. The wrap panel's own offset still carries the grouped layout's
    // header spacing on this build, which leaves a tall empty band.
    let Some((_, viewport_y)) =
        (unsafe { fast_offset(&snapshot, &by_handle, site, grid_handle) })
    else {
        return;
    };
    let Some(grid_el) = (unsafe { ComPtr(site).get_inspectable(grid_handle) }) else {
        return;
    };
    let grid_h = unsafe { xaml::framework_element_actual_height(XamlPtr(grid_el.0)) };
    let grid_w = unsafe { xaml::framework_element_actual_width(XamlPtr(grid_el.0)) };
    unsafe { grid_el.release() };
    let grid_y = viewport_y + 8.0;
    let avail_w = if wrap_w > 80.0 { wrap_w } else { grid_w };
    let avail_h = if grid_h > 80.0 { grid_h - 8.0 } else { 400.0 };
    let base_w = tiles.iter().fold(0.0f64, |m, t| m.max(t.w));
    let base_h = tiles.iter().fold(0.0f64, |m, t| m.max(t.h));
    if base_w < 8.0 || base_h < 8.0 || avail_w < 8.0 {
        return;
    }

    // Keep full-size tiles and let the page scroll vertically when there are
    // more shortcuts than fit in the viewport.
    let n = tiles.len();
    let cols = ((avail_w / base_w).floor() as usize).max(1);
    let rows = (n + cols - 1) / cols;
    let cell_w = base_w;
    let cell_h = base_h;
    let max_scroll = (rows as f64 * cell_h - avail_h).max(0.0);
    if let Ok(mut max) = MAX_SCROLL.lock() {
        *max = max_scroll;
    }
    let scroll = if let Ok(mut guard) = SCROLL_Y.lock() {
        if *guard < 0.0 {
            *guard = 0.0;
        }
        if *guard > max_scroll {
            *guard = max_scroll;
        }
        *guard
    } else {
        0.0
    };

    if let Ok(mut changed) = LAST_LOG.lock() {
        let sig = (tiles.len(), cols, rows, 100);
        if *changed != Some(sig) {
            *changed = Some(sig);
            crate::log(&format!(
                "start layout: items={} cols={} rows={} max_scroll={:.0} avail={:.0}x{:.0}",
                sig.0, sig.1, sig.2, max_scroll, avail_w, avail_h
            ));
        }
    }
    let mut cache = match ITEMS.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    let mut live: HashSet<u64> = tiles.iter().map(|t| t.handle).collect();
    live.extend(hidden_grid.iter().map(|(h, _, _)| *h));
    cache.retain(|it| {
        if live.contains(&it.handle) {
            true
        } else {
            unsafe {
                it.xf.release();
                it.element.release();
            }
            false
        }
    });
    for (index, tile) in tiles.iter().enumerate() {
        let row = index / cols;
        let base_tx = grid_x + (index % cols) as f64 * cell_w - tile.x;
        let base_ty = grid_y + row as f64 * cell_h - tile.y;
        let ty = base_ty - scroll;
        let pos = cache.iter().position(|it| it.handle == tile.handle);
        let slot = match pos {
            Some(i) => i,
            None => {
                let Some(element) = (unsafe { ComPtr(site).get_inspectable(tile.handle) }) else {
                    continue;
                };
                let Some(xf) = (unsafe { xaml::composite_transform_new() }) else {
                    unsafe { element.release() };
                    continue;
                };
                cache.push(ItemXf {
                    handle: tile.handle,
                    element: ComPtr(element.0),
                    xf: ComPtr(xf.0),
                    last: (-1.0, f64::INFINITY, f64::INFINITY),
                    base_tx,
                    base_ty,
                    follow_scroll: true,
                });
                cache.len() - 1
            }
        };
        let it = &mut cache[slot];
        it.base_tx = base_tx;
        it.base_ty = base_ty;
        it.follow_scroll = true;
        if unsafe { ensure_transform_attached(it) } {
            unsafe {
                xaml::composite_transform_frame(
                    XamlPtr(it.xf.0),
                    1.0,
                    base_tx,
                    ty,
                    &mut it.last,
                    0.01,
                );
            }
        }
    }
    for &(handle, x, y) in &hidden_grid {
        let tx = -10_000.0 - x;
        let ty = -10_000.0 - y;
        let pos = cache.iter().position(|it| it.handle == handle);
        let slot = match pos {
            Some(i) => i,
            None => {
                let Some(element) = (unsafe { ComPtr(site).get_inspectable(handle) }) else {
                    continue;
                };
                let Some(xf) = (unsafe { xaml::composite_transform_new() }) else {
                    unsafe { element.release() };
                    continue;
                };
                cache.push(ItemXf {
                    handle,
                    element: ComPtr(element.0),
                    xf: ComPtr(xf.0),
                    last: (-1.0, f64::INFINITY, f64::INFINITY),
                    base_tx: tx,
                    base_ty: ty,
                    follow_scroll: false,
                });
                cache.len() - 1
            }
        };
        let it = &mut cache[slot];
        it.base_tx = tx;
        it.base_ty = ty;
        it.follow_scroll = false;
        if unsafe { ensure_transform_attached(it) } {
            unsafe {
                xaml::composite_transform_frame(XamlPtr(it.xf.0), 1.0, tx, ty, &mut it.last, 0.01);
            }
        }
    }
}
