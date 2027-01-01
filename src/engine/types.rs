//! Public, FFmpeg-free data types shared between the engine and the UI.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

/// What to play.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaSource {
    File(PathBuf),
    Url(String),
    /// A DVD-Video disc: a device (`/dev/sr0`, `D:`), an ISO image, or a
    /// folder containing `VIDEO_TS`. `title` 0 means "pick automatically".
    Dvd {
        path: String,
        title: u32,
        angle: u32,
    },
    /// An audio CD track: `device` is a drive (`/dev/sr0`, `D:`) or a
    /// `.cue` image of an audio CD. Track 0 means "the whole disc" (the UI
    /// expands it into one item per track).
    Cd {
        device: String,
        track: u32,
    },
}

impl MediaSource {
    pub fn display_name(&self) -> String {
        match self {
            MediaSource::File(p) => {
                p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
            }
            MediaSource::Url(u) => {
                let trimmed = u.split(['?', '#']).next().unwrap_or(u);
                trimmed.rsplit('/').find(|s| !s.is_empty()).map(percent_decode).unwrap_or_else(|| u.clone())
            }
            MediaSource::Dvd { path, title, .. } => {
                let base = std::path::Path::new(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.clone());
                if *title == 0 { format!("DVD ({base})") } else { format!("DVD ({base}) – Title {title}") }
            }
            MediaSource::Cd { track: 0, .. } => "Audio CD".into(),
            MediaSource::Cd { track, .. } => format!("Audio CD – Track {track}"),
        }
    }

    /// Stable key used for resume positions and the recent list.
    pub fn key(&self) -> String {
        match self {
            MediaSource::File(p) => p.display().to_string(),
            MediaSource::Url(u) => u.clone(),
            MediaSource::Dvd { path, title, .. } => format!("dvd://{title}/{path}"),
            MediaSource::Cd { device, track } => format!("cdda://{track}/{device}"),
        }
    }
}

