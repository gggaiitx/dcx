//! Taskbar button watch for the hover magnifier.
//!
//! `record_element` (lib.rs) only hears about a `TaskListButton` when the shell
//! creates or recycles one (`VisualMutationType::Add`). Two things still need a
//! periodic look at the live tree:
//!
//! * a pure drag-and-drop reorder moves existing buttons in layout without
//!   recycling them, so the `Add` callback never runs — `hover` would keep a
//!   stale geometry table and write translations onto elements that are now
//!   elsewhere on screen;
//! * a freshly opened window can miss its `Add` callback entirely, leaving a
//!   live repeater child that `ELEMENTS` does not know about.
//!
//! This module samples the repeater every 250 ms (and one-shot right after a
//! button change) to reconcile the element list and to bump `hover`'s dirty
//! flag whenever the layout signature changes. It is **read-only** towards the
//! taskbar: the old file-box slot reservation (right margin on the repeater,
//! `box_slot.txt`, `box_host_alive`) was removed when the box became a normal
//! taskbar application.

#![allow(non_snake_case)]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

use dcx_xaml::com::ComPtr as XamlPtr;
use dcx_xaml::xaml;

use crate::xaml::ComPtr;

const TIMER_ID: usize = 0x0DC0_0002;
const TICK_MS: u32 = 250;
/// One-shot timer: sample right after the layout pass that reported a button
/// change, instead of waiting for the next beat.
const TIMER_SOON: usize = 0x0DC0_0003;
/// Re-inspect the repeater's child list at least this often (ticks), even when
/// its size did not change: a recycled element keeps the count but can carry a
/// stale parent link.
const RECON_FULL_TICKS: u32 = 8;

static STARTED: AtomicBool = AtomicBool::new(false);
static TICKS: AtomicU32 = AtomicU32::new(0);
static SOON_ARMED: AtomicBool = AtomicBool::new(false);
static LAST_TICK: AtomicU64 = AtomicU64::new(0);
static REARMED: AtomicBool = AtomicBool::new(false);
/// A live sampler ticks every 250 ms; three seconds of silence means the timer
/// is gone, not that it is merely slow.
const QUIET_MS: u128 = 3000;

/// Last seen per-button layout signature: `(element handle, rounded x in DIP)`,
/// sorted by handle.
static LAST_SIG: Mutex<Option<Vec<(u64, i64)>>> = Mutex::new(None);
/// State of the live child scan of `TaskbarFrameRepeater` (see [`reconcile`]).
static RECON: Mutex<Option<ReconMemo>> = Mutex::new(None);

struct ReconMemo {
    repeater: u64,
    children: u32,
    full_at_seq: u32,
}

#[link(name = "user32")]
extern "system" {
    fn FindWindowW(class: *const u16, name: *const u16) -> isize;
}

/// Start sampling. Must run on the thread that hosts the taskbar XAML — the
/// timer delivers to that thread's message queue, and XAML may only be read
/// there.
pub fn ensure_started() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    unsafe {
        dcx_win32::SetTimer(0, TIMER_ID, TICK_MS, timer_proc as *const () as usize);
    }
    crate::log("watch: taskbar button sampler started");
}

/// A task button appeared or vanished: sample once shortly after the layout
/// pass settles.
pub fn note_change() {
    ensure_started();
    if SOON_ARMED.swap(true, Ordering::SeqCst) {
        return;
    }
    unsafe {
        dcx_win32::SetTimer(0, TIMER_SOON, 16, soon_proc as *const () as usize);
    }
}

unsafe extern "system" fn soon_proc(_hwnd: isize, _msg: u32, _id: usize, _time: u32) {
    unsafe {
        dcx_win32::KillTimer(0, TIMER_SOON);
    }
    SOON_ARMED.store(false, Ordering::SeqCst);
    tick();
}

/// Revive the sampler if its timer stopped firing.
///
/// `SetTimer(0, …)` binds the timer to the *calling thread*, and XAML recycles
/// the dispatcher threads it hands to third-party callbacks: measured on
/// 10.0.26200, the sampler ran for exactly ~8 minutes after attach and then
/// went quiet for good while the shell itself stayed healthy. `hover`'s timer
/// survives because it is re-armed on every retune, so it is the natural place
/// to notice and re-arm. `SetTimer` replaces the entry, and the call now
/// happens on a thread that is demonstrably pumping.
pub fn keep_alive() {
    if !STARTED.load(Ordering::SeqCst) {
        ensure_started();
        return;
    }
    let last = LAST_TICK.load(Ordering::SeqCst);
    if last == 0 {
        return;
    }
    let now = now_ms() as u64;
    if (now as u128).saturating_sub(last as u128) < QUIET_MS {
        return;
    }
    LAST_TICK.store(now, Ordering::SeqCst);
    unsafe {
        dcx_win32::SetTimer(0, TIMER_ID, TICK_MS, timer_proc as *const () as usize);
    }
    if !REARMED.swap(true, Ordering::SeqCst) {
        crate::log("watch: taskbar button sampler re-armed (timer had gone silent)");
    }
}

unsafe extern "system" fn timer_proc(_hwnd: isize, _msg: u32, _id: usize, _time: u32) {
    tick();
}

