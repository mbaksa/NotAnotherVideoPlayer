//! Lightweight metadata probing for playlist entries.

use super::av::{self, ff};
use super::demux;
use super::types::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

mod cache;

#[derive(Clone, Debug, Default)]
pub struct ProbeResult {
    pub duration: f64,
    pub video_stream: Option<usize>,
    pub audio_stream: Option<usize>,
    pub has_subtitles: bool,
    pub title: Option<String>,
    pub artist: Option<String>,
    /// False for the initial cache-only result or an inaccessible source.
    pub source_validated: bool,
}

/// The selected streams are independent of playlist identity and user titles.
/// Store FFmpeg's default audio choice separately from language preferences.
#[derive(Debug, Serialize, Deserialize)]
struct Metadata {
    info: MediaInfo,
    video_stream: Option<usize>,
    default_audio_stream: Option<usize>,
    sidecars: Option<Sidecars>,
    video_formats: Vec<VideoFormat>,
    #[serde(default)]
    camera_sidecars: Option<Vec<super::camera_metadata::SidecarStamp>>,
    #[serde(default)]
    camera_reader_version: u8,
}

#[derive(Debug, Serialize, Deserialize)]
struct Sidecars {
    directories: Vec<(PathBuf, SystemTime)>,
    paths: Vec<PathBuf>,
    /// How they were found: 1 leaves out `.SMI` files that aren't SAMI
    /// subtitles (Sony's XDCAM clip information beside each clip).
    #[serde(default)]
    version: u8,
}

#[derive(Debug, Serialize, Deserialize)]
struct VideoFormat {
    stream: usize,
    pixel_format: String,
    bit_depth: Option<i32>,
    color_primaries: Option<String>,
    color_transfer: Option<String>,
    color_space: Option<String>,
    color_range: Option<String>,
}

impl Metadata {
    fn refresh_camera(&mut self, path: &Path) -> bool {
        let stamps = super::camera_metadata::candidates(path);
        // Version 2: the camera's serial number; 3: its timecode.
        if self.camera_reader_version == 3 && self.camera_sidecars.as_ref() == Some(&stamps) {
            return false;
        }
        self.info.camera = super::camera_metadata::read_for_media(path, &stamps);
        self.camera_reader_version = 3;
        self.camera_sidecars = Some(stamps);
        true
    }

    /// Only the playlist subtitle indicator needs sidecars, and only when
    /// there is no embedded subtitle stream. Directory timestamps let us
    /// avoid repeating the directory scan for unchanged media.
    fn refresh_sidecars(&mut self, path: &Path) -> bool {
        if self.video_stream.is_none() || self.info.tracks.iter().any(|t| t.kind == TrackKind::Subtitle) {
            return false;
        }
        let Some(parent) = path.parent() else { return false };
        let mut directories = Vec::new();
        let mut stamp = |dir: &Path| {
            let Ok(meta) = std::fs::metadata(dir) else { return false };
            if !meta.is_dir() {
                return false;
            }
            let Ok(modified) = meta.modified() else { return false };
            directories.push((dir.to_owned(), modified));
            true
        };
        if !stamp(parent) {
            return false;
        }
        for name in ["Subs", "subs", "Subtitles", "subtitles"] {
            let dir = parent.join(name);
            if stamp(&dir) {
                stamp(&dir.join(path.file_stem().unwrap_or_default()));
            }
        }
        if self.sidecars.as_ref().is_some_and(|s| s.directories == directories && s.version == 1) {
            return false;
        }
        self.sidecars =
            Some(Sidecars { directories, paths: super::subs::find_sidecar_subtitles(path, &[]), version: 1 });
        true
    }

    fn result(self, cfg: &EngineConfig, source_validated: bool) -> ProbeResult {
        let preferred_audio = cfg.audio_langs.iter().find_map(|lang| {
            self.info.tracks_of(TrackKind::Audio).find_map(|track| {
                if track.language.as_deref().is_some_and(|l| language_matches(l, lang)) {
                    demux::stream_index(Some(track.id))
                } else {
                    None
                }
            })
        });
        let audio_stream = if self.info.seekable { preferred_audio.or(self.default_audio_stream) } else { None };
        let has_subtitles = self.info.tracks.iter().any(|t| t.kind == TrackKind::Subtitle)
            || self.sidecars.as_ref().is_some_and(|s| !s.paths.is_empty());
        ProbeResult {
            duration: self.info.duration,
            video_stream: self.video_stream,
            audio_stream,
            has_subtitles,
            title: self.info.title,
            artist: self.info.artist,
            source_validated,
        }
    }
}

