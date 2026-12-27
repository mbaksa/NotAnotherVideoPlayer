//! Image sequences: numbered pictures in a folder (`render_0001.png`,
//! `render_0002.png`, …) played as a video.
//!
//! When pictures are added to a playlist and enough of them in their folder
//! share the name around an unbroken run of numbers, NAVP writes a timeline
//! of its own for them, an OpenTimelineIO file with one clip whose media is
//! an `ImageSequenceReference` (OTIO's own way to name such a run), and adds
//! that instead of the pictures. It goes where NAVP's sequences go
//! (`navp_files`), never among the user's files. The frame rate and whether
//! it loops are kept in it, so they can be changed for that sequence.
//!
//! The engine plays such a file with FFmpeg's `image2` demuxer, as one
//! video stream; it is not a multicam sequence (`sequence::is_sequence_path`
//! leaves it out).

use crate::engine::MediaSource;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// Picture formats FFmpeg's `image2` demuxer reads.
pub const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "tif", "tiff", "exr", "dpx", "bmp", "tga", "webp", "jp2", "j2k", "jxl", "ppm", "pgm", "pnm",
    "pam", "sgi", "hdr", "qoi",
];

/// Frame rates offered for a sequence (and in Preferences).
pub const RATES: &[f64] =
    &[1.0, 2.0, 5.0, 8.0, 10.0, 12.0, 15.0, 23.976, 24.0, 25.0, 29.97, 30.0, 48.0, 50.0, 59.94, 60.0, 100.0, 120.0];

