//! Icons.
//!
//! Every icon is referred to by its freedesktop name. On Linux the desktop's
//! own icon theme (KDE, GNOME, ...) is used so NAVP matches the rest of
//! the system; Papirus symbolic icons, embedded at build time from the
//! Papirus git submodule, are the fallback and the default elsewhere.

use gpui::{AssetSource, SharedString};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

include!(concat!(env!("OUT_DIR"), "/bundled_icons.rs"));

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Play,
    Pause,
    Stop,
    Previous,
    Next,
    SeekBack,
    SeekForward,
    VolumeHigh,
    VolumeMedium,
    VolumeLow,
    VolumeMuted,
    Fullscreen,
    ExitFullscreen,
    Playlist,
    Search,
    RepeatAll,
    RepeatOne,
    Shuffle,
    RepeatOff,
    Settings,
    Subtitles,
    WindowClose,
    WindowMinimize,
    WindowMaximize,
    WindowRestore,
    /// A panel out into a window of its own.
    Detach,
    OpenFile,
    OpenFolder,
    Add,
    Remove,
    Clear,
    Disc,
    Url,
    Info,
    Audio,
    Video,
    Up,
    Down,
    Screenshot,
    ChevronRight,
    ChevronLeft,
    Check,
    DropDown,
    Menu,
    More,
    Save,
    Export,
    Delete,
    ZoomIn,
    ZoomOut,
    Reset,
    About,
    Speakers,
    Recent,
    Speed,
    AppGeneric,
    Eject,
    Lock,
    Unlock,
    Undo,
    Redo,
    Waveform,
    Filmstrip,
    /// Every camera at once (NAVP's own: four screens).
    CameraGrid,
    /// The picture over the timeline under the pointer (NAVP's own: a
    /// frame over the pointer's line).
    HoverPicture,
    /// The chosen camera large, the others small (NAVP's own: a small frame
    /// in a large one's corner).
    Pip,
    /// The sound follows the camera shown (NAVP's own: an arrow from a
    /// picture to a speaker).
    AudioFollowsVideo,
    /// Skipping the time between recordings (NAVP's own: an arrow over a
    /// gap between two clips).
    SkipGaps,
    /// Choosing the clip to synchronize the others to (NAVP's own: a
    /// target's crosshair).
    SyncTarget,
    /// Choosing the clip whose camera's clock places the others (NAVP's
    /// own: a clock in a target's ticks).
    ClockTarget,
    TimeWindow,
    Calendar,
    TrackInfo,
    /// The grid of only the cameras recording (NAVP's own: a grid with one
    /// cell empty, dashed).
    GridRecording,
    ContentOnly,
    /// Item search's scopes (NAVP's own): the playing playlist (a list),
    /// this collection (a stack of lists), every collection (two stacks).
    ScopePlaylist,
    ScopeCollection,
    ScopeCollections,
    Barcode,
    Copy,
    LinkedFolder,
    /// The fullscreen controls beside the picture, not over it.
    ControlsBeside,
    /// The controls hide by themselves.
    ControlsAutohide,
    /// Compact rows (a list of titles alone).
    CompactRows,
    /// Where a setting is made (media overrides' levels): a folder, a
    /// camera, everything (a file is `Video`, a playlist `ScopePlaylist`, a
    /// sequence `CameraGrid`).
    Folder,
    Camera,
    Everything,
    /// Renaming (a pencil).
    Rename,
    /// A setting taken from the level above (to the right in the levels'
    /// row): NAVP's own, an arrow to the right out of a bar.
    Inherit,
    /// This picture as the playlist's: NAVP's own, a picture over list lines.
    PlaylistThumbnail,
    /// Copy or move items to another playlist, or to one in another
    /// collection (NAVP's own: a sheet to a list, a list of a stack).
    CopyToPlaylist,
    MoveToPlaylist,
    CopyToCollection,
    MoveToCollection,
    /// Interpret Footage (NAVP's own: a tone curve in a square) and
    /// Recorded at (a pin).
    InterpretFootage,
    RecordedAt,
    /// Audio sync data (NAVP's own: two sound waves lined up on a mark).
    AudioSync,
    /// Join (two clips end to end) and Join by time of day (a clock over
    /// clips laid out with gaps): NAVP's own.
    Join,
    JoinByTime,
    /// Picture adjustments (NAVP's own: sliders in a frame).
    PictureAdjust,
    /// A surveillance cameras' folder (NAVP's own: a camera on a wall mount).
    SurveillanceCamera,
    /// A panel folded to its title bar (NAVP's own: a bar over the top).
    FoldPanel,
    /// Clearing a search field (NAVP's own: a backspace key's shape).
    ClearField,
    /// A magnifier with a plus (the picture zoomed in).
    PictureZoom,
    /// A crescent moon (midnight on the surveillance overview strip).
    Moon,
    /// A sun with rays (noon there).
    Sun,
}