/// Decodes `%XX` escapes. Works on bytes, so a `%` followed by a
/// multi-byte character is kept as-is instead of panicking.
pub fn percent_decode(s: &str) -> String {
    fn hex(b: u8) -> Option<u8> {
        (b as char).to_digit(16).map(|d| d as u8)
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(h << 4 | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What a screenshot holds. None of them opens the media again (a stream or
/// a disc mustn't be): pictures come from the playback itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScreenshotKind {
    /// The picture as prepared for the screen, every filter applied, at the
    /// size it waits in the queue at (the window's, or the screen's with
    /// "Always prepare video at full resolution").
    Displayed,
    /// Every filter applied, at the video's own size: the picture shown when
    /// it is that size already, otherwise the decoded one filtered again
    /// without the fitting to the window. Never enlarged.
    #[default]
    Source,
    /// The decoded picture as it is in the file, at its own size, without
    /// filters (only turned into RGB, with square pixels).
    Unprocessed,
}

/// What is drawn over a screenshot (the subtitles on screen): pictures
/// placed in fractions of the picture, so they land where they were shown
/// whatever size the screenshot is.
#[derive(Debug, Default)]
pub struct ShotOverlay {
    pub items: Vec<OverlayItem>,
}

#[derive(Debug)]
pub struct OverlayItem {
    /// Left, top, width and height, as fractions of the picture's.
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub width: u32,
    pub height: u32,
    /// RGBA, straight alpha.
    pub rgba: Vec<u8>,
}

impl ShotOverlay {
    /// Draws the items over `rgba` (straight alpha, `w`×`h`), each resized
    /// (bilinear) to where it goes.
    pub fn draw(&self, rgba: &mut [u8], w: u32, h: u32) {
        for it in &self.items {
            if it.width == 0 || it.height == 0 || it.rgba.len() < (it.width * it.height * 4) as usize {
                continue;
            }
            let (x0, y0) = (it.x * w as f32, it.y * h as f32);
            let (dw, dh) = (it.w * w as f32, it.h * h as f32);
            if dw <= 0.0 || dh <= 0.0 {
                continue;
            }
            let (sx, sy) = (it.width as f32 / dw, it.height as f32 / dh);
            let x_from = x0.floor().max(0.0) as u32;
            let x_to = ((x0 + dw).ceil() as u32).min(w);
            let y_from = y0.floor().max(0.0) as u32;
            let y_to = ((y0 + dh).ceil() as u32).min(h);
            for y in y_from..y_to {
                for x in x_from..x_to {
                    let src = it.sample((x as f32 + 0.5 - x0) * sx - 0.5, (y as f32 + 0.5 - y0) * sy - 0.5);
                    let a = src[3];
                    if a <= 0.0 {
                        continue;
                    }
                    let i = (y as usize * w as usize + x as usize) * 4;
                    let da = rgba[i + 3] as f32 / 255.0;
                    let out_a = a + da * (1.0 - a);
                    for c in 0..3 {
                        let d = rgba[i + c] as f32 / 255.0;
                        let v = (src[c] * a + d * da * (1.0 - a)) / out_a.max(1e-6);
                        rgba[i + c] = (v * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                    rgba[i + 3] = (out_a * 255.0).round() as u8;
                }
            }
        }
    }
}

impl OverlayItem {
    /// Bilinear (the edge pixels repeated beyond), premultiplied while
    /// mixed; colors and alpha in 0..1.
    fn sample(&self, x: f32, y: f32) -> [f32; 4] {
        let (w, h) = (self.width as i32, self.height as i32);
        let (fx, fy) = (x.floor(), y.floor());
        let (tx, ty) = (x - fx, y - fy);
        let mut acc = [0.0f32; 4];
        for (dy, wy) in [(0, 1.0 - ty), (1, ty)] {
            for (dx, wx) in [(0, 1.0 - tx), (1, tx)] {
                let (px, py) = ((fx as i32 + dx).clamp(0, w - 1), (fy as i32 + dy).clamp(0, h - 1));
                let i = (py as usize * self.width as usize + px as usize) * 4;
                let a = self.rgba[i + 3] as f32 / 255.0 * wx * wy;
                for c in 0..3 {
                    acc[c] += self.rgba[i + c] as f32 / 255.0 * a;
                }
                acc[3] += a;
            }
        }
        let a = acc[3];
        if a > 0.0 {
            for c in acc.iter_mut().take(3) {
                *c /= a;
            }
        }
        acc
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
}

/// Identifies a track. Embedded tracks use the container stream index,
/// external subtitle files get their own id space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrackId {
    Stream(usize),
    External(usize),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub kind: TrackKind,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub default: bool,
    pub forced: bool,
    pub hearing_impaired: bool,
    // video
    pub width: i32,
    pub height: i32,
    pub fps: f64,
    pub is_cover_art: bool,
    // audio
    pub channels: i32,
    pub channel_layout: String,
    pub sample_rate: i32,
    /// Bits a sample as stored (16, 24), for lossless sound; 0 when the
    /// codec has none (AAC, MP3, Opus).
    #[serde(default)]
    pub audio_bits: i32,
    pub bitrate: i64,
    pub external_path: Option<PathBuf>,
}

impl Track {
    pub fn label(&self, n: usize) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(t) = &self.title {
            parts.push(t.clone());
        }
        if let Some(l) = &self.language {
            parts.push(language_name(l));
        }
        let mut s = if parts.is_empty() { format!("Track {n}") } else { parts.join(" – ") };
        let mut tags: Vec<String> = vec![self.codec.clone()];
        match self.kind {
            TrackKind::Audio if self.channels > 0 => tags.push(self.channel_layout.clone()),
            TrackKind::Video if self.width > 0 => tags.push(format!("{}×{}", self.width, self.height)),
            _ => {}
        }
        if self.forced {
            tags.push("forced".into());
        }
        if self.hearing_impaired {
            tags.push("SDH".into());
        }
        if self.external_path.is_some() {
            tags.push("external".into());
        }
        s.push_str(&format!("  [{}]", tags.join(", ")));
        s
    }
}

/// Expands common ISO 639 language codes.
pub fn language_name(code: &str) -> String {
    let name = match code.to_ascii_lowercase().as_str() {
        "en" | "eng" => "English",
        "fr" | "fre" | "fra" => "French",
        "de" | "ger" | "deu" => "German",
        "es" | "spa" => "Spanish",
        "it" | "ita" => "Italian",
        "pt" | "por" => "Portuguese",
        "ru" | "rus" => "Russian",
        "ja" | "jpn" => "Japanese",
        "zh" | "chi" | "zho" => "Chinese",
        "ko" | "kor" => "Korean",
        "nl" | "dut" | "nld" => "Dutch",
        "sv" | "swe" => "Swedish",
        "no" | "nor" | "nob" => "Norwegian",
        "da" | "dan" => "Danish",
        "fi" | "fin" => "Finnish",
        "pl" | "pol" => "Polish",
        "cs" | "cze" | "ces" => "Czech",
        "hu" | "hun" => "Hungarian",
        "tr" | "tur" => "Turkish",
        "el" | "gre" | "ell" => "Greek",
        "he" | "heb" => "Hebrew",
        "ar" | "ara" => "Arabic",
        "hi" | "hin" => "Hindi",
        "th" | "tha" => "Thai",
        "uk" | "ukr" => "Ukrainian",
        "ro" | "rum" | "ron" => "Romanian",
        "bg" | "bul" => "Bulgarian",
        "hr" | "hrv" => "Croatian",
        "sr" | "srp" => "Serbian",
        "vi" | "vie" => "Vietnamese",
        "id" | "ind" => "Indonesian",
        "und" => "Undetermined",
        _ => return code.to_string(),
    };
    name.to_string()
}

/// Does `lang` (a stream tag) match a user preference such as "en" / "eng"?
pub fn language_matches(lang: &str, pref: &str) -> bool {
    let (a, b) = (lang.trim().to_ascii_lowercase(), pref.trim().to_ascii_lowercase());
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || language_name(&a).eq_ignore_ascii_case(&language_name(&b))
}

/// The desktop's languages, most preferred first, as ISO 639-1 codes
/// ("en", "pt"): `LANGUAGE`/`LC_ALL`/`LC_MESSAGES`/`LANG` on Unix, the user's
/// display languages on Windows and macOS.
pub fn system_languages() -> Vec<String> {
    static LANGS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LANGS
        .get_or_init(|| {
            let mut v: Vec<String> = Vec::new();
            for loc in sys_locale::get_locales() {
                if let Some(l) = locale_language(&loc)
                    && !v.contains(&l)
                {
                    v.push(l);
                }
            }
            v
        })
        .clone()
}

/// "en-US", "pt_BR.UTF-8", "sr@latin" → "en", "pt", "sr". None for "C"/"POSIX".
fn locale_language(loc: &str) -> Option<String> {
    let l = loc.split(['-', '_', '.', '@']).next()?.trim().to_ascii_lowercase();
    (l.len() >= 2 && l.len() <= 3 && l.chars().all(|c| c.is_ascii_alphabetic()) && l != "c" && l != "posix")
        .then_some(l)
}

/// Chooses the subtitle track to show when subtitles are on.
///
/// `langs` is the preference order. The audio language doesn't matter: the
/// user turned subtitles on, so they get full subtitles even when the audio
/// is in the same language. Full subtitles come before forced-only ones,
/// plain before SDH, flagged default first; with nothing in a preferred
/// language, the best of the rest.
pub fn pick_subtitle(info: &MediaInfo, langs: &[String]) -> Option<TrackId> {
    let subs: Vec<&Track> = info.tracks_of(TrackKind::Subtitle).collect();
    let is_lang = |t: &Track, l: &str| t.language.as_deref().is_some_and(|tl| language_matches(tl, l));
    let rank = |t: &&Track| (t.forced, t.hearing_impaired, !t.default);
    langs
        .iter()
        .find_map(|l| subs.iter().copied().filter(|t| is_lang(t, l)).min_by_key(rank))
        .or_else(|| subs.iter().copied().min_by_key(rank))
        .map(|t| t.id)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Chapter {
    pub start: f64,
    pub end: f64,
    pub title: String,
}

/// Capture settings explicitly reported by camera metadata, not codec tags.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraMetadata {
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub capture_gamma: Option<String>,
    pub capture_gamut: Option<String>,
    #[serde(default)]
    pub coding_equations: Option<String>,
    #[serde(default)]
    pub capture_fps: Option<String>,
    #[serde(default)]
    pub codec: Option<String>,
    #[serde(default)]
    pub lens_model: Option<String>,
    /// The camera body's serial number (Sony's `Device serialNo`): tells
    /// cameras of one model apart, wherever their cards were copied.
    #[serde(default)]
    pub serial: Option<String>,
    /// The timecode at the clip's first frame, `HH:MM:SS:FF` (`;` before
    /// the frames when drop-frame), from Sony's `LtcChangeTable`: XDCAM
    /// clips have no timecode track in their MP4, and editors take it from
    /// here.
    #[serde(default)]
    pub timecode: Option<String>,
    #[serde(default)]
    pub embedded: bool,
    pub source: PathBuf,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MediaInfo {
    pub source_name: String,
    pub format_name: String,
    pub format_long_name: String,
    pub duration: f64,
    pub start_time: f64,
    pub bitrate: i64,
    pub seekable: bool,
    pub is_live: bool,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub metadata: Vec<(String, String)>,
    pub tracks: Vec<Track>,
    pub chapters: Vec<Chapter>,
    pub file_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<CameraMetadata>,
}

impl MediaInfo {
    pub fn tracks_of(&self, kind: TrackKind) -> impl Iterator<Item = &Track> {
        self.tracks.iter().filter(move |t| t.kind == kind)
    }
    pub fn has_video(&self) -> bool {
        self.tracks_of(TrackKind::Video).any(|t| !t.is_cover_art)
    }

    /// Sound alone (Ogg/Vorbis-style streams keep their tags on the stream):
    /// the first audio stream's title and artist are the media's, unless it
    /// has its own. A film's audio tracks name themselves only ("English
    /// 5.1"), not the film.
    pub(super) fn take_audio_tags(&mut self, title: Option<String>, artist: Option<String>) {
        if self.has_video() {
            return;
        }
        if self.title.is_none() && title.is_some() {
            // Not the track's name as well.
            for t in self.tracks.iter_mut().filter(|t| t.kind == TrackKind::Audio && t.title == title) {
                t.title = None;
            }
            self.title = title;
        }
        self.artist = self.artist.take().or(artist);
    }
}

#[derive(Clone, Debug, Default)]
pub struct VideoParams {
    pub width: i32,
    pub height: i32,
    pub display_aspect: f64,
    pub pix_fmt: String,
    pub hwdec: Option<String>,
    pub fps: f64,
    pub decoder: String,
    pub color: String,
    pub hdr: bool,
}

#[derive(Clone, Debug, Default)]
pub struct AudioParams {
    pub decoder: String,
    pub in_rate: i32,
    pub in_layout: String,
    pub in_format: String,
    pub out_rate: u32,
    pub out_channels: u16,
    pub device: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Idle,
    Loading,
    Playing,
    Paused,
    Ended,
    Error(String),
}

#[derive(Clone, Debug, Default)]
pub struct Selected {
    pub video: Option<TrackId>,
    pub audio: Option<TrackId>,
    pub subtitle: Option<TrackId>,
}

#[derive(Clone, Debug)]
pub struct PlaybackState {
    pub status: Status,
    pub source: Option<MediaSource>,
    pub media: Option<Arc<MediaInfo>>,
    pub selected: Selected,
    pub video: Option<VideoParams>,
    pub audio: Option<AudioParams>,
    pub buffering: bool,
    /// Seconds of media buffered ahead of the play position.
    pub cache_secs: f64,
    /// How far into the media (seconds, like the position) the demuxer has
    /// read: the whole duration once it reached the end. NaN when unknown.
    pub cache_end: f64,
    pub dropped_frames: u64,
    /// Pictures handed to the screen (with `dropped_frames`, the frames
    /// the media had: the frame rate meter's target).
    pub presented_frames: u64,
    pub decoded_frames: u64,
    pub seeking: bool,
    /// Where a DVD played with its menus is (`None` for anything else).
    pub dvd: Option<DvdState>,
}

/// The part of a DVD that is playing.
#[cfg_attr(not(has_dvdnav), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DvdDomain {
    /// The disc's opening program (warnings, logos).
    FirstPlay,
    /// A menu.
    Menu,
    /// A title (film, episode, extra).
    Title,
}

/// A DVD played with its menus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DvdState {
    pub domain: DvdDomain,
    /// Buttons on screen (menus; some titles have them too).
    pub buttons: u32,
    /// The highlighted button (1-based, 0 when none).
    pub button: u32,
    /// Current title and chapter (0 outside titles).
    pub title: u32,
    pub chapter: u32,
    pub titles: u32,
    pub angle: u32,
    pub angles: u32,
}

impl DvdState {
    /// Arrow keys, Enter and the mouse go to the disc's buttons.
    pub fn takes_input(&self) -> bool {
        self.buttons > 0
    }
}

/// The menus a DVD can have (not every disc has all of them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DvdMenu {
    /// The disc's main (title) menu.
    Title,
    /// The menu of the title playing (often the same as the main menu).
    Root,
    Subtitle,
    Audio,
    Angle,
    Chapter,
}

/// Remote-control input for a DVD played with its menus.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DvdCommand {
    Up,
    Down,
    Left,
    Right,
    Activate,
    /// Highlights the button under this point of the picture (in the
    /// video's own pixels, e.g. 0..720 × 0..480).
    Hover(f32, f32),
    /// Activates the button under this point.
    Click(f32, f32),
    Menu(DvdMenu),
    /// Back: from a menu, resume the title; otherwise the menu above.
    Back,
    PlayTitle(u32),
    Angle(u32),
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            status: Status::Idle,
            source: None,
            media: None,
            selected: Selected::default(),
            video: None,
            audio: None,
            buffering: false,
            cache_secs: 0.0,
            cache_end: f64::NAN,
            dropped_frames: 0,
            presented_frames: 0,
            decoded_frames: 0,
            seeking: false,
            dvd: None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum PlayerEvent {
    /// The file was opened and its tracks are known.
    Loaded,
    /// Playback reached the end of the file.
    EndOfFile,
    /// The item queued with `Player::set_next` took over without a gap.
    /// Its own `Loaded` (and any other events) follow.
    Advanced(MediaSource),
    /// Could not open or play the file.
    Error(String),
    /// A non-fatal problem worth telling the user about.
    Warning(String),
    /// A track changed (e.g. after a switch).
    TracksChanged,
    /// A cue arrived or ended while playback was paused.
    SubtitlesChanged,
    ScreenshotSaved(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HwDecode {
    /// Use hardware decoding for content software decoding may struggle with
    /// (above 1080p), falling back to software automatically.
    Auto,
    /// Always try hardware decoding first.
    Always,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Deinterlace {
    /// Deinterlace only frames flagged as interlaced.
    Auto,
    On,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelMode {
    /// Use the media's channel count if the device supports it, otherwise downmix.
    Auto,
    Stereo,
    Mono,
    Surround51,
    Surround71,
}

/// Filter for shrinking pictures to the window (and for the HDR tone-mapping
/// path, which only ever shrinks).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScaleQuality {
    /// Nearest neighbour: hard pixel edges.
    Nearest,
    /// Bilinear. Saved settings from before used the name "Fast".
    #[serde(alias = "Fast")]
    Linear,
    /// Bicubic.
    Good,
    /// Lanczos.
    Best,
}

/// How pictures smaller than the window are enlarged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Upscaler {
    /// The GPU's bilinear texture filtering when drawing (cheapest).
    #[default]
    Bilinear,
    /// Nearest neighbour on the CPU: hard pixel edges, for pixel art.
    Nearest,
    /// Bicubic, by swscale (or `scale_cuda` for pictures on the GPU) in the
    /// presenter: sharper than bilinear, and needs no libplacebo.
    Bicubic,
    /// libplacebo's EWA Lanczos (sharp), as in mpv's high-quality profile.
    EwaLanczos,
    /// FSRCNNX x2 16-0-4-1: neural luma doubler, good for live action.
    Fsrcnnx,
    /// FSRCNNX x2 8-0-4-1: lighter version of the above.
    FsrcnnxFast,
    /// ArtCNN C4F16: newer neural luma doubler, very sharp; anime and art.
    ArtCnn,
    /// ArtCNN C4F16 DS: the same, trained to also denoise and sharpen.
    ArtCnnDenoise,
    /// RAVU-Lite AR r4: light prescaler with anti-ringing.
    Ravu,
    /// AMD FidelityFX Super Resolution 1.0 (EASU + RCAS).
    Fsr,
    /// NVIDIA Image Scaling 1.0.3.
    Nis,
    /// The bundled Anime4K presets (see [`Anime4KMode`]).
    Anime4K,
    /// The user's own mpv-style `.glsl`/`.hook` shader.
    CustomShader,
}

impl Upscaler {
    /// Whether this runs on the GPU through FFmpeg's libplacebo filter.
    pub fn needs_libplacebo(self) -> bool {
        !matches!(self, Upscaler::Bilinear | Upscaler::Nearest | Upscaler::Bicubic)
    }

    /// The filter the presenter enlarges with for this upscaler, or `None`
    /// when it leaves that to the GPU's drawing (bilinear) or to libplacebo.
    pub fn presenter_filter(self) -> Option<ScaleQuality> {
        match self {
            Upscaler::Nearest => Some(ScaleQuality::Nearest),
            Upscaler::Bicubic => Some(ScaleQuality::Good),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Upscaler::Bilinear => "Bilinear (fastest)",
            Upscaler::Nearest => "Nearest neighbor (pixel art)",
            Upscaler::Bicubic => "Bicubic (sharper)",
            Upscaler::EwaLanczos => "EWA Lanczos (high quality)",
            Upscaler::Fsrcnnx => "FSRCNNX (live action)",
            Upscaler::FsrcnnxFast => "FSRCNNX fast",
            Upscaler::ArtCnn => "ArtCNN (anime, sharp)",
            Upscaler::ArtCnnDenoise => "ArtCNN denoise + sharpen",
            Upscaler::Ravu => "RAVU-Lite (light)",
            Upscaler::Fsr => "AMD FSR",
            Upscaler::Nis => "NVIDIA Image Scaling",
            Upscaler::Anime4K => "Anime4K",
            Upscaler::CustomShader => "Custom shader file",
        }
    }

    pub const ALL: [Upscaler; 13] = [
        Upscaler::Bilinear,
        Upscaler::Bicubic,
        Upscaler::Nearest,
        Upscaler::EwaLanczos,
        Upscaler::Fsrcnnx,
        Upscaler::FsrcnnxFast,
        Upscaler::ArtCnn,
        Upscaler::ArtCnnDenoise,
        Upscaler::Ravu,
        Upscaler::Fsr,
        Upscaler::Nis,
        Upscaler::Anime4K,
        Upscaler::CustomShader,
    ];
}

/// Anime4K's mpv presets. A suits blurry 1080p-like sources, B 720p with
/// aliasing or ringing, C 480p/SD; the doubled modes restore twice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Anime4KMode {
    #[default]
    A,
    B,
    C,
    AA,
    BB,
    CA,
}

impl Anime4KMode {
    pub const ALL: [Anime4KMode; 6] =
        [Anime4KMode::A, Anime4KMode::B, Anime4KMode::C, Anime4KMode::AA, Anime4KMode::BB, Anime4KMode::CA];

    pub fn name(self) -> &'static str {
        match self {
            Anime4KMode::A => "A",
            Anime4KMode::B => "B",
            Anime4KMode::C => "C",
            Anime4KMode::AA => "A+A",
            Anime4KMode::BB => "B+B",
            Anime4KMode::CA => "C+A",
        }
    }
}

/// Anime4K network size: HQ for desktop GPUs, Fast for laptops and iGPUs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Anime4KQuality {
    #[default]
    High,
    Fast,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rotation {
    None,
    R90,
    R180,
    R270,
}

/// Picture adjustments, all applied by libavfilter on the decode thread.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoAdjust {
    pub brightness: f32, // -1..1
    pub contrast: f32,   // 0..3, 1 = neutral
    pub saturation: f32, // 0..3, 1 = neutral
    pub gamma: f32,      // 0.1..4, 1 = neutral
    pub hue: f32,        // degrees
    /// White balance: warmer (+) or cooler (−), −100..100.
    pub temperature: f32,
    /// White balance: magenta (+) or green (−), −100..100.
    pub tint: f32,
    pub sharpen: f32, // 0..2
    pub denoise: bool,
    pub hflip: bool,
    pub vflip: bool,
    pub rotation: Rotation,
    pub grayscale: bool,
    pub negate: bool,
    /// Crop as fractions removed from each edge (left, top, right, bottom).
    pub crop: Option<[f32; 4]>,
}

impl Default for VideoAdjust {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            gamma: 1.0,
            hue: 0.0,
            temperature: 0.0,
            tint: 0.0,
            sharpen: 0.0,
            denoise: false,
            hflip: false,
            vflip: false,
            rotation: Rotation::None,
            grayscale: false,
            negate: false,
            crop: None,
        }
    }
}