/// Reconcile the recorded element list with the live repeater children.
///
/// [`crate::ELEMENTS`] is filled only by the TAP `Add` callback. On this build
/// that event can be missed for a freshly opened app (measured: a running
/// window whose pinned sibling sat right before it — the newest button never
/// entered the store, so hover's geometry table missed it). The repeater's
/// children are exactly the row items, so read them from the live tree with
/// `VisualTreeHelper` instead of trusting the event.
fn reconcile(seq: u32) {
    let site = crate::tap::SITE.load(Ordering::SeqCst);
    if site.is_null() {
        return;
    }
    let snapshot = crate::elements_snapshot();
    let Some(repeater) = snapshot
        .iter()
        .find(|r| r.name == "TaskbarFrameRepeater" && r.ty.contains("ItemsRepeater"))
    else {
        return;
    };
    let Some(element) = (unsafe { ComPtr(site).get_inspectable(repeater.handle) }) else {
        return;
    };
    let children = unsafe { xaml::visual_children_count(XamlPtr(element.0)) };
    let full = match RECON.lock() {
        Ok(g) => match &*g {
            Some(m) if m.repeater == repeater.handle => {
                m.children != children || seq.wrapping_sub(m.full_at_seq) >= RECON_FULL_TICKS
            }
            _ => true,
        },
        Err(_) => true,
    };
    if full {
        let known: std::collections::HashSet<u64> = snapshot.iter().map(|r| r.handle).collect();
        let mut added = 0usize;
        let mut reparented = 0usize;
        for index in 0..children as i32 {
            let Some(child) = (unsafe { xaml::visual_child(XamlPtr(element.0), index) }) else {
                continue;
            };
            let class = unsafe { xaml::class_name(XamlPtr(child.0)) };
            if class == "Taskbar.TaskListButton" {
                let handle = unsafe { ComPtr(site).get_handle_from_inspectable(child.0) };
                if let Some(handle) = handle {
                    if known.contains(&handle) {
                        if crate::refresh_element_parent(handle, repeater.handle) {
                            reparented += 1;
                        }
                    } else {
                        crate::record_element(repeater.handle, handle, &class, "TaskListButton");
                        added += 1;
                    }
                }
            }
            unsafe { child.release() };
        }
        if added > 0 || reparented > 0 {
            crate::log(&format!(
                "watch: reconcile children={children} added={added} reparented={reparented}"
            ));
            if reparented > 0 {
                crate::hover::mark_dirty();
            }
        }
        if let Ok(mut g) = RECON.lock() {
            *g = Some(ReconMemo {
                repeater: repeater.handle,
                children,
                full_at_seq: seq,
            });
        }
    }
    unsafe { element.release() };
}

fn tick() {
    LAST_TICK.store(now_ms() as u64, Ordering::SeqCst);
    let seq = TICKS.fetch_add(1, Ordering::SeqCst) + 1;
    if seq >= 4 {
        reconcile(seq);
    }
    if let Some(sig) = layout_signature() {
        let n = sig.len();
        let changed = match LAST_SIG.lock() {
            Ok(mut g) => {
                let changed = g.as_ref() != Some(&sig);
                if changed {
                    *g = Some(sig);
                }
                changed
            }
            Err(_) => false,
        };
        if changed {
            crate::log(&format!(
                "watch: layout signature changed (n={n}) — marking hover dirty"
            ));
            crate::hover::mark_dirty();
        }
    }
}

/// Per-button layout signature — see [`LAST_SIG`]. Rounded to 1 DIP so sub-pixel
/// layout jitter does not flap the dirty flag every tick.
fn layout_signature() -> Option<Vec<(u64, i64)>> {
    let site = crate::tap::SITE.load(Ordering::SeqCst);
    if site.is_null() {
        return None;
    }
    let bar = unsafe { FindWindowW(wstr("Shell_TrayWnd").as_ptr(), core::ptr::null()) };
    let mut rc = dcx_win32::RECT::default();
    if bar == 0 || unsafe { dcx_win32::GetWindowRect(bar, &mut rc) } == 0 || rc.right <= rc.left {
        return None;
    }
    let dpi = unsafe { dcx_win32::GetDpiForWindow(bar) }.max(96) as f64 / 96.0;
    let bar_w_dip = (rc.right - rc.left) as f64 / dpi;
    let snapshot = crate::elements_snapshot();
    let mut sig: Vec<(u64, i64)> = Vec::new();
    for record in snapshot
        .iter()
        .filter(|r| r.name == "TaskListButton" && r.ty.starts_with("Taskbar."))
    {
        let Some((x, _y)) =
            (unsafe { crate::hover::absolute_offset(&snapshot, site, record.handle) })
        else {
            continue;
        };
        let Some(element) = (unsafe { ComPtr(site).get_inspectable(record.handle) }) else {
            continue;
        };
        let w = unsafe { xaml::framework_element_actual_width(XamlPtr(element.0)) };
        unsafe { element.release() };
        if w < 8.0 {
            continue;
        }
        // `ItemsRepeater` parks recycled buttons far off-screen (measured x ≈
        // -9700 DIP).
        if x < -1.0 || x + w > bar_w_dip + 1.0 {
            continue;
        }
        sig.push((record.handle, x.round() as i64));
    }
    if sig.is_empty() {
        return None;
    }
    sig.sort_by_key(|(h, _)| *h);
    Some(sig)
}

fn wstr(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}
