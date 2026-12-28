//! Pull Start-menu folder tiles out into flat app tiles.
//!
//! Win11 25H2's all-apps grid groups shortcuts that live in the same Start Menu
//! folder into a folder tile (`AllAppsSuiteLogo`), opening a modal on click.
//! The injected engine reports the folder tile labels it sees
//! (`start_folder_tiles.txt`); this module resolves those folders under the
//! user/common Programs directories, copies their shortcuts into the user
//! Programs root (skipping uninstall entries and localizing names from
//! `desktop.ini`), and records every copy in `start_flat.toml`. Once the
//! shortcuts are ordinary root entries the shell lists them as individual app
//! tiles and drops the folder tile; the engine reads `start_expanded_labels.txt`
//! and hides any folder tile the shell still keeps.
//!
//! Copies are only written while the Start menu is closed, and the (hidden)
//! StartMenuExperienceHost process is restarted afterwards so the next open
//! re-indexes a clean, sorted list. `cleanup` removes every copy and is called
//! on the restore-taskbar-and-quit path.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const STATE_FILE: &str = "start_flat.toml";
const REQUEST_FILE: &str = "start_folder_tiles.txt";
const EXPANDED_FILE: &str = "start_expanded_labels.txt";
const POLL: Duration = Duration::from_millis(500);
const RESCAN_EVERY: Duration = Duration::from_secs(5);

static STOP: AtomicBool = AtomicBool::new(false);
/// Serialises a tick against [`cleanup`] so a reconcile cannot recreate a copy
/// after cleanup has deleted it.
static WORK: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
struct State {
    #[serde(default)]
    folders: Vec<FolderState>,
    #[serde(default)]
    copies: Vec<CopyState>,
    /// Source shortcut paths the user deleted from the flat list; they are
    /// not recreated on the next reconcile.
    #[serde(default)]
    suppressed: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct FolderState {
    label: String,
    dirs: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct CopyState {
    file: String,
    source: String,
    folder: String,
}

struct Child {
    source: PathBuf,
    label: String,
    ext: String,
}

#[derive(Default)]
struct IniInfo {
    folder_name: Option<String>,
    files: HashMap<String, String>,
}

#[link(name = "shlwapi")]
extern "system" {
    fn SHLoadIndirectString(
        source: *const u16,
        out: *mut u16,
        cch: u32,
        reserved: *mut c_void,
    ) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn SHChangeNotify(event_id: i32, flags: u32, item1: *const c_void, item2: *const c_void);
}

const SHCNE_UPDATEDIR: i32 = 0x0000_1000;
const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
const SHCNF_PATHW: u32 = 0x0005;
const SHCNF_FLUSH: u32 = 0x1000;

/// Tell the shell that the Programs folder changed; without this the Start
/// menu keeps cached entries for deleted copies (or misses new ones) even
/// after StartMenuExperienceHost restarts.
fn notify_programs_changed() {
    if let Some(root) = user_programs() {
        let wide: Vec<u16> = root
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SHChangeNotify(
                SHCNE_UPDATEDIR,
                SHCNF_PATHW | SHCNF_FLUSH,
                wide.as_ptr() as *const c_void,
                std::ptr::null(),
            );
        }
    }
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, 0, std::ptr::null(), std::ptr::null());
    }
}

fn data_file(name: &str) -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("dcx").join(name))
}

fn user_programs() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs"),
    )
}

fn common_programs() -> PathBuf {
    let data = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    data.join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
}

fn load_state() -> State {
    let Some(path) = data_file(STATE_FILE) else {
        return State::default();
    };
    match fs::read_to_string(&path) {
        Ok(text) => match toml::from_str::<State>(&text) {
            Ok(state) => state,
            Err(e) => {
                eprintln!("[dcx-host] start flat: parse state failed ({e}); starting empty");
                State::default()
            }
        },
        Err(_) => State::default(),
    }
}

