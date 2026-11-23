//! Search window layout, skin and interactions.
//!
//! Top-to-bottom: search row (scope picker + keyword + mode + magnifier),
//! category tiles, a five-column result table (name / type / path / size /
//! modified) with draggable column edges, and a status bar. There is
//! deliberately no tab strip: the app has exactly one page.
//!
//! `ScrollArea::show_rows` is used for the result table: it is a real virtual
//! list and avoids per-frame allocation for 2000 rows.

use crate::model::{categories, Hit, Mode, ScopeSel};
use egui::{
    Align2, Color32, CursorIcon, FontId, Id, Margin, Pos2, Rect, RichText, Rounding, Sense, Stroke,
    Vec2,
};
use std::cmp::Ordering;
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub struct Skin {
    pub dark: bool,
    pub bg: Color32,
    pub surface: Color32,
    pub popup: Color32,
    pub hairline: Color32,
    pub text: Color32,
    pub secondary: Color32,
    pub tertiary: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub hover: Color32,
    pub divider: Color32,
    pub danger: Color32,
    pub ok: Color32,
}

impl Skin {
    pub fn system() -> Self {
        if dcx_win32::apps_use_light_theme() {
            Skin::light()
        } else {
            Skin::dark()
        }
    }

    fn light() -> Self {
        Skin {
            dark: false,
            bg: Color32::WHITE,
            surface: Color32::from_rgb(0xF5, 0xF6, 0xF8),
            popup: Color32::WHITE,
            hairline: Color32::from_rgba_unmultiplied(0, 0, 0, 0x16),
            text: Color32::from_rgb(0x1B, 0x1C, 0x1E),
            secondary: Color32::from_rgb(0x5B, 0x5F, 0x66),
            tertiary: Color32::from_rgb(0x7C, 0x82, 0x8B),
            accent: Color32::from_rgb(0x0E, 0x7C, 0x7E),
            accent_soft: Color32::from_rgba_unmultiplied(0x0E, 0x7C, 0x7E, 0x18),
            hover: Color32::from_rgba_unmultiplied(0, 0, 0, 0x08),
            divider: Color32::from_rgba_unmultiplied(0, 0, 0, 0x0D),
            danger: Color32::from_rgb(0xC4, 0x2B, 0x1C),
            ok: Color32::from_rgb(0x1F, 0x8A, 0x55),
        }
    }

    fn dark() -> Self {
        Skin {
            dark: true,
            bg: Color32::from_rgb(0x1E, 0x1F, 0x22),
            surface: Color32::from_rgb(0x2A, 0x2C, 0x30),
            popup: Color32::from_rgb(0x2C, 0x2E, 0x33),
            hairline: Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 0x16),
            text: Color32::from_rgb(0xF2, 0xF3, 0xF5),
            secondary: Color32::from_rgb(0xB8, 0xBC, 0xC2),
            tertiary: Color32::from_rgb(0x9A, 0xA0, 0xA8),
            accent: Color32::from_rgb(0x4F, 0xD8, 0xCC),
            accent_soft: Color32::from_rgba_unmultiplied(0x4F, 0xD8, 0xCC, 0x26),
            hover: Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 0x0C),
            divider: Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 0x12),
            danger: Color32::from_rgb(0xF1, 0x70, 0x63),
            ok: Color32::from_rgb(0x63, 0xD0, 0x93),
        }
    }
}

/// Table preferences lifted out of `search.toml` by `app.rs`, so the view does
/// not read the config file itself.
#[derive(Clone, Copy)]
pub struct TablePrefs {
    pub name_w: f32,
    pub path_w: f32,
    pub type_w: f32,
    pub size_w: f32,
}

impl TablePrefs {
    pub fn from_config(cfg: &crate::config::Config) -> Self {
        TablePrefs {
            name_w: cfg.ui.col_name_w,
            path_w: cfg.ui.col_path_w,
            type_w: cfg.ui.col_type_w,
            size_w: cfg.ui.col_size_w,
        }
    }
}

pub struct ViewState {
    pub text: String,
    pub mode: Mode,
    pub scope: ScopeSel,
    pub scope_items: Vec<(ScopeSel, String)>,
    pub category: String,
    pub show_scope: bool,
    pub scope_anchor: Pos2,
    pub hits: Vec<Hit>,
    /// Distinct files behind `hits`. Content mode reports several lines from
    /// the same file; "共匹配 N 个文件" must not count those as N files.
    pub file_paths: std::collections::HashSet<String>,
    pub selected: Option<usize>,
    pub busy: bool,
    pub partial: bool,
    pub indexing: bool,
    pub index_entries: usize,
    pub scanned: u64,
    pub elapsed_ms: u64,
    pub status_note: Option<String>,
    /// Live content-scan progress; `total == 0` means "not known yet".
    pub query_scanned: u64,
    pub query_total: u64,
    /// Candidates dropped before reading: over the size cap, or a binary
    /// extension. Shown after the scan so "why is X missing" has an answer.
    pub skipped_size: u64,
    pub skipped_binary: u64,
    /// Set by `Ctrl+F` in `app.rs`; consumed by the search box on its next frame.
    pub focus_request: bool,
    /// Keyboard navigation moved the selection; scroll it into view once.
    pub scroll_to_selected: bool,
    // Table columns. The modified-time column takes the remaining width.
    pub col_name_w: f32,
    pub col_path_w: f32,
    pub col_type_w: f32,
    pub col_size_w: f32,
    pub show_type_menu: bool,
    pub type_menu_anchor: Pos2,
    /// Active suffix filter, lowercase. `Some("")` means "files without a
    /// suffix". Filtering is a view operation over `all_hits`, so switching it
    /// never re-runs the query — the list narrows on the same frame.
    pub ext_filter: Option<String>,
    /// Suffix → row count across `all_hits`; rebuilt whenever rows change.
    pub ext_counts: Vec<(String, usize)>,
    /// Path waiting for the "move to recycle bin" confirmation.
    pub pending_delete: Option<String>,
    /// None = the query's score order.
    pub sort_col: Option<SortCol>,
    pub sort_desc: bool,
    /// Every row the current query produced. `hits` is the subset that passes
    /// `ext_filter`; keeping both means clearing the filter is instant.
    all_hits: Vec<Hit>,
    /// Shell icons, keyed by extension (or full path for per-file artwork).
    icon_cache: crate::file_icon::IconCache,
    /// Category list, built once: `categories()` allocates seven extension
    /// vectors and used to run on every repaint.
    cats: Vec<crate::model::Cat>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SortCol {
    Name,
    Path,
    Type,
    Size,
    Mtime,
}

impl SortCol {
    pub fn key(self) -> &'static str {
        match self {
            SortCol::Name => "name",
            SortCol::Path => "path",
            SortCol::Type => "type",
            SortCol::Size => "size",
            SortCol::Mtime => "mtime",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "name" => Some(SortCol::Name),
            "path" => Some(SortCol::Path),
            "type" => Some(SortCol::Type),
            "size" => Some(SortCol::Size),
            "mtime" => Some(SortCol::Mtime),
            _ => None,
        }
    }
}

impl ViewState {
    pub fn new(
        scope_items: Vec<(ScopeSel, String)>,
        mode: Mode,
        scope: ScopeSel,
        category: String,
        prefs: TablePrefs,
        sort: (Option<SortCol>, bool),
    ) -> Self {
        ViewState {
            text: String::new(),
            mode,
            scope,
            scope_items,
            category,
            show_scope: false,
            scope_anchor: Pos2::ZERO,
            hits: Vec::new(),
            file_paths: std::collections::HashSet::new(),
            selected: None,
            busy: false,
            partial: false,
            indexing: true,
            index_entries: 0,
            scanned: 0,
            elapsed_ms: 0,
            status_note: None,
            query_scanned: 0,
            query_total: 0,
            skipped_size: 0,
            skipped_binary: 0,
            focus_request: false,
            scroll_to_selected: false,
            col_name_w: prefs.name_w,
            col_path_w: prefs.path_w,
            col_type_w: prefs.type_w,
            col_size_w: prefs.size_w,
            show_type_menu: false,
            type_menu_anchor: Pos2::ZERO,
            ext_filter: None,
            ext_counts: Vec::new(),
            pending_delete: None,
            sort_col: sort.0,
            sort_desc: sort.1,
            all_hits: Vec::new(),
            icon_cache: crate::file_icon::IconCache::new(),
            cats: categories(),
        }
    }

    fn icon_for(&mut self, ctx: &egui::Context, hit: &Hit) -> Option<egui::TextureHandle> {
        let ext = if hit.is_dir {
            String::new()
        } else {
            std::path::Path::new(&hit.path)
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default()
        };
        self.icon_cache
            .get(ctx, std::path::Path::new(&hit.path), &ext, hit.is_dir)
    }