/// The picture's color and enhancement (Effects & Filters › Picture),
/// set per file, folder, playlist… like the color transform
/// (`media_overrides`), or in general; the geometry (flips, rotation,
/// crop) stays with what plays (`VideoAdjust`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PictureAdjust {
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub gamma: f32,
    pub hue: f32,
    /// White balance (see `VideoAdjust::temperature`, `tint`).
    pub temperature: f32,
    pub tint: f32,
    pub sharpen: f32,
    pub denoise: bool,
    pub grayscale: bool,
    pub negate: bool,
}

impl Default for PictureAdjust {
    fn default() -> Self {
        let a = VideoAdjust::default();
        Self {
            brightness: a.brightness,
            contrast: a.contrast,
            saturation: a.saturation,
            gamma: a.gamma,
            hue: a.hue,
            temperature: a.temperature,
            tint: a.tint,
            sharpen: a.sharpen,
            denoise: a.denoise,
            grayscale: a.grayscale,
            negate: a.negate,
        }
    }
}

impl PictureAdjust {
    /// Nothing changed.
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }
}

impl VideoAdjust {
    /// These geometry settings with `p`'s color and enhancement.
    pub fn with_picture(&self, p: &PictureAdjust) -> Self {
        Self {
            brightness: p.brightness,
            contrast: p.contrast,
            saturation: p.saturation,
            gamma: p.gamma,
            hue: p.hue,
            temperature: p.temperature,
            tint: p.tint,
            sharpen: p.sharpen,
            denoise: p.denoise,
            grayscale: p.grayscale,
            negate: p.negate,
            ..self.clone()
        }
    }
}