/// Generation workers require an accessible source; never use an offline hit.
pub fn probe(source: &MediaSource, cfg: &EngineConfig) -> Option<ProbeResult> {
    probe_cached(source, cfg, false)
}

/// Capture metadata, stream choices and source timecode for sequence creation.
pub(crate) fn sequence_media(path: &Path, cfg: &EngineConfig) -> Option<(ProbeResult, MediaInfo, Option<String>)> {
    let source = MediaSource::File(path.to_owned());
    let (mut metadata, timecode) = read_media(&source, cfg, true)?;
    metadata.refresh_camera(path);
    let info = metadata.info.clone();
    // XDCAM clips have no timecode track, but the camera's metadata has it,
    // and editors (Resolve) find the clip by it.
    let timecode = timecode.or_else(|| info.camera.as_ref().and_then(|camera| camera.timecode.clone()));
    Some((metadata.result(cfg, true), info, timecode))
}

/// Read only the local cache, without touching the source file. This pass
/// lets a whole playlist become browsable even if a NAS is slow or offline.
pub fn cached_playlist(source: &MediaSource, cfg: &EngineConfig) -> Option<ProbeResult> {
    let MediaSource::File(path) = source else { return None };
    Some(cache::snapshot(path, &cache::directory())?.result(cfg, false))
}

/// A line on a file's video and one on its sound (`H264 · 1920×1080 ·
/// 25 fps · 10-bit`, `AAC · 48 kHz · stereo`), from the probe cache alone;
/// remembered, as playlist hover cards ask on every frame.
pub fn cached_summary(path: &Path) -> Option<(Option<String>, Option<String>)> {
    type Summary = (Option<String>, Option<String>);
    type Memo = HashMap<PathBuf, (Option<SystemTime>, Option<Summary>)>;
    static MEMO: parking_lot::Mutex<Option<Memo>> = parking_lot::Mutex::new(None);
    // Remembered while the file is unchanged (an image sequence's new rate).
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    if let Some((when, found)) = MEMO.lock().as_ref().and_then(|m| m.get(path).cloned())
        && when == modified
    {
        return found;
    }
    let summary = cache::snapshot(path, &cache::directory()).map(|m| {
        let video = m
            .video_stream
            .and_then(|i| m.info.tracks.iter().find(|t| t.id == TrackId::Stream(i)))
            .filter(|t| !t.is_cover_art)
            .map(|t| {
                let mut parts = vec![codec_label(&t.codec)];
                if t.width > 0 && t.height > 0 {
                    parts.push(format!("{}×{}", t.width, t.height));
                }
                if t.fps > 0.0 && t.fps < 1000.0 {
                    let fps = (t.fps * 1000.0).round() / 1000.0;
                    parts.push(format!("{fps} fps"));
                }
                if let Some(bits) =
                    m.video_formats.iter().find(|f| Some(f.stream) == m.video_stream).and_then(|f| f.bit_depth)
                {
                    parts.push(format!("{bits}-bit"));
                }
                parts.join(" · ")
            });
        let audio = m
            .default_audio_stream
            .and_then(|i| m.info.tracks.iter().find(|t| t.id == TrackId::Stream(i)))
            .or_else(|| m.info.tracks.iter().find(|t| t.kind == TrackKind::Audio))
            .map(|t| {
                let mut parts = vec![codec_label(&t.codec)];
                // PCM's label has its bits already.
                if t.audio_bits > 0 && !t.codec.starts_with("pcm_") {
                    parts.push(format!("{}-bit", t.audio_bits));
                }
                if t.sample_rate > 0 {
                    let khz = t.sample_rate as f64 / 1000.0;
                    parts.push(format!("{} kHz", (khz * 10.0).round() / 10.0));
                }
                match (t.channel_layout.as_str(), t.channels) {
                    ("", 1) => parts.push("mono".into()),
                    ("", 2) => parts.push("stereo".into()),
                    ("", n) if n > 0 => parts.push(format!("{n} ch")),
                    ("", _) => {}
                    (layout, _) => parts.push(layout.to_owned()),
                }
                parts.join(" · ")
            });
        (video, audio)
    });
    // Not remembered before the file is probed.
    if summary.is_some() {
        MEMO.lock().get_or_insert_with(HashMap::new).insert(path.to_path_buf(), (modified, summary.clone()));
    }
    summary
}