impl Icon {
    pub fn freedesktop_name(self) -> &'static str {
        use Icon::*;
        match self {
            Play => "media-playback-start",
            Pause => "media-playback-pause",
            Stop => "media-playback-stop",
            Previous => "media-skip-backward",
            Next => "media-skip-forward",
            SeekBack => "media-seek-backward",
            SeekForward => "media-seek-forward",
            VolumeHigh => "audio-volume-high",
            VolumeMedium => "audio-volume-medium",
            VolumeLow => "audio-volume-low",
            VolumeMuted => "audio-volume-muted",
            Fullscreen => "view-fullscreen",
            ExitFullscreen => "view-restore",
            Playlist => "view-list",
            Search => "edit-find",
            RepeatAll => "media-playlist-repeat",
            RepeatOne => "media-playlist-repeat-song",
            Shuffle => "media-playlist-shuffle",
            RepeatOff => "media-playlist-consecutive",
            Settings => "preferences-system",
            Subtitles => "media-view-subtitles",
            WindowClose => "window-close",
            WindowMinimize => "window-minimize",
            WindowMaximize => "window-maximize",
            WindowRestore => "window-restore",
            Detach => "window-pop-out",
            OpenFile => "document-open",
            OpenFolder => "folder-open",
            Add => "list-add",
            Remove => "list-remove",
            Clear => "edit-clear-all",
            Disc => "media-optical-dvd",
            Url => "globe",
            Info => "help-about",
            Audio => "audio-x-generic",
            Video => "video-x-generic",
            Up => "go-up",
            Down => "go-down",
            Screenshot => "camera-photo",
            ChevronRight => "pan-end",
            ChevronLeft => "pan-start",
            Check => "object-select",
            DropDown => "pan-down",
            Menu => "open-menu",
            More => "view-more",
            Save => "document-save",
            Export => "document-export",
            Delete => "edit-delete",
            ZoomIn => "zoom-in",
            ZoomOut => "zoom-out",
            Reset => "view-refresh",
            About => "help-about",
            Speakers => "audio-speakers",
            Recent => "document-open-recent",
            Speed => "speedometer",
            AppGeneric => "multimedia-player",
            Eject => "media-eject",
            Lock => "object-locked",
            Unlock => "object-unlocked",
            Undo => "edit-undo",
            Redo => "edit-redo",
            Waveform => "navp-waveform",
            Filmstrip => "navp-filmstrip",
            CameraGrid => "navp-camera-grid",
            HoverPicture => "navp-hover-picture",
            Pip => "navp-pip",
            AudioFollowsVideo => "navp-audio-follows-video",
            SkipGaps => "navp-skip-gaps",
            SyncTarget => "navp-sync-target",
            ClockTarget => "navp-clock-target",
            TimeWindow => "navp-time-window",
            Calendar => "office-calendar",
            TrackInfo => "navp-track-info",
            GridRecording => "navp-grid-recording",
            ContentOnly => "navp-content-only",
            ScopePlaylist => "navp-scope-playlist",
            ScopeCollection => "navp-scope-collection",
            ScopeCollections => "navp-scope-collections",
            Barcode => "navp-barcode",
            LinkedFolder => "navp-linked-folder",
            ControlsBeside => "view-bottom-pane",
            ControlsAutohide => "navp-autohide-controls",
            CompactRows => "view-list-compact",
            Folder => "folder",
            Camera => "camera-video",
            Everything => "globe",
            Rename => "document-edit",
            Inherit => "navp-inherit",
            PlaylistThumbnail => "navp-playlist-thumbnail",
            CopyToPlaylist => "navp-copy-to-playlist",
            MoveToPlaylist => "navp-move-to-playlist",
            CopyToCollection => "navp-copy-to-collection",
            MoveToCollection => "navp-move-to-collection",
            InterpretFootage => "navp-interpret-footage",
            RecordedAt => "navp-recorded-at",
            AudioSync => "navp-audio-sync",
            Join => "navp-join",
            JoinByTime => "navp-join-by-time",
            PictureAdjust => "navp-picture-adjust",
            SurveillanceCamera => "navp-surveillance-camera",
            FoldPanel => "navp-fold-panel",
            ClearField => "navp-clear-field",
            PictureZoom => "navp-picture-zoom",
            Moon => "navp-moon",
            Sun => "navp-sun",
            Copy => "edit-copy",
        }
    }

    /// Asset path for `gpui::svg().path(..)`.
    /// Called for every icon on every render, so both answers are cached.
    pub fn path(self) -> SharedString {
        let name = self.freedesktop_name();
        if use_system_theme()
            && let Some(map) = SYSTEM.get()
            && let Some(p) = map.read().ok().and_then(|m| m.get(name).cloned())
        {
            return p;
        }
        static BUNDLED: OnceLock<HashMap<&'static str, SharedString>> = OnceLock::new();
        BUNDLED
            .get_or_init(|| {
                ALL.iter()
                    .map(|i| (i.freedesktop_name(), format!("icons/{}.svg", i.freedesktop_name()).into()))
                    .collect()
            })
            .get(name)
            .cloned()
            .unwrap_or_else(|| format!("icons/{name}.svg").into())
    }
}