pub const EQ_BANDS: [f32; 10] = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioFx {
    pub eq_enabled: bool,
    pub preamp_db: f32,
    pub eq_db: [f32; 10],
    pub normalize: bool,
    pub stereo_widen: bool,
    pub swap_channels: bool,
    pub karaoke: bool,
}

impl Default for AudioFx {
    fn default() -> Self {
        Self {
            eq_enabled: false,
            preamp_db: 0.0,
            eq_db: [0.0; 10],
            normalize: false,
            stereo_widen: false,
            swap_channels: false,
            karaoke: false,
        }
    }
}

/// Engine-level configuration (the user-facing settings that influence decoding).
#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub hwdec: HwDecode,
    /// The hardware decoding interface and GPU (`super::gpu::Gpu::id`)
    /// chosen; `None`: automatic.
    pub hw_api: Option<super::gpu::HwApi>,
    pub hw_gpu: Option<String>,
    pub thumbnail_decoding: super::gpu::ThumbnailDecoding,
    pub deinterlace: Deinterlace,
    pub channels: ChannelMode,
    pub audio_device: Option<String>,
    pub scale_quality: ScaleQuality,
    pub upscaler: Upscaler,
    pub anime4k_mode: Anime4KMode,
    pub anime4k_quality: Anime4KQuality,
    /// For [`Upscaler::CustomShader`].
    pub custom_shader: Option<std::path::PathBuf>,
    /// KrigBilateral chroma upscaling alongside a GPU upscaler.
    pub shader_chroma: bool,
    /// AMD CAS sharpening after a GPU upscaler.
    pub shader_sharpen: bool,
    pub tone_map_hdr: bool,
    pub audio_langs: Vec<String>,
    pub sub_langs: Vec<String>,
    /// Subtitles are on: each file starts with its best subtitle track.
    pub show_subs: bool,
    pub auto_load_subs: bool,
    pub sub_charset: Option<String>,
    pub network_cache_secs: f64,
    /// What shows through transparent pictures (an image sequence may have its own).
    pub backdrop: Backdrop,
    pub linear_view: LinearView,
    pub decoder_threads: u32,
    pub dvd_region: u32,
    pub user_agent: String,
    /// Optional cache of packet indexes for exact local video seeking.
    pub keyframe_cache_dir: Option<std::path::PathBuf>,
    /// Log footage to Rec.709 (`super::color`), and where NAVP's LUTs are kept.
    pub color_transform: super::color::ColorTransform,
    /// Exposure compensation (stops) for log footage (`color::resolve`).
    pub log_exposure: f32,
    pub lut_dir: std::path::PathBuf,
    /// A creative look after the transform (`color::with_style`).
    pub creative_style: super::color::Style,
    /// The picture's color and enhancement (a file's own, or the general).
    pub picture: PictureAdjust,
    /// How loud files play.
    pub leveling: super::loudness::Leveling,
    /// How far the limiter may press a normalized file's peaks (dB) to
    /// bring it to the target; past that it plays quieter.
    pub loudness_most_limiting: f32,
    /// The day's periods (`dynamics`), whether the clock picks one (else
    /// the first plays always), and one chosen by hand until a time.
    pub loudness_periods: Vec<super::dynamics::Period>,
    pub loudness_by_time: bool,
    /// Normalizing (and riding) at all: off, normalized files play as
    /// recorded.
    pub leveling_on: bool,
    /// How periods' ranges are kept to.
    pub dynamics_method: super::dynamics::Method,
    pub loudness_period_chosen: Option<(String, i64)>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            hwdec: HwDecode::Auto,
            hw_api: None,
            hw_gpu: None,
            thumbnail_decoding: Default::default(),
            deinterlace: Deinterlace::Auto,
            channels: ChannelMode::Auto,
            audio_device: None,
            scale_quality: ScaleQuality::Good,
            upscaler: Upscaler::Bilinear,
            anime4k_mode: Anime4KMode::A,
            anime4k_quality: Anime4KQuality::High,
            custom_shader: None,
            shader_chroma: false,
            shader_sharpen: false,
            tone_map_hdr: true,
            audio_langs: vec![],
            sub_langs: vec![],
            show_subs: false,
            auto_load_subs: true,
            sub_charset: None,
            network_cache_secs: 10.0,
            backdrop: Backdrop::Checkerboard,
            linear_view: LinearView::AgX,
            decoder_threads: 0,
            dvd_region: 0,
            user_agent: format!("NAVP/{}", env!("CARGO_PKG_VERSION")),
            keyframe_cache_dir: None,
            color_transform: Default::default(),
            log_exposure: 0.0,
            creative_style: Default::default(),
            picture: Default::default(),
            leveling: Default::default(),
            loudness_most_limiting: super::loudness::DEFAULT_MOST_LIMITING,
            loudness_periods: super::dynamics::default_periods(-14.0),
            loudness_by_time: true,
            leveling_on: true,
            dynamics_method: Default::default(),
            loudness_period_chosen: None,
            lut_dir: std::env::temp_dir().join("navp-luts"),
        }
    }
}