/// Everything that matters of what a file holds, from the probe cache alone
/// (`None` when it isn't in it): a line on its video (codec, size, rate,
/// bit depth and chroma, gamma and color space, bitrate) and one on its
/// sound (codec, bits, rate, channels, bitrate). A sequence's "extended
/// info" on its cameras.
pub(crate) fn cached_details(path: &Path) -> Option<(Option<String>, Option<String>)> {
    type Details = (Option<String>, Option<String>);
    type Memo = HashMap<PathBuf, (Option<SystemTime>, Details)>;
    static MEMO: parking_lot::Mutex<Option<Memo>> = parking_lot::Mutex::new(None);
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    if let Some((when, found)) = MEMO.lock().as_ref().and_then(|m| m.get(path).cloned())
        && when == modified
    {
        return Some(found);
    }
    let Some(m) = cache::snapshot(path, &cache::directory()) else {
        // Not probed yet (a camera's file only played): probed once in the
        // background, and shown from the next redraw.
        static ASKED: parking_lot::Mutex<Option<std::collections::HashSet<PathBuf>>> = parking_lot::Mutex::new(None);
        if ASKED.lock().get_or_insert_with(Default::default).insert(path.to_path_buf()) {
            let source = MediaSource::File(path.to_path_buf());
            let _ = std::thread::Builder::new().name("probe-details".into()).spawn(move || {
                probe_playlist(&source, &EngineConfig::default());
            });
        }
        return None;
    };
    let rate = |bits: i64| {
        if bits >= 10_000_000 {
            format!("{:.0} Mbit/s", bits as f64 / 1e6)
        } else if bits >= 1_000_000 {
            format!("{:.1} Mbit/s", bits as f64 / 1e6)
        } else if bits > 0 {
            format!("{:.0} kbit/s", bits as f64 / 1e3)
        } else {
            String::new()
        }
    };
    let video_track = m
        .video_stream
        .and_then(|i| m.info.tracks.iter().find(|t| t.id == TrackId::Stream(i)))
        .filter(|t| !t.is_cover_art);
    let audio_tracks: Vec<_> = m.info.tracks.iter().filter(|t| t.kind == TrackKind::Audio).collect();
    let video = video_track.map(|t| {
        let mut parts = vec![codec_label(&t.codec)];
        if t.width > 0 && t.height > 0 {
            parts.push(format!("{}×{}", t.width, t.height));
        }
        if t.fps > 0.0 && t.fps < 1000.0 {
            parts.push(format!("{} fps", (t.fps * 1000.0).round() / 1000.0));
        }
        let format = m.video_formats.iter().find(|f| Some(f.stream) == m.video_stream);
        if let Some(f) = format {
            let chroma = chroma_of(&f.pixel_format);
            match (f.bit_depth, chroma) {
                (Some(bits), Some(chroma)) => parts.push(format!("{bits}-bit {chroma}")),
                (Some(bits), None) => parts.push(format!("{bits}-bit")),
                (None, Some(chroma)) => parts.push(chroma.to_owned()),
                (None, None) => {}
            }
        }
        // The camera's own words for its gamma and gamut (S-Log3 /
        // S-Gamut3.Cine) say more than the container's tags (BT.709).
        let look = super::audio_alignment::picture_look(&m.info).or_else(|| {
            let gamma =
                format.and_then(|f| f.color_transfer.as_deref()).filter(|t| *t != "unknown").map(transfer_label);
            let gamut =
                format.and_then(|f| f.color_primaries.as_deref()).filter(|p| *p != "unknown").map(primaries_label);
            match (gamma, gamut) {
                (Some(gamma), Some(gamut)) if gamma == gamut => Some(gamma),
                (Some(gamma), Some(gamut)) => Some(format!("{gamma} / {gamut}")),
                (one, other) => one.or(other),
            }
        });
        parts.extend(look);
        if format.and_then(|f| f.color_range.as_deref()) == Some("pc") {
            parts.push("full range".into());
        }
        // A stream's own bitrate, else the file's less its sound's.
        let audio_bits: i64 = audio_tracks.iter().map(|a| a.bitrate.max(0)).sum();
        let bits = if t.bitrate > 0 { t.bitrate } else { (m.info.bitrate - audio_bits).max(0) };
        let bits = rate(bits);
        if !bits.is_empty() {
            parts.push(bits);
        }
        parts.join(" · ")
    });
    let audio = m
        .default_audio_stream
        .and_then(|i| audio_tracks.iter().find(|t| t.id == TrackId::Stream(i)).copied())
        .or_else(|| audio_tracks.first().copied())
        .map(|t| {
            let mut parts = vec![codec_label(&t.codec)];
            if t.audio_bits > 0 && !t.codec.starts_with("pcm_") {
                parts.push(format!("{}-bit", t.audio_bits));
            }
            if t.sample_rate > 0 {
                let khz = t.sample_rate as f64 / 1000.0;
                parts.push(format!("{} kHz", (khz * 10.0).round() / 10.0));
            }
            match t.channels {
                1 => parts.push("mono".into()),
                2 => parts.push("stereo".into()),
                n if n > 0 => parts.push(format!("{n} ch")),
                _ => {}
            }
            // Several streams (a PXW-X200's four mono ones): say so.
            if audio_tracks.len() > 1 {
                parts.push(format!("{} streams", audio_tracks.len()));
            }
            let bits = rate(if m.video_stream.is_none() && t.bitrate <= 0 { m.info.bitrate } else { t.bitrate });
            if !bits.is_empty() {
                parts.push(bits);
            }
            parts.join(" · ")
        });
    let details = (video, audio);
    MEMO.lock().get_or_insert_with(HashMap::new).insert(path.to_path_buf(), (modified, details.clone()));
    Some(details)
}