    /// Label of the active category chip, `None` when the filter is 文件.
    fn category_label(&self) -> Option<&'static str> {
        if self.category == "all" {
            return None;
        }
        self.cats
            .iter()
            .find(|c| c.key == self.category)
            .map(|c| c.label)
    }

    /// Suffix printed in the type column: upper-cased, "—" when there is none.
    /// Directories say so instead of pretending to be an extensionless file.
    fn type_text(hit: &Hit) -> String {
        if hit.is_dir {
            return "目录".to_string();
        }
        if hit.ext.is_empty() {
            "—".to_string()
        } else {
            hit.ext.to_ascii_uppercase()
        }
    }

    /// Drop every row of the current query (new query, mode/scope/category
    /// change, index rebuild). The suffix filter is kept: it is a user choice
    /// about what to look at, not part of one query's answer.
    pub fn clear_hits(&mut self) {
        self.all_hits.clear();
        self.hits.clear();
        self.file_paths.clear();
        self.ext_counts.clear();
        self.selected = None;
    }

    /// Append one streaming batch and re-derive the visible rows. Returns true
    /// when the per-query row cap clipped the batch.
    pub fn push_results(&mut self, batch: Vec<Hit>, cap: usize) -> bool {
        self.all_hits.extend(batch);
        let mut truncated = false;
        if self.all_hits.len() > cap {
            self.all_hits.truncate(cap);
            truncated = true;
        }
        self.refresh_visible();
        truncated
    }

    /// Re-derive rows, file set and suffix counts from `all_hits` + the active
    /// filter. Runs once per batch, so counts stay live while results stream.
    pub fn refresh_visible(&mut self) {
        let filter = self.ext_filter.clone();
        self.hits.clear();
        self.file_paths.clear();
        let mut counts: HashMap<String, usize> = HashMap::new();
        for h in &self.all_hits {
            *counts.entry(h.ext.clone()).or_insert(0) += 1;
            if let Some(ref f) = filter {
                if !h.ext.eq_ignore_ascii_case(f) {
                    continue;
                }
            }
            self.file_paths.insert(h.path.clone());
            self.hits.push(h.clone());
        }
        // Most common suffix first; ties alphabetical. Files without a suffix
        // sort last inside the popup so the list reads like a type menu.
        let mut list: Vec<(String, usize)> = counts.into_iter().collect();
        list.sort_by(|a, b| {
            a.0.is_empty()
                .cmp(&b.0.is_empty())
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.0.cmp(&b.0))
        });
        self.ext_counts = list;
        self.sort_hits();
        if self.selected.is_some_and(|i| i >= self.hits.len()) {
            self.selected = if self.hits.is_empty() { None } else { Some(0) };
        }
    }

    /// Switch the suffix filter (None = all) and re-render immediately.
    pub fn set_ext_filter(&mut self, ext: Option<String>) {
        self.ext_filter = ext;
        self.selected = None;
        self.refresh_visible();
    }

    /// Drop every row at or below `path`. A deleted file matches only itself;
    /// a deleted folder takes its children with it, and leaving them behind
    /// would leave results pointing at nothing.
    pub fn remove_path(&mut self, path: &str) {
        let base = path.trim_end_matches(['\\', '/']);
        let below = format!("{}\\", base.to_ascii_lowercase());
        self.all_hits.retain(|h| {
            !h.path.eq_ignore_ascii_case(base)
                && !h.path.to_ascii_lowercase().starts_with(&below)
        });
        self.refresh_visible();
    }

    /// Clip the full result set to the configured row cap.
    pub fn trim_to(&mut self, cap: usize) -> bool {
        if self.all_hits.len() <= cap {
            return false;
        }
        self.all_hits.truncate(cap);
        self.refresh_visible();
        true
    }

    /// Re-order rows. `None` restores the query's score order, so a column
    /// click is reversible and the streaming order stays stable.
    pub fn sort_hits(&mut self) {
        let selected = self
            .selected
            .and_then(|i| self.hits.get(i))
            .map(|h| (h.path.clone(), h.line));
        let hits = &mut self.hits;
        let Some(col) = self.sort_col else {
            hits.sort_by(|a, b| {
                b.score
                    .cmp(&a.score)
                    .then_with(|| a.name_lower.cmp(&b.name_lower))
                    .then_with(|| a.path.cmp(&b.path))
            });
            return;
        };
        let desc = self.sort_desc;
        hits.sort_by(|a, b| {
            // Folders first for every column, the way Explorer lists them.
            // Deliberately outside the `desc` reversal: a descending sort must
            // not scatter directories into the middle of the file list.
            let dirs = b.is_dir.cmp(&a.is_dir);
            let primary = match col {
                SortCol::Name => a.name_lower.cmp(&b.name_lower),
                SortCol::Path => a.dir_lower.cmp(&b.dir_lower),
                // Files without a suffix go last, not first.
                SortCol::Type => a
                    .ext
                    .is_empty()
                    .cmp(&b.ext.is_empty())
                    .then_with(|| a.ext.cmp(&b.ext)),
                SortCol::Size => cmp_optional(a.size, b.size, desc),
                SortCol::Mtime => cmp_optional(a.mtime, b.mtime, desc),
            };
            let primary = if desc && matches!(col, SortCol::Name | SortCol::Path | SortCol::Type) {
                primary.reverse()
            } else {
                primary
            };
            dirs.then_with(|| primary)
                .then_with(|| a.name_lower.cmp(&b.name_lower))
                .then_with(|| a.dir_lower.cmp(&b.dir_lower))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.line.cmp(&b.line))
        });
        // Keep the same row selected after the indices move.
        if let Some((path, line)) = selected {
            self.selected = self
                .hits
                .iter()
                .position(|h| h.path == path && h.line == line);
        }
    }

    pub fn signature(&self) -> String {
        let scope = match &self.scope {
            ScopeSel::Desktop => "desktop".to_string(),
            ScopeSel::Computer => "computer".to_string(),
            ScopeSel::Path(p) => format!("path:{p}"),
        };
        format!(
            "{}\u{1}{}\u{1}{}\u{1}{}",
            self.text,
            self.mode.key(),
            scope,
            self.category
        )
    }
}

#[derive(Clone, Debug)]
pub enum Action {
    Open(usize),
    Reveal(usize),
    OpenWith(usize),
    Properties(usize),
    OpenTerminal(usize),
    Copy(usize),
    CopyName(usize),
    CopyDir(usize),
    /// Copy the matched line of a content hit, without the gutter preview.
    CopyHitLine(usize),
    /// Ask for confirmation before the only write operation this app has.
    AskDelete(usize),
    ConfirmDelete,
    CancelDelete,
    Cancel,
    ConfigChanged,
    /// The magnifier: query now, even when the input signature is unchanged.
    Submit,
    /// The scope popup just opened: re-enumerate volumes so a USB stick
    /// plugged in after launch shows up without restarting the app.
    RefreshScopes,
    /// "选择目录…" in the scope popup.
    PickFolder,
}

const SEARCH_H: f32 = 56.0;
const CAT_H: f32 = 66.0;
const STATUS_H: f32 = 30.0;
const HEADER_H: f32 = 30.0;
const ROW_NAME_H: f32 = 36.0;
const ROW_CONTENT_H: f32 = 50.0;
const SCROLL_GUTTER: f32 = 12.0;

const MIN_NAME_W: f32 = 150.0;
const MIN_PATH_W: f32 = 120.0;
const MIN_TYPE_W: f32 = 76.0;
const MIN_SIZE_W: f32 = 72.0;
const MIN_TIME_W: f32 = 110.0;

pub fn draw(ui: &mut egui::Ui, s: &mut ViewState, p: &Skin) -> Vec<Action> {
    let mut actions = Vec::new();
    ui.style_mut().visuals.override_text_color = Some(p.text);

    ui.add_space(10.0);
    search_row(ui, s, p, &mut actions);
    ui.add_space(4.0);
    // Take the cached list out so `category_row` can mutate the selection
    // while reading it; putting it back is a pointer move, not a rebuild.
    let cats = std::mem::take(&mut s.cats);
    category_row(ui, s, p, &cats, &mut actions);
    s.cats = cats;
    ui.add_space(4.0);

    let list_h = (ui.available_height() - STATUS_H).max(80.0);
    let (list_rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), list_h), Sense::hover());
    let content_w = (list_rect.width() - SCROLL_GUTTER).max(220.0);
    let header = Rect::from_min_max(
        list_rect.left_top(),
        egui::pos2(list_rect.right(), list_rect.top() + HEADER_H),
    );
    let body = Rect::from_min_max(
        egui::pos2(list_rect.left(), header.bottom()),
        list_rect.right_bottom(),
    );

    table_header(ui, s, p, header, content_w, &mut actions);
    table_rows(ui, s, p, body, content_w, &mut actions);
    if s.hits.is_empty() {
        empty_state(ui, s, p, body);
    }

    status_bar(ui, s, p);
    type_menu(ui, s, p, &mut actions);
    delete_confirm(ui, s, p, &mut actions);
    actions
}

// ---------------------------------------------------------------------------
// Search row
// ---------------------------------------------------------------------------