/// A decoded, color-converted picture ready for the screen. Pixels are BGRA,
/// tightly packed, with square pixels (aspect already applied).
pub struct PresentedFrame {
    /// The playback session that produced this frame.
    pub session_id: u64,
    /// Size of the picture itself.
    pub width: u32,
    pub height: u32,
    /// Border around the picture in `bgra`, repeating its edge pixels: the
    /// buffer is `width + 2*pad` × `height + 2*pad`. Draw the image `pad`
    /// pixels larger on each side, clipped to the picture.
    pub pad: u32,
    pub bgra: Vec<u8>,
    /// A color transform's preview for the screen to lay over this picture
    /// on the GPU (see `Player::preview_transform`); otherwise the screen
    /// takes the look in use (`Player::gpu_look`), or the presenter has
    /// laid it over already (`bgra`).
    pub look: Option<std::sync::Arc<super::color::LookTable>>,
    /// Where in the file the picture is, in seconds (as `Player::position`).
    pub position: f64,
    /// Set when the picture is transparent (straight alpha in `bgra`): what
    /// to draw beneath it.
    pub backdrop: Option<Backdrop>,
    /// The exact shape the picture is drawn at, width / height (see
    /// `present::picture_shape`): its size, rounded to whole pixels, misses
    /// it a little, differently at each size.
    pub shape: f64,
}