/// The picture a file carries as its cover, encoded (JPEG or PNG).
pub fn embedded_cover(path: &Path) -> Option<Vec<u8>> {
    demux::embedded_cover(path)
}

/// A pixel format's chroma subsampling (`yuv422p10le` → 4:2:2).
fn chroma_of(pixel_format: &str) -> Option<&'static str> {
    let f = pixel_format;
    Some(if f.starts_with("nv12") || f.starts_with("p010") || f.starts_with("p016") || f.contains("420") {
        "4:2:0"
    } else if f.starts_with("nv16") || f.starts_with("p210") || f.starts_with("y210") || f.contains("422") {
        "4:2:2"
    } else if f.contains("444") || f.starts_with("gbr") || f.starts_with("rgb") || f.starts_with("bgr") {
        "4:4:4"
    } else if f.contains("411") {
        "4:1:1"
    } else if f.starts_with("gray") {
        "mono"
    } else {
        return None;
    })
}

/// FFmpeg's name of a transfer function as people know it.
fn transfer_label(transfer: &str) -> String {
    match transfer {
        "bt709" => "Rec.709".into(),
        "bt2020-10" | "bt2020-12" => "Rec.2020".into(),
        "smpte170m" | "bt470bg" => "Rec.601".into(),
        "smpte2084" => "PQ".into(),
        "arib-std-b67" => "HLG".into(),
        "iec61966-2-1" => "sRGB".into(),
        "iec61966-2-4" => "xvYCC".into(),
        "linear" => "Linear".into(),
        other => other.to_owned(),
    }
}

/// FFmpeg's name of color primaries as people know them.
fn primaries_label(primaries: &str) -> String {
    match primaries {
        "bt709" => "Rec.709".into(),
        "bt2020" => "Rec.2020".into(),
        "smpte170m" | "bt470bg" => "Rec.601".into(),
        "smpte432" => "Display P3".into(),
        "smpte431" => "DCI-P3".into(),
        other => other.to_owned(),
    }
}