fn search_row(ui: &mut egui::Ui, s: &mut ViewState, p: &Skin, actions: &mut Vec<Action>) {
    let (row_rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), SEARCH_H), Sense::hover());
    let inner = Rect::from_min_max(
        egui::pos2(row_rect.left() + 12.0, row_rect.top() + 5.0),
        egui::pos2(row_rect.right() - 12.0, row_rect.bottom() - 7.0),
    );
    let rp = ui.painter_at(row_rect);
    rp.rect(
        inner,
        Rounding::same(10.0),
        p.popup,
        Stroke::new(1.0_f32, p.hairline),
    );

    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner.shrink2(Vec2::new(10.0, 5.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.spacing_mut().item_spacing.x = 6.0;

    let (scope_rect, scope_resp) = scope_button(&mut child, s, p);
    // A hairline between the scope picker and the keyword box, not a second
    // box: the whole search row has exactly one border.
    rp.vline(
        scope_rect.right() + 4.0,
        inner.center().y - 9.0..=inner.center().y + 9.0,
        Stroke::new(1.0_f32, p.divider),
    );
    if scope_resp.clicked() {
        s.show_scope = !s.show_scope;
        s.scope_anchor = scope_rect.left_bottom() + Vec2::new(0.0, 6.0);
        if s.show_scope {
            actions.push(Action::RefreshScopes);
        }
    }
    if s.show_scope && s.scope_anchor == Pos2::ZERO {
        s.scope_anchor = scope_rect.left_bottom() + Vec2::new(0.0, 6.0);
    }

    let tail_w = 108.0 + 34.0 + 6.0 * 4.0 + 10.0;
    let edit_w = (child.available_width() - tail_w).max(140.0);
    let edit = child.add(
        egui::TextEdit::singleline(&mut s.text)
            .hint_text(RichText::new(s.mode.placeholder()).color(p.tertiary))
            .desired_width(edit_w)
            .frame(false)
            .font(FontId::proportional(14.0)),
    );
    if edit.changed() {
        s.selected = None;
    }
    if s.focus_request {
        edit.request_focus();
        // Ctrl+F means "focus and select all", not just focus: the first
        // keystroke must replace the previous query instead of appending.
        if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), edit.id) {
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(s.text.chars().count()),
            )));
            state.store(ui.ctx(), edit.id);
        }
        s.focus_request = false;
    }

    mode_switch(&mut child, s, p, actions);
    search_button(&mut child, s, p, actions);

    if edit.has_focus() {
        rp.rect_stroke(
            inner,
            Rounding::same(10.0),
            Stroke::new(1.2_f32, p.accent),
        );
    }

    scope_popup(ui, s, p, scope_rect, actions);
}

fn scope_button(ui: &mut egui::Ui, s: &ViewState, p: &Skin) -> (Rect, egui::Response) {
    let label = s.scope.label();
    let font = FontId::proportional(13.0);
    let text_w = ui
        .painter()
        .layout_no_wrap(label.clone(), font.clone(), p.text)
        .size()
        .x;
    let w = (text_w + 54.0).clamp(96.0, 200.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 32.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let painter = ui.painter();
    if resp.hovered() {
        painter.rect_filled(rect, Rounding::same(7.0), p.hover);
    }
    let icon = Rect::from_center_size(
        egui::pos2(rect.left() + 15.0, rect.center().y),
        Vec2::splat(17.0),
    );
    scope_icon(painter, icon, ScopeIcon::for_scope(&s.scope), p.secondary);
    let text = elide(painter, &label, &font, rect.width() - 52.0);
    painter.text(
        egui::pos2(rect.left() + 28.0, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        font,
        p.text,
    );
    chevron(
        painter,
        egui::pos2(rect.right() - 12.0, rect.center().y + 1.0),
        p.secondary,
    );
    (rect, resp)
}

fn mode_switch(ui: &mut egui::Ui, s: &mut ViewState, p: &Skin, actions: &mut Vec<Action>) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(108.0, 30.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, Rounding::same(7.0), p.surface);
    let half = rect.width() / 2.0;
    for (i, mode) in [Mode::Name, Mode::Content].into_iter().enumerate() {
        let cell = Rect::from_min_max(
            egui::pos2(rect.left() + i as f32 * half + 2.0, rect.top() + 2.0),
            egui::pos2(rect.left() + (i + 1) as f32 * half - 2.0, rect.bottom() - 2.0),
        );
        let resp = ui
            .interact(cell, ui.id().with(("mode", i)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let active = s.mode == mode;
        if active {
            ui.painter()
                .rect_filled(cell, Rounding::same(5.0), p.accent_soft);
        } else if resp.hovered() {
            ui.painter()
                .rect_filled(cell, Rounding::same(5.0), p.hover);
        }
        ui.painter().text(
            cell.center(),
            Align2::CENTER_CENTER,
            mode.label(),
            FontId::proportional(12.0),
            if active { p.accent } else { p.secondary },
        );
        if resp.clicked() && !active {
            s.mode = mode;
            // 目录 is a name-search category; a content scan never has files
            // to look at in it.
            if mode == Mode::Content && s.category == "folder" {
                s.category = "all".to_string();
                s.status_note = Some("已退出「目录」分类：目录没有内容可检索".into());
            }
            s.clear_hits();
            s.partial = false;
            actions.push(Action::ConfigChanged);
        }
    }
}

fn search_button(ui: &mut egui::Ui, s: &ViewState, p: &Skin, actions: &mut Vec<Action>) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(34.0, 30.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, Rounding::same(6.0), p.hover);
    }
    let c = rect.center();
    if s.busy {
        let stop = Rect::from_center_size(c, Vec2::splat(9.0));
        ui.painter().rect_filled(stop, Rounding::same(2.0), p.accent);
    } else {
        let stroke = Stroke::new(1.6_f32, p.accent);
        let lens = egui::pos2(c.x - 1.5, c.y - 1.5);
        ui.painter().circle_stroke(lens, 5.2, stroke);
        ui.painter().line_segment(
            [
                egui::pos2(lens.x + 3.7, lens.y + 3.7),
                egui::pos2(lens.x + 7.2, lens.y + 7.2),
            ],
            stroke,
        );
    }
    if resp.clicked() {
        if s.busy {
            actions.push(Action::Cancel);
        } else {
            actions.push(Action::Submit);
        }
    }
}

fn scope_popup(
    ui: &mut egui::Ui,
    s: &mut ViewState,
    p: &Skin,
    scope_rect: Rect,
    actions: &mut Vec<Action>,
) {
    if !s.show_scope {
        return;
    }
    let items = s.scope_items.clone();
    let width = 286.0;
    let mut picked: Option<ScopeSel> = None;
    let mut pick_folder = false;

    let area = egui::Window::new("dcx_search_scope")
        .id(Id::new("dcx_search_scope_popup"))
        .title_bar(false)
        .resizable(false)
        .collapsible(false)
        .fixed_pos(s.scope_anchor)
        .frame(
            egui::Frame::none()
                .fill(p.popup)
                .stroke(Stroke::new(1.0_f32, p.hairline))
                .rounding(Rounding::same(10.0))
                .shadow(egui::epaint::Shadow {
                    offset: Vec2::new(0.0, 6.0),
                    blur: 18.0,
                    spread: 0.0,
                    color: if p.dark {
                        Color32::from_black_alpha(140)
                    } else {
                        Color32::from_black_alpha(34)
                    },
                })
                .inner_margin(Margin::same(6.0)),
        )
        .show(ui.ctx(), |fui| {
            fui.set_width(width);
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, true])
                        .max_height(310.0)
                        .show(fui, |lui| {
                            for (sel, label) in &items {
                                let chosen = *sel == s.scope;
                                let (rect, resp) = lui
                                    .allocate_exact_size(Vec2::new(width, 34.0), Sense::click());
                                let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                                let painter = lui.painter();
                                if chosen || resp.hovered() {
                                    painter.rect_filled(
                                        rect,
                                        Rounding::same(7.0),
                                        if chosen { p.accent_soft } else { p.hover },
                                    );
                                }
                                let icon = Rect::from_center_size(
                                    egui::pos2(rect.left() + 21.0, rect.center().y),
                                    Vec2::splat(17.0),
                                );
                                scope_icon(
                                    painter,
                                    icon,
                                    ScopeIcon::for_scope(sel),
                                    if chosen { p.accent } else { p.secondary },
                                );
                                let font = FontId::proportional(13.0);
                                let text = elide(painter, label, &font, width - 76.0);
                                painter.text(
                                    egui::pos2(rect.left() + 38.0, rect.center().y),
                                    Align2::LEFT_CENTER,
                                    text,
                                    font,
                                    if chosen { p.accent } else { p.text },
                                );
                                if chosen {
                                    check_mark(
                                        painter,
                                        egui::pos2(rect.right() - 19.0, rect.center().y),
                                        p.accent,
                                    );
                                }
                                if resp.clicked() {
                                    picked = Some(sel.clone());
                                }
                            }
                        });

                    let (divider, _) = fui.allocate_exact_size(Vec2::new(width, 9.0), Sense::hover());
                    fui.painter().hline(
                        divider.left() + 6.0..=divider.right() - 6.0,
                        divider.center().y,
                        Stroke::new(1.0_f32, p.divider),
                    );

                    let (rect, resp) =
                        fui.allocate_exact_size(Vec2::new(width, 34.0), Sense::click());
                    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                    if resp.hovered() {
                        fui.painter()
                            .rect_filled(rect, Rounding::same(7.0), p.hover);
                    }
                    let icon = Rect::from_center_size(
                        egui::pos2(rect.left() + 21.0, rect.center().y),
                        Vec2::splat(17.0),
                    );
                    scope_icon(fui.painter(), icon, ScopeIcon::Folder, p.secondary);
                    fui.painter().text(
                        egui::pos2(rect.left() + 38.0, rect.center().y),
                        Align2::LEFT_CENTER,
                        "选择目录…",
                        FontId::proportional(13.0),
                        p.secondary,
                    );
                    if resp.clicked() {
                        pick_folder = true;
                    }
        });

    if let Some(sel) = picked {
        s.scope = sel;
        s.show_scope = false;
        s.clear_hits();
        actions.push(Action::ConfigChanged);
    } else if pick_folder {
        s.show_scope = false;
        actions.push(Action::PickFolder);
    } else if ui.input(|i| i.pointer.any_click()) {
        let inside = ui
            .input(|i| i.pointer.interact_pos())
            .map(|pos| {
                area.as_ref()
                    .map(|win| win.response.rect.contains(pos))
                    .unwrap_or(false)
                    || scope_rect.contains(pos)
            })
            .unwrap_or(false);
        if !inside {
            s.show_scope = false;
        }
    }
}