fn write_expanded(state: &State) {
    let mut labels: Vec<String> = state.folders.iter().map(|f| f.label.clone()).collect();
    labels.sort_by_key(|s| s.to_lowercase());
    labels.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let text = if labels.is_empty() {
        String::new()
    } else {
        format!("{}\n", labels.join("\n"))
    };
    if let Some(path) = data_file(EXPANDED_FILE) {
        if let Err(e) = dcx_win32::config_file::write_atomic(&path, text.as_bytes()) {
            eprintln!("[dcx-host] start flat: write expanded labels failed: {e}");
        }
    }
}

fn save_state(state: &State) {
    if let Some(path) = data_file(STATE_FILE) {
        match toml::to_string_pretty(state) {
            Ok(text) => {
                if let Err(e) = dcx_win32::config_file::write_atomic(&path, text.as_bytes()) {
                    eprintln!("[dcx-host] start flat: write state failed: {e}");
                }
            }
            Err(e) => eprintln!("[dcx-host] start flat: serialize state failed: {e}"),
        }
    }
    write_expanded(state);
}

fn read_lines(name: &str) -> Vec<String> {
    let Some(path) = data_file(name) else {
        return Vec::new();
    };
    fs::read_to_string(path)
        .map(|text| {
            text.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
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

fn label_key(label: &str) -> String {
    label.trim().to_lowercase()
}

fn source_key(source: &str) -> String {
    source.to_lowercase()
}

fn sanitize(label: &str) -> String {
    let s: String = label
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let s = s.trim().trim_end_matches(['.', ' ']).trim().to_string();
    if s.is_empty() {
        "shortcut".to_string()
    } else {
        s
    }
}

fn load_indirect(source: &str) -> Option<String> {
    let wide: Vec<u16> = source.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = [0u16; 512];
    let hr = unsafe {
        SHLoadIndirectString(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, std::ptr::null_mut())
    };
    if hr < 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

fn resolve_localized(value: &str) -> String {
    let v = value.trim().trim_matches('"');
    if let Some(rest) = v.strip_prefix('@') {
        if let Some(text) = load_indirect(v) {
            if !text.trim().is_empty() {
                return text.trim().to_string();
            }
        }
        return rest.to_string();
    }
    v.to_string()
}

fn decode_ini(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.iter().take(64).filter(|&&b| b == 0).count() > 2 {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn read_desktop_ini(dir: &Path) -> IniInfo {
    let Ok(bytes) = fs::read(dir.join("desktop.ini")) else {
        return IniInfo::default();
    };
    let text = decode_ini(&bytes);
    let mut info = IniInfo::default();
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        let Some(eq) = line.find('=') else {
            continue;
        };
        let key = line[..eq].trim();
        let value = line[eq + 1..].trim();
        if section == ".shellclassinfo" && key.eq_ignore_ascii_case("LocalizedResourceName") {
            let name = resolve_localized(value);
            if !name.is_empty() {
                info.folder_name = Some(name);
            }
        } else if section == "localizedfilenames" {
            let k = key.trim_matches('"').to_lowercase();
            let name = resolve_localized(value);
            if !k.is_empty() && !name.is_empty() {
                info.files.insert(k, name);
            }
        }
    }
    info
}

fn dir_display_name(dir: &Path) -> String {
    if let Some(name) = read_desktop_ini(dir).folder_name {
        return name;
    }
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn collect_shortcuts(dir: &Path, out: &mut Vec<Child>, seen: &mut HashSet<String>) {
    let ini = read_desktop_ini(dir);
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
    for ent in entries {
        let path = ent.path();
        let name = ent.file_name().to_string_lossy().into_owned();
        let Ok(ft) = ent.file_type() else { continue };
        if ft.is_dir() {
            collect_shortcuts(&path, out, seen);
            continue;
        }
        let lower = name.to_lowercase();
        let is_link = lower.ends_with(".lnk")
            || lower.ends_with(".url")
            || lower.ends_with(".appref-ms");
        if !is_link {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("lnk")
            .to_ascii_lowercase();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&name)
            .trim()
            .to_string();
        let label = ini
            .files
            .get(&lower)
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| stem.clone());
        if is_uninstall(&label) || is_uninstall(&stem) {
            continue;
        }
        let key = label_key(&label);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        out.push(Child {
            source: path,
            label,
            ext,
        });
    }
}

fn resolve_folder(label: &str) -> Option<(Vec<String>, Vec<Child>)> {
    let mut roots = Vec::new();
    if let Some(p) = user_programs() {
        roots.push(p);
    }
    roots.push(common_programs());
    let key = label_key(label);
    let mut dirs: Vec<PathBuf> = Vec::new();
    for root in &roots {
        let Ok(rd) = fs::read_dir(root) else { continue };
        for ent in rd.flatten() {
            let Ok(ft) = ent.file_type() else { continue };
            if !ft.is_dir() {
                continue;
            }
            let path = ent.path();
            let disp = dir_display_name(&path);
            let raw = ent.file_name().to_string_lossy().into_owned();
            if label_key(&disp) == key || label_key(&raw) == key {
                dirs.push(path);
            }
        }
    }
    if dirs.is_empty() {
        return None;
    }
    let mut children = Vec::new();
    let mut seen = HashSet::new();
    for dir in &dirs {
        collect_shortcuts(dir, &mut children, &mut seen);
    }
    let dir_strings = dirs
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    Some((dir_strings, children))
}

fn destination_file(child: &Child) -> String {
    format!("{}.{}", sanitize(&child.label), child.ext)
}

fn suppress_source(state: &mut State, source: &Path, file: &str, reason: &str) {
    let text = source.to_string_lossy().into_owned();
    if !state
        .suppressed
        .iter()
        .any(|s| source_key(s) == source_key(&text))
    {
        println!(
            "[dcx-host] start flat: {} '{}' — keeping untouched",
            reason, file
        );
        state.suppressed.push(text);
    }
}

fn make_copy(state: &State, folder: &str, child: &Child) -> Option<CopyState> {
    let root = user_programs()?;
    fs::create_dir_all(&root).ok()?;
    let file = destination_file(child);
    let lower = file.to_lowercase();
    if state.copies.iter().any(|c| c.file.to_lowercase() == lower) {
        return None;
    }
    let dest = root.join(&file);
    if dest.exists() {
        return None;
    }
    if let Err(e) = fs::copy(&child.source, &dest) {
        eprintln!(
            "[dcx-host] start flat: copy {} failed: {e}",
            child.source.display()
        );
        return None;
    }
    Some(CopyState {
        file,
        source: child.source.to_string_lossy().into_owned(),
        folder: folder.to_string(),
    })
}

fn remove_copy(root: &Path, copy: &CopyState) {
    if copy.file.is_empty() || copy.file.contains(['\\', '/']) || copy.file.contains("..") {
        return;
    }
    let _ = fs::remove_file(root.join(&copy.file));
}

/// Re-scan every expanded folder and bring its copies in line with the source
/// shortcuts (added, removed, or deleted copies). Returns true when anything
/// changed.
fn reconcile(state: &mut State) -> bool {
    let Some(root) = user_programs() else {
        return false;
    };
    let mut changed = false;
    let mut idx = 0;
    while idx < state.folders.len() {
        let folder = state.folders[idx].clone();
        let dirs: Vec<PathBuf> = folder
            .dirs
            .iter()
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .collect();
        let fkey = folder.label.to_lowercase();
        if dirs.is_empty() {
            let mut kept = Vec::new();
            for copy in state.copies.drain(..) {
                if copy.folder.to_lowercase() == fkey {
                    remove_copy(&root, &copy);
                } else {
                    kept.push(copy);
                }
            }
            state.copies = kept;
            state.folders.remove(idx);
            // Drop stale user-removal marks for a folder that is gone, so a
            // later reinstall of the app is not pre-suppressed.
            let dir_keys: Vec<String> = folder
                .dirs
                .iter()
                .map(|d| d.to_lowercase())
                .collect();
            state.suppressed.retain(|s| {
                let key = s.to_lowercase();
                !dir_keys.iter().any(|d| key.starts_with(d))
            });
            changed = true;
            continue;
        }

        let mut children = Vec::new();
        let mut seen = HashSet::new();
        for dir in &dirs {
            collect_shortcuts(dir, &mut children, &mut seen);
        }
        let desired: HashSet<String> = children
            .iter()
            .map(|c| c.source.to_string_lossy().to_lowercase())
            .collect();

        let mut kept = Vec::new();
        let mut to_suppress: Vec<String> = Vec::new();
        for copy in state.copies.drain(..) {
            if copy.folder.to_lowercase() == fkey {
                let source_ok = desired.contains(&copy.source.to_lowercase())
                    && Path::new(&copy.source).exists();
                let owned = root.join(&copy.file).exists();
                if source_ok && owned {
                    kept.push(copy);
                } else if source_ok && !owned {
                    // The user removed this shortcut from the Programs root:
                    // remember that choice instead of recreating it next tick.
                    to_suppress.push(copy.source.clone());
                    changed = true;
                } else {
                    remove_copy(&root, &copy);
                    changed = true;
                }
            } else {
                kept.push(copy);
            }
        }
        state.copies = kept;
        for source in to_suppress {
            if !state
                .suppressed
                .iter()
                .any(|s| source_key(s) == source_key(&source))
            {
                println!(
                    "[dcx-host] start flat: '{}' removed by user — not restoring",
                    Path::new(&source)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| source.clone())
                );
                state.suppressed.push(source);
            }
        }
        // A suppressed shortcut whose source disappeared is stale; drop the
        // mark so a later reinstall can surface it again.
        let dir_keys: Vec<String> = folder
            .dirs
            .iter()
            .map(|d| d.to_lowercase())
            .collect();
        state.suppressed.retain(|s| {
            let key = s.to_lowercase();
            let in_folder = dir_keys.iter().any(|d| key.starts_with(d));
            !in_folder || Path::new(s).exists()
        });
        state.folders[idx].dirs = dirs
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();

        let mut suppressed: HashSet<String> = state
            .suppressed
            .iter()
            .map(|s| source_key(s))
            .collect();
        let existing: HashSet<String> = state
            .copies
            .iter()
            .filter(|c| c.folder.eq_ignore_ascii_case(&folder.label))
            .map(|c| c.source.to_lowercase())
            .collect();
        for child in children {
            let key = child.source.to_string_lossy().to_lowercase();
            if existing.contains(&key) || suppressed.contains(&key) {
                continue;
            }
            let file = destination_file(&child);
            if root.join(&file).exists() {
                suppress_source(state, &child.source, &file, "existing shortcut");
                suppressed.insert(key);
                changed = true;
                continue;
            }
            if let Some(copy) = make_copy(state, &folder.label, &child) {
                state.copies.push(copy);
                changed = true;
            }
        }
        idx += 1;
    }
    changed
}

fn start_visible() -> bool {
    let pids = crate::injector::start_menu_pids();
    if pids.is_empty() {
        return false;
    }
    let class: Vec<u16> = "Windows.UI.Core.CoreWindow"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut after: isize = 0;
    unsafe {
        loop {
            let hwnd = dcx_win32::FindWindowExW(0, after, class.as_ptr(), std::ptr::null());
            if hwnd == 0 {
                break;
            }
            after = hwnd;
            let mut pid: u32 = 0;
            dcx_win32::GetWindowThreadProcessId(hwnd, &mut pid);
            if pids.contains(&pid)
                && dcx_win32::IsWindowVisible(hwnd) != 0
                && !dcx_win32::is_cloaked(hwnd)
            {
                return true;
            }
        }
    }
    false
}

fn restart_start_host() {
    let status = Command::new("taskkill")
        .args(["/F", "/IM", "StartMenuExperienceHost.exe"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if matches!(status, Ok(s) if s.success()) {
        println!("[dcx-host] start flat: restarted Start host to re-index shortcuts");
    }
}

/// Background loop: expand newly reported folder tiles and keep existing
/// expansions in sync with their source folders.
pub fn spawn() {
    if !dcx_win32::platform::taskbar_style_supported() {
        return;
    }
    std::thread::spawn(|| {
        let mut state = load_state();
        write_expanded(&state);
        let mut last_scan = Instant::now();
        let mut first_scan = true;
        let mut hidden_since: Option<Instant> = None;
        let mut last_request: Vec<String> = Vec::new();
        let mut last_pids: Vec<u32> = Vec::new();
        let mut saw_visible = false;
        let mut reported_unknown: HashSet<String> = HashSet::new();
        loop {
            if STOP.load(Ordering::SeqCst) {
                break;
            }
            {
            let _guard = WORK.lock().unwrap_or_else(|e| e.into_inner());
            let pids = crate::injector::start_menu_pids();
            if pids != last_pids {
                last_pids = pids;
                saw_visible = false;
                hidden_since = None;
            }
            let visible = start_visible();
            let request = read_lines(REQUEST_FILE);
            if request != last_request {
                last_request = request.clone();
                // A new report can arrive while StartMenuExperienceHost is
                // still building its tree before the menu is shown; start the
                // hidden interval over so an opening animation is not mistaken
                // for "closed".
                hidden_since = None;
                saw_visible = visible;
            }
            if visible {
                saw_visible = true;
                hidden_since = None;
            } else if saw_visible {
                let _ = hidden_since.get_or_insert_with(Instant::now);
            }
            // Only touch the Programs folder after the menu has actually been
            // seen open and then closed for a moment: a freshly launched
            // StartMenuExperienceHost can build its tree before the window is
            // shown, and that must not be mistaken for "closed".
            let settled_hidden = !visible
                && saw_visible
                && hidden_since.is_some_and(|t| t.elapsed() >= Duration::from_millis(1200));
            let mut changed = false;
            let new_labels: Vec<String> = request
                .iter()
                .filter(|l| {
                    !state
                        .folders
                        .iter()
                        .any(|f| f.label.eq_ignore_ascii_case(l))
                })
                .cloned()
                .collect();
            if !new_labels.is_empty() && settled_hidden {
                for label in new_labels {
                    let Some((dirs, children)) = resolve_folder(&label) else {
                        if reported_unknown.insert(label.clone()) {
                            eprintln!("[dcx-host] start flat: folder tile '{label}' has no matching Programs folder");
                        }
                        continue;
                    };
                    reported_unknown.remove(&label);
                    let mut added = 0usize;
                    state.folders.push(FolderState {
                        label: label.clone(),
                        dirs,
                    });
                    let root = user_programs();
                    for child in children {
                        if state
                            .suppressed
                            .iter()
                            .any(|s| source_key(s) == source_key(&child.source.to_string_lossy()))
                        {
                            continue;
                        }
                        let file = destination_file(&child);
                        if root.as_ref().is_some_and(|r| r.join(&file).exists()) {
                            suppress_source(&mut state, &child.source, &file, "existing shortcut");
                            continue;
                        }
                        if let Some(copy) = make_copy(&state, &label, &child) {
                            state.copies.push(copy);
                            added += 1;
                        }
                    }
                    changed = true;
                    println!("[dcx-host] start flat: expanded '{label}' (+{added} tile(s))");
                }
            }
            if (first_scan || last_scan.elapsed() >= RESCAN_EVERY) && settled_hidden {
                if reconcile(&mut state) {
                    changed = true;
                }
                last_scan = Instant::now();
                first_scan = false;
            }
            if changed {
                save_state(&state);
                notify_programs_changed();
                restart_start_host();
            }
            }
            std::thread::sleep(POLL);
        }
    });
}

/// Delete every managed shortcut copy and the coordination files. Called when
/// the user restores the stock taskbar and quits.
pub fn cleanup() {
    STOP.store(true, Ordering::SeqCst);
    let _guard = WORK.lock().unwrap_or_else(|e| e.into_inner());
    let state = load_state();
    if let Some(root) = user_programs() {
        for copy in &state.copies {
            remove_copy(&root, copy);
        }
    }
    if !state.copies.is_empty() {
        notify_programs_changed();
    }
    for name in [STATE_FILE, REQUEST_FILE, EXPANDED_FILE] {
        if let Some(path) = data_file(name) {
            let _ = fs::remove_file(path);
        }
    }
    if !state.copies.is_empty() {
        println!(
            "[dcx-host] start flat: removed {} shortcut copies",
            state.copies.len()
        );
    }
}