/// `25`, `23.976`
pub fn rate_label(rate: f64) -> String {
    let text = format!("{rate:.3}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[derive(Clone, Copy, Debug)]
struct Config {
    enabled: bool,
    fps: f64,
    min_frames: u64,
}

static CONFIG: Mutex<Config> = Mutex::new(Config { enabled: true, fps: 25.0, min_frames: 10 });

/// Sets whether numbered pictures become sequences, their frame rate and
/// how many pictures make one (from the settings).
pub fn configure(enabled: bool, fps: f64, min_frames: u32) {
    let mut config = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    *config = Config { enabled, fps: if fps > 0.0 { fps } else { 25.0 }, min_frames: u64::from(min_frames.max(2)) };
}

fn config() -> Config {
    *CONFIG.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn is_image_path(path: &Path) -> bool {
    path.extension().is_some_and(|ext| IMAGE_EXTS.contains(&ext.to_string_lossy().to_ascii_lowercase().as_str()))
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImageSequence {
    pub dir: PathBuf,
    /// The name before the number and after it (the extension included).
    pub prefix: String,
    pub suffix: String,
    pub first: u64,
    pub count: u64,
    /// Digits of every number, zeros in front; 0 for numbers written as
    /// they are (`9`, `10`).
    pub padding: usize,
    pub rate: f64,
    pub looped: bool,
    /// How long the last picture stays (ms) before the sequence ends or
    /// loops; the sequence is that much longer.
    pub hold_ms: u32,
    /// Its own backdrop for transparent pictures; `None`: the settings'.
    pub backdrop: Option<crate::engine::Backdrop>,
}

impl ImageSequence {
    /// The last picture's hold in frames.
    pub fn hold_frames(&self) -> u64 {
        (self.hold_ms as f64 / 1000.0 * self.rate).round() as u64
    }

    pub fn last(&self) -> u64 {
        self.first + self.count.saturating_sub(1)
    }

    fn number(&self, n: u64) -> String {
        format!("{n:0width$}", width = self.padding)
    }

    pub fn frame_path(&self, n: u64) -> PathBuf {
        self.dir.join(format!("{}{}{}", self.prefix, self.number(n), self.suffix))
    }

    /// The `image2` pattern of its file names (`%` in the names doubled).
    pub fn pattern(&self) -> PathBuf {
        let number = if self.padding > 0 { format!("%0{}d", self.padding) } else { "%d".to_owned() };
        self.dir.join(format!("{}{number}{}", self.prefix.replace('%', "%%"), self.suffix.replace('%', "%%")))
    }

    /// `render_[0001-0240].png`
    pub fn name(&self) -> String {
        // Pictures named by numbers alone (`0001.exr`) take their folder's
        // name in front: `Spin 01 [0001-0120].exr`.
        if !self.prefix.chars().any(char::is_alphanumeric)
            && let Some(folder) = self.dir.file_name().map(|n| n.to_string_lossy())
        {
            let between = if self.prefix.is_empty() { " " } else { self.prefix.as_str() };
            return format!("{folder}{between}{}", self.range_name());
        }
        format!("{}{}", self.prefix, self.range_name())
    }

    /// `[0001-0120].exr`: the range and the suffix.
    fn range_name(&self) -> String {
        format!("[{}-{}]{}", self.number(self.first), self.number(self.last()), self.suffix)
    }

    /// The same pictures (whatever the rate, loop or how many there are now).
    fn same_pictures(&self, other: &ImageSequence) -> bool {
        self.dir == other.dir
            && self.prefix == other.prefix
            && self.suffix == other.suffix
            && self.padding == other.padding
            && self.first == other.first
    }

    fn contains(&self, path: &Path) -> bool {
        path.parent() == Some(self.dir.as_path())
            && path.file_name().and_then(|n| split_number(&n.to_string_lossy())).is_some_and(
                |(prefix, digits, suffix)| {
                    prefix == self.prefix
                        && suffix == self.suffix
                        && digits.parse::<u64>().is_ok_and(|n| (self.first..=self.last()).contains(&n))
                },
            )
    }

    /// The clip's timecode in frames. Resolve gives a run of pictures
    /// without timecode of their own 00:00:00:00 at its first picture,
    /// whatever their numbers: starting at 1 lost the first picture there
    /// and repeated the last, and a number past 24 hours finds no clip.
    fn start_timecode(&self) -> u64 {
        0
    }

    /// The sequence as a timeline Resolve imports: one clip whose media is
    /// the run written as Resolve names it (`/dir/render_[0001-0240].png`),
    /// with the numbering NAVP keeps in its metadata.
    pub fn to_otio(&self) -> Value {
        let time = |value: u64| json!({ "OTIO_SCHEMA": "RationalTime.1", "rate": self.rate, "value": value as f64 });
        let range = json!({
            "OTIO_SCHEMA": "TimeRange.1", "start_time": time(self.start_timecode()), "duration": time(self.count)
        });
        let name = self.name();
        // The pictures' own names (`0001.exr` … as `[0001-0120].exr`): the
        // name with the folder's in front is the sequence's, not a path.
        let files = format!("{}{}", self.prefix, self.range_name());
        json!({
            "OTIO_SCHEMA": "Timeline.1",
            "name": name,
            "global_start_time": null,
            "metadata": { "navp": { "image_sequence": {
                "loop": self.looped,
                "hold_ms": self.hold_ms,
                "backdrop": self.backdrop.map(|b| b.to_text()),
                "prefix": self.prefix,
                "suffix": self.suffix,
                "first": self.first,
                "padding": self.padding,
            } } },
            "tracks": {
                "OTIO_SCHEMA": "Stack.1",
                "name": "",
                "children": [{
                    "OTIO_SCHEMA": "Track.1",
                    "name": "Video 1",
                    "kind": "Video",
                    "children": [{
                        "OTIO_SCHEMA": "Clip.2",
                        "name": name,
                        "source_range": range,
                        "effects": [],
                        "markers": [],
                        "enabled": true,
                        "media_references": {
                            "DEFAULT_MEDIA": {
                                "OTIO_SCHEMA": "ExternalReference.1",
                                "name": files,
                                "target_url": self.dir.join(&files).to_string_lossy(),
                                "available_range": range,
                                "available_image_bounds": null,
                                "metadata": {},
                            }
                        },
                        "active_media_reference_key": "DEFAULT_MEDIA",
                        "metadata": {},
                    }],
                    "metadata": {},
                }],
                "metadata": {},
            },
        })
    }

    /// A timeline whose only clip is an image sequence: NAVP's own, one
    /// written as Resolve does (`render_[0001-0240].png`), or one with
    /// OTIO's `ImageSequenceReference`. Only NAVP's loop.
    pub fn from_otio(json: &Value, base: &Path) -> Option<Self> {
        if !json["OTIO_SCHEMA"].as_str().is_some_and(|s| s.starts_with("Timeline.")) {
            return None;
        }
        let clips: Vec<&Value> = json["tracks"]["children"]
            .as_array()?
            .iter()
            .flat_map(|track| track["children"].as_array().into_iter().flatten())
            .filter(|child| child["OTIO_SCHEMA"].as_str().is_some_and(|s| s.starts_with("Clip.")))
            .collect();
        let [clip] = clips.as_slice() else { return None };
        let references = &clip["media_references"];
        let key = clip["active_media_reference_key"].as_str().unwrap_or("DEFAULT_MEDIA");
        let media = references.get(key).or_else(|| clip.get("media_reference"))?;
        let looped = json["metadata"]["navp"]["image_sequence"]["loop"].as_bool().unwrap_or(false);
        let hold_ms = json["metadata"]["navp"]["image_sequence"]["hold_ms"].as_u64().unwrap_or(0) as u32;
        let backdrop = json["metadata"]["navp"]["image_sequence"]["backdrop"]
            .as_str()
            .and_then(crate::engine::Backdrop::from_text);
        let schema = media["OTIO_SCHEMA"].as_str().unwrap_or("");
        let local = |target: &str| {
            url::Url::parse(target)
                .ok()
                .filter(|u| u.scheme() == "file")
                .and_then(|u| u.to_file_path().ok())
                .unwrap_or_else(
                    || if Path::new(target).is_relative() { base.join(target) } else { PathBuf::from(target) },
                )
        };
        if schema.starts_with("ExternalReference.") {
            let path = local(media["target_url"].as_str()?);
            let rate = media["available_range"]["duration"]["rate"]
                .as_f64()
                .or_else(|| clip["source_range"]["duration"]["rate"].as_f64())
                .filter(|r| *r > 0.0)?;
            let mut seq = from_bracketed(&path, rate)?;
            // NAVP's own: the numbering as it was found.
            let navp = &json["metadata"]["navp"]["image_sequence"];
            // NAVP's own: the numbering as it was found. Its names win over
            // the path's (a few files were written with the sequence's name,
            // folder in front, as the path).
            if let (Some(prefix), Some(suffix)) = (navp["prefix"].as_str(), navp["suffix"].as_str())
                && navp["first"].as_u64() == Some(seq.first)
                && suffix == seq.suffix
            {
                seq.prefix = prefix.to_owned();
                if let Some(padding) = navp["padding"].as_u64() {
                    seq.padding = padding as usize;
                }
            }
            seq.looped = looped;
            seq.hold_ms = hold_ms;
            seq.backdrop = backdrop;
            return Some(seq);
        }
        if !schema.starts_with("ImageSequenceReference.") {
            return None;
        }
        if media["frame_step"].as_u64().unwrap_or(1) != 1 {
            return None;
        }
        let rate = media["rate"].as_f64().filter(|r| *r > 0.0)?;
        let dir = local(media["target_url_base"].as_str()?);
        let first = media["start_frame"].as_u64().unwrap_or(0);
        let range = &media["available_range"]["duration"];
        let count = range["value"]
            .as_f64()
            .or_else(|| clip["source_range"]["duration"]["value"].as_f64())
            .filter(|c| *c >= 1.0)? as u64;
        Some(ImageSequence {
            dir,
            prefix: media["name_prefix"].as_str().unwrap_or("").to_owned(),
            suffix: media["name_suffix"].as_str().unwrap_or("").to_owned(),
            first,
            count,
            padding: media["frame_zero_padding"].as_u64().unwrap_or(0) as usize,
            rate,
            looped,
            hold_ms,
            backdrop,
        })
    }
}

/// `/dir/render_[0001-0240].png`, a run of pictures as Resolve names it.
fn from_bracketed(path: &Path, rate: f64) -> Option<ImageSequence> {
    let name = path.file_name()?.to_str()?;
    let open = name.rfind('[')?;
    let close = open + name[open..].find(']')?;
    let (from, to) = name[open + 1..close].split_once('-')?;
    let all_digits = |s: &str| !s.is_empty() && s.len() <= 12 && s.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(from) || !all_digits(to) {
        return None;
    }
    let (first, last): (u64, u64) = (from.parse().ok()?, to.parse().ok()?);
    if last < first {
        return None;
    }
    // Numbers of one width with zeros in front are padded to it.
    let padding = if from.len() == to.len() && from.len() > 1 { from.len() } else { 0 };
    Some(ImageSequence {
        dir: path.parent()?.to_path_buf(),
        prefix: name[..open].to_owned(),
        suffix: name[close + 1..].to_owned(),
        first,
        count: last - first + 1,
        padding,
        rate,
        looped: false,
        hold_ms: 0,
        backdrop: None,
    })
}

/// `render_0042.png` → (`render_`, `0042`, `.png`): the last run of digits
/// before the extension.
fn split_number(file_name: &str) -> Option<(String, String, String)> {
    let (stem, ext) = match file_name.rfind('.') {
        Some(dot) if dot > 0 => (&file_name[..dot], &file_name[dot..]),
        _ => return None,
    };
    let digits_at = stem.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let digits = &stem[digits_at..];
    if digits.is_empty() || digits.len() > 12 {
        return None;
    }
    Some((stem[..digits_at].to_owned(), digits.to_owned(), ext.to_owned()))
}

/// The run of numbered pictures `path` belongs to, if its folder holds at
/// least `min_frames` of them without a gap.
pub fn find(path: &Path, min_frames: u64, rate: f64) -> Option<ImageSequence> {
    let dir = path.parent()?;
    let (prefix, digits, suffix) = split_number(&path.file_name()?.to_string_lossy())?;
    let picked: u64 = digits.parse().ok()?;
    // Numbers written to one width (zeros in front), or as they are.
    let padded = digits.len() > 1 && digits.starts_with('0');
    let mut numbers = Vec::new();
    let mut widths_differ = false;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        let Some((p, d, s)) = split_number(&name.to_string_lossy()) else { continue };
        if p != prefix || s != suffix {
            continue;
        }
        if d.len() != digits.len() {
            widths_differ = true;
            // Unpadded numbers have their own widths; padded ones don't.
            if padded || (d.len() > 1 && d.starts_with('0')) {
                continue;
            }
        }
        if let Ok(n) = d.parse::<u64>() {
            numbers.push(n);
        }
    }
    numbers.sort_unstable();
    numbers.dedup();
    let at = numbers.binary_search(&picked).ok()?;
    let mut start = at;
    while start > 0 && numbers[start - 1] + 1 == numbers[start] {
        start -= 1;
    }
    let mut end = at;
    while end + 1 < numbers.len() && numbers[end] + 1 == numbers[end + 1] {
        end += 1;
    }
    let count = (end - start + 1) as u64;
    if count < min_frames {
        return None;
    }
    let padding = if widths_differ && !padded { 0 } else { digits.len() };
    Some(ImageSequence {
        dir: dir.to_path_buf(),
        prefix,
        suffix,
        first: numbers[start],
        count,
        padding: if padding == 1 { 0 } else { padding },
        rate,
        looped: true,
        hold_ms: 0,
        backdrop: None,
    })
}

type Cached = (SystemTime, u64, Option<ImageSequence>);
static READ: Mutex<Option<HashMap<PathBuf, Cached>>> = Mutex::new(None);

/// The image sequence an `.otio` file holds, if that is all it holds
/// (cached while the file is unchanged).
pub fn read(path: &Path) -> Option<ImageSequence> {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("otio")) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let stamp = (meta.modified().ok()?, meta.len());
    let mut cache = READ.lock().unwrap_or_else(|e| e.into_inner());
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some((modified, len, seq)) = cache.get(path)
        && (*modified, *len) == stamp
    {
        return seq.clone();
    }
    let seq = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|json| ImageSequence::from_otio(&json, path.parent().unwrap_or(Path::new("."))));
    cache.insert(path.to_path_buf(), (stamp.0, stamp.1, seq.clone()));
    seq
}

pub fn is_image_sequence_file(path: &Path) -> bool {
    read(path).is_some()
}

/// Whether NAVP wrote this sequence file (only those are changed).
pub fn navp_made(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .is_some_and(|json| json["metadata"]["navp"]["image_sequence"].is_object())
}

/// Writes `seq`'s timeline where NAVP's sequences for its pictures go and
/// returns it. A file there for the same pictures is used again: with the
/// pictures counted anew, its rate and loop kept.
pub fn save_new(seq: &ImageSequence) -> anyhow::Result<PathBuf> {
    let (dir, _) = crate::navp_files::dir_for_writing(&seq.frame_path(seq.first), crate::navp_files::Kind::Sequences)?;
    // A file under the name sequences had before (no folder's name in
    // front) is used again too.
    let older = crate::navp_files::safe_file_name(&format!("{}{}", seq.prefix, seq.range_name()));
    for n in 1.. {
        let path = if n == 1 { dir.join(format!("{older}.otio")) } else { dir.join(format!("{older} - {n}.otio")) };
        if !path.exists() {
            break;
        }
        if let Some(old) = read(&path)
            && old.same_pictures(seq)
            && navp_made(&path)
        {
            let new = ImageSequence { count: seq.count, ..old.clone() };
            if new != old {
                write(&path, &new)?;
            } else {
                rewrite_if_older(&path)?;
            }
            return Ok(path);
        }
    }
    let stem = crate::navp_files::safe_file_name(&seq.name());
    for n in 1.. {
        let path = if n == 1 { dir.join(format!("{stem}.otio")) } else { dir.join(format!("{stem} - {n}.otio")) };
        if !path.exists() {
            write(&path, seq)?;
            return Ok(path);
        }
        if let Some(old) = read(&path)
            && old.same_pictures(seq)
            && navp_made(&path)
        {
            let new = ImageSequence { count: seq.count, ..old.clone() };
            if new != old {
                write(&path, &new)?;
            } else {
                rewrite_if_older(&path)?;
            }
            return Ok(path);
        }
    }
    unreachable!()
}

/// Writes a sequence file of NAVP's again if it is in an older form (the
/// one with OTIO's `ImageSequenceReference`, which Resolve doesn't read).
pub fn rewrite_if_older(path: &Path) -> anyhow::Result<()> {
    let Some(seq) = read(path) else { return Ok(()) };
    if !navp_made(path) {
        return Ok(());
    }
    let now: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    if now != seq.to_otio() {
        write(path, &seq)?;
    }
    Ok(())
}

/// Writes NAVP's own sequence file (a new rate, loop on or off).
pub fn write(path: &Path, seq: &ImageSequence) -> anyhow::Result<()> {
    let data = serde_json::to_vec_pretty(&seq.to_otio())?;
    crate::playlist::collections::storage::write_atomic(path, &data)?;
    Ok(())
}

/// Turns pictures being added into sequences: the first picture of a run
/// becomes its timeline, the rest of the run is left out.
#[derive(Default)]
pub struct Grouper {
    found: Vec<(ImageSequence, PathBuf)>,
}

pub enum Taken {
    /// The timeline to add in the picture's place.
    Sequence(MediaSource),
    /// A picture of a run already added.
    Covered,
    /// A picture of no run (or sequences are off).
    Single,
}

impl Grouper {
    pub fn take(&mut self, path: &Path) -> Taken {
        let config = config();
        if !config.enabled || !is_image_path(path) {
            return Taken::Single;
        }
        if self.found.iter().any(|(seq, _)| seq.contains(path)) {
            return Taken::Covered;
        }
        let Some(seq) = find(path, config.min_frames, config.fps) else { return Taken::Single };
        match save_new(&seq) {
            Ok(file) => {
                self.found.push((seq, file.clone()));
                Taken::Sequence(MediaSource::File(file))
            }
            Err(e) => {
                log::warn!("could not write the sequence of {}: {e:#}", path.display());
                Taken::Single
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An absolute path written the Unix way, on a drive on Windows.
    fn abs(unix: &str) -> PathBuf {
        PathBuf::from(if cfg!(windows) { format!("C:{unix}") } else { unix.to_owned() })
    }

    /// A file URL for an absolute path written the Unix way.
    fn file_url(unix: &str) -> String {
        format!("file://{}{unix}", if cfg!(windows) { "/C:" } else { "" })
    }

    fn folder(names: &[String]) -> PathBuf {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "navp-imgseq-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in names {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        dir
    }

    #[test]
    fn numbers_split_off_the_name() {
        assert_eq!(split_number("render_0042.png"), Some(("render_".into(), "0042".into(), ".png".into())));
        assert_eq!(split_number("12.exr"), Some(("".into(), "12".into(), ".exr".into())));
        assert_eq!(split_number("shot.v2.0101.dpx"), Some(("shot.v2.".into(), "0101".into(), ".dpx".into())));
        assert_eq!(split_number("cover.png"), None);
    }

    #[test]
    fn a_run_of_padded_pictures_is_found_up_to_its_gap() {
        let mut names: Vec<String> = (1..=30).map(|n| format!("a_{n:04}.png")).collect();
        names.extend((40..=60).map(|n| format!("a_{n:04}.png")));
        names.push("b_0001.png".into());
        let dir = folder(&names);
        let seq = find(&dir.join("a_0005.png"), 10, 25.0).unwrap();
        assert_eq!((seq.first, seq.count, seq.padding), (1, 30, 4));
        assert_eq!(seq.pattern(), dir.join("a_%04d.png"));
        assert_eq!(seq.name(), "a_[0001-0030].png");
        let numbers = ImageSequence { prefix: String::new(), ..seq.clone() };
        let folder_name = dir.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(numbers.name(), format!("{folder_name} [0001-0030].png"));
        let later = find(&dir.join("a_0050.png"), 10, 25.0).unwrap();
        assert_eq!((later.first, later.count), (40, 21));
        assert!(find(&dir.join("b_0001.png"), 10, 25.0).is_none());
        assert!(seq.contains(&dir.join("a_0030.png")) && !seq.contains(&dir.join("a_0040.png")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unpadded_numbers_make_a_run_too() {
        let names: Vec<String> = (8..=20).map(|n| format!("f{n}.jpg")).collect();
        let dir = folder(&names);
        let seq = find(&dir.join("f9.jpg"), 10, 24.0).unwrap();
        assert_eq!((seq.first, seq.count, seq.padding), (8, 13, 0));
        assert_eq!(seq.pattern(), dir.join("f%d.jpg"));
        assert_eq!(seq.frame_path(10), dir.join("f10.jpg"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_timeline_reads_back() {
        let seq = ImageSequence {
            dir: PathBuf::from("/tmp/a b%"),
            prefix: "x 100%_".into(),
            suffix: ".png".into(),
            first: 1001,
            count: 48,
            padding: 4,
            rate: 23.976,
            looped: true,
            hold_ms: 0,
            backdrop: None,
        };
        let back = ImageSequence::from_otio(&seq.to_otio(), Path::new("/")).unwrap();
        assert_eq!(back, seq);
        assert_eq!(back.pattern(), PathBuf::from("/tmp/a b%/x 100%%_%04d.png"));
    }

    #[test]
    fn numbers_alone_keep_their_files_path() {
        let seq = ImageSequence {
            dir: abs("/r/Spin 01"),
            prefix: String::new(),
            suffix: ".exr".into(),
            first: 1,
            count: 120,
            padding: 4,
            rate: 25.0,
            looped: false,
            hold_ms: 0,
            backdrop: None,
        };
        let otio = seq.to_otio();
        let clip = &otio["tracks"]["children"][0]["children"][0];
        assert_eq!(otio["name"], "Spin 01 [0001-0120].exr");
        let target = abs("/r/Spin 01").join("[0001-0120].exr");
        assert_eq!(clip["media_references"]["DEFAULT_MEDIA"]["target_url"], *target.to_string_lossy());
        assert_eq!(ImageSequence::from_otio(&otio, Path::new("/")).unwrap(), seq);
        // Written for a while with the sequence's name as the path: read
        // as the pictures they are.
        let mut broken = otio.clone();
        broken["tracks"]["children"][0]["children"][0]["media_references"]["DEFAULT_MEDIA"]["target_url"] =
            abs("/r/Spin 01").join("Spin 01 [0001-0120].exr").to_string_lossy().into();
        assert_eq!(ImageSequence::from_otio(&broken, Path::new("/")).unwrap(), seq);
    }

    #[test]
    fn resolve_finds_the_clip_from_its_first_picture() {
        let seq = ImageSequence {
            dir: abs("/data/p"),
            prefix: "IK2026-1920x".into(),
            suffix: ".png".into(),
            first: 10_800_001,
            count: 75,
            padding: 8,
            rate: 25.0,
            looped: true,
            hold_ms: 0,
            backdrop: None,
        };
        let otio = seq.to_otio();
        let clip = &otio["tracks"]["children"][0]["children"][0];
        assert_eq!(clip["source_range"]["start_time"]["value"].as_f64(), Some(0.0));
        let media = &clip["media_references"]["DEFAULT_MEDIA"];
        let target = abs("/data/p").join("IK2026-1920x[10800001-10800075].png");
        assert_eq!(media["target_url"].as_str(), Some(&*target.to_string_lossy()));
        assert_eq!(ImageSequence::from_otio(&otio, Path::new("/")).unwrap(), seq);
    }

    #[test]
    fn a_bracketed_run_and_otios_own_reference_are_read() {
        let mut otio = ImageSequence {
            dir: abs("/x"),
            prefix: "a_".into(),
            suffix: ".exr".into(),
            first: 1001,
            count: 10,
            padding: 4,
            rate: 24.0,
            looped: false,
            hold_ms: 0,
            backdrop: None,
        }
        .to_otio();
        // Someone else's (Resolve's): no NAVP metadata, a file URL.
        otio["metadata"] = json!({});
        otio["tracks"]["children"][0]["children"][0]["media_references"]["DEFAULT_MEDIA"]["target_url"] =
            json!(file_url("/x/a_%5B1001-1010%5D.exr"));
        let seq = ImageSequence::from_otio(&otio, Path::new("/")).unwrap();
        assert_eq!((seq.first, seq.count, seq.padding, seq.looped), (1001, 10, 4, false));
        assert_eq!(seq.frame_path(1010), abs("/x").join("a_1010.exr"));
        let reference = json!({"OTIO_SCHEMA": "Timeline.1", "tracks": {"children": [{"children": [{
            "OTIO_SCHEMA": "Clip.2", "media_references": {"DEFAULT_MEDIA": {
                "OTIO_SCHEMA": "ImageSequenceReference.1", "target_url_base": file_url("/y/"),
                "name_prefix": "f.", "name_suffix": ".png", "start_frame": 1, "rate": 25.0,
                "frame_zero_padding": 3,
                "available_range": {"duration": {"value": 20.0, "rate": 25.0}}}}}]}]}});
        let seq = ImageSequence::from_otio(&reference, Path::new("/")).unwrap();
        assert_eq!(seq.frame_path(20), abs("/y").join("f.020.png"));
    }
}
