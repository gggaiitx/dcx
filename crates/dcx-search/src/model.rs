//! Shared data types and the channel wire format between search workers and UI.
//!
//! PRD §7.4 specifies `path_id: u32` into a compact string table; this first
//! draft keeps a `String` per hit for clarity (results are capped at 2000),
//! while the *index* itself uses the compact layout. Promoting hits to ids is
//! a pure optimisation and does not change the protocol shape.

use std::time::{SystemTime, UNIX_EPOCH};

pub type Gen = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Name,
    Content,
}

impl Mode {
    pub fn key(self) -> &'static str {
        match self {
            Mode::Name => "name",
            Mode::Content => "content",
        }
    }

    pub fn from_key(s: &str) -> Mode {
        if s.eq_ignore_ascii_case("content") {
            Mode::Content
        } else {
            Mode::Name
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Mode::Name => "文件名",
            Mode::Content => "内容",
        }
    }

    pub fn placeholder(self) -> &'static str {
        match self {
            Mode::Name => "输入关键词查找本地文件和目录，支持通配符 ? 和 *，例如：我的工作计划",
            Mode::Content => "输入要查找的文件内容，支持字面量或正则；大文件与二进制默认跳过",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScopeSel {
    Desktop,
    Computer,
    /// Root path, e.g. `D:\` or a custom folder.
    Path(String),
}

impl ScopeSel {
    pub fn label(&self) -> String {
        match self {
            ScopeSel::Desktop => "桌面".into(),
            ScopeSel::Computer => "此电脑".into(),
            ScopeSel::Path(p) => {
                let trimmed = p.trim_end_matches(['\\', '/']);
                trimmed.rsplit(['\\', '/']).next().unwrap_or(p).to_string()
            }
        }
    }
}

/// One of the eight category chips. Extension sets come from
/// `dcx_organizer::default_categories()` so the search app and the desktop
/// box agree on what counts as an image / archive / program.
/// The box's single `media` bucket is split into video + audio here.
///
/// `folder` has no extension set on purpose: a directory is identified by the
/// index's `is_dir` flag, not by its name. Every chip other than `folder`
/// — including `all` (文件) — lists files only, so the two form a partition:
/// a result row appears under exactly one of 文件 / 目录.
#[derive(Clone, Debug)]
pub struct Cat {
    pub key: &'static str,
    pub label: &'static str,
    pub exts: Vec<String>,
}

pub fn categories() -> Vec<Cat> {
    let base = dcx_organizer::default_categories();
    let take = |key: &str| -> Vec<String> {
        base.iter()
            .find(|c| c.key == key)
            .map(|c| c.exts.clone())
            .unwrap_or_default()
    };
    let media = take("media");
    // `.ts` is deliberately absent: it is TypeScript source far more often than
    // an MPEG transport stream on a developer's machine. The container still
    // gets covered by `.m2ts` / `.mts`, which are never source files.
    // Removing it here only is not enough — `audio` is "media minus video", so
    // it has to be gone from the organizer bucket as well.
    let video: Vec<String> = ["mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "m2ts", "mts"]
        .iter()
        .map(|s| s.to_string())
        .filter(|e| media.contains(e))
        .collect();
    // `m4p` is protected AAC (audio), not video; it falls through below.
    let audio: Vec<String> = media
        .iter()
        .filter(|e| !video.contains(e))
        .cloned()
        .collect();

    vec![
        Cat { key: "all", label: "文件", exts: Vec::new() },
        Cat { key: "folder", label: "目录", exts: Vec::new() },
        Cat { key: "image", label: "图片", exts: take("image") },
        Cat { key: "archive", label: "压缩包", exts: take("archive") },
        Cat { key: "app", label: "应用程序", exts: take("app") },
        Cat { key: "video", label: "视频", exts: video },
        Cat { key: "audio", label: "音频", exts: audio },
        Cat { key: "other", label: "其他", exts: Vec::new() },
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitKind {
    Name,
    Content,
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub kind: HitKind,
    pub path: String,
    pub line: Option<u64>,
    pub col: Option<u64>,
    pub preview: String,
    /// Byte range inside `preview` to highlight, if known.
    pub highlight: Option<(usize, usize)>,
    pub score: i32,
    /// Filled from `metadata` when the hit is emitted (at most `max_results`).
    pub size: Option<u64>,
    /// Last write time, seconds since the Unix epoch.
    pub mtime: Option<u64>,
    /// Lowercase extension without the dot. Empty for extensionless files.
    /// Stored once here so the type column and its sort never re-parse a path
    /// per frame.
    pub ext: String,
    /// A directory row. Directories are indexed only for name search, always
    /// have an empty `ext`, and are never candidate files for content search.
    pub is_dir: bool,
    /// Lowercase sort keys, computed once when the hit is created so a column
    /// sort never allocates inside the comparator.
    pub name_lower: String,
    pub dir_lower: String,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub scanned: u64,
    pub matched: u64,
    pub errors: u64,
    pub elapsed_ms: u64,
    /// Candidate files skipped because they exceed `content.max_file_size_mb`.
    pub skipped_size: u64,
    /// Candidates skipped because their extension is on the binary list.
    pub skipped_binary: u64,
}

/// Events pushed from workers to the egui frame loop through a bounded
/// channel. `gen` is checked by the receiver: results from a superseded query
/// are dropped instead of flashing stale rows.
#[derive(Clone, Debug)]
pub enum Ev {
    Batch { gen: Gen, hits: Vec<Hit> },
    /// `epoch` identifies the index generation. A rebuild swaps in a fresh
    /// index; progress from the previous walk must not reset the new one's UI.
    Progress {
        gen: Gen,
        epoch: u64,
        scanned: u64,
        indexing: bool,
    },
    Done { gen: Gen, partial: bool, stats: Stats },
    IndexReady {
        epoch: u64,
        entries: usize,
        errors: u64,
        elapsed_ms: u64,
        /// True when the rows came from the on-disk snapshot, not a fresh walk.
        cached: bool,
    },
    /// The watcher's buffer overflowed (events were dropped). The UI asks the
    /// engine for a fresh walk instead of silently serving a stale index.
    Rebuild { epoch: u64, reason: String },
    /// Live progress for a content query. Kept separate from `Progress`, which
    /// belongs to the index walk: a content scan must not make the status bar
    /// claim the index is being rebuilt.
    QueryProgress { gen: Gen, scanned: u64, total: u64 },
}

#[derive(Clone, Debug)]
pub struct Query {
    pub gen: Gen,
    pub mode: Mode,
    pub raw: String,
    pub scope: ScopeSel,
    pub category: String,
    pub case_sensitive: bool,
    pub max_results: usize,
    pub max_file_size: u64,
    pub encoding: String,
    pub time_budget_ms: u64,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Batch threshold from fd's `BatchSender`: send when 256 hits accumulate or
/// 32 ms elapsed, whichever comes first.
pub const BATCH_SIZE: usize = 256;
pub const BATCH_MS: u64 = 32;

#[cfg(test)]
mod tests {
    use super::categories;

    fn exts_of(key: &str) -> Vec<String> {
        categories()
            .into_iter()
            .find(|c| c.key == key)
            .map(|c| c.exts)
            .unwrap_or_default()
    }

    #[test]
    fn typescript_is_not_a_video() {
        // `.ts` collides with MPEG-TS. It must not land in 视频, and it must
        // not land in 音频 either: `audio` is "media minus video".
        assert!(!exts_of("video").contains(&"ts".to_string()));
        assert!(!exts_of("audio").contains(&"ts".to_string()));
        // No other chip claims it, so it is reachable through 其他.
        assert!(!categories().iter().any(|c| c.exts.iter().any(|e| e == "ts")));
        // The container is still covered by the names that are never source.
        assert!(exts_of("video").contains(&"m2ts".to_string()));
        assert!(exts_of("video").contains(&"mts".to_string()));
    }

    #[test]
    fn protected_aac_is_audio_not_video() {
        assert!(exts_of("audio").contains(&"m4p".to_string()));
    }

    #[test]
    fn folder_chip_is_marked_by_directory_flag_not_by_extension() {
        let cats = categories();
        let folder = cats
            .iter()
            .find(|c| c.key == "folder")
            .expect("目录分类必须存在");
        assert_eq!(folder.label, "目录");
        assert!(folder.exts.is_empty(), "目录不靠扩展名匹配");
        // The unfiltered chip returns files and directories alike; it is named
        // 文件（files）by product decision, so pin the label to catch a rename.
        assert_eq!(cats[0].key, "all");
        assert_eq!(cats[0].label, "文件");
    }
}