/// A codec's name as people know it (`h264` → `H.264`, `pcm_s24le` →
/// `PCM 24-bit`).
fn codec_label(codec: &str) -> String {
    match codec {
        "h264" => "H.264".into(),
        "hevc" => "HEVC".into(),
        "mpeg2video" => "MPEG-2".into(),
        "mpeg4" => "MPEG-4".into(),
        "prores" => "ProRes".into(),
        "dnxhd" => "DNxHD".into(),
        "vorbis" | "opus" => {
            let mut c = codec.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        }
        "eac3" => "E-AC-3".into(),
        "ac3" => "AC-3".into(),
        c if c.starts_with("pcm_") => {
            let bits: String = c.chars().filter(|ch| ch.is_ascii_digit()).collect();
            let float = c.contains("_f");
            match (bits.is_empty(), float) {
                (true, _) => "PCM".into(),
                (false, true) => format!("PCM {bits}-bit float"),
                (false, false) => format!("PCM {bits}-bit"),
            }
        }
        c => c.to_uppercase(),
    }
}

/// The camera metadata and whether the video is flagged full range, from the
/// probe cache alone (`None` when the file isn't in it): what the color
/// transform needs, without opening the file again.
pub(crate) fn cached_color(path: &Path) -> Option<(Option<CameraMetadata>, bool)> {
    let metadata = cache::snapshot(path, &cache::directory())?;
    let full_range = metadata
        .video_formats
        .iter()
        .find(|f| Some(f.stream) == metadata.video_stream)
        .is_some_and(|f| f.color_range.as_deref() == Some("pc"));
    Some((metadata.info.camera, full_range))
}

/// What the probe cache knows of a file (`None` when it isn't in it), without
/// opening the file.
pub(crate) fn cached_info(path: &Path) -> Option<MediaInfo> {
    Some(cache::snapshot(path, &cache::directory())?.info)
}

/// Only the cached duration, without stream selection, source stat or FFmpeg.
/// Metadata uses zero as the unknown-duration sentinel; a runtime caller can
/// separately supply an explicitly known zero to a playlist summary.
pub(crate) fn cached_duration(source: &MediaSource) -> Option<f64> {
    let MediaSource::File(path) = source else { return None };
    let metadata = cache::snapshot(path, &cache::directory())?;
    let duration = metadata.info.duration;
    (!metadata.info.is_live && duration.is_finite() && duration > 0.0).then_some(duration)
}

/// Playlist browsing may use the last known metadata of an offline source.
pub fn probe_playlist(source: &MediaSource, cfg: &EngineConfig) -> Option<ProbeResult> {
    probe_cached(source, cfg, true)
}

fn probe_cached(source: &MediaSource, cfg: &EngineConfig, allow_offline: bool) -> Option<ProbeResult> {
    let MediaSource::File(path) = source else { return None };
    if crate::sequence::is_sequence_path(path) {
        return probe_sequence(path);
    }
    let directory = cache::directory();
    let (metadata, source_validated) =
        cache::load_or_probe(path, &directory, allow_offline, || read_metadata(source, cfg))?;
    Some(metadata.result(cfg, source_validated))
}

/// A sequence (FFmpeg can't open it): its length, and pictures (put
/// together from its cameras' files) as if it had a video stream.
fn probe_sequence(path: &Path) -> Option<ProbeResult> {
    let sequence = crate::sequence::Sequence::load(path).ok()?;
    let duration = sequence.duration();
    (duration > 0.0).then(|| ProbeResult {
        duration,
        video_stream: sequence.tracks.iter().any(|t| t.video).then_some(0),
        audio_stream: None,
        has_subtitles: false,
        title: Some(sequence.name).filter(|n| !n.is_empty()),
        artist: None,
        source_validated: true,
    })
}

fn read_metadata(source: &MediaSource, cfg: &EngineConfig) -> Option<Metadata> {
    read_media(source, cfg, false).map(|(metadata, _)| metadata)
}