static USE_SYSTEM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// Icon name → asset path (`sys:<file>`) in the desktop's theme.
static SYSTEM: OnceLock<RwLock<HashMap<&'static str, SharedString>>> = OnceLock::new();

fn use_system_theme() -> bool {
    USE_SYSTEM.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_use_system_theme(v: bool) {
    USE_SYSTEM.store(v, std::sync::atomic::Ordering::Relaxed);
}

/// Resolves the desktop icon theme in the background (Linux only).
/// `done` is called once the lookup has finished.
pub fn init_system_icons(done: impl FnOnce() + Send + 'static) {
    SYSTEM.get_or_init(|| RwLock::new(HashMap::new()));
    #[cfg(target_os = "linux")]
    std::thread::Builder::new()
        .name("icon-theme".into())
        .spawn(move || {
            let found = linux::resolve_all();
            if !found.is_empty() {
                if let Some(m) = SYSTEM.get()
                    && let Ok(mut w) = m.write()
                {
                    *w = found.into_iter().map(|(k, p)| (k, format!("sys:{}", p.display()).into())).collect();
                }
                done();
            }
        })
        .ok();
    #[cfg(not(target_os = "linux"))]
    {
        let _ = done;
    }
}

const ALL: &[Icon] = &[
    Icon::Play,
    Icon::Pause,
    Icon::Stop,
    Icon::Previous,
    Icon::Next,
    Icon::SeekBack,
    Icon::SeekForward,
    Icon::VolumeHigh,
    Icon::VolumeMedium,
    Icon::VolumeLow,
    Icon::VolumeMuted,
    Icon::Fullscreen,
    Icon::ExitFullscreen,
    Icon::Playlist,
    Icon::Search,
    Icon::RepeatAll,
    Icon::RepeatOne,
    Icon::Shuffle,
    Icon::RepeatOff,
    Icon::Settings,
    Icon::Subtitles,
    Icon::WindowClose,
    Icon::WindowMinimize,
    Icon::WindowMaximize,
    Icon::WindowRestore,
    Icon::OpenFile,
    Icon::OpenFolder,
    Icon::Add,
    Icon::Remove,
    Icon::Clear,
    Icon::Disc,
    Icon::Url,
    Icon::Info,
    Icon::Audio,
    Icon::Video,
    Icon::Up,
    Icon::Down,
    Icon::Screenshot,
    Icon::ChevronRight,
    Icon::ChevronLeft,
    Icon::Check,
    Icon::DropDown,
    Icon::Menu,
    Icon::More,
    Icon::Save,
    Icon::Export,
    Icon::Delete,
    Icon::ZoomIn,
    Icon::ZoomOut,
    Icon::Reset,
    Icon::About,
    Icon::Speakers,
    Icon::Recent,
    Icon::Speed,
    Icon::AppGeneric,
    Icon::Eject,
    Icon::Lock,
    Icon::Unlock,
    Icon::Undo,
    Icon::Redo,
    Icon::Waveform,
    Icon::Filmstrip,
    Icon::CameraGrid,
    Icon::HoverPicture,
    Icon::Pip,
    Icon::AudioFollowsVideo,
    Icon::SkipGaps,
    Icon::SyncTarget,
    Icon::ClockTarget,
    Icon::TimeWindow,
    Icon::Calendar,
    Icon::TrackInfo,
    Icon::GridRecording,
    Icon::ContentOnly,
    Icon::ScopePlaylist,
    Icon::ScopeCollection,
    Icon::ScopeCollections,
    Icon::Barcode,
    Icon::Copy,
    Icon::LinkedFolder,
    Icon::ControlsBeside,
    Icon::ControlsAutohide,
    Icon::CompactRows,
    Icon::Folder,
    Icon::Camera,
    Icon::Everything,
    Icon::Rename,
    Icon::Inherit,
    Icon::PlaylistThumbnail,
    Icon::CopyToPlaylist,
    Icon::MoveToPlaylist,
    Icon::CopyToCollection,
    Icon::MoveToCollection,
    Icon::InterpretFootage,
    Icon::RecordedAt,
    Icon::AudioSync,
    Icon::Join,
    Icon::JoinByTime,
    Icon::PictureAdjust,
    Icon::SurveillanceCamera,
    Icon::FoldPanel,
    Icon::ClearField,
    Icon::PictureZoom,
    Icon::Moon,
    Icon::Sun,
    Icon::Detach,
];

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::path::{Path, PathBuf};

    fn data_dirs() -> Vec<PathBuf> {
        let mut v = Vec::new();
        if let Some(h) = dirs::data_dir() {
            v.push(h.join("icons"));
        }
        if let Some(h) = dirs::home_dir() {
            v.push(h.join(".icons"));
        }
        let xdg = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        for d in xdg.split(':').filter(|s| !s.is_empty()) {
            v.push(Path::new(d).join("icons"));
        }
        // Inside Flatpak the host's themes are exposed here.
        v.push(PathBuf::from("/run/host/share/icons"));
        v.push(PathBuf::from("/run/host/user-share/icons"));
        v.push(PathBuf::from("/usr/share/icons"));
        v.dedup();
        v
    }

    fn ini_value(text: &str, section: &str, key: &str) -> Option<String> {
        let mut in_sec = false;
        for line in text.lines() {
            let l = line.trim();
            if l.starts_with('[') {
                in_sec = l.trim_matches(['[', ']']).eq_ignore_ascii_case(section);
            } else if in_sec
                && let Some((k, v)) = l.split_once('=')
                && k.trim() == key
            {
                return Some(v.trim().trim_matches(['"', '\'']).to_string());
            }
        }
        None
    }

    pub fn current_theme() -> Option<String> {
        if let Ok(t) = std::env::var("NAVP_ICON_THEME") {
            return Some(t);
        }
        let cfg = dirs::config_dir()?;
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_ascii_uppercase();
        if desktop.contains("KDE")
            && let Ok(t) = std::fs::read_to_string(cfg.join("kdeglobals"))
        {
            return ini_value(&t, "Icons", "Theme").or(Some("breeze".into()));
        }
        if let Ok(out) =
            std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.interface", "icon-theme"]).output()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().trim_matches('\'').to_string();
            if out.status.success() && !s.is_empty() {
                return Some(s);
            }
        }
        for f in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
            if let Ok(t) = std::fs::read_to_string(cfg.join(f))
                && let Some(v) = ini_value(&t, "Settings", "gtk-icon-theme-name")
            {
                return Some(v);
            }
        }
        None
    }

    struct ThemeDir {
        path: PathBuf,
        size: i32,
        symbolic: bool,
    }

    struct Theme {
        dirs: Vec<ThemeDir>,
        inherits: Vec<String>,
    }

    fn load_theme(name: &str, roots: &[PathBuf]) -> Option<Theme> {
        let base = roots.iter().map(|r| r.join(name)).find(|p| p.join("index.theme").exists())?;
        let text = std::fs::read_to_string(base.join("index.theme")).ok()?;
        let list = ini_value(&text, "Icon Theme", "Directories").unwrap_or_default();
        let mut dirs = Vec::new();
        for d in list.split(',').map(str::trim).filter(|d| !d.is_empty()) {
            let size = ini_value(&text, d, "Size").and_then(|s| s.parse().ok()).unwrap_or(16);
            let ctx = ini_value(&text, d, "Context").unwrap_or_default();
            if !matches!(
                ctx.as_str(),
                "Actions"
                    | "Status"
                    | "Devices"
                    | "Places"
                    | "MimeTypes"
                    | "Categories"
                    | "Emblems"
                    | "Applications"
                    | ""
            ) {
                continue;
            }
            // Same theme may be split across several roots (e.g. ~/.local and /usr).
            for r in roots {
                let p = r.join(name).join(d);
                if p.is_dir() {
                    dirs.push(ThemeDir { path: p, size, symbolic: d.contains("symbolic") });
                }
            }
        }
        // Prefer symbolic directories, then sizes closest to 16px.
        dirs.sort_by_key(|d| (!d.symbolic, (d.size - 16).abs()));
        let inherits = ini_value(&text, "Icon Theme", "Inherits")
            .map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
            .unwrap_or_default();
        Some(Theme { dirs, inherits })
    }

    fn lookup(theme: &Theme, name: &str) -> Option<PathBuf> {
        for d in &theme.dirs {
            let p = d.path.join(format!("{name}-symbolic.svg"));
            if p.exists() {
                return Some(p);
            }
        }
        // Monochrome action icons at small sizes (e.g. Breeze) work too.
        for d in theme.dirs.iter().filter(|d| d.size <= 24) {
            let p = d.path.join(format!("{name}.svg"));
            if p.exists() {
                return Some(p);
            }
        }
        None
    }

    pub fn resolve_all() -> HashMap<&'static str, PathBuf> {
        let mut out = HashMap::new();
        let Some(theme_name) = current_theme() else { return out };
        let roots = data_dirs();
        // Theme plus its inheritance chain (excluding hicolor: no symbolic set).
        let mut chain = Vec::new();
        let mut queue = vec![theme_name];
        while let Some(n) = queue.pop() {
            if chain.iter().any(|(c, _): &(String, Theme)| c == &n) || n == "hicolor" || chain.len() > 6 {
                continue;
            }
            if let Some(t) = load_theme(&n, &roots) {
                queue.extend(t.inherits.iter().rev().cloned());
                chain.push((n, t));
            }
        }
        for icon in ALL {
            let name = icon.freedesktop_name();
            if let Some(p) = chain.iter().find_map(|(_, t)| lookup(t, name)) {
                out.insert(name, p);
            }
        }
        log::debug!("system icon theme provided {}/{} icons", out.len(), ALL.len());
        out
    }
}

