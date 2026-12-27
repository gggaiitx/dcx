//! Start-menu adaptations that XAML property rules cannot express.
//!
//! * Uninstall shortcuts ("卸载 …", "Uninstall …") and duplicate entries for the
//!   same app (the "most used" strip repeats apps that are also in the A–Z
//!   list) are hidden by collapsing their `GridViewItem` container.
//! * The all-apps `GridView` is grouped alphabetically, and WinUI starts a new
//!   row for every group. The theme hides the group headers, but the grouped
//!   layout still breaks rows; to show every shortcut as one flat tiled page we
//!   give each tile a `CompositeTransform` that translates it from its group
//!   slot into a dense row-major grid. `RenderTransform` participates in hit
//!   testing, so hover and click keep working on the moved tiles.

#![allow(non_snake_case)]

use core::ffi::c_void;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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
}

static ITEMS: Mutex<Vec<ItemXf>> = Mutex::new(Vec::new());
static COLLAPSED: Mutex<Option<HashSet<u64>>> = Mutex::new(None);
static REQUEST_AT: AtomicU64 = AtomicU64::new(0);
static LAST_LOG: Mutex<Option<(usize, usize, usize)>> = Mutex::new(None);
static TEXT_DP: Mutex<Option<usize>> = Mutex::new(None);
static TIMER_STARTED: AtomicBool = AtomicBool::new(false);
static WAS_OPEN: AtomicBool = AtomicBool::new(false);
static RECHECKS: AtomicU32 = AtomicU32::new(0);
const TICK_TIMER_ID: usize = 0x0DC0_0012;
const TICK_MS: u32 = 300;

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[link(name = "user32")]
extern "system" {
    fn WindowFromPoint(pt: Point) -> isize;
    fn GetSystemMetrics(index: i32) -> i32;
}