/// One displayed subtitle event.
#[derive(Clone, Debug)]
pub struct SubEvent {
    pub start: f64,
    pub end: f64,
    pub content: SubContent,
}

#[derive(Clone, Debug)]
pub enum SubContent {
    Text(String),
    Bitmap(Arc<Vec<SubBitmap>>),
}

#[derive(Debug)]
pub struct SubBitmap {
    pub id: u64,
    /// Placement relative to the subtitle canvas (normally the video frame).
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub canvas_w: u32,
    pub canvas_h: u32,
    /// BGRA pixels, premultiplication not applied.
    pub bgra: Vec<u8>,
}

/// What shows through a picture's transparent parts (PNGs with alpha,
/// videos with an alpha channel).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Backdrop {
    Black,
    White,
    /// The default: what video production and 3D renders expect.
    #[default]
    Checkerboard,
    /// `0xRRGGBB`.
    Color(u32),
}

impl Backdrop {
    /// As written in a sequence's file: `black`, `white`, `checkerboard`, `#rrggbb`.
    pub fn to_text(self) -> String {
        match self {
            Self::Black => "black".into(),
            Self::White => "white".into(),
            Self::Checkerboard => "checkerboard".into(),
            Self::Color(c) => format!("#{:06x}", c & 0xff_ffff),
        }
    }

