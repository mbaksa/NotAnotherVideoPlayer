//! User settings and small bits of persistent state (recent files, resume
//! positions), stored as JSON in the platform config directory.

use crate::engine::audio_alignment::{ClipColor, Colors, ExportOptions};
use crate::engine::thumbnails::FrameSampling;
use crate::engine::thumbnails::{ThumbnailFrequency, ThumbnailPolicy, ThumbnailResolution};
use crate::engine::{
    Anime4KMode, Anime4KQuality, AudioFx, ChannelMode, Deinterlace, EngineConfig, HwDecode, MediaSource, ScaleQuality,
    Upscaler,
};
use serde::{Deserialize, Serialize};

/// Platform-specific first choice for subtitles (not bundled).
#[cfg(target_os = "windows")]
pub const DEFAULT_SUB_FONT_FAMILY: &str = "Calibri";
#[cfg(target_os = "macos")]
pub const DEFAULT_SUB_FONT_FAMILY: &str = "Helvetica Neue";
#[cfg(target_os = "linux")]
pub const DEFAULT_SUB_FONT_FAMILY: &str = "Noto Sans";
#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
pub const DEFAULT_SUB_FONT_FAMILY: &str = "Open Sans";
pub const BUNDLED_SUB_FONT_FAMILY: &str = "Open Sans";
pub const DEFAULT_SUB_FONT_WEIGHT: u16 = 400;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeMode {
    System,
    Dark,
    Light,
}

/// Which stream of a surveillance camera plays (Reolink records each moment
/// twice: the main stream and a smaller copy).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamQuality {
    /// The main stream everywhere.
    #[default]
    High,
    /// The smaller copy for the other cameras of the grid, the main stream
    /// for the chosen one.
    Grid,
    /// The smaller copy everywhere.
    Low,
}

/// How large the small cameras are next to the one shown large: the most
/// of the picture's width and height they take together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmallGridSize {
    Small,
    Medium,
    #[default]
    Large,
}

impl SmallGridSize {
    pub fn share(self) -> f32 {
        match self {
            Self::Small => 0.25,
            Self::Medium => 0.35,
            Self::Large => 0.45,
        }
    }
}

/// The corner the small cameras sit in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GridCorner {
    #[default]
    BottomRight,
    BottomLeft,
    TopRight,
    TopLeft,
}

/// A sequence's camera grid as the user arranged it: `cols` × `rows`
/// cells along the rows, each with the name of the camera in it, or empty.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GridArrangement {
    pub cols: u8,
    pub rows: u8,
    pub cells: Vec<Option<String>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmallGrid {
    pub size: SmallGridSize,
    pub corner: GridCorner,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IconTheme {
    /// Use the desktop's icon theme where available (Linux), Papirus otherwise.
    System,
    Papirus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScrollAction {
    Volume,
    Seek,
    /// Zooms the picture around the pointer (`ui/picture_zoom.rs`).
    Zoom,
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubStyle {
    Outline,
    Box,
}

/// Reference edge for positioning text subtitles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubPosition {
    /// Prefer the lower letterbox bar, but respect the player area's bottom margin.
    #[default]
    Automatic,
    /// Keep the subtitle block above the bottom edge of the video picture.
    VideoPicture,
    /// Keep the subtitle block above the bottom edge of the player area.
    PlayerWindow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpenMode {
    /// Opening files replaces the playlist.
    Replace,
    /// Opening files appends to the playlist and plays the first one.
    Append,
}

/// Whether to open the saved item when entering a playlist.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaylistEntryPlayback {
    None,
    #[default]
    Paused,
    Playing,
}

impl PlaylistEntryPlayback {
    pub fn paused(self) -> Option<bool> {
        match self {
            Self::None => None,
            Self::Paused => Some(true),
            Self::Playing => Some(false),
        }
    }

    pub fn choices() -> Vec<(String, Self)> {
        vec![
            ("Do not open any media".into(), Self::None),
            ("Open last played item (paused)".into(), Self::Paused),
            ("Resume playback of last played item".into(), Self::Playing),
        ]
    }
}

/// What playback does while the progress bar is held down.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeekDragMode {
    /// Keep playing; the picture follows the bar as it is dragged.
    KeepPlaying,
    /// Pause while the bar is held and resume when it is released.
    Pause,
}

/// What opening media does while a NAVP window is already open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunningMode {
    /// Start another, independent window.
    NewWindow,
    /// Add to the open window's playlist and play it.
    PlayNow,
    /// Add to the open window's playlist without interrupting playback.
    Enqueue,
    /// Clear the open window's playlist and play it.
    Replace,
}

/// Visual representations of the cached video samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimelineVisualization {
    None,
    Filmstrip,
    BarcodeAverage,
    BarcodeCompressed,
    Luma,
    LumaRange,
    Saturation,
    DominantColors,
    VisualComplexity,
    FrameDifference,
    Waveform,
    FilmstripWaveform,
    Bitrate,
    /// The color of the shadows, midtones and highlights (split toning).
    ToneColors,
    /// How much warmer the highlights are than the shadows.
    OrangeTeal,
    /// The color the midtones lean to.
    ColorCast,
    /// The two colors a frame's colors differ most between, and how far.
    ColorContrast,
}

impl TimelineVisualization {
    pub fn uses_video(self) -> bool {
        !matches!(self, Self::None | Self::Waveform | Self::Bitrate)
    }

    pub fn uses_audio(self) -> bool {
        matches!(self, Self::Waveform | Self::FilmstripWaveform)
    }

    pub fn is_single_row_barcode(self) -> bool {
        matches!(
            self,
            Self::BarcodeAverage
                | Self::Luma
                | Self::Saturation
                | Self::VisualComplexity
                | Self::FrameDifference
                | Self::OrangeTeal
                | Self::ColorCast
        )
    }

    /// Whether it can show as bars: one value per frame (and color
    /// contrast, its two colors' distance).
    pub fn has_bars(self) -> bool {
        self.is_single_row_barcode() || self == Self::ColorContrast
    }

    pub fn available(self, video: bool, audio: bool) -> Self {
        match self {
            Self::FilmstripWaveform => match (video, audio) {
                (true, true) => self,
                (true, false) => Self::Filmstrip,
                (false, true) => Self::Waveform,
                _ => Self::None,
            },
            _ if self.uses_video() && !video || self.uses_audio() && !audio => Self::None,
            _ => self,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None (classic seekbar)",
            Self::Filmstrip => "Filmstrip",
            Self::BarcodeAverage => "Barcode – average color",
            Self::BarcodeCompressed => "Barcode – compressed frames",
            Self::Luma => "Average brightness",
            Self::LumaRange => "Brightness range",
            Self::Saturation => "Color saturation",
            Self::DominantColors => "Barcode – dominant colors",
            Self::VisualComplexity => "Visual complexity",
            Self::FrameDifference => "Frame difference",
            Self::Waveform => "Audio waveform",
            Self::FilmstripWaveform => "Filmstrip + waveform",
            Self::Bitrate => "Bitrate",
            Self::ToneColors => "Color by tone",
            Self::OrangeTeal => "Orange and teal",
            Self::ColorCast => "Color cast",
            Self::ColorContrast => "Color contrast",
        }
    }
}

/// How the music visualizer draws the sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MusicVisualizerStyle {
    /// Bars under the cover art.
    Bars,
    /// A ring of light around the cover art.
    #[default]
    Ring,
    /// A wide ring of fine threads, swelling on kicks.
    Ribbon,
    /// The last seconds' spectrum flowing by under the cover art.
    Spectrogram,
    /// Left and right as a glowing trace beside the cover art.
    Vectorscope,
}

/// Where the playlist's filter looks for items (F3 goes round them).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ItemSearchScope {
    /// The playlist playing.
    #[default]
    Playlist,
    /// Every playlist of the collection open.
    Collection,
    /// Every playlist of every collection.
    AllCollections,
}

impl ItemSearchScope {
    pub fn next(self) -> Self {
        match self {
            Self::Playlist => Self::Collection,
            Self::Collection => Self::AllCollections,
            Self::AllCollections => Self::Playlist,
        }
    }
}

/// How a sound file's cover art is shown while it plays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoverArtView {
    /// Not shown: the title alone (and the visualizer).
    Hide,
    /// In the middle, on black.
    Center,
    /// In the middle, over itself blurred and darkened filling the area.
    #[default]
    Blurred,
}

/// Pictures in a sequence timeline's camera lanes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LaneThumbnails {
    Off,
    /// One at the clip's start and one at its end.
    ClipEnds,
    /// One at each end of the part of the clip in view.
    VisibleEnds,
    /// Pictures all along the clip.
    #[default]
    Along,
    /// No pictures: each clip's sound envelope (to see what happened in
    /// the clips, e.g. after synchronizing).
    Waveform,
}

/// Whether the card over a sequence's timeline, under the pointer, shows
/// the picture there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HoverPicture {
    Show,
    /// Not while the timeline is dragged or glides on (kinetic scrolling).
    #[default]
    NotWhileScrolling,
    Hide,
}

/// When a sequence's timeline view goes after the playhead again, once
/// the user has moved it (it pages along as the playhead leaves it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimelineFollow {
    /// 4 s after the view was last moved.
    Soon,
    /// At the next jump (a click on the timeline, a marker, Home…).
    #[default]
    AfterJump,
    /// Never while playing: only a jump out of view brings the view there.
    OnlyJumps,
}

/// Whether a sequence grid's cameras are prepared at full resolution.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MulticamFullResolution {
    /// Every camera at its cell's size.
    Off,
    /// Only the camera that may be shown large (the chosen one, and the
    /// one under the pointer) at full resolution; the rest at their cells'.
    #[default]
    Adaptive,
    /// Every camera at full resolution.
    On,
}

/// Reads the multicam choice, also as the switch it was (true = On).
fn multicam_full_resolution<'de, D: serde::Deserializer<'de>>(d: D) -> Result<MulticamFullResolution, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Either {
        Switch(bool),
        Mode(MulticamFullResolution),
    }
    Ok(match Either::deserialize(d)? {
        Either::Switch(true) => MulticamFullResolution::On,
        Either::Switch(false) => MulticamFullResolution::Off,
        Either::Mode(mode) => mode,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimelineBitrateStyle {
    #[default]
    Barcode,
    Bars,
}

/// Independent automatic generation options for persistent source-frame barcodes.
/// Missing fields in older or partial settings remain disabled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarcodeImportRules {
    pub average_color: bool,
    pub compressed_frames: bool,
    pub dominant_colors: bool,
    pub average_brightness: bool,
    pub brightness_range: bool,
    pub saturation: bool,
    pub visual_complexity: bool,
    pub frame_difference: bool,
    pub tone_colors: bool,
    pub orange_teal: bool,
    pub color_cast: bool,
    pub color_contrast: bool,
}

impl BarcodeImportRules {
    pub const MODES: [TimelineVisualization; 12] = [
        TimelineVisualization::BarcodeAverage,
        TimelineVisualization::BarcodeCompressed,
        TimelineVisualization::DominantColors,
        TimelineVisualization::Luma,
        TimelineVisualization::LumaRange,
        TimelineVisualization::Saturation,
        TimelineVisualization::VisualComplexity,
        TimelineVisualization::FrameDifference,
        TimelineVisualization::ToneColors,
        TimelineVisualization::OrangeTeal,
        TimelineVisualization::ColorCast,
        TimelineVisualization::ColorContrast,
    ];

    pub fn enabled(self, mode: TimelineVisualization) -> bool {
        use TimelineVisualization as V;
        match mode {
            V::BarcodeAverage => self.average_color,
            V::BarcodeCompressed => self.compressed_frames,
            V::DominantColors => self.dominant_colors,
            V::Luma => self.average_brightness,
            V::LumaRange => self.brightness_range,
            V::Saturation => self.saturation,
            V::VisualComplexity => self.visual_complexity,
            V::FrameDifference => self.frame_difference,
            V::ToneColors => self.tone_colors,
            V::OrangeTeal => self.orange_teal,
            V::ColorCast => self.color_cast,
            V::ColorContrast => self.color_contrast,
            V::None | V::Filmstrip | V::Waveform | V::FilmstripWaveform | V::Bitrate => false,
        }
    }

    pub fn set_enabled(&mut self, mode: TimelineVisualization, enabled: bool) {
        use TimelineVisualization as V;
        match mode {
            V::BarcodeAverage => self.average_color = enabled,
            V::BarcodeCompressed => self.compressed_frames = enabled,
            V::DominantColors => self.dominant_colors = enabled,
            V::Luma => self.average_brightness = enabled,
            V::LumaRange => self.brightness_range = enabled,
            V::Saturation => self.saturation = enabled,
            V::VisualComplexity => self.visual_complexity = enabled,
            V::FrameDifference => self.frame_difference = enabled,
            V::ToneColors => self.tone_colors = enabled,
            V::OrangeTeal => self.orange_teal = enabled,
            V::ColorCast => self.color_cast = enabled,
            V::ColorContrast => self.color_contrast = enabled,
            V::None | V::Filmstrip | V::Waveform | V::FilmstripWaveform | V::Bitrate => {}
        }
    }

    pub fn enabled_modes(self) -> impl Iterator<Item = TimelineVisualization> {
        Self::MODES.into_iter().filter(move |&mode| self.enabled(mode))
    }
}

/// Number of requested source frames per video, independent of the filmstrip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceBarcodeSampling {
    Low,
    #[default]
    Standard,
    High,
    Ultra,
}

impl SourceBarcodeSampling {
    pub const ALL: [Self; 4] = [Self::Low, Self::Standard, Self::High, Self::Ultra];

    pub fn count(self) -> u32 {
        match self {
            Self::Low => 120,
            Self::Standard => 240,
            Self::High => 480,
            Self::Ultra => 960,
        }
    }
}

/// Output dimensions are independent of the number of decoded source frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceBarcodeWidth {
    Compact,
    #[default]
    Standard,
    Wide,
    Ultra,
}

impl SourceBarcodeWidth {
    pub const ALL: [Self; 4] = [Self::Compact, Self::Standard, Self::Wide, Self::Ultra];