fn start_menu_visible() -> bool {
    unsafe {
        let x = GetSystemMetrics(0) / 2;
        let y = GetSystemMetrics(1) / 2;
        let hwnd = WindowFromPoint(Point { x, y });
        if hwnd == 0 {
            return false;
        }
        let mut pid: u32 = 0;
        dcx_win32::GetWindowThreadProcessId(hwnd, &mut pid);
        pid == dcx_win32::GetCurrentProcessId()
    }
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
    if open {
        if !was {
            RECHECKS.store(3, Ordering::SeqCst);
            crate::apply_all();
        } else if RECHECKS.load(Ordering::SeqCst) > 0 {
            RECHECKS.fetch_sub(1, Ordering::SeqCst);
            refresh();
        }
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
        for sleep in [260u64, 500, 800] {
            std::thread::sleep(std::time::Duration::from_millis(sleep));
            crate::bootstrap::request_apply();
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

struct Tile {
    handle: u64,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// Hide uninstall/duplicate shortcuts, then repack the all-apps grid into one
/// flat page with the trailing partial row centred.
pub fn refresh() {
    ensure_timer();
    let site = crate::tap::SITE.load(Ordering::SeqCst);
    if site.is_null() {
        return;
    }
    let snapshot = crate::elements_snapshot();
    let mut by_handle: HashMap<u64, usize> = HashMap::with_capacity(snapshot.len());
    for (i, r) in snapshot.iter().enumerate() {
        by_handle.insert(r.handle, i);
    }

    // --- read tile labels + uninstall shortcuts -----------------------------
    let mut item_texts: HashMap<u64, Vec<String>> = HashMap::new();
    let mut uninstall_items: HashSet<u64> = HashSet::new();
    for r in &snapshot {
        if short(&r.ty) != "TextBlock" {
            continue;
        }
        let Some(item) = ancestor_of(&snapshot, &by_handle, r.handle, "GridViewItem") else {
            continue;
        };
        if let Some(text) = unsafe { read_text(site, r) } {
            if is_uninstall(&text) {
                uninstall_items.insert(item);
            }
            item_texts.entry(item).or_default().push(text);
        }
    }

    // --- collect the all-apps tiles in the shell's sorted order -------------
    let Some(grid) = snapshot
        .iter()
        .find(|r| r.name == "AllAppsGrid" && short(&r.ty) == "GridView")
    else {
        return;
    };
    let pinned = snapshot
        .iter()
        .find(|r| r.name == "StartMenuPinnedList")
        .map(|r| r.handle);

    // TAP reports the tile containers in the shell's own item order: the
    // "most used" strip first, then the alphabetical groups. Use that stable
    // order for de-duplication (keep the later A–Z entry, hide the earlier
    // "most used" copy) and for laying the visible tiles out row-major.
    let mut ordered: Vec<(u64, String)> = Vec::new();
    for r in &snapshot {
        if short(&r.ty) != "GridViewItem" {
            continue;
        }
        if !is_descendant(&snapshot, &by_handle, r.handle, grid.handle) {
            continue;
        }
        if pinned.is_some_and(|p| is_descendant(&snapshot, &by_handle, r.handle, p)) {
            continue;
        }
        if uninstall_items.contains(&r.handle) {
            continue;
        }
        let label = item_texts
            .get(&r.handle)
            .map(|texts| pick_label(texts))
            .unwrap_or_default();
        ordered.push((r.handle, label));
    }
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
        if !is_descendant(&snapshot, &by_handle, r.handle, grid.handle) {
            continue;
        }
        if pinned.is_some_and(|p| is_descendant(&snapshot, &by_handle, r.handle, p)) {
            continue;
        }
        if !hidden_items.contains(&r.handle) {
            continue;
        }
        if let Some((x, y)) = unsafe { crate::hover::absolute_offset(&snapshot, site, r.handle) } {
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
            if is_descendant(&snapshot, &by_handle, r.handle, grid.handle) {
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
        let Some((x, y)) = (unsafe { crate::hover::absolute_offset(&snapshot, site, r.handle) })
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
    if tiles.is_empty() || wrap_handle == 0 {
        return;
    }
    let Some(wrap_el) = (unsafe { ComPtr(site).get_inspectable(wrap_handle) }) else {
        return;
    };
    let wrap_w = unsafe { xaml::framework_element_actual_width(XamlPtr(wrap_el.0)) };
    unsafe { wrap_el.release() };
    let Some((grid_x, _wrap_y)) =
        (unsafe { crate::hover::absolute_offset(&snapshot, site, wrap_handle) })
    else {
        return;
    };
    // Top-left of the all-apps viewport, plus a small breathing gap below the
    // search bar. The wrap panel's own offset still carries the grouped layout's
    // header spacing on this build, which leaves a tall empty band.
    let Some((_, viewport_y)) =
        (unsafe { crate::hover::absolute_offset(&snapshot, site, grid.handle) })
    else {
        return;
    };
    let grid_y = viewport_y + 8.0;
    let cell_w = tiles.iter().fold(0.0f64, |m, t| m.max(t.w));
    let cell_h = tiles.iter().fold(0.0f64, |m, t| m.max(t.h));
    if cell_w < 8.0 || cell_h < 8.0 {
        return;
    }
    let cols = ((wrap_w / cell_w).floor() as usize).max(1);
    let rows = (tiles.len() + cols - 1) / cols;
    let last_row_start = rows.saturating_sub(1) * cols;
    let last_row_count = tiles.len() - last_row_start;
    // Centre the partial trailing row so its empty cells split evenly on both
    // sides instead of leaving a gap at the right edge.
    let last_row_offset = if last_row_count < cols {
        ((cols - last_row_count) as f64 * cell_w) / 2.0
    } else {
        0.0
    };

    if let Ok(mut changed) = LAST_LOG.lock() {
        let sig = (tiles.len(), cols, rows);
        if *changed != Some(sig) {
            *changed = Some(sig);
            crate::log(&format!(
                "start layout: items={} cols={} rows={}",
                sig.0, sig.1, sig.2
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
        let target_x = if index >= last_row_start {
            grid_x + last_row_offset + (index - last_row_start) as f64 * cell_w
        } else {
            grid_x + (index % cols) as f64 * cell_w
        };
        let tx = target_x - tile.x;
        let ty = grid_y + row as f64 * cell_h - tile.y;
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
                let hr = unsafe {
                    xaml::ui_element_put_render_transform(XamlPtr(element.0), XamlPtr(xf.0))
                };
                if hr < 0 {
                    unsafe {
                        xf.release();
                        element.release();
                    }
                    continue;
                }
                cache.push(ItemXf {
                    handle: tile.handle,
                    element: ComPtr(element.0),
                    xf: ComPtr(xf.0),
                    last: (-1.0, f64::INFINITY, f64::INFINITY),
                });
                cache.len() - 1
            }
        };
        let it = &mut cache[slot];
        // Rewrite every pass: the Start opening transition can replace or clear
        // the element's RenderTransform while keeping the same handle.
        it.last = (-1.0, f64::INFINITY, f64::INFINITY);
        unsafe {
            xaml::composite_transform_frame(XamlPtr(it.xf.0), 1.0, tx, ty, &mut it.last, 0.01);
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
                let hr = unsafe {
                    xaml::ui_element_put_render_transform(XamlPtr(element.0), XamlPtr(xf.0))
                };
                if hr < 0 {
                    unsafe {
                        xf.release();
                        element.release();
                    }
                    continue;
                }
                cache.push(ItemXf {
                    handle,
                    element: ComPtr(element.0),
                    xf: ComPtr(xf.0),
                    last: (-1.0, f64::INFINITY, f64::INFINITY),
                });
                cache.len() - 1
            }
        };
        let it = &mut cache[slot];
        it.last = (-1.0, f64::INFINITY, f64::INFINITY);
        unsafe {
            xaml::composite_transform_frame(XamlPtr(it.xf.0), 1.0, tx, ty, &mut it.last, 0.01);
        }
    }
}