    pub fn from_text(s: &str) -> Option<Self> {
        match s.trim() {
            "black" => Some(Self::Black),
            "white" => Some(Self::White),
            "checkerboard" => Some(Self::Checkerboard),
            s => parse_hex_color(s).map(Self::Color),
        }
    }
}

/// `#rrggbb` or `rrggbb` (also `#rgb`).
pub fn parse_hex_color(s: &str) -> Option<u32> {
    let h = s.trim().trim_start_matches('#');
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match h.len() {
        6 => u32::from_str_radix(h, 16).ok(),
        3 => {
            let v = u32::from_str_radix(h, 16).ok()?;
            let (r, g, b) = ((v >> 8) & 0xf, (v >> 4) & 0xf, v & 0xf);
            Some(((r * 17) << 16) | ((g * 17) << 8) | (b * 17))
        }
        _ => None,
    }
}

/// How pictures in linear light (EXR renders) are made displayable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum LinearView {
    /// Blender's default view transform: highlights roll off and lose
    /// saturation as on film, so renders look as Blender showed them.
    #[default]
    AgX,
    /// Plain sRGB encoding: anything over 1.0 clips.
    Standard,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(i: usize, kind: TrackKind, lang: &str) -> Track {
        Track {
            id: TrackId::Stream(i),
            kind,
            codec: String::new(),
            language: Some(lang.to_string()).filter(|l| !l.is_empty()),
            title: None,
            default: false,
            forced: false,
            hearing_impaired: false,
            width: 0,
            height: 0,
            fps: 0.0,
            is_cover_art: false,
            channels: 0,
            channel_layout: String::new(),
            sample_rate: 0,
            audio_bits: 0,
            bitrate: 0,
            external_path: None,
        }
    }

    fn media(tracks: Vec<Track>) -> MediaInfo {
        MediaInfo { tracks, ..Default::default() }
    }

    fn langs(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn subtitles_ignore_audio_language() {
        let mut signs = track(3, TrackKind::Subtitle, "eng");
        signs.forced = true;
        let mut sdh = track(4, TrackKind::Subtitle, "eng");
        sdh.hearing_impaired = true;
        let m = media(vec![
            track(0, TrackKind::Audio, "jpn"),
            track(1, TrackKind::Audio, "eng"),
            signs,
            sdh,
            track(5, TrackKind::Subtitle, "eng"),
            track(6, TrackKind::Subtitle, "ger"),
        ]);
        // Full English subtitles, not the signs or SDH track, whatever the audio.
        assert_eq!(pick_subtitle(&m, &langs(&["en"])), Some(TrackId::Stream(5)));
        // The first preferred language that has subtitles wins.
        assert_eq!(pick_subtitle(&m, &langs(&["fr", "de", "en"])), Some(TrackId::Stream(6)));
        // Forced-only in a preferred language beats nothing in it.
        let mut fr = track(7, TrackKind::Subtitle, "fre");
        fr.forced = true;
        let m = media(vec![fr, track(8, TrackKind::Subtitle, "spa")]);
        assert_eq!(pick_subtitle(&m, &langs(&["fr"])), Some(TrackId::Stream(7)));
    }

    #[test]
    fn subtitles_without_preferred_language() {
        // One untagged track: shown whatever the preferences.
        let m = media(vec![track(0, TrackKind::Audio, ""), track(1, TrackKind::Subtitle, "")]);
        assert_eq!(pick_subtitle(&m, &langs(&["en"])), Some(TrackId::Stream(1)));
        assert_eq!(pick_subtitle(&m, &[]), Some(TrackId::Stream(1)));
        // No preferred language: the default-flagged track.
        let mut fr = track(2, TrackKind::Subtitle, "fre");
        fr.default = true;
        let m = media(vec![track(1, TrackKind::Subtitle, "spa"), fr]);
        assert_eq!(pick_subtitle(&m, &langs(&["en"])), Some(TrackId::Stream(2)));
        assert_eq!(pick_subtitle(&media(vec![]), &[]), None);
    }

    #[test]
    fn locale_languages() {
        assert_eq!(locale_language("en-US").as_deref(), Some("en"));
        assert_eq!(locale_language("pt_BR.UTF-8").as_deref(), Some("pt"));
        assert_eq!(locale_language("sr@latin").as_deref(), Some("sr"));
        assert_eq!(locale_language("C"), None);
        assert_eq!(locale_language("POSIX"), None);
    }
}

#[cfg(test)]
mod overlay_tests {
    use super::*;

    #[test]
    fn an_overlay_lands_where_it_was_placed_at_any_size() {
        // A half-transparent white square over the picture's lower right quarter.
        let overlay = ShotOverlay {
            items: vec![OverlayItem {
                x: 0.5,
                y: 0.5,
                w: 0.5,
                h: 0.5,
                width: 2,
                height: 2,
                rgba: [255, 255, 255, 128].repeat(4),
            }],
        };
        for size in [4u32, 10] {
            let mut rgba = [0, 0, 0, 255].repeat((size * size) as usize);
            overlay.draw(&mut rgba, size, size);
            let at = |x: u32, y: u32| rgba[((y * size + x) * 4) as usize];
            assert_eq!(at(0, 0), 0, "outside");
            assert_eq!(at(size - 1, size - 1), 128, "inside");
            assert_eq!(rgba[((size * size - 1) * 4 + 3) as usize], 255, "still opaque");
        }
    }
}