    pub fn pixels(self) -> u32 {
        match self {
            Self::Compact => 960,
            Self::Standard => 1920,
            Self::Wide => 3840,
            Self::Ultra => 7680,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceBarcodeHeight {
    #[default]
    Standard,
    High,
    Ultra,
}

impl SourceBarcodeHeight {
    pub const ALL: [Self; 3] = [Self::Standard, Self::High, Self::Ultra];

    pub fn pixels(self) -> u32 {
        match self {
            Self::Standard => 32,
            Self::High => 64,
            Self::Ultra => 128,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceBarcodeRecipe {
    pub sampling: SourceBarcodeSampling,
    pub width: SourceBarcodeWidth,
    pub height: SourceBarcodeHeight,
}

impl SourceBarcodeRecipe {
    /// Scalar algorithms need only a single row; increasing the configured
    /// height must not invalidate their cache or create redundant pixels.
    pub fn dimensions(self, mode: TimelineVisualization) -> Option<(u32, u32)> {
        use TimelineVisualization as V;
        let height = match mode {
            V::BarcodeCompressed | V::DominantColors | V::LumaRange | V::ToneColors => self.height.pixels(),
            mode if mode.is_single_row_barcode() => 1,
            // Its two colors.
            V::ColorContrast => 2,
            _ => return None,
        };
        Some((self.width.pixels(), height))
    }
}

/// Optional independent recipes per algorithm; absent recipes use the common
/// defaults. These preferences do not enable automatic generation on their own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceBarcodeProfiles {
    pub default: SourceBarcodeRecipe,
    pub average_color: Option<SourceBarcodeRecipe>,
    pub compressed_frames: Option<SourceBarcodeRecipe>,
    pub dominant_colors: Option<SourceBarcodeRecipe>,
    pub average_brightness: Option<SourceBarcodeRecipe>,
    pub brightness_range: Option<SourceBarcodeRecipe>,
    pub saturation: Option<SourceBarcodeRecipe>,
    pub visual_complexity: Option<SourceBarcodeRecipe>,
    pub frame_difference: Option<SourceBarcodeRecipe>,
    pub tone_colors: Option<SourceBarcodeRecipe>,
    pub orange_teal: Option<SourceBarcodeRecipe>,
    pub color_cast: Option<SourceBarcodeRecipe>,
    pub color_contrast: Option<SourceBarcodeRecipe>,
    /// Shared frame-selection preference for filmstrips and source analysis.
    #[serde(rename = "include_non_keyframes", skip_serializing_if = "FrameSampling::is_fast")]
    pub frame_sampling: FrameSampling,
}

impl SourceBarcodeProfiles {
    pub fn override_for(self, mode: TimelineVisualization) -> Option<Option<SourceBarcodeRecipe>> {
        use TimelineVisualization as V;
        let recipe = match mode {
            V::BarcodeAverage => self.average_color,
            V::BarcodeCompressed => self.compressed_frames,
            V::DominantColors => self.dominant_colors,
            V::Luma => self.average_brightness,
            V::LumaRange => self.brightness_range,
            V::Saturation => self.saturation,
            V::VisualComplexity => self.visual_complexity,
            V::FrameDifference => self.frame_difference,
            V::ToneColors => self.tone_colors,
            V::OrangeTeal => self.orange_teal,
            V::ColorCast => self.color_cast,
            V::ColorContrast => self.color_contrast,
            _ => return None,
        };
        Some(recipe)
    }

    pub fn recipe_for(self, mode: TimelineVisualization) -> Option<SourceBarcodeRecipe> {
        Some(self.override_for(mode)?.unwrap_or(self.default))
    }

    pub fn set_override(&mut self, mode: TimelineVisualization, recipe: Option<SourceBarcodeRecipe>) {
        use TimelineVisualization as V;
        let slot = match mode {
            V::BarcodeAverage => &mut self.average_color,
            V::BarcodeCompressed => &mut self.compressed_frames,
            V::DominantColors => &mut self.dominant_colors,
            V::Luma => &mut self.average_brightness,
            V::LumaRange => &mut self.brightness_range,
            V::Saturation => &mut self.saturation,
            V::VisualComplexity => &mut self.visual_complexity,
            V::FrameDifference => &mut self.frame_difference,
            V::ToneColors => &mut self.tone_colors,
            V::OrangeTeal => &mut self.orange_teal,
            V::ColorCast => &mut self.color_cast,
            V::ColorContrast => &mut self.color_contrast,
            _ => return,
        };
        *slot = recipe;
    }

    pub fn edit_recipe(&mut self, mode: Option<TimelineVisualization>, edit: impl FnOnce(&mut SourceBarcodeRecipe)) {
        if let Some(mode) = mode {
            if let Some(mut recipe) = self.recipe_for(mode) {
                edit(&mut recipe);
                self.set_override(mode, Some(recipe));
            }
        } else {
            edit(&mut self.default);
        }
    }
}

/// Snapshot of import preferences. Existing automatic generation flags remain
/// the source of truth until the import pipeline is migrated to this model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportRules {
    pub representative_thumbnail: bool,
    pub filmstrip: bool,
    pub waveform_audio: bool,
    pub waveform_video: bool,
    pub audio_sync: bool,
    pub bitrate_video: bool,
    pub bitrate_audio: bool,
    pub barcodes: BarcodeImportRules,
}

impl ImportRules {
    pub fn waveform_for(self, has_video: bool) -> bool {
        if has_video { self.waveform_video } else { self.waveform_audio }
    }

    pub fn bitrate_streams(self, video: Option<usize>, audio: Option<usize>) -> impl Iterator<Item = usize> {
        [
            video.filter(|_| self.bitrate_video),
            audio.filter(|_| self.bitrate_audio && !self.audio_sync && !self.waveform_for(video.is_some())),
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaylistLabels {
    Title,
    FileName,
    Both,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CollectionPlaylistSort {
    #[default]
    Manual,
    Name,
    ItemCount,
    Duration,
}

impl CollectionPlaylistSort {
    pub const ALL: [Self; 4] = [Self::Manual, Self::Name, Self::ItemCount, Self::Duration];

    pub fn label(self) -> &'static str {
        match self {
            Self::Manual => "Manual order",
            Self::Name => "Name",
            Self::ItemCount => "Item count",
            Self::Duration => "Total duration",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaylistItemSort {
    #[default]
    Manual,
    Title,
    FileName,
    Duration,
}

impl PlaylistItemSort {
    pub const ALL: [Self; 4] = [Self::Manual, Self::Title, Self::FileName, Self::Duration];

    pub fn label(self) -> &'static str {
        match self {
            Self::Manual => "Manual order",
            Self::Title => "Title",
            Self::FileName => "File name",
            Self::Duration => "Duration",
        }
    }
}

/// How the playlist groups its items (`ui/playlist_groups.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PlaylistGroup {
    #[default]
    None,
    /// What synchronizing them would put on one track: a camera (and its
    /// gamma and gamut), or a sound recorder's folder.
    SyncTracks,
    Folder,
    RecordingDate,
    MediaType,
}

impl PlaylistGroup {
    pub const ALL: [Self; 5] = [Self::None, Self::SyncTracks, Self::Folder, Self::RecordingDate, Self::MediaType];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "No groups",
            Self::SyncTracks => "Sync tracks (camera)",
            Self::Folder => "Folder",
            Self::RecordingDate => "Recording date",
            Self::MediaType => "Media type",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaylistThumbnails {
    None,
    Hover,
    Inline,
    InlineSide,
    StaticInline,
}

impl PlaylistThumbnails {
    pub const ALL: [Self; 5] = [Self::None, Self::StaticInline, Self::Inline, Self::InlineSide, Self::Hover];
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::StaticInline => "Static",
            Self::Inline => "Inline preview",
            Self::InlineSide => "Static + side preview",
            Self::Hover => "Side preview on hover",
        }
    }
    pub fn inline(self) -> bool {
        matches!(self, Self::Inline | Self::InlineSide | Self::StaticInline)
    }
    pub fn scrubbing(self) -> bool {
        matches!(self, Self::Hover | Self::Inline | Self::InlineSide)
    }
    pub fn side(self) -> bool {
        matches!(self, Self::Hover | Self::InlineSide)
    }
    /// The rows' own pictures are read: shown in the rows, or beside them
    /// (side preview on hover, for an item without filmstrip pictures).
    pub fn reads_row_pictures(self) -> bool {
        self.inline() || self == Self::Hover
    }
}

/// A control the bottom bar can show. Play/Pause is always there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BarControl {
    Stop,
    Previous,
    Next,
    Time,
    Subtitles,
    AudioTrack,
    ColorTransform,
    Zoom,
    Speed,
    Repeat,
    Shuffle,
    Playlist,
    Settings,
    Fullscreen,
    Volume,
}

impl BarControl {
    /// Every control, in the bar's default order.
    pub const ALL: [BarControl; 15] = [
        Self::Stop,
        Self::Previous,
        Self::Next,
        Self::Time,
        Self::Subtitles,
        Self::AudioTrack,
        Self::ColorTransform,
        Self::Zoom,
        Self::Speed,
        Self::Repeat,
        Self::Shuffle,
        Self::Playlist,
        Self::Settings,
        Self::Fullscreen,
        Self::Volume,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Stop => "Stop",
            Self::Previous => "Previous",
            Self::Next => "Next",
            Self::Time => "Time",
            Self::Subtitles => "Subtitle track",
            Self::AudioTrack => "Audio track",
            Self::ColorTransform => "Color transform (LUT)",
            Self::Zoom => "Zoom (while zoomed in)",
            Self::Speed => "Playback speed",
            Self::Repeat => "Repeat",
            Self::Shuffle => "Shuffle",
            Self::Playlist => "Playlist",
            Self::Settings => "Preferences",
            Self::Fullscreen => "Fullscreen",
            Self::Volume => "Volume",
        }
    }

    /// Shown next to Play/Pause, left of the title (the rest go right of it).
    pub fn on_left(self) -> bool {
        matches!(self, Self::Stop | Self::Previous | Self::Next | Self::Time)
    }
}

/// Reads the bar's control list, skipping entries this version doesn't know
/// (so a settings file from a newer version doesn't reset every setting).
fn de_bar_controls<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<BarControl>, D::Error> {
    let raw = Vec::<serde_json::Value>::deserialize(d)?;
    let mut out: Vec<BarControl> = Vec::new();
    for c in raw.into_iter().filter_map(|v| serde_json::from_value(v).ok()) {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    Ok(out)
}

/// Display sizing is independent of the thumbnail generation/cache policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThumbnailDisplayMode {
    #[default]
    Fixed,
    Native,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThumbnailDisplaySize {
    Small,
    #[default]
    Medium,
    Large,
    ExtraLarge,
}

impl ThumbnailDisplaySize {
    pub fn dimensions(self) -> (f32, f32) {
        match self {
            Self::Small => (160.0, 90.0),
            Self::Medium => (240.0, 135.0),
            Self::Large => (320.0, 180.0),
            Self::ExtraLarge => (480.0, 270.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThumbnailDisplaySettings {
    pub mode: ThumbnailDisplayMode,
    pub size: ThumbnailDisplaySize,
    pub scale_percent: u32,
}

impl Default for ThumbnailDisplaySettings {
    fn default() -> Self {
        Self { mode: ThumbnailDisplayMode::Fixed, size: ThumbnailDisplaySize::Medium, scale_percent: 100 }
    }
}

impl ThumbnailDisplaySettings {
    pub fn scale_percent(self) -> u32 {
        self.scale_percent.clamp(50, 200)
    }

    /// Logical UI pixels, preserving the image aspect ratio. Fixed presets are
    /// bounding boxes; Native uses the actual cached image dimensions.
    /// Available space excludes any surrounding padding and labels.
    pub fn fitted_dimensions(self, image: (u32, u32), available: (f32, f32)) -> Option<(f32, f32)> {
        let (w, h) = (image.0 as f32, image.1 as f32);
        let (aw, ah) = available;
        if w == 0.0 || h == 0.0 || !aw.is_finite() || !ah.is_finite() || aw <= 0.0 || ah <= 0.0 {
            return None;
        }
        let base = match self.mode {
            ThumbnailDisplayMode::Fixed => {
                let (bw, bh) = self.size.dimensions();
                (bw / w).min(bh / h)
            }
            ThumbnailDisplayMode::Native => 1.0,
        };
        let factor = (base * self.scale_percent() as f32 / 100.0).min(aw / w).min(ah / h);
        Some((w * factor, h * factor))
    }
}

/// Which new things NAVP asks a name for (Preferences → Playback). With
/// Shift, the command does the other: asks when this says not to, and
/// names it itself when this says to ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskNames {
    pub marker: bool,
    /// A subclip of In–Out (its title).
    pub subclip: bool,
    /// A joined sequence (Join into a sequence).
    pub sequence: bool,
    /// Synchronized by audio.
    pub multicam_sync: bool,
    /// Arranged by the times in the file names (surveillance cameras,
    /// dashcams).
    pub multicam_time: bool,
}

impl Default for AskNames {
    fn default() -> Self {
        AskNames { marker: false, subclip: true, sequence: true, multicam_sync: true, multicam_time: true }
    }
}

/// The playlist a recent media was played in.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RecentPlace {
    pub collection: crate::playlist::collections::CollectionId,
    pub playlist: crate::playlist::collections::PlaylistId,
    pub item: crate::playlist::collections::PlaylistItemId,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    // Interface
    pub theme: ThemeMode,
    pub icon_theme: IconTheme,
    pub show_menubar: bool,
    pub osd_messages: bool,
    /// Whether the controls hide when the mouse is idle (off: they always
    /// show, in fullscreen too).
    pub controls_autohide: bool,
    pub controls_autohide_secs: f64,
    pub show_remaining_time: bool,
    /// The length under the time in the control bar.
    pub show_total_time: bool,
    /// The frame rate playing and the one due, beside the time.
    pub show_frame_rate: bool,
    /// No seek bar while a sequence's timeline shows (it has a playhead
    /// of its own).
    pub hide_seek_bar_with_timeline: bool,
    pub fit_window_to_video: bool,
    /// The window keeps the video's shape: resizing it by hand keeps the
    /// picture without black bars around it, and another file or a panel
    /// opened or closed resizes it to fit.
    pub window_follows_video: bool,
    /// Time to the frame: the control bar's time readout, the seek bar's
    /// hover times as `(hh:)mm:ss:ff [frame]`, and Jump to… taking them.
    pub precise_time: bool,
    pub single_click_pause: bool,
    pub drag_video_to_move_window: bool,
    pub double_click_fullscreen: bool,
    /// In fullscreen, the controls (and a sequence's timeline) take their
    /// own room when they show: the picture moves up and shrinks instead of
    /// being covered.
    pub fullscreen_controls_beside: bool,
    /// Sync sequences' own autohide and controls beside the picture, and
    /// surveillance sequences' (wall clock): unset, the videos' above.
    pub sequence_controls_autohide: Option<bool>,
    pub sequence_controls_beside: Option<bool>,
    pub surveillance_controls_autohide: Option<bool>,
    pub surveillance_controls_beside: Option<bool>,
    /// In fullscreen, the picture under the controls is blurred, as frosted
    /// glass: the controls read better over a busy picture.
    pub fullscreen_glass: bool,
    /// How much the glass is darkened, 0 to `glass::DARKEN_MOST`.
    pub fullscreen_glass_darken: f32,
    /// While only sound plays, a picture of it (its spectrum) over the
    /// cover art, rather than an empty screen.
    pub music_visualizer: bool,
    /// How the music visualizer draws the sound.
    pub music_visualizer_style: MusicVisualizerStyle,
    /// How a sound file's cover art is shown while it plays.
    pub cover_art_view: CoverArtView,
    /// A sound file's title under its cover art (both the file's own and
    /// the user's); without a cover the title is always in the middle.
    pub cover_art_title: bool,
    /// The wheel over a video with sound (and over sound alone).
    pub scroll_action: ScrollAction,
    /// The wheel over a video without sound (animations, pictures).
    pub scroll_action_silent: ScrollAction,
    /// The wheel over a multicam sequence (surveillance cameras too).
    pub scroll_action_multicam: ScrollAction,
    /// A sequence's cameras zoomed together: the same zoom and place in
    /// the picture (`ui/picture_zoom.rs`).
    pub link_camera_zoom: bool,
    pub show_playlist: bool,
    /// The playlist (and the collection panel) in a window of its own.
    pub playlist_in_window: bool,
    /// That window's size.
    pub playlist_window_size: Option<(f32, f32)>,
    /// View › Control Bar in Its Own Window.
    pub controls_in_window: bool,
    /// That window's size.
    pub controls_window_size: Option<(f32, f32)>,
    /// The scopes' window (View › Scopes) is open, which scopes it shows,
    /// and its size.
    pub scopes_open: bool,
    pub scopes_shown: Vec<crate::ui::ScopeKind>,
    pub scopes_window_size: Option<(f32, f32)>,
    /// Its height set by the user: no longer fitted to the bar's.
    pub controls_window_sized: bool,
    pub playlist_width: f32,
    pub collection_panel_width: f32,
    pub collection_panel_replace: bool,
    pub collection_close_on_activate: bool,
    /// The same two with the playlist in its own window, where the panel
    /// has the window to itself and nothing is covered.
    pub collection_panel_replace_detached: bool,
    pub collection_close_on_activate_detached: bool,
    /// The collection panel is open beside the playlist in its own window.
    pub collection_open_detached: bool,
    pub collection_activate_on_single_click: bool,
    pub trash_retention_days: u32,
    pub collection_panel_thumbnails: PlaylistThumbnails,
    /// The collection panel's playlists one line of text high (name, then
    /// the count and length dimmed at the right), no thumbnails.
    pub collection_compact_rows: bool,
    /// The picture beside a playlist (collection panel) or an item (the
    /// playlist) under the pointer, by the side thumbnail modes.
    pub collection_hover_picture: HoverPicture,
    /// Stereo level meter beside the control bar's time.
    pub show_level_meter: bool,
    /// The playlist's filter searches every playlist's items.
    pub playlist_filter_scope: ItemSearchScope,
    /// The playlists' filter looks in every collection (else this one).
    pub collection_filter_all: bool,
    /// Results from every playlist as titles alone (else as the
    /// playlist's rows: thumbnail, duration, scrubbing).
    pub playlist_filter_compact: bool,
    pub playlist_hover_picture: HoverPicture,
    pub collection_order_locked: bool,
    /// Playlists whose sub-playlists are folded away in the collection panel.
    pub collection_collapsed: Vec<String>,
    pub collection_playlist_sort: CollectionPlaylistSort,
    pub collection_sort_descending: bool,
    pub playlist_autohide: bool,
    /// Independent fullscreen preferences; None preserves legacy settings.
    pub playlist_fullscreen_autohide: Option<bool>,
    pub show_playlist_fullscreen: Option<bool>,
    /// Legacy fullscreen visibility preference, used when no explicit value exists.
    pub hide_playlist_in_fullscreen: bool,
    /// Keyboard shortcuts changed from the defaults: command id (see
    /// `ui::keymap::COMMANDS`) to its keystrokes. An empty list unbinds it.
    pub key_bindings: BTreeMap<String, Vec<String>>,
    /// Controls shown in the bottom bar, in order.
    #[serde(deserialize_with = "de_bar_controls")]
    pub bar_controls: Vec<BarControl>,
    // Playback
    pub resume_playback: bool,
    pub auto_play_next: bool,
    /// After a playlist's own items, play on into its sub-playlists. Each
    /// playlist may choose otherwise; sub-playlists follow their parent.
    pub play_sub_playlists: bool,
    /// Searches beyond the playlist itself leave out files a camera or
    /// recorder numbered (C0001.MP4, DSC01234.JPG, RecM01_20260705…):
    /// seldom looked for by name, and many.
    pub wider_search_skips_camera_files: bool,
    /// Leave out the collection panel's subfolders of linked folders that
    /// have no media (nor anything below them with media).
    pub hide_empty_folders: bool,
    /// Files you open start paused (moving on to the next item never does).
    pub start_paused: bool,
    /// The playback speed carries on to the next file; off, another file
    /// starts at 1× (a loop of the same one keeps it).
    pub keep_speed_between_files: bool,
    /// Sequences (.otio) skip the time between recordings.
    pub sequence_skip_gaps: bool,
    /// Kinds of event (`Marker::kind`: a surveillance camera's Person,
    /// Vehicle, …, or "Red markers") not shown on sequences' timelines, nor
    /// stepped to: the timeline's legend toggles them.
    pub hidden_event_kinds: Vec<String>,
    /// Kinds of event in the order the legend shows them, dragged there: one
    /// earlier is drawn over those after it where they overlap.
    pub event_order: Vec<String>,
    /// Whether the card over a sequence's timeline shows the picture under
    /// the pointer.
    pub sequence_hover_picture: HoverPicture,
    /// When the timeline view goes after the playhead again.
    pub sequence_follow: TimelineFollow,
    /// Export Video's last choices: format, picture height, folder.
    pub export_codec: Option<crate::engine::export::VideoCodec>,
    pub export_encoder: Option<String>,
    pub export_container: Option<crate::engine::export::Container>,
    pub export_audio: Option<crate::engine::export::AudioCodec>,
    pub export_alpha: bool,
    pub export_backdrop: crate::engine::Backdrop,
    pub export_matte: bool,
    /// Export Video: the GPU upscaler for pictures enlarged (None: Lanczos).
    pub export_upscaler: Option<crate::engine::Upscaler>,
    /// Edit › Show Keyframes: the playing file's keyframes marked on the
    /// filmstrip (or the seek bar without one).
    pub show_keyframes: bool,
    /// Edit › Limit In and Out to Keyframes: I and O land on the nearest.
    pub limit_in_out_to_keyframes: bool,
    pub export_ten_bit: bool,
    pub export_quality: crate::engine::export::Quality,
    pub export_height: u32,
    pub export_dir: Option<PathBuf>,
    /// Sequences play the sound of the reference recording whatever camera
    /// is on screen; off, the sound follows the picture.
    pub sequence_audio_from_reference: bool,
    /// Sequences show every camera at once.
    pub sequence_grid: bool,
    /// In that grid, the chosen camera large and the others small.
    pub sequence_grid_focus: bool,
    /// In that grid, only the cameras recording at the moment (the grid
    /// changes as they start and stop).
    pub sequence_grid_recording_only: bool,
    /// A surveillance camera's file plays as a sequence of its own (its
    /// clock, the time of day, its detections); off, as any video.
    pub surveillance_as_sequence: bool,
    /// After a jump in a sequence, everything waits until every camera
    /// shows its picture there; off, the cameras that can start at once do,
    /// and slower ones join as they catch up.
    pub sequence_wait_on_jump: bool,
    /// The Preferences dialog's height (its bottom edge is dragged).
    pub preferences_height: f32,
    /// Generating for a playlist does the playlists in it too.
    pub generate_in_sub_playlists: bool,
    /// The Background Tasks window's size (dragged at its corner).
    pub background_tasks_size: (f32, f32),
    /// Pictures in a sequence timeline's camera lanes.
    pub sequence_lane_thumbnails: LaneThumbnails,
    /// Each clip's sound envelope in a sequence timeline's lanes, with or
    /// without pictures (beneath them; below them when all along).
    pub sequence_lane_waveform: bool,
    /// Waveforms show only the sound's upper half, from the bottom up, at
    /// the full height (as Resolve can): quieter passages read better.
    pub half_waveform: bool,
    /// "Only cameras recording" as last chosen for each sequence (by key).
    pub sequence_grid_recording_only_in: HashMap<String, bool>,
    /// Camera grids the user arranged: by sequence (key), then by location
    /// shown ("" for every location).
    pub sequence_grids: HashMap<String, HashMap<String, GridArrangement>>,
    /// Tracks the user put in another order: by sequence (key), track names
    /// in their order (each location's kept together).
    pub sequence_track_order: HashMap<String, Vec<String>>,
    /// Tracks opened into their sound's channels: by sequence (key), the
    /// tracks' names.
    pub sequence_opened_tracks: HashMap<String, Vec<String>>,
    /// Channels marked "Microphone channel" (the stage's microphones through
    /// the desk, clean): by sequence (key), the track's name and the channel.
    pub sequence_microphones: HashMap<String, Vec<(String, crate::sequence::AudioChannel)>>,
    /// Surveillance sequences (by key) that are only the last this many
    /// seconds up to their last recording.
    pub surveillance_windows: HashMap<String, f64>,
    /// The timeline only from the first recording to the last (not whole
    /// days): for sequences synchronized by sound, and for surveillance
    /// cameras' sequences.
    pub sequence_content_only: bool,
    pub surveillance_content_only: bool,
    /// Under each camera's name in a sequence's pictures, what its file
    /// playing is: video codec, size, rate, bit depth and chroma, gamma and
    /// color space, bitrate, and its sound's (`probe::cached_details`). For
    /// sequences synchronized by sound, and surveillance cameras' sequences.
    pub sequence_track_info: bool,
    pub surveillance_track_info: bool,
    /// Video › Extended Info: the same over a file playing.
    pub video_track_info: bool,
    /// Pictures of a video played alone wait in the queue prepared for the
    /// whole screen (or as decoded, if smaller), not for the window, and are
    /// fitted to it only as they are shown: sharp at once when the window is
    /// maximized or made fullscreen, for a little more work.
    pub full_resolution_single: bool,
    /// The same for a sequence grid's cameras (not their cells' size): one
    /// made large or fullscreen is sharp at once. Adaptive prepares only the
    /// one that may be made large so; On every camera (much more work).
    #[serde(alias = "sequence_full_size", alias = "decode_full_size", deserialize_with = "multicam_full_resolution")]
    pub full_resolution_multicam: MulticamFullResolution,
    /// Which stream of a surveillance camera plays, where it has two.
    pub stream_quality: StreamQuality,
    /// Adaptive quality (AQ): grids of this many cells or more play the
    /// smaller stream (every camera alike); smaller grids, and one camera
    /// alone, the main one.
    pub adaptive_low_cells: u32,
    /// The audience track's fades, and the shortest applause on it (seconds).
    pub applause_fade: f64,
    /// Log footage to Rec.709 for everything (files, folders, cameras,
    /// sequences and playlists can set their own: `crate::media_overrides`).
    pub color_transform: crate::engine::color::ColorTransform,
    /// Exposure compensation for log footage, in stops (Sony recommends
    /// shooting S-Log3 +1.7 EV over; −1.7 brings it back). Levels can set
    /// their own, like the transform.
    pub log_exposure: f32,
    /// A creative look (a .cube LUT for Rec.709 pictures) after the color
    /// transform, for everything; levels can set their own.
    pub creative_style: crate::engine::color::Style,
    /// The picture's color and enhancement for everything (Effects &
    /// Filters › Picture, Global); levels can set their own.
    pub picture_adjust: crate::engine::PictureAdjust,
    /// How loud files play (Global; levels can set their own): normalized
    /// to `loudness_target` (LUFS) by default.
    pub leveling: crate::engine::loudness::Leveling,
    pub loudness_target: f32,
    /// How far the limiter may press a normalized file's peaks (dB, 0–12).
    pub loudness_most_limiting: f32,
    /// The day's periods with their loudness and range (empty: the
    /// default three, the day at `loudness_target`).
    pub loudness_periods: Vec<crate::engine::dynamics::Period>,
    /// Whether the clock picks the period (else the first always).
    pub loudness_by_time: bool,
    /// Normalizing loudness at all (Audio › Normalize Loudness).
    pub normalize_loudness: bool,
    /// How periods' ranges are kept to (Preferences › Audio).
    pub dynamics_method: crate::engine::dynamics::Method,
    /// A period chosen by hand (Audio menu) and until when (seconds since
    /// 1970: the next period's start).
    pub loudness_period_chosen: Option<(String, i64)>,
    /// The strip above the seek bar showing how a file plays normalized:
    /// its loudness over time against the target, and the limiter's work.
    pub show_normalization_strip: bool,
    /// The strips' heights above the seek track (logical px; adjusted by
    /// hand, `strip_heights`).
    pub keyframe_strip_height: f32,
    pub normalization_strip_height: f32,
    /// The level meter's strip showing the limiter pressing now.
    pub show_limiter_meter: bool,
    /// The folder whose LUTs the looks window showed (before it kept
    /// several): moved into `creative_lut_folders` when the window opens.
    pub creative_lut_folder: Option<std::path::PathBuf>,
    /// The folders of LUTs the looks window shows, each with a name of its
    /// own if given.
    pub creative_lut_folders: Vec<LutFolder>,
    /// The looks window's section open ("internal", "folder:<path>",
    /// "other"; "" none); unset: the one with the look in use.
    pub creative_looks_open: Option<String>,
    /// The Resolve script puts the color transform on the first node, or
    /// on the last one (after the grade, where it belongs).
    pub resolve_transform_last_node: bool,
    /// The Resolve script sets each log clip's Input Color Space (Resolve's
    /// own color management) instead of putting NAVP's LUT on a node.
    pub resolve_color_managed: bool,
    pub applause_min: f64,
    /// How much earlier than the key a cut recorded live goes (reaction time).
    pub program_cut_delay: f64,
    /// What NAVP asks a name for when it makes it (Shift with the command
    /// does the other).
    pub ask_names: AskNames,
    /// The small cameras' size and corner in a window, and in fullscreen.
    pub sequence_small_grid: SmallGrid,
    pub sequence_small_grid_fullscreen: SmallGrid,
    pub playlist_entry_playback: PlaylistEntryPlayback,
    pub startup_playlist_playback: PlaylistEntryPlayback,
    pub open_mode: OpenMode,
    pub when_running: RunningMode,
    /// Closing the window leaves NAVP running with a system tray icon,
    /// so media opened later plays without a cold start.
    pub keep_in_tray: bool,
    /// "Play in the background": closing the window while a file is open
    /// hides it to the tray and playback goes on; the tray icon's menu has
    /// playback controls.
    pub tray_playback: bool,
    pub start_fullscreen: bool,
    pub seek_step: f64,
    pub seek_step_large: f64,
    pub volume_step: f64,
    pub max_volume: u32,
    pub exact_seeks: bool,
    pub seek_drag: SeekDragMode,
    pub screenshot_dir: Option<PathBuf>,
    /// What a screenshot holds (see `ScreenshotKind`).
    pub screenshot_kind: crate::engine::ScreenshotKind,
    /// The subtitles on screen are drawn into screenshots (not into
    /// unprocessed ones).
    pub screenshot_subtitles: bool,
    /// Numbered pictures added to a playlist become one image sequence
    /// (`image_sequence`) when at least `image_sequence_min_frames` of them
    /// run without a gap, played at `image_sequence_fps` until set apart.
    pub image_sequences: bool,
    pub image_sequence_fps: f64,
    pub image_sequence_min_frames: u32,
    /// Megabytes of an image sequence's decoded pictures kept in memory
    /// (`engine::picture_cache`); 0 keeps none.
    pub image_sequence_memory_mb: u32,
    /// What shows through transparent pictures; `Color` takes `backdrop_color`.
    pub backdrop: crate::engine::Backdrop,
    /// The color chosen for a colored backdrop (`0xRRGGBB`).
    pub backdrop_color: u32,
    /// How images in linear light (EXR) are shown.
    pub linear_view: crate::engine::LinearView,
    pub timeline_thumbnails: bool,
    pub timeline_waveform: bool,
    pub waveform_auto_audio: bool,
    pub waveform_auto_video: bool,
    pub audio_sync_import: bool,
    /// Multicam & Sync: write a .txt report next to an exported synchronized timeline.
    pub sync_report: bool,
    /// A camera's recordings in another gamma or gamut (S-Log3, S-Cinetone)
    /// on tracks of their own when synchronizing (and in the playlist's
    /// sync groups); off, each camera's on one track, in order.
    pub sync_tracks_by_look: bool,
    /// Multicam & Sync: keep NAVP's script, which imports an exported timeline and colors
    /// its clips, in Resolve's Workspace › Scripts › Edit › Not Another Video Player menu.
    pub sync_resolve_menu: bool,
    /// Multicam & Sync: begin clip names with "*" (approximate) or "x" (not synchronized).
    pub sync_mark_names: bool,
    pub sync_color_synced: Option<ClipColor>,
    pub sync_color_approximate: Option<ClipColor>,
    pub sync_color_unmatched: Option<ClipColor>,
    pub sync_color_clock_anchor: Option<ClipColor>,
    pub sync_color_via_clock: Option<ClipColor>,
    pub bitrate_import_video: bool,
    pub bitrate_import_audio: bool,
    pub waveform_playback_audio: Option<bool>,
    pub waveform_playback_video: Option<bool>,
    pub filmstrip_auto_video: bool,
    pub filmstrip_auto_playback: bool,
    pub playlist_thumbnail_auto_video: bool,
    pub barcode_import_rules: BarcodeImportRules,
    pub source_barcode_profiles: SourceBarcodeProfiles,
    pub timeline_hover_playhead: bool,
    pub timeline_filmstrip: bool, // legacy setting, used when the new modes are unset
    pub timeline_windowed_visualization: Option<TimelineVisualization>,
    pub timeline_fullscreen_visualization: Option<TimelineVisualization>,
    pub timeline_barcode_bars: bool,
    pub timeline_bitrate_style: TimelineBitrateStyle,
    pub timeline_bitrate_audio_overlay: bool,
    pub bitrate_auto_playback: bool,
    pub timeline_fullscreen_hover: Option<bool>,
    pub timeline_opacity: u32,
    pub timeline_fullscreen_opacity: Option<u32>,
    pub timeline_fullscreen_height: Option<u32>,
    pub playlist_order_locked: bool,
    pub playlist_item_sort: PlaylistItemSort,
    pub playlist_sort_descending: bool,
    pub playlist_group: PlaylistGroup,
    /// Folded groups, as `ui/playlist_groups.rs` keys them.
    pub playlist_groups_folded: Vec<String>,
    pub playlist_thumbnails: PlaylistThumbnails,
    pub playlist_scrub_bitrate: bool,
    /// The hover card's lines on the item's video and sound streams.
    pub playlist_hover_stream_info: bool,
    pub playlist_compact_prefer_title: bool,
    pub playlist_inline_labels: PlaylistLabels,
    pub playlist_thumbnail_times: HashMap<String, f64>,
    pub chapter_thumbnails: bool,
    pub timeline_adaptive: bool,
    pub timeline_filmstrip_height: u32,
    /// A sequence timeline's lane (camera row) height, set with the handle
    /// above the controls.
    pub sequence_lane_height: u32,
    /// The width of a sequence's track names, dragged at their right edge.
    pub sequence_label_width: f32,
    /// The same for sequences of surveillance cameras (by the time of day):
    /// each kind keeps its own.
    pub surveillance_lane_height: u32,
    pub timeline_filmstrip_min_height: u32,
    pub timeline_hover: bool,
    pub thumbnail_cache_dir: Option<PathBuf>,
    pub thumbnail_cache_days: u32,
    /// Audio synchronization data unused this many days is removed (0:
    /// never). It is rarely needed again once the files are in sync.
    pub sync_cache_days: u32,
    pub thumbnail_cache_mb: u32,
    /// Surveillance cameras' folders: the cache of a recording the camera
    /// (or the share) deleted is kept this many days after NAVP first saw
    /// it missing (a rolling cache; `engine::rolling_cache`).
    pub surveillance_deleted_cache_days: u32,
    /// How often a surveillance cameras' folder is read for new
    /// recordings, in seconds; 0: every 5 s, every 30 s on a network share.
    pub camera_folder_refresh_secs: u32,
    /// Their recordings still there follow rules of their own
    /// (`surveillance_cache_days`/`_mb`) rather than the general ones.
    pub surveillance_cache_own: bool,
    pub surveillance_cache_days: u32,
    pub surveillance_cache_mb: u32,
    pub thumbnail_decoded_ram_mb: u32,
    pub thumbnail_frequency: ThumbnailFrequency,
    pub thumbnail_resolution: ThumbnailResolution,
    pub timeline_hover_display: ThumbnailDisplaySettings,
    pub timeline_fullscreen_hover_display: Option<ThumbnailDisplaySettings>,
    pub playlist_side_display: ThumbnailDisplaySettings,
    #[serde(skip)]
    pub(crate) collection_thumbnail_overrides: crate::playlist::collections::thumbnail_quality::ThumbnailOverrides,
    #[serde(skip)]
    pub(crate) playlist_thumbnail_overrides: crate::playlist::collections::thumbnail_quality::ThumbnailOverrides,
    // Video
    pub hwdec: HwDecode,
    /// The hardware decoding interface and GPU; `None`: automatic.
    pub hw_api: Option<crate::engine::gpu::HwApi>,
    pub hw_gpu: Option<String>,
    /// Where thumbnails decode: like playback, in software, or on a GPU.
    pub thumbnail_decoding: crate::engine::gpu::ThumbnailDecoding,
    pub deinterlace: Deinterlace,
    pub scale_quality: ScaleQuality,
    pub upscaler: Upscaler,
    pub anime4k_mode: Anime4KMode,
    pub anime4k_quality: Anime4KQuality,
    pub custom_shader: Option<PathBuf>,
    pub shader_chroma: bool,
    pub shader_sharpen: bool,
    pub tone_map_hdr: bool,
    // Audio
    pub audio_device: Option<String>,
    pub channels: ChannelMode,
    pub audio_langs: String,
    pub audio_fx: AudioFx,
    // Subtitles
    pub sub_langs: String,
    /// Subtitles are on. Only the user changes it (the subtitle button, V,
    /// the track menus, Preferences), and it carries over to later files and launches.
    #[serde(alias = "subs_enabled_by_default")]
    pub show_subtitles: bool,
    pub auto_load_subs: bool,
    pub sub_scale: f32,
    pub sub_margin: f32,
    pub sub_position: SubPosition,
    pub sub_style: SubStyle,
    /// Font family used by text subtitles.
    pub sub_font_family: String,
    /// Font weight (100..=900, 400 = Regular).
    pub sub_font_weight: u16,
    pub sub_charset: String,
    // Network & discs
    pub network_cache_secs: f64,
    pub web_remote_port: u16,
    pub web_remote_url: String,
    pub web_remote_autostart: bool,
    pub web_remote_key: String,
    pub dvd_region: u32,
    pub dvd_device: Option<String>,
    // Advanced
    pub decoder_threads: u32,
    // Remembered state
    pub volume: f64,
    pub muted: bool,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub window_size: Option<(f32, f32)>,
    /// The window manager's session for NAVP's windows (Wayland's
    /// xdg-session-management): it puts them back where they were.
    pub window_session: Option<String>,
    /// Where NAVP's windows were ("player", "playlist", "controls": their
    /// top-left corners), where no compositor puts them back (not Wayland).
    pub window_places: std::collections::BTreeMap<String, (f32, f32)>,
    pub recent: Vec<MediaSource>,
    /// Where each recent media was played (by `MediaSource::key`): opened
    /// from Recent, it plays there again, not in whatever playlist is open.
    pub(crate) recent_places: HashMap<String, RecentPlace>,
    /// Playlists whose offer to become a Surveillance system was turned
    /// down (playlist ids): not asked again.
    pub surveillance_system_declined: Vec<String>,
    /// Each collection's "Recent" playlist (collection id → playlist): the
    /// recent media that belong to no playlist play there, refilled each time.
    pub(crate) recent_playlists: HashMap<String, crate::playlist::collections::PlaylistId>,
    pub last_dir: Option<PathBuf>,
    /// Which defaults this file was written with (see `Settings::from_value`).
    pub config_version: u32,
}

/// Bumped when a changed default should also reach settings files that
/// still hold the old default (see `Settings::from_value`).
const CONFIG_VERSION: u32 = 4;
const DEFAULT_WEB_REMOTE_PORT: u16 = 8765;

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            icon_theme: IconTheme::System,
            show_menubar: true,
            osd_messages: true,
            controls_autohide: true,
            controls_autohide_secs: 2.0,
            show_remaining_time: false,
            show_total_time: true,
            show_frame_rate: false,
            hide_seek_bar_with_timeline: false,
            fit_window_to_video: true,
            window_follows_video: true,
            precise_time: false,
            single_click_pause: false,
            drag_video_to_move_window: true,
            double_click_fullscreen: true,
            fullscreen_controls_beside: false,
            sequence_controls_autohide: None,
            sequence_controls_beside: None,
            surveillance_controls_autohide: None,
            surveillance_controls_beside: None,
            fullscreen_glass: false,
            fullscreen_glass_darken: crate::ui::glass::DARKEN,
            music_visualizer: true,
            music_visualizer_style: MusicVisualizerStyle::Ring,
            cover_art_view: CoverArtView::Blurred,
            cover_art_title: true,
            scroll_action: ScrollAction::Volume,
            scroll_action_silent: ScrollAction::Zoom,
            scroll_action_multicam: ScrollAction::Zoom,
            link_camera_zoom: false,
            show_playlist: false,
            playlist_in_window: false,
            playlist_window_size: None,
            controls_in_window: false,
            controls_window_size: None,
            scopes_open: false,
            scopes_shown: vec![crate::ui::ScopeKind::Waveform, crate::ui::ScopeKind::Vectorscope],
            scopes_window_size: None,
            controls_window_sized: false,
            playlist_width: 320.,
            collection_panel_width: 280.,
            collection_panel_replace: false,
            collection_close_on_activate: false,
            collection_panel_replace_detached: false,
            collection_close_on_activate_detached: false,
            collection_open_detached: false,
            collection_activate_on_single_click: false,
            trash_retention_days: 0,
            collection_panel_thumbnails: PlaylistThumbnails::StaticInline,
            collection_compact_rows: false,
            collection_hover_picture: HoverPicture::default(),
            playlist_filter_scope: ItemSearchScope::Playlist,
            collection_filter_all: false,
            playlist_filter_compact: false,
            show_level_meter: true,
            playlist_hover_picture: HoverPicture::default(),
            collection_order_locked: false,
            collection_collapsed: Vec::new(),
            collection_playlist_sort: CollectionPlaylistSort::Manual,
            collection_sort_descending: false,
            playlist_autohide: false,
            playlist_fullscreen_autohide: None,
            show_playlist_fullscreen: None,
            hide_playlist_in_fullscreen: true,
            key_bindings: BTreeMap::new(),
            bar_controls: BarControl::ALL.to_vec(),
            resume_playback: true,
            auto_play_next: true,
            play_sub_playlists: false,
            wider_search_skips_camera_files: true,
            hide_empty_folders: true,
            start_paused: false,
            keep_speed_between_files: false,
            sequence_skip_gaps: true,
            hidden_event_kinds: Vec::new(),
            event_order: Vec::new(),
            sequence_hover_picture: HoverPicture::default(),
            sequence_follow: TimelineFollow::default(),
            export_codec: None,
            export_encoder: None,
            export_container: None,
            export_audio: None,
            export_alpha: true,
            export_backdrop: crate::engine::Backdrop::Black,
            export_matte: false,
            export_upscaler: None,
            show_keyframes: false,
            limit_in_out_to_keyframes: false,
            export_ten_bit: true,
            export_quality: Default::default(),
            export_height: 1080,
            export_dir: None,
            sequence_audio_from_reference: true,
            sequence_grid: false,
            sequence_grid_focus: false,
            sequence_grid_recording_only: false,
            sequence_small_grid: SmallGrid::default(),
            surveillance_as_sequence: true,
            sequence_wait_on_jump: false,
            preferences_height: 520.,
            generate_in_sub_playlists: true,
            background_tasks_size: (680., 520.),
            sequence_lane_thumbnails: LaneThumbnails::Along,
            sequence_lane_waveform: false,
            half_waveform: true,
            sequence_grid_recording_only_in: Default::default(),
            sequence_grids: Default::default(),
            sequence_track_order: Default::default(),
            sequence_opened_tracks: Default::default(),
            sequence_microphones: Default::default(),
            surveillance_windows: Default::default(),
            sequence_content_only: true,
            surveillance_content_only: false,
            sequence_track_info: false,
            surveillance_track_info: false,
            video_track_info: false,
            full_resolution_single: true,
            full_resolution_multicam: MulticamFullResolution::Adaptive,
            stream_quality: StreamQuality::High,
            adaptive_low_cells: 4,
            applause_fade: 1.5,
            color_transform: Default::default(),
            log_exposure: 0.0,
            creative_style: Default::default(),
            picture_adjust: Default::default(),
            leveling: Default::default(),
            loudness_target: -14.0,
            loudness_most_limiting: crate::engine::loudness::DEFAULT_MOST_LIMITING,
            loudness_periods: Vec::new(),
            loudness_by_time: true,
            normalize_loudness: true,
            dynamics_method: Default::default(),
            loudness_period_chosen: None,
            show_normalization_strip: false,
            keyframe_strip_height: 7.0,
            normalization_strip_height: 22.0,
            show_limiter_meter: true,
            creative_lut_folder: None,
            creative_lut_folders: Vec::new(),
            creative_looks_open: None,
            resolve_transform_last_node: true,
            resolve_color_managed: false,
            applause_min: 3.0,
            program_cut_delay: 0.25,
            ask_names: AskNames::default(),
            sequence_small_grid_fullscreen: SmallGrid { size: SmallGridSize::Medium, corner: GridCorner::BottomRight },
            playlist_entry_playback: PlaylistEntryPlayback::Paused,
            startup_playlist_playback: PlaylistEntryPlayback::Paused,
            open_mode: OpenMode::Replace,
            when_running: RunningMode::NewWindow,
            keep_in_tray: false,
            tray_playback: false,
            start_fullscreen: false,
            seek_step: 5.0,
            seek_step_large: 60.0,
            volume_step: 5.0,
            max_volume: 130,
            exact_seeks: true,
            seek_drag: SeekDragMode::KeepPlaying,
            screenshot_dir: None,
            screenshot_kind: Default::default(),
            screenshot_subtitles: true,
            image_sequences: true,
            image_sequence_fps: 25.0,
            image_sequence_min_frames: 10,
            image_sequence_memory_mb: 256,
            backdrop: crate::engine::Backdrop::Checkerboard,
            backdrop_color: 0x808080,
            linear_view: crate::engine::LinearView::AgX,
            timeline_thumbnails: true,
            timeline_waveform: true,
            waveform_auto_audio: true,
            waveform_auto_video: false,
            audio_sync_import: false,
            sync_report: true,
            sync_tracks_by_look: true,
            sync_resolve_menu: false,
            sync_mark_names: true,
            sync_color_synced: None,
            sync_color_approximate: Some(ClipColor::Orange),
            sync_color_unmatched: Some(ClipColor::Pink),
            sync_color_clock_anchor: Some(ClipColor::Teal),
            sync_color_via_clock: Some(ClipColor::Purple),
            waveform_playback_audio: None,
            waveform_playback_video: None,
            filmstrip_auto_video: false,
            filmstrip_auto_playback: false,
            playlist_thumbnail_auto_video: true,
            bitrate_import_video: false,
            bitrate_import_audio: false,
            barcode_import_rules: BarcodeImportRules::default(),
            source_barcode_profiles: SourceBarcodeProfiles::default(),
            timeline_hover_playhead: true,
            timeline_filmstrip: true,
            timeline_windowed_visualization: None,
            timeline_fullscreen_visualization: None,
            timeline_barcode_bars: false,
            timeline_bitrate_style: TimelineBitrateStyle::default(),
            timeline_bitrate_audio_overlay: false,
            bitrate_auto_playback: false,
            timeline_fullscreen_hover: None,
            timeline_opacity: 100,
            timeline_fullscreen_opacity: None,
            timeline_fullscreen_height: None,
            playlist_order_locked: false,
            playlist_item_sort: PlaylistItemSort::Manual,
            playlist_sort_descending: false,
            playlist_group: PlaylistGroup::None,
            playlist_groups_folded: Vec::new(),
            playlist_thumbnails: PlaylistThumbnails::InlineSide,
            playlist_scrub_bitrate: false,
            playlist_hover_stream_info: true,
            playlist_compact_prefer_title: true,
            playlist_inline_labels: PlaylistLabels::Both,
            playlist_thumbnail_times: HashMap::new(),
            chapter_thumbnails: true,
            timeline_adaptive: true,
            timeline_filmstrip_height: 32,
            sequence_lane_height: 18,
            sequence_label_width: 168.,
            surveillance_lane_height: 18,
            timeline_filmstrip_min_height: 16,
            timeline_hover: true,
            thumbnail_cache_dir: None,
            thumbnail_cache_days: 90,
            sync_cache_days: 30,
            thumbnail_cache_mb: 1024,
            surveillance_deleted_cache_days: 3,
            camera_folder_refresh_secs: 0,
            surveillance_cache_own: false,
            surveillance_cache_days: 0,
            surveillance_cache_mb: 10240,
            thumbnail_decoded_ram_mb: 256,
            thumbnail_frequency: ThumbnailFrequency::default(),
            thumbnail_resolution: ThumbnailResolution::default(),
            timeline_hover_display: Default::default(),
            timeline_fullscreen_hover_display: None,
            playlist_side_display: Default::default(),
            collection_thumbnail_overrides: Default::default(),
            playlist_thumbnail_overrides: Default::default(),
            hwdec: HwDecode::Always,
            hw_api: None,
            hw_gpu: None,
            thumbnail_decoding: Default::default(),
            deinterlace: Deinterlace::Auto,
            scale_quality: ScaleQuality::Good,
            upscaler: Upscaler::Bilinear,
            anime4k_mode: Anime4KMode::A,
            anime4k_quality: Anime4KQuality::High,
            custom_shader: None,
            shader_chroma: false,
            shader_sharpen: false,
            tone_map_hdr: true,
            audio_device: None,
            channels: ChannelMode::Auto,
            audio_langs: String::new(),
            audio_fx: AudioFx::default(),
            sub_langs: String::new(),
            show_subtitles: false,
            auto_load_subs: true,
            sub_scale: 1.0,
            sub_margin: 0.05,
            sub_position: SubPosition::Automatic,
            sub_style: SubStyle::Outline,
            sub_font_family: String::new(),
            sub_font_weight: DEFAULT_SUB_FONT_WEIGHT,
            sub_charset: String::new(),
            network_cache_secs: 10.0,
            web_remote_port: DEFAULT_WEB_REMOTE_PORT,
            web_remote_url: String::new(),
            web_remote_autostart: false,
            web_remote_key: String::new(),
            dvd_region: 0,
            dvd_device: None,
            decoder_threads: 0,
            volume: 1.0,
            muted: false,
            repeat: RepeatMode::Off,
            shuffle: false,
            window_size: None,
            window_session: None,
            window_places: Default::default(),
            recent: Vec::new(),
            recent_places: HashMap::new(),
            surveillance_system_declined: Vec::new(),
            recent_playlists: HashMap::new(),
            last_dir: None,
            config_version: CONFIG_VERSION,
        }
    }
}

fn split_langs(s: &str) -> Vec<String> {
    s.split([',', ' ', ';']).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

/// The user's own subtitle languages, then the system's (so "auto" means
/// the desktop language, and a list that matches nothing still falls back
/// to it).
fn sub_lang_prefs(own: &str) -> Vec<String> {
    let mut v = split_langs(own);
    for l in crate::engine::system_languages() {
        if !v.iter().any(|x| crate::engine::language_matches(x, &l)) {
            v.push(l);
        }
    }
    v
}

impl Settings {
    /// The day's periods, sorted by start (the default three when none
    /// are set).
    pub fn loudness_periods(&self) -> Vec<crate::engine::dynamics::Period> {
        let mut p = if self.loudness_periods.is_empty() {
            crate::engine::dynamics::default_periods(self.loudness_target.clamp(-31.0, -5.0))
        } else {
            self.loudness_periods.clone()
        };
        p.sort_by_key(|p| p.start);
        p
    }

    /// How far the limiter may press peaks, within 0–12 dB.
    pub fn loudness_most_limiting(&self) -> f32 {
        self.loudness_most_limiting.clamp(0.0, crate::engine::loudness::MOST_LIMITING)
    }

    /// The pictures in a sequence's lanes (the old "Waveform" choice is
    /// no pictures, with the waveform).
    pub fn lane_pictures(&self) -> LaneThumbnails {
        match self.sequence_lane_thumbnails {
            LaneThumbnails::Waveform => LaneThumbnails::Off,
            mode => mode,
        }
    }

    /// Whether a sequence's lanes show each clip's sound envelope.
    pub fn lane_waveform(&self) -> bool {
        self.sequence_lane_waveform || self.sequence_lane_thumbnails == LaneThumbnails::Waveform
    }

    /// What shows behind transparent pictures by default, a color with
    /// the one chosen.
    pub fn effective_backdrop(&self) -> crate::engine::Backdrop {
        match self.backdrop {
            crate::engine::Backdrop::Color(_) => crate::engine::Backdrop::Color(self.backdrop_color),
            b => b,
        }
    }

    /// What an audio-synchronized export writes besides the .otio timeline.
    pub fn sync_export_options(&self) -> ExportOptions {
        ExportOptions {
            report: self.sync_report,
            colors: Colors {
                synced: self.sync_color_synced,
                approximate: self.sync_color_approximate,
                unmatched: self.sync_color_unmatched,
                clock_anchor: self.sync_color_clock_anchor,
                via_clock: self.sync_color_via_clock,
            },
            mark_names: self.sync_mark_names,
            tracks: Default::default(),
            stop: None,
            locations: Default::default(),
            clock: Default::default(),
            clock_start: None,
        }
    }

    pub fn import_rules(&self) -> ImportRules {
        ImportRules {
            representative_thumbnail: self.playlist_thumbnail_auto_video,
            filmstrip: self.filmstrip_auto_video,
            waveform_audio: self.waveform_auto_audio,
            waveform_video: self.waveform_auto_video,
            audio_sync: self.audio_sync_import,
            bitrate_video: self.bitrate_import_video,
            bitrate_audio: self.bitrate_import_audio,
            barcodes: self.barcode_import_rules,
        }
    }

    pub fn waveform_on_playback(&self, video: bool) -> bool {
        if video {
            self.waveform_playback_video.unwrap_or(self.waveform_auto_video)
        } else {
            self.waveform_playback_audio.unwrap_or(self.waveform_auto_audio)
        }
    }

    pub fn set_waveform_on_import(&mut self, video: bool, enabled: bool) {
        let previous = self.waveform_on_playback(video);
        if video {
            self.waveform_playback_video = Some(previous);
            self.waveform_auto_video = enabled;
        } else {
            self.waveform_playback_audio = Some(previous);
            self.waveform_auto_audio = enabled;
        }
    }

    pub fn set_waveform_on_playback(&mut self, video: bool, enabled: bool) {
        if video {
            self.waveform_playback_video = Some(enabled);
        } else {
            self.waveform_playback_audio = Some(enabled);
        }
    }

    pub fn playlist_autohide_for(&self, fullscreen: bool) -> bool {
        if fullscreen {
            self.playlist_fullscreen_autohide.unwrap_or(self.playlist_autohide)
        } else {
            self.playlist_autohide
        }
    }

    pub fn fullscreen_playlist_initially_visible(&self) -> bool {
        self.show_playlist_fullscreen.unwrap_or(!self.hide_playlist_in_fullscreen && self.show_playlist)
    }

    pub fn set_playlist_visibility(&mut self, fullscreen: bool, visible: bool) {
        if fullscreen {
            self.show_playlist_fullscreen = Some(visible);
        } else {
            let fullscreen_visible = self.fullscreen_playlist_initially_visible();
            self.show_playlist_fullscreen.get_or_insert(fullscreen_visible);
            self.show_playlist = visible;
        }
    }

    pub fn set_playlist_autohide_for(&mut self, fullscreen: bool, enabled: bool) {
        if fullscreen {
            self.playlist_fullscreen_autohide = Some(enabled);
        } else {
            self.playlist_fullscreen_autohide.get_or_insert(self.playlist_autohide);
            self.playlist_autohide = enabled;
        }
    }

    /// Either setting that needs a tray icon is on.
    pub fn wants_tray(&self) -> bool {
        self.keep_in_tray || self.tray_playback
    }

    pub fn engine_config(&self) -> EngineConfig {
        EngineConfig {
            hwdec: self.hwdec,
            hw_api: self.hw_api,
            hw_gpu: self.hw_gpu.clone(),
            thumbnail_decoding: self.thumbnail_decoding.clone(),
            deinterlace: self.deinterlace,
            channels: self.channels,
            audio_device: self.audio_device.clone(),
            scale_quality: self.scale_quality,
            upscaler: self.upscaler,
            anime4k_mode: self.anime4k_mode,
            anime4k_quality: self.anime4k_quality,
            custom_shader: self.custom_shader.clone(),
            shader_chroma: self.shader_chroma,
            shader_sharpen: self.shader_sharpen,
            tone_map_hdr: self.tone_map_hdr,
            audio_langs: split_langs(&self.audio_langs),
            sub_langs: sub_lang_prefs(&self.sub_langs),
            show_subs: self.show_subtitles,
            auto_load_subs: self.auto_load_subs,
            sub_charset: Some(self.sub_charset.trim().to_string()).filter(|s| !s.is_empty()),
            network_cache_secs: self.network_cache_secs,
            backdrop: self.backdrop,
            linear_view: self.linear_view,
            decoder_threads: self.decoder_threads,
            dvd_region: self.dvd_region,
            keyframe_cache_dir: Some(self.thumbnail_cache_dir()),
            color_transform: self.color_transform.clone(),
            log_exposure: self.log_exposure,
            creative_style: self.creative_style.clone(),
            picture: self.picture_adjust.clone(),
            leveling: self.leveling,
            loudness_most_limiting: self.loudness_most_limiting(),
            loudness_periods: self.loudness_periods(),
            loudness_by_time: self.loudness_by_time,
            leveling_on: self.normalize_loudness,
            dynamics_method: self.dynamics_method,
            loudness_period_chosen: self.loudness_period_chosen.clone(),
            lut_dir: lut_dir(),
            ..EngineConfig::default()
        }
    }

    pub fn add_recent(&mut self, src: &MediaSource) {
        self.recent.retain(|r| r != src);
        self.recent.insert(0, src.clone());
        self.recent.truncate(15);
        let kept: std::collections::HashSet<String> = self.recent.iter().map(|r| r.key()).collect();
        self.recent_places.retain(|key, _| kept.contains(key));
    }

    pub fn timeline_visualization(&self, fullscreen: bool) -> TimelineVisualization {
        let mode = if fullscreen {
            self.timeline_fullscreen_visualization.or(self.timeline_windowed_visualization)
        } else {
            self.timeline_windowed_visualization
        };
        mode.unwrap_or(if self.timeline_filmstrip {
            TimelineVisualization::Filmstrip
        } else {
            TimelineVisualization::None
        })
    }

    pub fn visualization_enabled(&self, fullscreen: bool) -> bool {
        let mode = self.timeline_visualization(fullscreen);
        mode.available(self.timeline_thumbnails, self.timeline_waveform) != TimelineVisualization::None
            || (mode.uses_video() && self.timeline_waveform && self.waveform_on_playback(false))
    }

    pub fn set_timeline_visualization(&mut self, fullscreen: bool, mode: TimelineVisualization) {
        if fullscreen {
            self.timeline_fullscreen_visualization = Some(mode);
        } else {
            self.timeline_windowed_visualization = Some(mode);
        }
    }

    pub fn timeline_hover_enabled(&self, fullscreen: bool) -> bool {
        if fullscreen { self.timeline_fullscreen_hover.unwrap_or(self.timeline_hover) } else { self.timeline_hover }
    }

    pub fn set_timeline_hover(&mut self, fullscreen: bool, enabled: bool) {
        if fullscreen {
            self.timeline_fullscreen_hover = Some(enabled);
        } else {
            self.timeline_hover = enabled;
        }
    }

    /// Fullscreen inherits the windowed preview sizing until explicitly overridden.
    pub fn timeline_hover_display_settings(&self, fullscreen: bool) -> ThumbnailDisplaySettings {
        if fullscreen {
            self.timeline_fullscreen_hover_display.unwrap_or(self.timeline_hover_display)
        } else {
            self.timeline_hover_display
        }
    }

    pub fn timeline_hover_display_mut(&mut self, fullscreen: bool) -> &mut ThumbnailDisplaySettings {
        if fullscreen {
            self.timeline_fullscreen_hover_display.get_or_insert(self.timeline_hover_display)
        } else {
            &mut self.timeline_hover_display
        }
    }

    pub fn set_timeline_hover_display_inherit(&mut self, inherit: bool) {
        if inherit {
            self.timeline_fullscreen_hover_display = None;
        } else {
            self.timeline_hover_display_mut(true);
        }
    }

    pub fn visualization_height(&self, fullscreen: bool) -> u32 {
        (if fullscreen {
            self.timeline_fullscreen_height.unwrap_or(self.timeline_filmstrip_height)
        } else {
            self.timeline_filmstrip_height
        })
        .clamp(12, 96)
    }

    pub fn visualization_opacity(&self, fullscreen: bool) -> u32 {
        (if fullscreen {
            self.timeline_fullscreen_opacity.unwrap_or(self.timeline_opacity)
        } else {
            self.timeline_opacity
        })
        .clamp(50, 100)
    }

    /// Common policy entry point for timeline, generation and browsing.
    pub fn thumbnail_policy(&self) -> ThumbnailPolicy {
        self.playlist_thumbnail_overrides.resolve(self.collection_thumbnail_policy())
    }

    /// Both scopes matter: an explicit active playlist can mask a change
    /// affecting all other playlists that inherit the collection policy.
    pub(crate) fn thumbnail_policy_context(&self) -> (ThumbnailPolicy, ThumbnailPolicy) {
        (self.collection_thumbnail_policy(), self.thumbnail_policy())
    }

    pub(crate) fn with_thumbnail_policy(&self, policy: ThumbnailPolicy) -> Self {
        let mut settings = self.clone();
        settings.playlist_thumbnail_overrides.frequency = Some(policy.frequency);
        settings.playlist_thumbnail_overrides.resolution = Some(policy.resolution);
        settings.source_barcode_profiles.frame_sampling = policy.frame_sampling;
        settings
    }

    pub fn collection_thumbnail_policy(&self) -> ThumbnailPolicy {
        self.collection_thumbnail_overrides.resolve(self.global_thumbnail_policy())
    }

    pub fn global_thumbnail_policy(&self) -> ThumbnailPolicy {
        ThumbnailPolicy {
            frequency: self.thumbnail_frequency,
            resolution: self.thumbnail_resolution,
            frame_sampling: self.source_barcode_profiles.frame_sampling,
        }
    }

    /// Shared target for retained decoded thumbnail sets; not a hard process-wide memory limit.
    pub fn thumbnail_decoded_ram_bytes(&self) -> u64 {
        u64::from(self.thumbnail_decoded_ram_mb.clamp(64, 8192)) * 1024 * 1024
    }

    pub fn thumbnail_cache_dir(&self) -> PathBuf {
        self.thumbnail_cache_dir.clone().unwrap_or_else(|| crate::settings::cache_root().join("thumbnails"))
    }

    /// Tells `image_sequence` how numbered pictures become sequences.
    pub fn configure_navp_files(&self) {
        crate::image_sequence::configure(self.image_sequences, self.image_sequence_fps, self.image_sequence_min_frames);
    }

    pub fn screenshot_dir(&self) -> PathBuf {
        self.screenshot_dir
            .clone()
            .or_else(|| dirs::picture_dir().map(|p| p.join(crate::app_name::APP_SHORT_NAME)))
            .or_else(|| dirs::home_dir().map(|p| p.join(format!("{} Screenshots", crate::app_name::APP_SHORT_NAME))))
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

/// The timeline exported last, which NAVP's Resolve script offers first.
pub fn resolve_last_export_note() -> PathBuf {
    config_dir().join("resolve-last-export.txt")
}

/// NAVP's color LUTs (`engine::color`): kept, as timelines exported to
/// Resolve refer to them.
pub fn lut_dir() -> PathBuf {
    config_dir().join("luts")
}

/// NAVP's cache folder (thumbnails, metadata, shader cache…).
pub fn cache_root() -> PathBuf {
    dirs::cache_dir().map(|p| p.join(crate::app_name::DATA_DIR_NAME)).unwrap_or_else(config_dir)
}

pub fn config_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("NAVP_CONFIG_DIR") {
        return PathBuf::from(d);
    }
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join(crate::app_name::DATA_DIR_NAME)
}

pub(crate) fn read_json<T: for<'de> Deserialize<'de>>(p: &Path) -> Option<T> {
    let data = std::fs::read(p).ok()?;
    match serde_json::from_slice(&data) {
        Ok(v) => Some(v),
        Err(e) => {
            log::warn!("ignoring unreadable {}: {e}", p.display());
            None
        }
    }
}

/// Writes atomically so a crash never leaves a half-written file. The
/// temporary file is per process, so two windows saving at once can't mix
/// their writes, and (on Unix) readable only by the user: these files hold
/// what was watched, and stream URLs can carry credentials.
pub(crate) fn write_json<T: Serialize>(p: &Path, v: &T) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension(format!("json.{}.tmp", std::process::id()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let written = opts.open(&tmp).and_then(|mut f| f.write_all(&serde_json::to_vec_pretty(v)?));
    if let Err(e) = written.and_then(|_| std::fs::rename(&tmp, p)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

// Held by the primary NAVP (across tray handovers too). Every NAVP saves its
// settings and resume positions, but only what it changed itself (see
// `Settings::save`, `ResumeStore::save`), so none replaces another's.

fn global_write_lock(config: &Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(config)?;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(config.join("global-state.lock"))?;
    lock.try_lock().map_err(|err| std::io::Error::other(format!("Global state lock unavailable: {err}")))?;
    Ok(lock)
}

pub(crate) fn claim_global_writes() -> Option<std::fs::File> {
    match global_write_lock(&config_dir()) {
        Ok(lock) => Some(lock),
        Err(err) => {
            log::debug!("another NAVP holds the global state: {err}");
            None
        }
    }
}

pub(crate) fn release_global_writes(lock: Option<std::fs::File>) {
    drop(lock);
}

impl Settings {
    pub fn load() -> Self {
        let path = config_dir().join("settings.json");
        let raw: Option<serde_json::Value> = read_json(&path);
        let Some(mut raw) = raw else {
            keep_damaged(&path);
            return Self::default();
        };
        let dropped = drop_unreadable(&mut raw);
        if !dropped.is_empty() {
            log::warn!("settings.json: using the defaults for {}", dropped.join(", "));
            keep_damaged(&path);
        }
        *SAVED.lock() = Some(raw.clone());
        Self::from_value(raw).unwrap_or_default()
    }

    fn from_value(v: serde_json::Value) -> serde_json::Result<Self> {
        // Before upscaling had its own setting, choosing nearest-neighbour
        // scaling also enlarged with it: keep that for old settings files.
        let had_upscaler = v.get("upscaler").is_some();
        let version = v.get("config_version").and_then(|x| x.as_u64()).unwrap_or(0);
        let mut s: Settings = serde_json::from_value(v)?;
        if s.web_remote_port == 0 {
            s.web_remote_port = DEFAULT_WEB_REMOTE_PORT;
        }
        if !had_upscaler && s.scale_quality == ScaleQuality::Nearest {
            s.upscaler = Upscaler::Nearest;
        }
        // Version 1: hardware decoding defaults to Always. Older files saved
        // the old default (Automatic) whether or not anyone chose it.
        if version < 1 && s.hwdec == HwDecode::Auto {
            s.hwdec = HwDecode::Always;
        }
        // Version 2: the color transform indicator, left of the speed.
        if version < 2 && !s.bar_controls.contains(&BarControl::ColorTransform) {
            let at = s.bar_controls.iter().position(|&c| c == BarControl::Speed).unwrap_or(s.bar_controls.len());
            s.bar_controls.insert(at, BarControl::ColorTransform);
        }
        // Version 3: the time to the frame, right of Next.
        if version < 3 && !s.bar_controls.contains(&BarControl::Time) {
            let at = s.bar_controls.iter().rposition(|c| c.on_left()).map_or(0, |i| i + 1);
            s.bar_controls.insert(at, BarControl::Time);
        }
        // Version 4: the zoom indicator, left of the speed.
        if version < 4 && !s.bar_controls.contains(&BarControl::Zoom) {
            let at = s.bar_controls.iter().position(|&c| c == BarControl::Speed).unwrap_or(s.bar_controls.len());
            s.bar_controls.insert(at, BarControl::Zoom);
        }
        s.config_version = CONFIG_VERSION;
        Ok(s)
    }
    /// Writes what changed since this process last loaded or saved, leaving
    /// the rest as it is on disk: other NAVPs save their changes there too.
    /// (From MavPlayer.)
    pub fn save(&self) {
        if let Err(e) = self.save_to(&config_dir().join("settings.json"), &mut SAVED.lock()) {
            log::warn!("could not save settings: {e}");
        }
    }

    fn save_to(&self, path: &Path, saved: &mut Option<serde_json::Value>) -> std::io::Result<()> {
        let mine = serde_json::to_value(self)?;
        let _lock = lock_beside(path);
        let on_disk = std::fs::read(path).ok().and_then(|d| serde_json::from_slice(&d).ok());
        let merged = match (on_disk, saved.as_ref()) {
            (Some(serde_json::Value::Object(disk)), Some(base)) => {
                merge_changes(disk, base, &mine, &serde_json::to_value(Self::default())?)
            }
            _ => mine.clone(),
        };
        write_json(path, &merged)?;
        *saved = Some(mine);
        Ok(())
    }
}

/// `settings.json` as this process last loaded or saved it.
static SAVED: parking_lot::Mutex<Option<serde_json::Value>> = parking_lot::Mutex::new(None);

/// `disk` with the fields that differ between `base` and `mine` set to `mine`.
fn merge_changes(
    mut disk: serde_json::Map<String, serde_json::Value>,
    base: &serde_json::Value,
    mine: &serde_json::Value,
    default: &serde_json::Value,
) -> serde_json::Value {
    let empty = serde_json::Map::new();
    let (base, mine) = (base.as_object().unwrap_or(&empty), mine.as_object().unwrap_or(&empty));
    disk.retain(|k, _| mine.contains_key(k) || !base.contains_key(k));
    for (k, v) in mine {
        let unchanged = match base.get(k) {
            Some(b) => b == v,
            // Not in the file when it was loaded, so at its default.
            None => default.get(k) == Some(v),
        };
        if !unchanged || !disk.contains_key(k) {
            disk.insert(k.clone(), v.clone());
        }
    }
    serde_json::Value::Object(disk)
}

/// Removes the settings this version can't read (values from a newer one, a
/// slip in a hand edit), so that they don't reset all the others. Returns
/// their names.
fn drop_unreadable(v: &mut serde_json::Value) -> Vec<String> {
    if serde_json::from_value::<Settings>(v.clone()).is_ok() {
        return Vec::new();
    }
    let Some(all) = v.as_object_mut() else {
        *v = serde_json::json!({});
        return vec!["everything".into()];
    };
    let mut dropped = Vec::new();
    let mut good = serde_json::Map::new();
    for (k, value) in std::mem::take(all) {
        good.insert(k.clone(), value);
        if serde_json::from_value::<Settings>(serde_json::Value::Object(good.clone())).is_err() {
            good.remove(&k);
            dropped.push(k);
        }
    }
    *all = good;
    dropped
}

/// Copies a file that couldn't be (wholly) read to `NAME.bad` before the next
/// save replaces it.
fn keep_damaged(path: &Path) {
    if path.exists() {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".bad");
        let _ = std::fs::copy(path, path.with_file_name(name));
    }
}

/// Held while a file several NAVPs share is read, changed and written
/// (`NAME.lock` beside it). `None` where that can't be locked.
fn lock_beside(path: &Path) -> Option<std::fs::File> {
    std::fs::create_dir_all(path.parent()?).ok()?;
    let mut name = path.file_name()?.to_os_string();
    name.push(".lock");
    let file =
        std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path.with_file_name(name)).ok()?;
    file.lock().ok()?;
    Some(file)
}

/// Remembered playback positions, keyed by `MediaSource::key()`.
#[derive(Default, Serialize, Deserialize)]
pub struct ResumeStore {
    positions: HashMap<String, f64>,
    /// Keys from least to most recently stored, so the oldest go first when
    /// the store is full. (Missing from files written before it existed.)
    #[serde(default)]
    order: Vec<String>,
    /// Remembered (`Some`) or forgotten here since the last save, oldest first.
    #[serde(skip)]
    changes: Vec<(String, Option<f64>)>,
    /// Everything was cleared since the last save.
    #[serde(skip)]
    cleared: bool,
}

const MAX_RESUME: usize = 500;

impl ResumeStore {
    pub fn load() -> Self {
        read_json(&config_dir().join("resume.json")).unwrap_or_default()
    }
    /// Adds what this process remembered and forgot to the file, which other
    /// NAVPs save theirs to as well. (From MavPlayer.)
    pub fn save(&mut self) {
        if let Err(e) = self.save_to(&config_dir().join("resume.json")) {
            log::warn!("could not save resume positions: {e}");
        }
    }

    fn save_to(&mut self, path: &Path) -> std::io::Result<()> {
        if self.changes.is_empty() && !self.cleared {
            return Ok(());
        }
        let _lock = lock_beside(path);
        let mut merged = if self.cleared { Self::default() } else { read_json(path).unwrap_or_default() };
        for (key, pos) in &self.changes {
            match pos {
                Some(pos) => merged.insert(key.clone(), *pos),
                None => merged.forget(key),
            }
        }
        write_json(path, &merged)?;
        merged.changes.clear();
        *self = merged;
        Ok(())
    }

    fn note(&mut self, key: &str, pos: Option<f64>) {
        self.changes.retain(|(k, _)| k != key);
        self.changes.push((key.to_string(), pos));
    }
    pub fn get(&self, key: &str) -> Option<f64> {
        self.positions.get(key).copied()
    }
    /// Stores a position unless it's at the very start or end.
    pub fn remember(&mut self, key: String, pos: f64, duration: f64) {
        if !(duration > 60.0 && pos > 10.0 && pos < duration - 20.0) {
            self.forget(&key);
            return;
        }
        self.insert(key, pos);
    }

    fn insert(&mut self, key: String, pos: f64) {
        // Only a change is written (see `save`).
        if self.positions.get(&key) == Some(&pos) {
            return;
        }
        self.note(&key, Some(pos));
        self.order.retain(|k| *k != key);
        self.order.push(key.clone());
        self.positions.insert(key, pos);
        if self.positions.len() > MAX_RESUME {
            // Entries saved before `order` existed count as the oldest.
            let ordered: std::collections::HashSet<&String> = self.order.iter().collect();
            let mut victims: Vec<String> = self.positions.keys().filter(|k| !ordered.contains(k)).cloned().collect();
            victims.extend(self.order.iter().cloned());
            victims.truncate(self.positions.len() - MAX_RESUME + 100);
            for k in victims {
                self.forget(&k);
            }
        }
    }

    /// The position kept under `from` moves to `to` (a renamed file).
    pub fn rename(&mut self, from: &str, to: &str) {
        if let Some(pos) = self.positions.get(from).copied() {
            self.forget(from);
            self.insert(to.to_owned(), pos);
        }
    }

    pub fn forget(&mut self, key: &str) {
        if self.positions.remove(key).is_none() {
            return;
        }
        self.note(key, None);
        self.order.retain(|k| k != key);
    }

    pub fn clear(&mut self) {
        self.changes.clear();
        self.cleared = true;
        self.positions.clear();
        self.order.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("navp-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn windows_merge_their_resume_positions() {
        let dir = scratch("resume");
        let path = dir.join("resume.json");
        let mut first = ResumeStore::default();
        first.remember("old".into(), 50.0, 1000.0);
        first.save_to(&path).unwrap();
        // Two NAVPs start from the same file; each watches its own film.
        let (mut a, mut b): (ResumeStore, ResumeStore) = (read_json(&path).unwrap(), read_json(&path).unwrap());
        a.remember("a".into(), 100.0, 1000.0);
        a.forget("old");
        a.save_to(&path).unwrap();
        b.remember("b".into(), 200.0, 1000.0);
        b.save_to(&path).unwrap();
        let r: ResumeStore = read_json(&path).unwrap();
        assert_eq!((r.get("a"), r.get("b"), r.get("old")), (Some(100.0), Some(200.0), None));
        b.clear();
        b.save_to(&path).unwrap();
        assert!(read_json::<ResumeStore>(&path).unwrap().positions.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn windows_merge_their_settings() {
        let dir = scratch("settings");
        let path = dir.join("settings.json");
        let start = Settings { seek_step: 7.0, ..Default::default() };
        start.save_to(&path, &mut None).unwrap();
        let base = serde_json::to_value(&start).unwrap();
        let (mut base_a, mut base_b) = (Some(base.clone()), Some(base));
        let a = Settings { seek_step: 9.0, ..start.clone() };
        a.save_to(&path, &mut base_a).unwrap();
        // The other one only changed its volume.
        let b = Settings { volume: 0.5, ..start };
        b.save_to(&path, &mut base_b).unwrap();
        let now: Settings = read_json(&path).unwrap();
        assert_eq!((now.seek_step, now.volume), (9.0, 0.5));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn full_resolution_keeps_the_earlier_choice_for_multicam() {
        for old in ["sequence_full_size", "decode_full_size"] {
            let s = Settings::from_value(serde_json::json!({ old: true })).unwrap();
            assert!(s.full_resolution_multicam == MulticamFullResolution::On && s.full_resolution_single);
        }
        let s = Settings::from_value(serde_json::json!({ "full_resolution_multicam": false })).unwrap();
        assert_eq!(s.full_resolution_multicam, MulticamFullResolution::Off);
        let s = Settings::from_value(serde_json::json!({ "full_resolution_multicam": "On" })).unwrap();
        assert_eq!(s.full_resolution_multicam, MulticamFullResolution::On);
        let s = Settings::default();
        assert!(s.full_resolution_single && s.full_resolution_multicam == MulticamFullResolution::Adaptive);
    }

    #[test]
    fn one_unreadable_setting_does_not_reset_the_rest() {
        let mut v =
            serde_json::json!({"muted": true, "scale_quality": "Quantum", "seek_step": 9.0, "from_the_future": 1});
        assert_eq!(drop_unreadable(&mut v), ["scale_quality"]);
        let s = Settings::from_value(v).unwrap();
        assert!(s.muted && s.seek_step == 9.0);
        assert_eq!(s.scale_quality, Settings::default().scale_quality);
    }

    #[test]
    fn source_barcode_profiles_dimensions_and_sampling() {
        use TimelineVisualization as V;
        for sampling in SourceBarcodeSampling::ALL {
            assert!((2..=crate::engine::thumbnails::MAX_THUMBNAILS).contains(&sampling.count()));
            for width in SourceBarcodeWidth::ALL {
                for height in SourceBarcodeHeight::ALL {
                    let recipe = SourceBarcodeRecipe { sampling, width, height };
                    for mode in BarcodeImportRules::MODES {
                        let (w, h) = recipe.dimensions(mode).unwrap();
                        assert!((1..=8192).contains(&w));
                        assert!((1..=256).contains(&h));
                        assert_eq!(w, width.pixels());
                        assert_eq!(
                            h,
                            match mode {
                                V::BarcodeCompressed | V::DominantColors | V::LumaRange | V::ToneColors => {
                                    height.pixels()
                                }
                                // Its two colors.
                                V::ColorContrast => 2,
                                _ => 1,
                            }
                        );
                    }
                    assert_eq!(recipe.dimensions(V::Filmstrip), None);
                }
            }
        }
    }

    #[test]
    fn source_barcode_profiles_edit_and_reset_override() {
        use TimelineVisualization as V;
        let mut profiles = SourceBarcodeProfiles::default();
        for mode in BarcodeImportRules::MODES {
            assert_eq!(profiles.override_for(mode), Some(None));
            profiles.edit_recipe(Some(mode), |r| r.sampling = SourceBarcodeSampling::Ultra);
            assert_eq!(profiles.recipe_for(mode).unwrap().sampling, SourceBarcodeSampling::Ultra);
            assert_eq!(profiles.recipe_for(mode).unwrap().width, profiles.default.width);
        }
        profiles.edit_recipe(None, |r| r.width = SourceBarcodeWidth::Wide);
        for mode in BarcodeImportRules::MODES {
            assert_eq!(profiles.recipe_for(mode).unwrap().width, SourceBarcodeWidth::Standard);
            profiles.set_override(mode, None);
            assert_eq!(profiles.recipe_for(mode), Some(profiles.default));
        }
        let before = profiles;
        profiles.edit_recipe(Some(V::Waveform), |r| r.width = SourceBarcodeWidth::Ultra);
        assert_eq!(profiles, before);
        assert_eq!(profiles.override_for(V::Waveform), None);
    }

    #[test]
    fn source_barcode_profiles_settings_roundtrip() {
        use TimelineVisualization as V;
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        let defaults = SourceBarcodeRecipe::default();
        assert_eq!(settings.thumbnail_policy().frame_sampling, FrameSampling::Fast);
        assert_eq!(settings.source_barcode_profiles.recipe_for(V::BarcodeAverage), Some(defaults));
        assert_eq!(defaults.sampling.count(), 240);
        assert_eq!(defaults.dimensions(V::BarcodeAverage), Some((1920, 1)));
        let custom = SourceBarcodeRecipe {
            sampling: SourceBarcodeSampling::Ultra,
            width: SourceBarcodeWidth::Wide,
            height: SourceBarcodeHeight::High,
        };
        settings.source_barcode_profiles.compressed_frames = Some(custom);
        settings.source_barcode_profiles.frame_sampling = FrameSampling::BetweenKeyframes;
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.thumbnail_policy().spec(0, 90.0).unwrap().frame_sampling, FrameSampling::BetweenKeyframes);
        assert_eq!(restored.source_barcode_profiles.recipe_for(V::BarcodeCompressed), Some(custom));
        assert_eq!(restored.source_barcode_profiles.recipe_for(V::BarcodeAverage), Some(defaults));
        assert_eq!(restored.source_barcode_profiles.recipe_for(V::Waveform), None);
        assert_eq!(restored.import_rules().barcodes.enabled_modes().count(), 0);
        assert_eq!(serde_json::to_value(restored.source_barcode_profiles).unwrap()["include_non_keyframes"], true);
        settings.source_barcode_profiles.frame_sampling = FrameSampling::Auto;
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.thumbnail_policy().frame_sampling, FrameSampling::Auto);
    }

    #[test]
    fn import_rules_preserve_legacy_preferences() {
        let settings: Settings = serde_json::from_str(
            r#"{"playlist_thumbnail_auto_video":false,"filmstrip_auto_video":true,"waveform_auto_audio":false,"waveform_auto_video":true}"#,
        )
        .unwrap();
        let rules = settings.import_rules();
        assert!(!rules.representative_thumbnail);
        assert!(rules.filmstrip);
        assert!(!rules.waveform_audio);
        assert!(rules.waveform_video);
        assert_eq!(rules.barcodes.enabled_modes().count(), 0);
        assert_eq!(Settings::default().import_rules().barcodes.enabled_modes().count(), 0);
    }

    #[test]
    fn import_rules_waveform_playback_is_independent() {
        let mut settings: Settings =
            serde_json::from_str(r#"{"waveform_auto_audio":false,"waveform_auto_video":true}"#).unwrap();
        assert!(!settings.waveform_on_playback(false));
        assert!(settings.waveform_on_playback(true));
        settings.set_waveform_on_import(false, true);
        settings.set_waveform_on_import(true, false);
        assert!(!settings.waveform_on_playback(false));
        assert!(settings.waveform_on_playback(true));
        settings.set_waveform_on_playback(false, true);
        settings.set_waveform_on_playback(true, false);
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert!(restored.import_rules().waveform_audio);
        assert!(!restored.import_rules().waveform_video);
        assert!(restored.waveform_on_playback(false));
        assert!(!restored.waveform_on_playback(true));
    }

    #[test]
    fn import_rules_barcode_modes_are_independent() {
        for mode in BarcodeImportRules::MODES {
            let mut rules = BarcodeImportRules::default();
            rules.set_enabled(mode, true);
            assert_eq!(rules.enabled_modes().collect::<Vec<_>>(), vec![mode]);
            rules.set_enabled(TimelineVisualization::Filmstrip, true);
            assert_eq!(rules.enabled_modes().collect::<Vec<_>>(), vec![mode]);
            rules.set_enabled(mode, false);
            assert_eq!(rules.enabled_modes().count(), 0);
        }
    }

    #[test]
    fn import_rules_partial_settings_and_roundtrip() {
        let settings: Settings =
            serde_json::from_str(r#"{"barcode_import_rules":{"average_color":true,"frame_difference":true}}"#).unwrap();
        let rules = settings.import_rules();
        assert_eq!(
            rules.barcodes.enabled_modes().collect::<Vec<_>>(),
            vec![TimelineVisualization::BarcodeAverage, TimelineVisualization::FrameDifference],
        );
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(rules, restored.import_rules());
    }

    #[test]
    fn thumbnail_policy_preserves_standard_specs() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        for (duration, count) in [(60.0, 20), (600.0, 60), (3600.0, 120), (3601.0, 240)] {
            assert_eq!(
                settings.thumbnail_policy().spec(2, duration).unwrap(),
                crate::engine::thumbnails::ThumbnailSpec::standard(2, count),
            );
        }
    }

    #[test]
    fn thumbnail_policy_global_preferences_roundtrip() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        settings.thumbnail_frequency = ThumbnailFrequency::Ultra;
        let spec = settings.thumbnail_policy().spec(0, 3601.0).unwrap();
        assert_eq!((spec.count, spec.width, spec.height), (960, 240, 135));
        settings.thumbnail_resolution = ThumbnailResolution::Low;
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        let spec = restored.thumbnail_policy().spec(0, 3601.0).unwrap();
        assert_eq!((spec.count, spec.width, spec.height), (960, 160, 90));
    }

    #[test]
    fn playlist_preview_policy_isolated_from_active_settings() {
        let mut settings = Settings::default();
        settings.collection_thumbnail_overrides.frequency = Some(ThumbnailFrequency::High);
        settings.playlist_thumbnail_overrides.resolution = Some(ThumbnailResolution::Ultra);
        let other = settings.collection_thumbnail_policy();
        let preview = settings.with_thumbnail_policy(other);
        assert_eq!(preview.thumbnail_policy(), other);
        assert_eq!(settings.thumbnail_policy().resolution, ThumbnailResolution::Ultra);
        assert_eq!(settings.global_thumbnail_policy(), preview.global_thumbnail_policy());
    }

    #[test]
    fn thumbnail_policy_context_detects_masked_parent_changes() {
        let mut settings = Settings::default();
        settings.playlist_thumbnail_overrides.frequency = Some(ThumbnailFrequency::Ultra);
        settings.playlist_thumbnail_overrides.resolution = Some(ThumbnailResolution::Ultra);
        let before = settings.thumbnail_policy_context();
        settings.collection_thumbnail_overrides.frequency = Some(ThumbnailFrequency::High);
        let after = settings.thumbnail_policy_context();
        assert_eq!(before.1, after.1);
        assert_ne!(before, after);
        settings.thumbnail_resolution = ThumbnailResolution::High;
        let after_global = settings.thumbnail_policy_context();
        assert_eq!(after.1, after_global.1);
        assert_ne!(after, after_global);
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.thumbnail_policy(), restored.global_thumbnail_policy());
        settings.thumbnail_frequency = ThumbnailFrequency::Low;
        assert_eq!(settings.thumbnail_policy_context(), after_global);
    }

    #[test]
    fn collection_thumbnail_quality_does_not_leak_into_global_preferences() {
        let mut settings = Settings { thumbnail_resolution: ThumbnailResolution::High, ..Default::default() };
        settings.collection_thumbnail_overrides.frequency = Some(ThumbnailFrequency::Ultra);
        assert_eq!(settings.thumbnail_policy().frequency, ThumbnailFrequency::Ultra);
        assert_eq!(settings.thumbnail_policy().resolution, ThumbnailResolution::High);
        settings.thumbnail_resolution = ThumbnailResolution::Low;
        assert_eq!(settings.thumbnail_policy().resolution, ThumbnailResolution::Low);
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.thumbnail_policy().frequency, ThumbnailFrequency::Standard);
        assert_eq!(restored.thumbnail_policy().resolution, ThumbnailResolution::Low);
    }

    #[test]
    fn thumbnail_display_preferences_roundtrip() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        let defaults = ThumbnailDisplaySettings::default();
        assert_eq!(settings.timeline_hover_display, defaults);
        assert_eq!(settings.playlist_side_display, defaults);
        let policy = settings.thumbnail_policy_context();
        settings.timeline_hover_display.mode = ThumbnailDisplayMode::Native;
        settings.timeline_hover_display.scale_percent = 150;
        settings.playlist_side_display.size = ThumbnailDisplaySize::Large;
        settings.playlist_side_display.scale_percent = 75;
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.timeline_hover_display, settings.timeline_hover_display);
        assert_eq!(restored.playlist_side_display, settings.playlist_side_display);
        assert_eq!(restored.thumbnail_policy_context(), policy);
    }

    #[test]
    fn thumbnail_display_fullscreen_inheritance_roundtrip() {
        let mut settings: Settings =
            serde_json::from_str(r#"{"timeline_hover_display":{"scale_percent":150}}"#).unwrap();
        assert_eq!(settings.timeline_fullscreen_hover_display, None);
        assert_eq!(settings.timeline_hover_display_settings(true).scale_percent(), 150);
        settings.set_timeline_hover_display_inherit(false);
        assert_eq!(settings.timeline_hover_display_settings(true), settings.timeline_hover_display);
        settings.timeline_hover_display_mut(true).mode = ThumbnailDisplayMode::Native;
        settings.timeline_hover_display_mut(false).scale_percent = 75;
        assert_eq!(settings.timeline_hover_display_settings(true).scale_percent(), 150);
        assert_eq!(settings.timeline_hover_display_settings(false).mode, ThumbnailDisplayMode::Fixed);
        let mut restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.timeline_fullscreen_hover_display, settings.timeline_fullscreen_hover_display);
        restored.set_timeline_hover_display_inherit(true);
        assert_eq!(restored.timeline_hover_display_settings(true), restored.timeline_hover_display);
        assert_eq!(restored.timeline_hover_display_settings(true).scale_percent(), 75);
        assert_eq!(restored.playlist_side_display, ThumbnailDisplaySettings::default());
    }

    #[test]
    fn thumbnail_display_partial_settings_default() {
        let settings: Settings = serde_json::from_str(r#"{"timeline_hover_display":{"scale_percent":150}}"#).unwrap();
        assert_eq!(settings.timeline_hover_display.scale_percent(), 150);
        assert_eq!(settings.timeline_hover_display.mode, ThumbnailDisplayMode::Fixed);
        assert_eq!(settings.timeline_hover_display.size, ThumbnailDisplaySize::Medium);
        assert_eq!(settings.playlist_side_display, ThumbnailDisplaySettings::default());
    }

    #[test]
    fn thumbnail_display_fixed_is_independent_of_resolution() {
        let settings = ThumbnailDisplaySettings::default();
        for image in [(160, 90), (240, 135), (320, 180), (480, 270), (640, 360)] {
            let (w, h) = settings.fitted_dimensions(image, (1000.0, 1000.0)).unwrap();
            assert!((w - 240.0).abs() < 0.001);
            assert!((h - 135.0).abs() < 0.001);
        }
        for (size, expected) in [
            (ThumbnailDisplaySize::Small, (160.0, 90.0)),
            (ThumbnailDisplaySize::Medium, (240.0, 135.0)),
            (ThumbnailDisplaySize::Large, (320.0, 180.0)),
            (ThumbnailDisplaySize::ExtraLarge, (480.0, 270.0)),
        ] {
            assert_eq!(size.dimensions(), expected);
        }
        let portrait = settings.fitted_dimensions((90, 160), (1000.0, 1000.0)).unwrap();
        assert!((portrait.0 - 75.9375).abs() < 0.001);
        assert!((portrait.1 - 135.0).abs() < 0.001);
    }

    #[test]
    fn thumbnail_display_native_scale_and_space_limits() {
        let mut settings =
            ThumbnailDisplaySettings { mode: ThumbnailDisplayMode::Native, scale_percent: 150, ..Default::default() };
        assert_eq!(settings.fitted_dimensions((320, 180), (1000.0, 1000.0)), Some((480.0, 270.0)));
        assert_eq!(settings.fitted_dimensions((320, 180), (160.0, 100.0)), Some((160.0, 90.0)));
        assert_eq!(settings.fitted_dimensions((320, 180), (500.0, 45.0)), Some((80.0, 45.0)));
        settings.scale_percent = 0;
        assert_eq!(settings.scale_percent(), 50);
        settings.scale_percent = u32::MAX;
        assert_eq!(settings.scale_percent(), 200);
        assert_eq!(settings.fitted_dimensions((0, 180), (1000.0, 1000.0)), None);
        assert_eq!(settings.fitted_dimensions((320, 180), (0.0, 100.0)), None);
        assert_eq!(settings.fitted_dimensions((320, 180), (100.0, f32::NAN)), None);
        settings.mode = ThumbnailDisplayMode::Fixed;
        assert_eq!(settings.fitted_dimensions((240, 135), (1000.0, 1000.0)), Some((480.0, 270.0)));
    }

    #[test]
    fn thumbnail_decoded_ram_preferences_roundtrip() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.thumbnail_decoded_ram_bytes(), 256 * 1024 * 1024);
        settings.thumbnail_decoded_ram_mb = 2048;
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.thumbnail_decoded_ram_bytes(), 2 * 1024 * 1024 * 1024);
        settings.thumbnail_decoded_ram_mb = 0;
        assert_eq!(settings.thumbnail_decoded_ram_bytes(), 64 * 1024 * 1024);
        settings.thumbnail_decoded_ram_mb = u32::MAX;
        assert_eq!(settings.thumbnail_decoded_ram_bytes(), 8 * 1024 * 1024 * 1024);
    }

    #[test]
    fn playlist_entry_playback_preferences_roundtrip() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.playlist_entry_playback, PlaylistEntryPlayback::Paused);
        assert_eq!(settings.startup_playlist_playback, PlaylistEntryPlayback::Paused);
        assert_eq!(PlaylistEntryPlayback::None.paused(), None);
        assert_eq!(PlaylistEntryPlayback::Paused.paused(), Some(true));
        assert_eq!(PlaylistEntryPlayback::Playing.paused(), Some(false));
        settings.playlist_entry_playback = PlaylistEntryPlayback::None;
        settings.startup_playlist_playback = PlaylistEntryPlayback::Playing;
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.playlist_entry_playback, PlaylistEntryPlayback::None);
        assert_eq!(restored.startup_playlist_playback, PlaylistEntryPlayback::Playing);
    }

    #[test]
    fn collection_panel_preferences_roundtrip() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.collection_panel_width, 280.);
        assert!(!settings.collection_panel_replace);
        assert!(!settings.collection_close_on_activate);
        assert!(!settings.collection_activate_on_single_click);
        assert_eq!(settings.collection_panel_thumbnails, PlaylistThumbnails::StaticInline);
        settings.collection_panel_thumbnails = PlaylistThumbnails::None;
        assert!(!settings.collection_order_locked);
        assert_eq!(settings.collection_playlist_sort, CollectionPlaylistSort::Manual);
        settings.collection_order_locked = true;
        settings.collection_playlist_sort = CollectionPlaylistSort::Duration;
        settings.collection_sort_descending = true;
        settings.collection_panel_width = 350.;
        settings.collection_panel_replace = true;
        settings.collection_close_on_activate = true;
        settings.collection_activate_on_single_click = true;
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.collection_panel_width, 350.);
        assert!(restored.collection_panel_replace);
        assert!(restored.collection_close_on_activate);
        assert!(restored.collection_activate_on_single_click);
        assert_eq!(restored.collection_panel_thumbnails, PlaylistThumbnails::None);
        assert!(restored.collection_order_locked);
        assert_eq!(restored.collection_playlist_sort, CollectionPlaylistSort::Duration);
        assert!(restored.collection_sort_descending);
    }

    #[test]
    fn playlist_preview_preferences_roundtrip() {
        let mut settings = Settings::default();
        assert_eq!(settings.playlist_thumbnails, PlaylistThumbnails::InlineSide);
        assert!(!settings.playlist_order_locked);
        assert!(settings.playlist_compact_prefer_title);
        assert_eq!(settings.playlist_inline_labels, PlaylistLabels::Both);
        assert!(PlaylistThumbnails::InlineSide.inline() && PlaylistThumbnails::InlineSide.side());
        assert!(PlaylistThumbnails::Inline.inline() && !PlaylistThumbnails::Inline.side());
        assert!(PlaylistThumbnails::StaticInline.inline() && !PlaylistThumbnails::StaticInline.scrubbing());
        assert!(PlaylistThumbnails::Hover.side() && !PlaylistThumbnails::Hover.inline());
        settings.playlist_width = 425.;
        assert_eq!(settings.playlist_item_sort, PlaylistItemSort::Manual);
        assert!(!settings.playlist_sort_descending);
        settings.playlist_order_locked = true;
        settings.playlist_item_sort = PlaylistItemSort::Duration;
        settings.playlist_sort_descending = true;
        settings.playlist_compact_prefer_title = false;
        settings.playlist_inline_labels = PlaylistLabels::FileName;
        settings.playlist_thumbnail_times.insert("0:example.mp4".into(), 25.);
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.playlist_width, 425.);
        assert!(restored.playlist_order_locked);
        assert_eq!(restored.playlist_item_sort, PlaylistItemSort::Duration);
        assert!(restored.playlist_sort_descending);
        assert!(!restored.playlist_compact_prefer_title);
        assert_eq!(restored.playlist_inline_labels, PlaylistLabels::FileName);
        assert_eq!(restored.playlist_thumbnail_times.get("0:example.mp4"), Some(&25.));
        assert_eq!(restored.playlist_thumbnails, PlaylistThumbnails::InlineSide);
    }

    #[test]
    fn playlist_visibility_modes_preserve_legacy_preferences_and_are_independent() {
        let mut s: Settings = serde_json::from_str(
            r#"{"show_playlist":true,"hide_playlist_in_fullscreen":true,"playlist_autohide":false}"#,
        )
        .unwrap();
        assert!(s.show_playlist);
        assert!(!s.fullscreen_playlist_initially_visible());
        s.set_playlist_visibility(true, true);
        s.set_playlist_autohide_for(true, true);
        assert!(!s.playlist_autohide_for(false));
        assert!(s.playlist_autohide_for(true));
        s.set_playlist_visibility(false, false);
        assert!(s.fullscreen_playlist_initially_visible());
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(!restored.show_playlist);
        assert!(restored.fullscreen_playlist_initially_visible());
        assert!(restored.playlist_autohide_for(true));

        let mut legacy: Settings = serde_json::from_str(
            r#"{"show_playlist":true,"hide_playlist_in_fullscreen":false,"playlist_autohide":true}"#,
        )
        .unwrap();
        legacy.set_playlist_visibility(false, false);
        legacy.set_playlist_autohide_for(false, false);
        assert!(legacy.fullscreen_playlist_initially_visible());
        assert!(legacy.playlist_autohide_for(true));
    }

    #[test]
    fn timeline_modes_preserve_legacy_settings_and_are_independent() {
        let mut s: Settings = serde_json::from_str(r#"{"timeline_filmstrip":false,"timeline_hover":true}"#).unwrap();
        assert_eq!(s.timeline_visualization(false), TimelineVisualization::None);
        assert_eq!(s.timeline_visualization(true), TimelineVisualization::None);
        s.set_timeline_visualization(false, TimelineVisualization::BarcodeAverage);
        s.set_timeline_hover(false, false);
        assert_eq!(s.timeline_visualization(true), TimelineVisualization::BarcodeAverage);
        assert!(!s.timeline_hover_enabled(true));
        s.set_timeline_visualization(true, TimelineVisualization::Filmstrip);
        s.set_timeline_hover(true, false);
        let s: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(s.timeline_visualization(false), TimelineVisualization::BarcodeAverage);
        assert_eq!(s.timeline_visualization(true), TimelineVisualization::Filmstrip);
        assert!(!s.timeline_hover_enabled(false));
        assert!(!s.timeline_hover_enabled(true));
    }

    #[test]
    fn fullscreen_visualization_inherits_each_windowed_setting() {
        let mut s = Settings { timeline_opacity: 70, timeline_filmstrip_height: 40, ..Default::default() };
        s.set_timeline_hover(false, false);
        s.set_timeline_visualization(false, TimelineVisualization::BarcodeAverage);
        assert_eq!(s.visualization_height(true), 40);
        assert_eq!(s.visualization_opacity(true), 70);
        assert!(!s.timeline_hover_enabled(true));
        assert_eq!(s.timeline_visualization(true), TimelineVisualization::BarcodeAverage);
        s.timeline_fullscreen_height = Some(56);
        s.timeline_fullscreen_opacity = Some(90);
        s.timeline_fullscreen_hover = Some(true);
        s.timeline_fullscreen_visualization = Some(TimelineVisualization::None);
        let mut s: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(s.visualization_height(true), 56);
        assert_eq!(s.visualization_opacity(true), 90);
        assert!(s.timeline_hover_enabled(true));
        assert_eq!(s.timeline_visualization(true), TimelineVisualization::None);
        s.timeline_fullscreen_height = None;
        s.timeline_fullscreen_opacity = None;
        s.timeline_fullscreen_hover = None;
        s.timeline_fullscreen_visualization = None;
        assert_eq!(s.visualization_height(true), 40);
        assert_eq!(s.visualization_opacity(true), 70);
        assert!(!s.timeline_hover_enabled(true));
        assert_eq!(s.timeline_visualization(true), TimelineVisualization::BarcodeAverage);
    }

    #[test]
    fn resume_store_evicts_the_oldest() {
        let mut r = ResumeStore::default();
        for i in 0..=MAX_RESUME {
            r.remember(format!("f{i}"), 100.0, 1000.0);
        }
        // Touch the first one again: it is now the newest.
        r.remember("f0".into(), 200.0, 1000.0);
        r.remember("new".into(), 100.0, 1000.0);
        assert!(r.positions.len() <= MAX_RESUME);
        assert_eq!(r.get("f0"), Some(200.0));
        assert_eq!(r.get("new"), Some(100.0));
        assert_eq!(r.get("f1"), None);
        assert_eq!(r.positions.len(), r.order.len());
    }

    #[test]
    fn bar_controls_load_leniently() {
        // Older files have no list: today's full bar.
        let s: Settings = serde_json::from_str("{\"muted\":true}").unwrap();
        assert_eq!(s.bar_controls, BarControl::ALL.to_vec());
        assert!(s.muted);
        // Unknown entries (from a newer version) and repeats are skipped
        // rather than resetting every setting.
        let s: Settings =
            serde_json::from_str(r#"{"bar_controls":["Volume","Teleport","Stop","Volume"],"muted":true}"#).unwrap();
        assert_eq!(s.bar_controls, vec![BarControl::Volume, BarControl::Stop]);
        assert!(s.muted);
        let round: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(round.bar_controls, s.bar_controls);
    }

    #[test]
    fn old_nearest_scaling_also_upscales() {
        let load = |j: &str| Settings::from_value(serde_json::from_str(j).unwrap()).unwrap();
        assert_eq!(load(r#"{"scale_quality":"Nearest"}"#).upscaler, Upscaler::Nearest);
        assert_eq!(load(r#"{"scale_quality":"Good"}"#).upscaler, Upscaler::Bilinear);
        assert_eq!(load(r#"{"scale_quality":"Nearest","upscaler":"Bilinear"}"#).upscaler, Upscaler::Bilinear);
        assert_eq!(load(r#"{"upscaler":"Anime4K"}"#).upscaler, Upscaler::Anime4K);
    }

    #[test]
    fn old_automatic_hwdec_becomes_always() {
        let load = |j: &str| Settings::from_value(serde_json::from_str(j).unwrap()).unwrap();
        assert_eq!(Settings::default().hwdec, HwDecode::Always);
        assert_eq!(load(r#"{"hwdec":"Auto"}"#).hwdec, HwDecode::Always);
        assert_eq!(load(r#"{"hwdec":"Off"}"#).hwdec, HwDecode::Off);
        // Chosen after the change: kept.
        assert_eq!(load(r#"{"hwdec":"Auto","config_version":1}"#).hwdec, HwDecode::Auto);
    }
}

#[cfg(test)]
#[test]
fn timeline_visualization_generators_are_independent() {
    use TimelineVisualization::*;
    assert_eq!(FilmstripWaveform.available(false, true), Waveform);
    assert_eq!(FilmstripWaveform.available(true, false), Filmstrip);
    assert_eq!(FilmstripWaveform.available(false, false), None);
    assert_eq!(Luma.available(false, true), None);
    assert_eq!(Waveform.available(false, true), Waveform);
}

#[cfg(test)]
#[test]
fn global_state_lock_is_exclusive_and_released_on_drop() {
    let root = std::env::temp_dir().join(format!("navp-global-state-{}", uuid::Uuid::new_v4()));
    let lock = global_write_lock(&root).unwrap();
    assert!(global_write_lock(&root).is_err());
    drop(lock);
    let lock = global_write_lock(&root).unwrap();
    drop(lock);
    std::fs::remove_dir_all(root).unwrap();
}

/// A folder of LUTs in the looks window.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LutFolder {
    pub path: std::path::PathBuf,
    /// Its name there (else the folder's own).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl LutFolder {
    pub fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| {
            self.path.file_name().map_or_else(|| self.path.display().to_string(), |n| n.to_string_lossy().into_owned())
        })
    }
}