// ---------------------------------------------------------------------------
// Category tiles
// ---------------------------------------------------------------------------

fn category_row(
    ui: &mut egui::Ui,
    s: &mut ViewState,
    p: &Skin,
    cats: &[crate::model::Cat],
    actions: &mut Vec<Action>,
) {
    let (cat_rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), CAT_H), Sense::hover());
    let n = cats.len().max(1);
    let left = cat_rect.left() + 14.0;
    let cw = (cat_rect.width() - 28.0) / n as f32;
    let cp = ui.painter_at(cat_rect);
    for (i, cat) in cats.iter().enumerate() {
        let cell = Rect::from_min_max(
            egui::pos2(left + i as f32 * cw + 2.0, cat_rect.top() + 2.0),
            egui::pos2(left + (i + 1) as f32 * cw - 2.0, cat_rect.bottom() - 4.0),
        );
        let resp = ui
            .interact(cell, ui.id().with(("cat", cat.key)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        if resp.hovered() && s.category != cat.key {
            cp.rect_filled(cell, Rounding::same(9.0), p.hover);
        }
        let active = s.category == cat.key;
        let tile = Rect::from_center_size(
            egui::pos2(cell.center().x, cell.top() + 17.0),
            Vec2::splat(30.0),
        );
        cp.rect_filled(
            tile,
            Rounding::same(8.0),
            if active { p.accent_soft } else { p.surface },
        );
        cat_glyph(
            &cp,
            tile.center(),
            cat.key,
            if active { p.accent } else { p.secondary },
        );
        cp.text(
            egui::pos2(cell.center().x, cell.bottom() - 12.0),
            Align2::CENTER_CENTER,
            cat.label,
            FontId::proportional(11.5),
            if active { p.accent } else { p.secondary },
        );
        if resp.clicked() {
            s.category = cat.key.to_string();
            // A directory has no content to scan, so 目录 + 内容检索 would always
            // be empty. Switch to name mode instead of showing a dead list.
            if cat.key == "folder" && s.mode == Mode::Content {
                s.mode = Mode::Name;
                s.status_note = Some("目录不支持内容检索，已切换到「文件名」".into());
            }
            s.clear_hits();
            actions.push(Action::ConfigChanged);
        }
    }
}

// ---------------------------------------------------------------------------
// Result table
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct ColLayout {
    name: f32,
    path: f32,
    ty: f32,
    size: f32,
    time: f32,
}

fn table_columns(s: &ViewState, avail: f32) -> ColLayout {
    let mut name = s.col_name_w.max(MIN_NAME_W);
    let mut ty = s.col_type_w.max(MIN_TYPE_W);
    let mut path = s.col_path_w.max(MIN_PATH_W);
    let mut size = s.col_size_w.max(MIN_SIZE_W);
    let mut time = avail - name - ty - path - size;

    if time < MIN_TIME_W {
        // Shrink in the order that costs the least: path first, then name,
        // then the type column, then size.
        let mut need = (MIN_TIME_W - time).max(0.0);
        let take = (path - MIN_PATH_W).max(0.0).min(need);
        path -= take;
        need -= take;
        let take = (name - MIN_NAME_W).max(0.0).min(need);
        name -= take;
        need -= take;
        let take = (ty - MIN_TYPE_W).max(0.0).min(need);
        ty -= take;
        need -= take;
        let take = (size - MIN_SIZE_W).max(0.0).min(need);
        size -= take;
        time = (avail - name - ty - path - size).max(0.0);
    }

    if time < 40.0 {
        // Window narrower than the sum of minima: scale everything down so the
        // header and rows still agree instead of overflowing.
        let total = name + ty + path + size + MIN_TIME_W;
        let scale = (avail / total.max(1.0)).clamp(0.0, 1.0);
        name *= scale;
        ty *= scale;
        path *= scale;
        size *= scale;
        time = (avail - name - ty - path - size).max(0.0);
    }

    ColLayout {
        name,
        ty,
        path,
        size,
        time,
    }
}

fn sort_header(
    ui: &mut egui::Ui,
    s: &mut ViewState,
    p: &Skin,
    hit: Rect,
    text_x: f32,
    label: &str,
    col: SortCol,
    font: &FontId,
    actions: &mut Vec<Action>,
) {
    let resp = ui
        .interact(hit, ui.id().with(("sort", col.key())), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let active = s.sort_col == Some(col);
    let color = if active || resp.hovered() {
        p.text
    } else {
        p.tertiary
    };
    let painter = ui.painter();
    let width = painter
        .layout_no_wrap(label.to_owned(), font.clone(), color)
        .size()
        .x;
    painter.text(
        egui::pos2(text_x, hit.center().y),
        Align2::LEFT_CENTER,
        label,
        font.clone(),
        color,
    );
    if active {
        sort_arrow(
            painter,
            egui::pos2(text_x + width + 6.0, hit.center().y),
            s.sort_desc,
            p.accent,
        );
    }
    if resp.clicked() {
        if active {
            s.sort_desc = !s.sort_desc;
        } else {
            s.sort_col = Some(col);
            s.sort_desc = false;
        }
        s.sort_hits();
        actions.push(Action::ConfigChanged);
    }
}

fn sort_arrow(painter: &egui::Painter, c: Pos2, desc: bool, color: Color32) {
    let pts = if desc {
        vec![
            egui::pos2(c.x - 4.0, c.y - 2.0),
            egui::pos2(c.x + 4.0, c.y - 2.0),
            egui::pos2(c.x, c.y + 3.0),
        ]
    } else {
        vec![
            egui::pos2(c.x - 4.0, c.y + 2.0),
            egui::pos2(c.x + 4.0, c.y + 2.0),
            egui::pos2(c.x, c.y - 3.0),
        ]
    };
    painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

fn table_header(
    ui: &mut egui::Ui,
    s: &mut ViewState,
    p: &Skin,
    rect: Rect,
    content_w: f32,
    actions: &mut Vec<Action>,
) {
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, Rounding::ZERO, p.surface);
    painter.hline(
        rect.left()..=rect.right(),
        rect.bottom() - 0.5,
        Stroke::new(1.0_f32, p.divider),
    );

    let cols = table_columns(s, content_w);
    let left = rect.left();
    let x1 = left + cols.name;
    let x2 = x1 + cols.ty;
    let x3 = x2 + cols.path;
    let x4 = x3 + cols.size;
    let right = left + content_w;
    let font = FontId::proportional(11.5);

    let name_hit = Rect::from_min_max(
        egui::pos2(left + 4.0, rect.top()),
        egui::pos2(x1 - 8.0, rect.bottom()),
    );
    sort_header(ui, s, p, name_hit, left + 12.0, "名称", SortCol::Name, &font, actions);

    // Type = the file's own suffix; the chevron on the right edge filters by it.
    let type_hit = Rect::from_min_max(
        egui::pos2(x1 + 8.0, rect.top()),
        egui::pos2(x2 - 24.0, rect.bottom()),
    );
    sort_header(ui, s, p, type_hit, x1 + 12.0, "类型", SortCol::Type, &font, actions);

    let arrow = Rect::from_center_size(
        egui::pos2(x2 - 14.0, rect.center().y),
        Vec2::splat(18.0),
    );
    let aresp = ui
        .interact(arrow, ui.id().with("type_filter"), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    // An active suffix filter is otherwise invisible once the popup closes, so
    // the chevron keeps the accent until it is cleared.
    let filtered = s.ext_filter.is_some();
    if aresp.hovered() || filtered {
        ui.painter().rect_filled(
            arrow,
            Rounding::same(5.0),
            if filtered { p.accent_soft } else { p.hover },
        );
    }
    chevron(
        ui.painter(),
        egui::pos2(x2 - 14.0, rect.center().y + 1.0),
        if aresp.hovered() || s.show_type_menu {
            p.text
        } else if filtered {
            p.accent
        } else {
            p.tertiary
        },
    );
    if aresp.clicked() {
        s.show_type_menu = !s.show_type_menu;
        s.type_menu_anchor = egui::pos2(x1 + 2.0, rect.bottom() + 4.0);
    }

    let path_hit = Rect::from_min_max(
        egui::pos2(x2 + 8.0, rect.top()),
        egui::pos2(x3 - 8.0, rect.bottom()),
    );
    sort_header(ui, s, p, path_hit, x2 + 12.0, "路径", SortCol::Path, &font, actions);

    let size_hit = Rect::from_min_max(
        egui::pos2(x3 + 8.0, rect.top()),
        egui::pos2(x4 - 8.0, rect.bottom()),
    );
    sort_header(ui, s, p, size_hit, x3 + 10.0, "大小", SortCol::Size, &font, actions);

    let time_hit = Rect::from_min_max(
        egui::pos2(x4 + 8.0, rect.top()),
        egui::pos2(right - 8.0, rect.bottom()),
    );
    sort_header(ui, s, p, time_hit, x4 + 12.0, "修改时间", SortCol::Mtime, &font, actions);

    for (bound, which) in [(x1, 0u8), (x2, 1), (x3, 2), (x4, 3)] {
        let handle = Rect::from_center_size(
            egui::pos2(bound, rect.center().y),
            Vec2::new(9.0, rect.height()),
        );
        let resp = ui
            .interact(handle, ui.id().with(("col_drag", which)), Sense::drag())
            .on_hover_cursor(CursorIcon::ResizeHorizontal);
        if resp.hovered() || resp.dragged() {
            ui.painter().vline(
                bound,
                rect.top()..=rect.bottom(),
                Stroke::new(1.0_f32, p.accent),
            );
        }
        if resp.dragged() {
            let dx = ui.input(|input| input.pointer.delta().x);
            if dx.abs() > 0.01 {
                // Everything except the dragged column keeps its width and the
                // time column keeps its minimum, so a drag can never squeeze
                // the last column out of existence.
                let fixed = |skip: u8| -> f32 {
                    let mut sum = MIN_TIME_W;
                    if skip != 0 {
                        sum += s.col_name_w.max(MIN_NAME_W);
                    }
                    if skip != 1 {
                        sum += s.col_type_w.max(MIN_TYPE_W);
                    }
                    if skip != 2 {
                        sum += s.col_path_w.max(MIN_PATH_W);
                    }
                    if skip != 3 {
                        sum += s.col_size_w.max(MIN_SIZE_W);
                    }
                    sum
                };
                let max_name = (content_w - fixed(0)).max(MIN_NAME_W);
                let max_type = (content_w - fixed(1)).max(MIN_TYPE_W);
                let max_path = (content_w - fixed(2)).max(MIN_PATH_W);
                let max_size = (content_w - fixed(3)).max(MIN_SIZE_W);
                match which {
                    0 => s.col_name_w = (s.col_name_w + dx).clamp(MIN_NAME_W, max_name),
                    1 => s.col_type_w = (s.col_type_w + dx).clamp(MIN_TYPE_W, max_type),
                    2 => s.col_path_w = (s.col_path_w + dx).clamp(MIN_PATH_W, max_path),
                    _ => s.col_size_w = (s.col_size_w + dx).clamp(MIN_SIZE_W, max_size),
                }
                actions.push(Action::ConfigChanged);
            }
        }
    }
}

fn table_rows(
    ui: &mut egui::Ui,
    s: &mut ViewState,
    p: &Skin,
    rect: Rect,
    content_w: f32,
    actions: &mut Vec<Action>,
) {
    let row_h = if s.mode == Mode::Content {
        ROW_CONTENT_H
    } else {
        ROW_NAME_H
    };
    let cols = table_columns(s, content_w);
    let mut list = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .scroll_bar_visibility(if s.hits.is_empty() {
            egui::scroll_area::ScrollBarVisibility::AlwaysHidden
        } else {
            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded
        })
        .show_rows(&mut list, row_h, s.hits.len(), |lui, range| {
            for i in range {
                let Some(hit) = s.hits.get(i).cloned() else {
                    continue;
                };
                let (row, resp) = lui.allocate_exact_size(
                    Vec2::new(lui.available_width(), row_h),
                    Sense::click(),
                );
                let x1 = row.left() + cols.name;
                let x2 = x1 + cols.ty;
                let x3 = x2 + cols.path;
                let x4 = x3 + cols.size;
                let selected = s.selected == Some(i);
                let painter = lui.painter_at(row);
                if selected || resp.hovered() {
                    painter.rect_filled(
                        row,
                        Rounding::ZERO,
                        if selected { p.accent_soft } else { p.hover },
                    );
                }
                painter.hline(
                    row.left()..=row.right(),
                    row.bottom() - 0.5,
                    Stroke::new(1.0_f32, p.divider),
                );
                if selected {
                    painter.rect_filled(
                        Rect::from_min_size(
                            row.left_top(),
                            Vec2::new(2.5, row.height()),
                        ),
                        Rounding::ZERO,
                        p.accent,
                    );
                }

                let content = hit.kind == crate::model::HitKind::Content;
                // Real shell icon, cached by extension (exe/lnk/ico by path,
                // folders by the directory attribute).
                let icon = s.icon_for(lui.ctx(), &hit);
                let name = std::path::Path::new(&hit.path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| hit.path.clone());
                let path = std::path::Path::new(&hit.path)
                    .parent()
                    .map(|d| d.to_string_lossy().into_owned())
                    .unwrap_or_default();

                // -- name ----------------------------------------------------
                let name_cell = Rect::from_min_max(
                    egui::pos2(row.left() + 10.0, row.top() + 2.0),
                    egui::pos2(x1 - 4.0, row.bottom() - 2.0),
                );
                let np = painter.with_clip_rect(name_cell);
                let icon_y = if content {
                    name_cell.center().y - 9.0
                } else {
                    name_cell.center().y
                };
                let tile = Rect::from_center_size(
                    egui::pos2(name_cell.left() + 10.0, icon_y),
                    Vec2::splat(20.0),
                );
                if let Some(tex) = icon {
                    np.image(
                        tex.id(),
                        tile,
                        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else {
                    let fallback = Rect::from_center_size(tile.center(), Vec2::splat(18.0));
                    np.rect(
                        fallback,
                        Rounding::same(4.0),
                        if content { p.accent_soft } else { p.surface },
                        Stroke::new(1.0_f32, p.hairline),
                    );
                    if hit.is_dir {
                        cat_glyph(&np, fallback.center(), "folder", p.accent);
                    } else {
                        row_glyph(
                            &np,
                            fallback.center(),
                            content,
                            if content { p.ok } else { p.accent },
                        );
                    }
                }
                let name_font = FontId::proportional(13.0);
                let name_text = elide(
                    &np,
                    &name,
                    &name_font,
                    name_cell.width() - 34.0,
                );
                let name_cut = name_text != name;
                np.text(
                    egui::pos2(name_cell.left() + 24.0, icon_y),
                    Align2::LEFT_CENTER,
                    name_text,
                    name_font,
                    p.text,
                );
                if content {
                    let preview = content_preview(&hit);
                    let preview_font = FontId::proportional(11.0);
                    np.text(
                        egui::pos2(name_cell.left() + 24.0, name_cell.center().y + 10.0),
                        Align2::LEFT_CENTER,
                        elide(&np, &preview, &preview_font, name_cell.width() - 30.0),
                        preview_font,
                        p.tertiary,
                    );
                }

                // -- type (the file's own suffix) -----------------------------
                let type_cell = Rect::from_min_max(
                    egui::pos2(x1 + 12.0, row.top()),
                    egui::pos2(x2 - 6.0, row.bottom()),
                );
                let type_text = ViewState::type_text(&hit);
                let type_font = FontId::proportional(11.5);
                painter.text(
                    egui::pos2(type_cell.left(), row.center().y),
                    Align2::LEFT_CENTER,
                    elide(&painter, &type_text, &type_font, type_cell.width()),
                    type_font,
                    p.tertiary,
                );

                // -- path ----------------------------------------------------
                let path_cell = Rect::from_min_max(
                    egui::pos2(x2 + 12.0, row.top()),
                    egui::pos2(x3 - 6.0, row.bottom()),
                );
                let path_font = FontId::proportional(11.5);
                let path_text = elide(&painter, &path, &path_font, path_cell.width());
                let path_cut = path_text != path;
                painter.text(
                    egui::pos2(path_cell.left(), row.center().y),
                    Align2::LEFT_CENTER,
                    path_text,
                    path_font,
                    p.secondary,
                );

                // A truncated cell reveals its full text on hover. Doing this
                // only when elided keeps full names free of noisy tooltips.
                if resp.hovered() {
                    if let Some(pos) = lui.ctx().pointer_hover_pos() {
                        if name_cut && name_cell.contains(pos) {
                            resp.clone().on_hover_text_at_pointer(name.clone());
                        } else if path_cut && path_cell.contains(pos) {
                            resp.clone().on_hover_text_at_pointer(path.clone());
                        }
                    }
                }

                // -- size ----------------------------------------------------
                let size_cell = Rect::from_min_max(
                    egui::pos2(x3, row.top()),
                    egui::pos2(x4 - 8.0, row.bottom()),
                );
                let size_font = FontId::proportional(11.5);
                painter.text(
                    egui::pos2(size_cell.right(), row.center().y),
                    Align2::RIGHT_CENTER,
                    fmt_size(hit.size),
                    size_font,
                    p.tertiary,
                );

                // -- modified time -------------------------------------------
                let time_cell = Rect::from_min_max(
                    egui::pos2(x4 + 12.0, row.top()),
                    egui::pos2(x4 + cols.time - 6.0, row.bottom()),
                );
                let time_font = FontId::proportional(11.5);
                painter.text(
                    egui::pos2(time_cell.left(), row.center().y),
                    Align2::LEFT_CENTER,
                    fmt_time(hit.mtime),
                    time_font,
                    p.tertiary,
                );

                if resp.clicked() {
                    s.selected = Some(i);
                }
                if selected && s.scroll_to_selected {
                    resp.scroll_to_me(Some(egui::Align::Center));
                }
                if resp.double_clicked() {
                    actions.push(Action::Open(i));
                }
                if let Some(menu) = resp.context_menu(|mui| {
                    mui.set_min_width(236.0);
                    // One stat when the menu opens, not per frame: a stale
                    // index row (deleted file, unplugged drive) must not look
                    // actionable.
                    let exists = std::path::Path::new(&hit.path).exists();
                    if !exists {
                        mui.add_enabled(
                            false,
                            egui::Label::new(RichText::new("文件已不存在").color(p.danger)),
                        );
                        mui.separator();
                    }
                    if mui
                        .add_enabled(exists, egui::Button::new("打开").shortcut_text("Enter"))
                        .clicked()
                    {
                        actions.push(Action::Open(i));
                        mui.close_menu();
                    }
                    if mui
                        .add_enabled(
                            exists,
                            egui::Button::new("打开所在目录").shortcut_text("Ctrl+Enter"),
                        )
                        .clicked()
                    {
                        actions.push(Action::Reveal(i));
                        mui.close_menu();
                    }
                    // "Open with" is a file-only verb; the shell shows an empty
                    // picker for a directory.
                    if mui
                        .add_enabled(
                            exists && !hit.is_dir,
                            egui::Button::new("打开方式…"),
                        )
                        .clicked()
                    {
                        actions.push(Action::OpenWith(i));
                        mui.close_menu();
                    }
                    if mui
                        .add_enabled(exists, egui::Button::new("属性"))
                        .clicked()
                    {
                        actions.push(Action::Properties(i));
                        mui.close_menu();
                    }
                    mui.separator();
                    if mui
                        .add(egui::Button::new("复制完整路径").shortcut_text("Ctrl+C"))
                        .clicked()
                    {
                        actions.push(Action::Copy(i));
                        mui.close_menu();
                    }
                    if mui.button("复制文件名").clicked() {
                        actions.push(Action::CopyName(i));
                        mui.close_menu();
                    }
                    if mui.button("复制所在目录").clicked() {
                        actions.push(Action::CopyDir(i));
                        mui.close_menu();
                    }
                    if hit.kind == crate::model::HitKind::Content
                        && mui.button("复制命中行").clicked()
                    {
                        actions.push(Action::CopyHitLine(i));
                        mui.close_menu();
                    }
                    mui.separator();
                    let terminal_label = if hit.is_dir {
                        "在此目录中打开终端"
                    } else {
                        "在终端中打开所在目录"
                    };
                    if mui
                        .add_enabled(exists, egui::Button::new(terminal_label))
                        .clicked()
                    {
                        actions.push(Action::OpenTerminal(i));
                        mui.close_menu();
                    }
                    mui.separator();
                    // Destructive, so it sits alone at the bottom and never
                    // shares a row with a harmless action.
                    let delete_hint = if hit.is_dir {
                        "整个目录连同其中的内容都会移到回收站"
                    } else {
                        "移到回收站，可从回收站还原"
                    };
                    if mui
                        .add_enabled(
                            exists,
                            egui::Button::new(RichText::new("删除").color(p.danger))
                                .shortcut_text("Delete"),
                        )
                        .on_hover_text(delete_hint)
                        .clicked()
                    {
                        actions.push(Action::AskDelete(i));
                        mui.close_menu();
                    }
                }) {
                    let _ = menu;
                }
            }
        });
    s.scroll_to_selected = false;
}

// ---------------------------------------------------------------------------
// Empty state / status bar
// ---------------------------------------------------------------------------

fn empty_state(ui: &egui::Ui, s: &ViewState, p: &Skin, rect: Rect) {
    let (title, sub) = if s.indexing && s.text.trim().is_empty() {
        (
            "正在建立本地索引…".to_string(),
            format!("已扫描 {} 项，索引就绪后结果会自动刷新", s.scanned),
        )
    } else if s.text.trim().is_empty() {
        (
            "输入关键词开始检索".to_string(),
            "支持 * ? 通配符、空格 AND，以及 ext: path: regex: 前缀".to_string(),
        )
    } else if s.busy {
        let sub = if s.mode == Mode::Content && s.query_total > 0 {
            format!(
                "已扫描 {} / {}，按 Esc 取消",
                s.query_scanned, s.query_total
            )
        } else {
            "按 Esc 可取消本次检索".to_string()
        };
        ("正在检索…".to_string(), sub)
    } else if let Some(cat) = s.category_label() {
        // A chip is a hard filter, so "nothing found" usually means "nothing of
        // *this* type" — say so instead of implying the file does not exist.
        (
            format!("当前分类「{cat}」下没有结果"),
            "点上方「文件」查看全部文件，或换个关键词".to_string(),
        )
    } else if s.ext_filter.is_some() && !s.all_hits.is_empty() {
        // Without this the window would claim "nothing matched" while the
        // query did produce rows — they are just hidden by the suffix filter.
        (
            "当前后缀筛选下没有结果".to_string(),
            format!(
                "另有 {} 条其他类型的结果；点「类型」表头的 ▾ 选「全部」",
                s.all_hits.len()
            ),
        )
    } else if s.category == "all" {
        // 文件 is files-only, so a keyword that names a folder legitimately
        // returns nothing here. Point at the other chip instead of implying
        // the path does not exist.
        (
            "没有找到匹配的文件".to_string(),
            "「文件」只列文件；找目录请点上方「目录」，或换个关键词".to_string(),
        )
    } else {
        (
            "没有找到匹配的条目".to_string(),
            "试试更短的关键词、去掉通配符，或切换检索范围与分类".to_string(),
        )
    };
    let center = rect.center();
    let painter = ui.painter_at(rect);
    painter.text(
        egui::pos2(center.x, center.y - 12.0),
        Align2::CENTER_CENTER,
        title,
        FontId::proportional(15.0),
        p.secondary,
    );
    painter.text(
        egui::pos2(center.x, center.y + 14.0),
        Align2::CENTER_CENTER,
        sub,
        FontId::proportional(12.0),
        p.tertiary,
    );
}

fn type_menu(ui: &mut egui::Ui, s: &mut ViewState, p: &Skin, _actions: &mut Vec<Action>) {
    if !s.show_type_menu {
        return;
    }
    // `Some(None)` = "全部", `Some(Some(ext))` = that suffix.
    let mut picked: Option<Option<String>> = None;
    let mut close = false;
    let frame = egui::Frame::none()
        .fill(p.popup)
        .stroke(Stroke::new(1.0_f32, p.hairline))
        .rounding(Rounding::same(10.0))
        .shadow(egui::epaint::Shadow {
            offset: Vec2::new(0.0, 6.0),
            blur: 18.0,
            spread: 0.0,
            color: if p.dark {
                Color32::from_black_alpha(140)
            } else {
                Color32::from_black_alpha(34)
            },
        })
        .inner_margin(Margin::same(8.0));
    egui::Window::new("dcx_search_types")
        .id(Id::new("dcx_search_types_popup"))
        .title_bar(false)
        .resizable(false)
        .collapsible(false)
        .fixed_pos(s.type_menu_anchor)
        .frame(frame)
        .show(ui.ctx(), |fui| {
            fui.set_width(190.0);
            fui.horizontal(|fui| {
                fui.label(RichText::new("按后缀筛选").size(12.5).color(p.text));
                fui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |fui| {
                    if fui.small_button("×").clicked() {
                        close = true;
                    }
                });
            });
            fui.separator();
            let total: usize = s.ext_counts.iter().map(|(_, n)| *n).sum();
            if fui
                .selectable_label(s.ext_filter.is_none(), format!("全部 ({total})"))
                .clicked()
            {
                picked = Some(None);
            }
            // A long result set can carry dozens of suffixes; the popup scrolls
            // instead of growing past the window.
            egui::ScrollArea::vertical()
                .id_salt("dcx_search_type_list")
                .max_height(266.0)
                .auto_shrink([false, true])
                .show(fui, |lui| {
                    for (ext, n) in &s.ext_counts {
                        let label = if ext.is_empty() {
                            format!("（无后缀）({n})")
                        } else {
                            format!("{} ({n})", ext.to_ascii_uppercase())
                        };
                        let active = s.ext_filter.as_deref() == Some(ext.as_str());
                        if lui.selectable_label(active, label).clicked() {
                            picked = Some(Some(ext.clone()));
                        }
                    }
                });
        });
    if close {
        s.show_type_menu = false;
    }
    if let Some(sel) = picked {
        // Pure view filter: `all_hits` keeps the full set, so this narrows the
        // list on the next frame without another query.
        s.set_ext_filter(sel);
        s.show_type_menu = false;
    }
}

/// Confirmation card for the one destructive action this app has. Drawn in-app
/// rather than with a native MessageBox: a modal Win32 dialog would block the
/// frame loop, and the card follows the window's skin.
fn delete_confirm(ui: &mut egui::Ui, s: &mut ViewState, p: &Skin, actions: &mut Vec<Action>) {
    let Some(path) = s.pending_delete.clone() else {
        return;
    };
    let name = std::path::Path::new(&path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());
    // A directory takes its whole subtree with it; saying "文件" there
    // understates what the button does.
    let is_dir = std::path::Path::new(&path).is_dir();
    let frame = egui::Frame::none()
        .fill(p.popup)
        .stroke(Stroke::new(1.0_f32, p.hairline))
        .rounding(Rounding::same(12.0))
        .shadow(egui::epaint::Shadow {
            offset: Vec2::new(0.0, 8.0),
            blur: 24.0,
            spread: 0.0,
            color: if p.dark {
                Color32::from_black_alpha(160)
            } else {
                Color32::from_black_alpha(40)
            },
        })
        .inner_margin(Margin::same(16.0));
    let center = ui.ctx().screen_rect().center();
    egui::Window::new("dcx_search_delete")
        .id(Id::new("dcx_search_delete_popup"))
        .title_bar(false)
        .resizable(false)
        .collapsible(false)
        .fixed_pos(egui::pos2(center.x - 190.0, center.y - 72.0))
        .frame(frame)
        .show(ui.ctx(), |fui| {
            fui.set_width(380.0);
            fui.label(RichText::new("移到回收站？").size(14.0).color(p.text));
            fui.add_space(6.0);
            fui.add(
                egui::Label::new(RichText::new(name.clone()).size(12.0).color(p.secondary))
                    .truncate(),
            );
            fui.add_space(2.0);
            fui.label(
                RichText::new(if is_dir {
                    "整个目录连同其中的内容都会进入回收站；索引会立即移除这些条目。"
                } else {
                    "文件进入回收站，可随时还原；索引会立即移除这一条。"
                })
                .size(11.0)
                .color(p.tertiary),
            );
            fui.add_space(12.0);
            fui.horizontal(|fui| {
                if fui
                    .add(egui::Button::new("取消").shortcut_text("Esc"))
                    .clicked()
                {
                    actions.push(Action::CancelDelete);
                }
                if fui
                    .add(
                        egui::Button::new(RichText::new("移到回收站").color(Color32::WHITE))
                            .fill(p.danger),
                    )
                    .clicked()
                {
                    actions.push(Action::ConfirmDelete);
                }
            });
        });
}

fn status_bar(ui: &mut egui::Ui, s: &ViewState, p: &Skin) {
    let (st_rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), STATUS_H), Sense::hover());
    let sp = ui.painter_at(st_rect);
    sp.hline(
        st_rect.left()..=st_rect.right(),
        st_rect.top() + 0.5,
        Stroke::new(1.0_f32, p.divider),
    );
    let count = if s.mode == Mode::Content {
        s.file_paths.len()
    } else {
        s.hits.len()
    };
    let filter = s
        .ext_filter
        .as_ref()
        .map(|e| {
            if e.is_empty() {
                " · 仅无后缀".to_string()
            } else {
                format!(" · 仅 {}", e.to_ascii_uppercase())
            }
        })
        .unwrap_or_default();
    // The active category chip is a hard filter and was invisible in the status
    // line, so a narrowed search looked like "the file does not exist".
    let scope = match s.category_label() {
        Some(cat) => format!("{} · {}", s.scope.label(), cat),
        None => s.scope.label(),
    };
    // 文件 lists files and 目录 lists directories, so the unit follows the
    // active chip instead of the old generic "项".
    let unit = if s.category == "folder" { "个目录" } else { "个文件" };
    let left = format!(
        "[{}] 共匹配 {}{}{}{}",
        scope,
        count,
        unit,
        filter,
        if s.partial {
            "（结果已截断，请细化关键词）"
        } else {
            ""
        }
    );
    sp.text(
        egui::pos2(st_rect.left() + 14.0, st_rect.center().y),
        Align2::LEFT_CENTER,
        left,
        FontId::proportional(12.0),
        p.secondary,
    );
    let right = if s.indexing {
        format!("正在建立索引… 已扫描 {} 项", s.scanned)
    } else if s.busy {
        if s.mode == Mode::Content {
            if s.query_total > 0 {
                format!("正在检索… 已扫描 {}/{}", s.query_scanned, s.query_total)
            } else {
                format!("正在检索… 已扫描 {}", s.query_scanned)
            }
        } else {
            "检索中…".to_string()
        }
    } else {
        let skipped = s.skipped_size + s.skipped_binary;
        let extra = if s.mode == Mode::Content && skipped > 0 {
            format!(" · 跳过 {skipped} 个")
        } else {
            String::new()
        };
        format!(
            "{} · 索引 {} 项 · 用时 {} ms{}",
            if s.mode == Mode::Content {
                "内容检索"
            } else {
                "文件名检索"
            },
            s.index_entries,
            s.elapsed_ms,
            extra
        )
    };
    sp.text(
        egui::pos2(st_rect.right() - 14.0, st_rect.center().y),
        Align2::RIGHT_CENTER,
        right,
        FontId::proportional(11.0),
        p.tertiary,
    );
    if let Some(note) = &s.status_note {
        sp.text(
            egui::pos2(st_rect.center().x, st_rect.center().y),
            Align2::CENTER_CENTER,
            note,
            FontId::proportional(11.0),
            p.danger,
        );
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn content_preview(hit: &Hit) -> String {
    let loc = match (hit.line, hit.col) {
        (Some(l), Some(c)) => format!("第 {l} 行 {c} 列"),
        (Some(l), None) => format!("第 {l} 行"),
        _ => "命中".to_string(),
    };
    // `highlight` is a byte range, so slice through `get` — a UTF-8 boundary
    // split must not panic (panic = abort here).
    let preview = match hit.highlight {
        Some((a, b)) => match (hit.preview.get(..a), hit.preview.get(a..b)) {
            (Some(pre), Some(mid)) => {
                format!("{}〖{}〗{}", pre, mid, hit.preview.get(b..).unwrap_or(""))
            }
            _ => hit.preview.clone(),
        },
        None => hit.preview.clone(),
    };
    format!("{loc} · {preview}")
}

fn elide(painter: &egui::Painter, text: &str, font: &FontId, max_w: f32) -> String {
    if max_w <= 0.0 {
        return String::new();
    }
    let probe = |candidate: &str| {
        painter
            .layout_no_wrap(candidate.to_owned(), font.clone(), Color32::WHITE)
            .size()
            .x
    };
    if probe(text) <= max_w {
        return text.to_owned();
    }
    let total = probe(text).max(1.0);
    let chars = text.chars().count();
    let mut take = (((max_w / total) * chars as f32).floor() as usize).max(1);
    take = take.min(chars.saturating_sub(1));
    loop {
        let mut candidate: String = text.chars().take(take).collect();
        candidate.push('…');
        if probe(&candidate) <= max_w || take == 0 {
            return candidate;
        }
        take -= 1;
    }
}

fn cmp_optional(a: Option<u64>, b: Option<u64>, desc: bool) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => {
            if desc {
                y.cmp(&x)
            } else {
                x.cmp(&y)
            }
        }
        // Unknown size/time always sinks to the bottom.
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn fmt_size(bytes: Option<u64>) -> String {
    let Some(bytes) = bytes else {
        return "—".to_string();
    };
    fmt_size_auto(bytes)
}

fn fmt_size_auto(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    // The first division already lands on KB: starting the unit index at 0
    // *before* dividing counted that step twice, so 9.6 MB rendered as 9.60 GB.
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0usize;
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

fn fmt_time(secs: Option<u64>) -> String {
    secs.map(crate::win::format_time)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "—".to_string())
}

fn chevron(painter: &egui::Painter, c: Pos2, color: Color32) {
    let st = Stroke::new(1.3_f32, color);
    painter.line_segment([egui::pos2(c.x - 3.0, c.y - 1.8), egui::pos2(c.x, c.y + 1.4)], st);
    painter.line_segment([egui::pos2(c.x, c.y + 1.4), egui::pos2(c.x + 3.0, c.y - 1.8)], st);
}

fn check_mark(painter: &egui::Painter, c: Pos2, color: Color32) {
    let st = Stroke::new(1.6_f32, color);
    painter.line_segment([egui::pos2(c.x - 4.0, c.y), egui::pos2(c.x - 1.0, c.y + 3.0)], st);
    painter.line_segment([egui::pos2(c.x - 1.0, c.y + 3.0), egui::pos2(c.x + 4.5, c.y - 3.5)], st);
}

#[derive(Clone, Copy)]
enum ScopeIcon {
    Desktop,
    Computer,
    Drive,
    Folder,
}

impl ScopeIcon {
    fn for_scope(scope: &ScopeSel) -> Self {
        match scope {
            ScopeSel::Desktop => ScopeIcon::Desktop,
            ScopeSel::Computer => ScopeIcon::Computer,
            ScopeSel::Path(path) => {
                let trimmed = path.trim_end_matches(['\\', '/']);
                if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
                    ScopeIcon::Drive
                } else {
                    ScopeIcon::Folder
                }
            }
        }
    }
}

fn scope_icon(painter: &egui::Painter, area: Rect, icon: ScopeIcon, color: Color32) {
    let c = area.center();
    let st = Stroke::new(1.2_f32, color);
    match icon {
        ScopeIcon::Desktop => {
            let screen = Rect::from_center_size(
                egui::pos2(c.x, c.y - 1.5),
                Vec2::new(14.0, 9.5),
            );
            painter.rect_stroke(screen, Rounding::same(1.5), st);
            painter.hline(c.x - 4.0..=c.x + 4.0, c.y + 5.5, st);
            painter.vline(c.x, c.y + 3.0..=c.y + 5.5, st);
        }
        ScopeIcon::Computer => {
            let tower = Rect::from_center_size(c, Vec2::new(10.0, 13.0));
            painter.rect_stroke(tower, Rounding::same(1.5), st);
            painter.hline(tower.left() + 2.0..=tower.right() - 2.0, tower.top() + 4.0, st);
            painter.circle_filled(egui::pos2(tower.center().x, tower.bottom() - 2.5), 1.0, color);
        }
        ScopeIcon::Drive => {
            let body = Rect::from_center_size(c, Vec2::new(15.0, 8.0));
            painter.rect_stroke(body, Rounding::same(2.0), st);
            painter.hline(body.left() + 2.5..=body.right() - 2.5, body.center().y, st);
            painter.circle_filled(egui::pos2(body.right() - 3.0, body.center().y), 1.0, color);
        }
        ScopeIcon::Folder => {
            let body = Rect::from_min_max(
                egui::pos2(c.x - 7.0, c.y - 3.5),
                egui::pos2(c.x + 7.0, c.y + 5.5),
            );
            painter.rect_stroke(body, Rounding::same(1.5), st);
            painter.hline(c.x - 7.0..=c.x - 2.0, c.y - 5.0, st);
        }
    }
}

fn row_glyph(painter: &egui::Painter, c: Pos2, content: bool, color: Color32) {
    let st = Stroke::new(1.0_f32, color);
    if content {
        painter.hline(c.x - 4.5..=c.x + 4.5, c.y - 2.2, st);
        painter.hline(c.x - 4.5..=c.x + 1.5, c.y + 1.6, st);
    } else {
        let r = Rect::from_center_size(c, Vec2::new(7.5, 9.5));
        painter.rect_stroke(r, Rounding::same(1.0), st);
        painter.hline(r.left() + 1.5..=r.right() - 1.5, c.y - 1.4, st);
        painter.hline(r.left() + 1.5..=r.right() - 2.5, c.y + 1.6, st);
    }
}

fn cat_glyph(painter: &egui::Painter, c: Pos2, key: &str, color: Color32) {
    let st = Stroke::new(1.25_f32, color);
    match key {
        "image" => {
            let r = Rect::from_center_size(c, Vec2::new(13.0, 10.5));
            painter.rect_stroke(r, Rounding::same(1.5), st);
            painter.circle_filled(egui::pos2(r.left() + 3.6, r.top() + 3.0), 1.2, color);
            painter.line_segment(
                [
                    egui::pos2(r.left() + 1.5, r.bottom() - 1.5),
                    egui::pos2(r.center().x, r.top() + 4.8),
                ],
                st,
            );
            painter.line_segment(
                [
                    egui::pos2(r.center().x, r.top() + 4.8),
                    egui::pos2(r.right() - 1.5, r.bottom() - 1.5),
                ],
                st,
            );
        }
        "archive" => {
            let r = Rect::from_center_size(c, Vec2::new(13.0, 10.5));
            painter.rect_stroke(r, Rounding::same(1.5), st);
            painter.hline(r.left()..=r.right(), r.top() + 3.2, st);
            painter.vline(c.x, r.top() + 5.6..=r.bottom() - 2.0, st);
        }
        "app" => {
            for dx in [-4.0_f32, 1.0] {
                for dy in [-4.5_f32, 0.5] {
                    let r = Rect::from_min_size(
                        egui::pos2(c.x + dx, c.y + dy),
                        Vec2::splat(3.8),
                    );
                    painter.rect_filled(r, Rounding::same(1.0), color);
                }
            }
        }
        "video" => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 3.2, c.y - 5.2),
                    egui::pos2(c.x + 5.2, c.y),
                    egui::pos2(c.x - 3.2, c.y + 5.2),
                ],
                color,
                Stroke::NONE,
            ));
        }
        "audio" => {
            painter.vline(c.x + 2.5, c.y - 5.0..=c.y + 2.5, st);
            painter.hline(c.x + 2.5..=c.x + 5.2, c.y - 5.0, st);
            painter.circle_filled(egui::pos2(c.x + 1.0, c.y + 3.5), 2.0, color);
        }
        "other" => {
            for dx in [-4.2_f32, 0.0, 4.2] {
                painter.circle_filled(egui::pos2(c.x + dx, c.y), 1.25, color);
            }
        }
        "folder" => {
            // Folder silhouette: tab strip on top, body below.
            let body = Rect::from_min_max(
                egui::pos2(c.x - 7.0, c.y - 4.0),
                egui::pos2(c.x + 7.0, c.y + 5.5),
            );
            painter.rect_stroke(body, Rounding::same(1.5), st);
            painter.line_segment(
                [
                    egui::pos2(c.x - 7.0, c.y - 4.0),
                    egui::pos2(c.x - 7.0, c.y - 6.5),
                ],
                st,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - 7.0, c.y - 6.5),
                    egui::pos2(c.x - 2.0, c.y - 6.5),
                ],
                st,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - 2.0, c.y - 6.5),
                    egui::pos2(c.x - 1.0, c.y - 4.0),
                ],
                st,
            );
        }
        _ => {
            let r = Rect::from_center_size(c, Vec2::new(10.0, 11.5));
            painter.rect_stroke(r, Rounding::same(1.2), st);
            painter.hline(r.left() + 2.0..=r.right() - 2.0, c.y - 2.2, st);
            painter.hline(r.left() + 2.0..=r.right() - 2.0, c.y + 1.6, st);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{fmt_size, fmt_time, SortCol, TablePrefs, ViewState};
    use crate::model::{Hit, HitKind, Mode, ScopeSel};

    fn hit(path: &str, ext: &str) -> Hit {
        Hit {
            kind: HitKind::Name,
            path: path.to_string(),
            line: None,
            col: None,
            preview: String::new(),
            highlight: None,
            score: 100,
            size: Some(1),
            mtime: None,
            ext: ext.to_string(),
            is_dir: false,
            name_lower: path.to_ascii_lowercase(),
            dir_lower: String::new(),
        }
    }

    fn dir_hit(path: &str) -> Hit {
        Hit { is_dir: true, size: None, ..hit(path, "") }
    }

    fn state() -> ViewState {
        ViewState::new(
            Vec::new(),
            Mode::Name,
            ScopeSel::Computer,
            "all".to_string(),
            TablePrefs {
                name_w: 280.0,
                path_w: 320.0,
                type_w: 96.0,
                size_w: 90.0,
            },
            (None, false),
        )
    }

    #[test]
    fn suffix_filter_narrows_rows_but_keeps_the_full_set() {
        let mut v = state();
        v.push_results(
            vec![
                hit("C:/a.docx", "docx"),
                hit("C:/b.pdf", "pdf"),
                hit("C:/c.docx", "docx"),
                hit("C:/README", ""),
            ],
            100,
        );
        assert_eq!(v.hits.len(), 4);

        v.set_ext_filter(Some("docx".to_string()));
        assert_eq!(v.hits.len(), 2);
        // Counts stay over the whole result set, so the popup does not shrink
        // while a filter is active.
        assert_eq!(v.ext_counts.len(), 3);

        v.set_ext_filter(None);
        assert_eq!(v.hits.len(), 4);

        // Files without a suffix are addressable as the empty key.
        v.set_ext_filter(Some(String::new()));
        assert_eq!(v.hits.len(), 1);
    }

    #[test]
    fn type_sort_orders_by_suffix_with_extensionless_last() {
        let mut v = state();
        v.push_results(
            vec![
                hit("C:/z.pdf", "pdf"),
                hit("C:/a.docx", "docx"),
                hit("C:/none", ""),
            ],
            100,
        );
        v.sort_col = Some(SortCol::Type);
        v.sort_desc = false;
        v.sort_hits();
        let order: Vec<&str> = v.hits.iter().map(|h| h.ext.as_str()).collect();
        assert_eq!(order, vec!["docx", "pdf", ""]);
    }

    #[test]
    fn folders_stay_on_top_for_column_sorts_and_report_their_own_type() {
        let mut v = state();
        v.push_results(
            vec![dir_hit("C:/z_folder"), hit("C:/a.txt", "txt")],
            100,
        );
        // Descending name order must not bury the folder in the middle.
        v.sort_col = Some(SortCol::Name);
        v.sort_desc = true;
        v.sort_hits();
        assert!(v.hits[0].is_dir);
        assert_eq!(ViewState::type_text(&v.hits[0]), "目录");
        assert_eq!(ViewState::type_text(&v.hits[1]), "TXT");
    }

    #[test]
    fn trim_and_remove_keep_the_two_lists_in_step() {
        let mut v = state();
        v.push_results(
            vec![
                hit("C:/a.docx", "docx"),
                hit("C:/b.docx", "docx"),
                hit("C:/c.pdf", "pdf"),
            ],
            2,
        );
        assert_eq!(v.hits.len(), 2);
        v.set_ext_filter(Some("docx".to_string()));
        assert_eq!(v.hits.len(), 2);
        v.remove_path("C:/a.docx");
        assert_eq!(v.hits.len(), 1);
        assert_eq!(v.ext_counts.iter().map(|(_, n)| *n).sum::<usize>(), 1);
    }

    #[test]
    fn size_units_are_not_shifted_by_one_step() {
        assert_eq!(fmt_size(Some(0)), "0 B");
        assert_eq!(fmt_size(Some(512)), "512 B");
        assert_eq!(fmt_size(Some(1024)), "1.00 KB");
        // 9829 KB is the 9.6 MB file from the bug report, not 9.60 GB.
        assert_eq!(fmt_size(Some(9_829 * 1024)), "9.60 MB");
        assert_eq!(fmt_size(Some(1024_u64.pow(3))), "1.00 GB");
        assert_eq!(fmt_size(Some(9_829 * 1024_u64.pow(2))), "9.60 GB");
        assert_eq!(fmt_size(None), "—");
    }

    #[test]
    fn time_is_local_date_and_minute() {
        // One source of truth for the column: YYYY-MM-DD HH:MM.
        let text = fmt_time(Some(1_700_000_000));
        assert_eq!(text.len(), 16);
        assert!(text.contains(':'));
        assert_eq!(fmt_time(None), "—");
    }
}