/// Asset source serving embedded Papirus icons and system theme files.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if let Some(p) = path.strip_prefix("sys:") {
            return Ok(std::fs::read(p).ok().map(Cow::Owned));
        }
        if let Some(name) = path.strip_prefix("icons/").and_then(|n| n.strip_suffix(".svg")) {
            if let Some((_, data)) = BUNDLED_ICONS.iter().find(|(n, _)| *n == name) {
                return Ok(Some(Cow::Borrowed(*data)));
            }
            if name == "object-locked" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="5" y="10" width="14" height="11" rx="2"/><path d="M8 10V7a4 4 0 0 1 8 0v3M12 14v3"/></svg>"#)));
            }
            if name == "object-unlocked" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="5" y="10" width="14" height="11" rx="2"/><path d="M8 10V7a4 4 0 0 1 8-1M12 14v3"/></svg>"#)));
            }
            if name == "edit-undo" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M9 5l-6 6 6 6M3 11h11a6 6 0 0 1 6 6v2"/></svg>"#)));
            }
            if name == "edit-redo" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 5l6 6-6 6m6-6H10a6 6 0 0 0-6 6v2"/></svg>"#)));
            }
            // App-specific task icons do not require additional Papirus assets.
            if name == "navp-waveform" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M3 10v4M7 6v12M12 3v18M17 7v10M21 10v4"/></svg>"#)));
            }
            if name == "navp-filmstrip" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round"><rect x="3" y="3" width="18" height="18" rx="1"/><path d="M7 3v18M17 3v18M3 8h4m-4 8h4m10-8h4m-4 8h4M7 12h10"/></svg>"#)));
            }
            if name == "navp-camera-grid" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round"><rect x="2.5" y="4" width="8.5" height="7" rx="1"/><rect x="13" y="4" width="8.5" height="7" rx="1"/><rect x="2.5" y="13" width="8.5" height="7" rx="1"/><rect x="13" y="13" width="8.5" height="7" rx="1"/></svg>"#)));
            }
            if name == "navp-hover-picture" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="4.5" y="2" width="15" height="10" rx="1.5"/><path d="M12 14.5v8" stroke-width="1.1"/></svg>"#)));
            }
            if name == "navp-pip" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round"><rect x="2.5" y="4" width="19" height="16" rx="1.5"/><rect x="12.5" y="12" width="6.5" height="5.5" rx="0.8" fill="currentColor" stroke-width="1"/></svg>"#)));
            }
            if name == "navp-audio-follows-video" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><rect x="11.5" y="2.5" width="10" height="8" rx="1.2"/><path d="M2.5 15.5h2.5l3.5-3v9l-3.5-3H2.5z" fill="currentColor"/><path d="M11.5 6.5H7a2 2 0 0 0-2 2v2"/><path d="M3 9l2 2 2-2"/><path d="M12 14.5a3.5 3.5 0 0 1 0 5"/></svg>"#)));
            }
            // A setting from the level to the right: an arrow out of a bar.
            if name == "navp-inherit" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3.5 5v14"/><path d="M8 12h12.5"/><path d="M15.5 7l5 5-5 5"/></svg>"#)));
            }
            // A picture (a hill and a sun in a frame) over the lines of a list.
            if name == "navp-playlist-thumbnail" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="2.5" width="18" height="12" rx="1.5"/><path d="M5.5 12.5l4-4 3 3 2-2 3.5 3.5"/><circle cx="16" cy="6.2" r="1.2" fill="currentColor" stroke="none"/><path d="M3 18h18M3 21.5h12"/></svg>"#)));
            }
            if name == "navp-copy-to-playlist" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><rect x="2.5" y="2.5" width="11" height="13" rx="1.5"/><rect x="9.5" y="8.5" width="12" height="13" rx="1.5" fill="none"/><path d="M12.5 12.5h6M12.5 15.5h6M12.5 18.5h4"/></svg>"#)));
            }
            if name == "navp-move-to-playlist" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M1.5 12h7M6 9l3 3-3 3"/><rect x="11" y="3.5" width="10.5" height="17" rx="1.5"/><path d="M14 8.5h4.5M14 12h4.5M14 15.5h3"/></svg>"#)));
            }
            if name == "navp-copy-to-collection" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><rect x="1.5" y="2.5" width="9" height="11" rx="1.5"/><path d="M14 3.5h7a1.5 1.5 0 0 1 1.5 1.5v11"/><rect x="8" y="7" width="12" height="14.5" rx="1.5"/><path d="M11 11.5h6M11 14.5h6M11 17.5h4"/></svg>"#)));
            }
            if name == "navp-move-to-collection" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M1 12.5h5.5M4 10l2.5 2.5L4 15"/><path d="M12 3h8.5A1.5 1.5 0 0 1 22 4.5V16"/><rect x="8.5" y="6" width="11" height="15.5" rx="1.5"/><path d="M11.5 10.5h5M11.5 13.5h5M11.5 16.5h3.5"/></svg>"#)));
            }
            if name == "navp-interpret-footage" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="18" height="18" rx="2"/><path d="M6 18c4-.5 5-3.5 6-6s2.5-5.5 6-6"/><path d="M6 18L18 6" stroke-dasharray="1.5 2.2" stroke-width="1.2"/></svg>"#)));
            }
            if name == "navp-recorded-at" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M12 21.5s-6.5-6.2-6.5-11.5a6.5 6.5 0 0 1 13 0c0 5.3-6.5 11.5-6.5 11.5z"/><circle cx="12" cy="10" r="2.4"/></svg>"#)));
            }
            if name == "navp-audio-sync" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M2 7h3l1.5-3 2 6 1.5-3H22"/><path d="M2 17h7l1.5-3 2 6 1.5-3H22"/><path d="M12 2v20" stroke-dasharray="2 2"/></svg>"#)));
            }
            if name == "navp-join" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="7" width="8" height="10" rx="1.2"/><rect x="14" y="7" width="8" height="10" rx="1.2"/><path d="M10 12h4"/></svg>"#)));
            }
            if name == "navp-join-by-time" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="9" r="6"/><path d="M12 5.5V9l2.5 1.5"/><path d="M2 20h5M9.5 20h5M17 20h5"/></svg>"#)));
            }
            // Three sliders, their knobs at different places.
            if name == "navp-picture-adjust" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18M3 12h18M3 18h18" stroke-width="1.4"/><circle cx="8" cy="6" r="2.2" fill="currentColor"/><circle cx="15.5" cy="12" r="2.2" fill="currentColor"/><circle cx="10.5" cy="18" r="2.2" fill="currentColor"/></svg>"#)));
            }
            // A surveillance camera on its wall mount.
            if name == "navp-surveillance-camera" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M3.5 5.5l14 4.5-2 5.5-14-4.5z"/><path d="M17.5 10l3 1-1.2 3.3-3-1"/><path d="M9 13.5L8 18H3.5M3.5 15.5v5"/></svg>"#)));
            }
            // Folded to its title bar: a thick bar along the top.
            if name == "navp-fold-panel" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"><path d="M5 6h14"/></svg>"#)));
            }
            // A backspace key: a tag pointing left with a cross in it.
            if name == "navp-clear-field" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M8.5 5H20a1.5 1.5 0 0 1 1.5 1.5v11A1.5 1.5 0 0 1 20 19H8.5L2 12z"/><path d="M11 9l6 6M17 9l-6 6"/></svg>"#)));
            }
            // A magnifier with a plus in its lens.
            if name == "navp-picture-zoom" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="10" cy="10" r="6.5"/><path d="M15 15l6 6"/><path d="M10 7v6M7 10h6"/></svg>"#)));
            }
            // A crescent moon.
            if name == "navp-moon" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="currentColor" d="M14.5 2.5a9.5 9.5 0 1 0 7 15.9A8 8 0 0 1 14.5 2.5z"/></svg>"#)));
            }
            // A sun: a disc and eight rays.
            if name == "navp-sun" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" stroke="currentColor" stroke-width="2" stroke-linecap="round"><circle cx="12" cy="12" r="4.5" fill="currentColor" stroke="none"/><path d="M12 1.5v3M12 19.5v3M1.5 12h3M19.5 12h3M4.6 4.6l2.1 2.1M17.3 17.3l2.1 2.1M4.6 19.4l2.1-2.1M17.3 6.7l2.1-2.1"/></svg>"#)));
            }
            if name == "navp-skip-gaps" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="1.5" y="15" width="6" height="6" rx="1" fill="currentColor"/><rect x="16.5" y="15" width="6" height="6" rx="1" fill="currentColor"/><path d="M4.5 12.5C4.5 4.5 19.5 4.5 19.5 11.5"/><path d="M16.5 9l3 3 3-3"/></svg>"#)));
            }
            if name == "navp-sync-target" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><circle cx="12" cy="12" r="7"/><circle cx="12" cy="12" r="2" fill="currentColor" stroke="none"/><path d="M12 1.5v4M12 18.5v4M1.5 12h4M18.5 12h4"/></svg>"#)));
            }
            if name == "navp-clock-target" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="7"/><path d="M12 8v4l2.5 2"/><path d="M12 1.5v3M12 19.5v3M1.5 12h3M19.5 12h3"/></svg>"#)));
            }
            if name == "navp-grid-recording" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round"><rect x="2.5" y="4" width="8.5" height="7" rx="1" fill="currentColor"/><rect x="13" y="4" width="8.5" height="7" rx="1" fill="currentColor"/><rect x="2.5" y="13" width="8.5" height="7" rx="1" fill="currentColor"/><rect x="13" y="13" width="8.5" height="7" rx="1" stroke-dasharray="2 2"/></svg>"#)));
            }
            // A window whose control bar slides down out of it.
            if name == "navp-autohide-controls" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><rect x="2.5" y="3.5" width="19" height="17" rx="1.5"/><path d="M5.5 16.5h13" stroke-dasharray="1.6 2.2"/><path d="M9.5 9l2.5 2.5L14.5 9"/></svg>"#)));
            }
            // A stretch of time: a clock between two brackets.
            if name == "navp-time-window" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M5 4H2.5v16H5M19 4h2.5v16H19"/><circle cx="12" cy="12" r="5.5"/><path d="M12 9v3l2 1.5"/></svg>"#)));
            }
            // A camera's picture with its name and two lines of what it plays.
            if name == "navp-track-info" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><rect x="2.5" y="3.5" width="19" height="17" rx="1.5"/><rect x="5.5" y="6.5" width="7.5" height="3.5" rx="0.8" fill="currentColor" stroke="none"/><path d="M5.5 13.5h11M5.5 17h7.5" stroke-width="1.4"/></svg>"#)));
            }
            // The timeline held between its first and last recording.
            if name == "navp-content-only" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M3.5 4v16M20.5 4v16"/><rect x="6.5" y="7" width="7" height="3.5" rx="0.8" fill="currentColor" stroke="none"/><rect x="10" y="13.5" width="7.5" height="3.5" rx="0.8" fill="currentColor" stroke="none"/></svg>"#)));
            }
            if name == "navp-scope-playlist" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><path d="M9 6h12M9 12h12M9 18h12"/><circle cx="4.5" cy="6" r="1.3" fill="currentColor" stroke="none"/><circle cx="4.5" cy="12" r="1.3" fill="currentColor" stroke="none"/><circle cx="4.5" cy="18" r="1.3" fill="currentColor" stroke="none"/></svg>"#)));
            }
            if name == "navp-scope-collection" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M7 4.5h13.5V16"/><path d="M5 7h13v11.5"/><rect x="2.5" y="9.5" width="13" height="11" rx="1"/><path d="M5.5 13.5h7M5.5 16.5h7" stroke-width="1.4"/></svg>"#)));
            }
            if name == "navp-scope-collections" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M4 5.5h7.5V15M15.5 5.5H23V15"/><rect x="1" y="8.5" width="8.5" height="10" rx="1"/><rect x="12.5" y="8.5" width="8.5" height="10" rx="1"/><path d="M3 12.5h4.5M3 15h4.5M14.5 12.5H19M14.5 15H19" stroke-width="1.2"/></svg>"#)));
            }
            if name == "navp-barcode" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor"><path stroke-width="2" d="M3 5v14M9 5v14M15 5v14M21 5v14"/><path d="M6 5v14M12 5v14M18 5v14"/></svg>"#)));
            }
            if name == "navp-linked-folder" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6.5A1.5 1.5 0 0 1 4.5 5h4.6l2 2h8.4A1.5 1.5 0 0 1 21 8.5v9a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z"/><path d="M10.5 10.5H9.25a2.25 2.25 0 0 0 0 4.5h1.25M13.5 10.5h1.25a2.25 2.25 0 0 1 0 4.5H13.5M10 12.75h4"/></svg>"#)));
            }
            // Older bundled icon sets do not necessarily include document-export.
            if name == "document-export" {
                return Ok(Some(Cow::Borrowed(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M13 3H5v18h14v-7M13 3v6h6M13 3l6 6M11 13h11m-4-4 4 4-4 4"/></svg>"#)));
            }
            return Ok(None);
        }
        // The Play/Pause button, in the colors of the play button in NAVP's icon.
        if path == "navp-play.svg" {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/ui/navp-play.svg"))));
        }
        if path == "navp-pause.svg" {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/ui/navp-pause.svg"))));
        }
        if path == "app-icon.svg" {
            return Ok(Some(Cow::Borrowed(crate::app_icon::SVG)));
        }
        if let Some(size) = path
            .strip_prefix("app-icon-")
            .and_then(|path| path.strip_suffix(".png"))
            .and_then(|size| size.parse::<u32>().ok())
        {
            return Ok(crate::app_icon::PNGS
                .iter()
                .find(|(pixels, _)| *pixels == size)
                .map(|&(_, bytes)| Cow::Borrowed(bytes)));
        }
        Ok(None)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let mut paths: Vec<SharedString> = BUNDLED_ICONS
            .iter()
            .map(|(n, _)| SharedString::from(format!("icons/{n}.svg")))
            .filter(|p| p.starts_with(path))
            .collect();
        for name in [
            "document-export",
            "object-locked",
            "object-unlocked",
            "edit-undo",
            "edit-redo",
            "navp-waveform",
            "navp-filmstrip",
            "navp-barcode",
            "navp-linked-folder",
            "navp-camera-grid",
            "navp-hover-picture",
            "navp-pip",
            "navp-audio-follows-video",
            "navp-skip-gaps",
            "navp-inherit",
            "navp-playlist-thumbnail",
            "navp-copy-to-playlist",
            "navp-move-to-playlist",
            "navp-copy-to-collection",
            "navp-move-to-collection",
            "navp-interpret-footage",
            "navp-recorded-at",
            "navp-audio-sync",
            "navp-join",
            "navp-join-by-time",
            "navp-picture-adjust",
            "navp-surveillance-camera",
            "navp-fold-panel",
            "navp-clear-field",
            "navp-picture-zoom",
            "navp-moon",
            "navp-sun",
            "navp-sync-target",
            "navp-clock-target",
            "navp-grid-recording",
            "navp-autohide-controls",
            "navp-content-only",
            "navp-time-window",
            "navp-track-info",
            "navp-scope-playlist",
            "navp-scope-collection",
            "navp-scope-collections",
        ] {
            let asset = format!("icons/{name}.svg");
            if asset.starts_with(path) && !BUNDLED_ICONS.iter().any(|(n, _)| *n == name) {
                paths.push(asset.into());
            }
        }
        paths.extend(
            std::iter::once("app-icon.svg".to_owned())
                .chain(crate::app_icon::PNGS.iter().map(|(size, _)| format!("app-icon-{size}.png")))
                .filter(|asset| asset.starts_with(path))
                .map(SharedString::from),
        );
        Ok(paths)
    }
}

#[cfg(test)]
mod bundled_tests {
    use super::*;

    /// Every icon the UI uses is there without the desktop's theme: in the
    /// bundled Papirus subset (`ICONS` in build.rs) or NAVP's own.
    #[test]
    fn every_icon_is_bundled() {
        let missing: Vec<_> = ALL
            .iter()
            .map(|i| i.freedesktop_name())
            .filter(|n| !matches!(Assets.load(&format!("icons/{n}.svg")), Ok(Some(_))))
            .collect();
        assert!(missing.is_empty(), "add to ICONS in build.rs: {missing:?}");
    }
}