fn read_media(
    source: &MediaSource,
    cfg: &EngineConfig,
    timecode_requested: bool,
) -> Option<(Metadata, Option<String>)> {
    let ic = demux::open_input(source, cfg, None).ok()?;
    let mut info = demux::build_media_info(&ic, source);
    // FFmpeg can report missing chapter timestamps. Do not write non-finite
    // values that would deserialize as invalid JSON numbers on the next load.
    info.chapters.retain(|chapter| chapter.start.is_finite() && chapter.end.is_finite());
    let mut defaults = cfg.clone();
    defaults.audio_langs.clear();
    let selected = demux::choose_tracks(&ic, &info, &defaults);
    let video_stream = match selected.video {
        Some(TrackId::Stream(i))
            if info.tracks.iter().any(|t| t.id == TrackId::Stream(i) && !t.is_cover_art) && info.seekable =>
        {
            Some(i)
        }
        _ => None,
    };
    let default_audio_stream = match selected.audio {
        Some(TrackId::Stream(i)) if info.seekable => Some(i),
        _ => None,
    };
    // Codec parameters are already available after probing; no extra decoding.
    let video_formats = info
        .tracks_of(TrackKind::Video)
        .filter_map(|track| {
            let TrackId::Stream(stream) = track.id else { return None };
            unsafe {
                let par = &*(*ic.stream(stream)).codecpar;
                let bit_depth = if par.bits_per_raw_sample > 0 {
                    Some(par.bits_per_raw_sample)
                } else if par.format >= 0 {
                    let desc = ff::av_pix_fmt_desc_get(std::mem::transmute::<i32, ff::AVPixelFormat>(par.format));
                    if desc.is_null() || (*desc).nb_components == 0 { None } else { Some((*desc).comp[0].depth) }
                } else {
                    None
                };
                Some(VideoFormat {
                    stream,
                    pixel_format: av::pix_fmt_name(par.format),
                    bit_depth,
                    color_primaries: av::from_cstr(ff::av_color_primaries_name(par.color_primaries)),
                    color_transfer: av::from_cstr(ff::av_color_transfer_name(par.color_trc)),
                    color_space: av::from_cstr(ff::av_color_space_name(par.color_space)),
                    color_range: av::from_cstr(ff::av_color_range_name(par.color_range)),
                })
            }
        })
        .collect();
    let timecode = video_stream.filter(|_| timecode_requested).and_then(|stream| unsafe {
        av::dict_get((*ic.stream(stream)).metadata, "timecode")
            .or_else(|| av::dict_get((*ic.0).metadata, "timecode"))
            .or_else(|| {
                (0..ic.nb_streams()).find_map(|index| {
                    let track = &*ic.stream(index);
                    // MOV timecode tracks and Sony RTMD tracks both expose
                    // their start label through a data stream's metadata.
                    if (*track.codecpar).codec_type == ff::AVMediaType::AVMEDIA_TYPE_DATA {
                        av::dict_get(track.metadata, "timecode")
                    } else {
                        None
                    }
                })
            })
    });
    Some((
        Metadata {
            info,
            video_stream,
            default_audio_stream,
            sidecars: None,
            video_formats,
            camera_sidecars: None,
            camera_reader_version: 0,
        },
        timecode,
    ))
}

/// Inspect a benchmark fixture without touching the persistent metadata cache.
#[cfg(test)]
pub(crate) fn benchmark_media_info(
    path: &Path,
    cfg: &EngineConfig,
) -> anyhow::Result<(MediaInfo, Option<usize>, Option<usize>)> {
    let source = MediaSource::File(path.to_owned());
    let ic = demux::open_input(&source, cfg, None)?;
    let info = demux::build_media_info(&ic, &source);
    anyhow::ensure!(info.seekable, "benchmark fixture must be seekable");
    let selected = demux::choose_tracks(&ic, &info, cfg);
    Ok((info, demux::stream_index(selected.video), demux::stream_index(selected.audio)))
}

#[cfg(test)]
mod summary_tests {
    #[test]
    fn codec_labels() {
        assert_eq!(super::codec_label("h264"), "H.264");
        assert_eq!(super::codec_label("pcm_s24le"), "PCM 24-bit");
        assert_eq!(super::codec_label("pcm_f32le"), "PCM 32-bit float");
        assert_eq!(super::codec_label("opus"), "Opus");
        assert_eq!(super::codec_label("aac"), "AAC");
        assert_eq!(super::codec_label("flac"), "FLAC");
    }
}
