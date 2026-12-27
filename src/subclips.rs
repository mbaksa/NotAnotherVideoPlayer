//! Subclips: a part (In–Out) of a file or of a sequence, kept as a small
//! OpenTimelineIO file NAVP writes in `NAVP/subclips` beside the source, or
//! in the NAVP library for portable or read-only drives
//! (`crate::navp_files`; new files only: never anything of the user's changed). Editors import
//! them (a file's subclip is a one-clip timeline; a sequence's is the
//! sequence cut to the range, every track kept). NAVP plays a file's
//! subclip as that file from In to Out, and a sequence's as a sequence.
//!
//! The name is permanent: the source's name and a counter
//! (`NAVP/subclips/C0008 - 3.otio`); the title lives in `metadata.navp`. The
//! counter takes the next number never used for that source (kept in
//! `subclips.json` in the config folder), so a deleted one's number isn't
//! reused, and an existing file is never written over.

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A file's subclip, as read back to play it.
#[derive(Clone, Debug, PartialEq)]
pub struct Subclip {
    pub source: PathBuf,
    /// In and Out, seconds in the file (Out exclusive).
    pub start: f64,
    pub end: f64,
    pub title: String,
}

/// What the subclip needs to know about its file (from probing it).
pub struct FileInfo {
    /// Frames per second (25 for sound only).
    pub fps: f64,
    /// The file's timecode at its first frame, in frames (0 without one).
    pub timecode: i64,
    pub duration: f64,
    pub video: bool,
    pub audio: bool,
}

/// Reads a file's subclip NAVP wrote (`None` for anything else, a
/// sequence's subclip included: that plays as a sequence).
pub fn read(path: &Path) -> Option<Subclip> {
    if !crate::sequence::is_sequence_path(path) {
        return None;
    }
    let json: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let sub = &json["metadata"]["navp"]["subclip"];
    if sub["kind"].as_str() != Some("file") {
        return None;
    }
    Some(Subclip {
        source: PathBuf::from(sub["source"].as_str()?),
        start: sub["in"].as_f64()?,
        end: sub["out"].as_f64()?,
        title: sub["title"].as_str().unwrap_or("").to_owned(),
    })
}

/// A subclip file as last read: its modification time and what it held.
type Cached = (Option<std::time::SystemTime>, Option<Subclip>);

/// [`read`], remembered by path and modification time (asked often while
/// the playlist queues what comes next).
pub fn read_cached(path: &Path) -> Option<Subclip> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    thread_local! {
        static CACHE: RefCell<HashMap<PathBuf, Cached>> = RefCell::new(HashMap::new());
    }
    if !crate::sequence::is_sequence_path(path) {
        return None;
    }
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    CACHE.with(|cache| {
        if let Some((when, sub)) = cache.borrow().get(path)
            && *when == modified
        {
            return sub.clone();
        }
        let sub = read(path);
        cache.borrow_mut().insert(path.to_path_buf(), (modified, sub.clone()));
        sub
    })
}

/// What the engine plays for a playlist entry: a file's subclip is its
/// file from In to Out.
pub fn playback_of(source: &crate::engine::MediaSource) -> Option<(crate::engine::MediaSource, f64, f64)> {
    let crate::engine::MediaSource::File(path) = source else { return None };
    let sub = read_cached(path)?;
    Some((crate::engine::MediaSource::File(sub.source), sub.start, sub.end))
}

/// Writes a subclip of `source` from `start` to `end` (seconds in the file),
/// with `markers` of the file that fall in it. Returns its path.
pub fn write_file(
    source: &Path,
    (start, end): (f64, f64),
    title: Option<&str>,
    info: &FileInfo,
    markers: &[crate::sequence::Marker],
) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(end > start, "Out must be after In");
    let path = next_path(source)?;
    let fps = info.fps;
    let frames = |s: f64| (s * fps).round() as i64;
    let time = |value: i64| json!({"OTIO_SCHEMA": "RationalTime.1", "value": value, "rate": fps});
    let title = title.map(str::to_owned).unwrap_or_else(|| stem_of(&path));
    let link = (info.video && info.audio).then_some(1);
    let track = |kind: &str| {
        json!({"OTIO_SCHEMA": "Track.1", "name": kind, "metadata": {}, "source_range": null,
            "effects": [], "markers": [], "enabled": true,
            "children": [file_clip(source, (start, end), info, link)], "kind": kind})
    };
    let mut tracks = Vec::new();
    if info.video {
        tracks.push(track("Video"));
    }
    if info.audio {
        tracks.push(track("Audio"));
    }
    let markers: Vec<Value> = markers
        .iter()
        .filter(|m| m.start >= start && m.start < end)
        .map(|m| crate::sequence::marker_json(&crate::sequence::Marker { start: m.start - start, ..m.clone() }, fps))
        .collect();
    let size = std::fs::metadata(source).map(|m| m.len()).unwrap_or(0);
    let timeline = json!({"OTIO_SCHEMA": "Timeline.1", "name": title,
        "metadata": {"navp": {"subclip": {"kind": "file", "source": source.to_string_lossy(),
            "in": start, "out": end, "title": title, "size": size, "duration": info.duration}}},
        "global_start_time": time(info.timecode + frames(start)),
        "tracks": {"OTIO_SCHEMA": "Stack.1", "name": "tracks", "metadata": {}, "source_range": null,
            "effects": [], "markers": markers, "enabled": true, "children": tracks}});
    write_new(&path, &timeline)?;
    Ok(path)
}

/// What a subclip or a sequence needs to know about `path`, probed (`None`
/// if it can't be read).
pub fn file_info(path: &Path, cfg: &crate::engine::EngineConfig) -> Option<FileInfo> {
    use crate::engine::TrackKind;
    let (_, media, timecode) = crate::engine::probe::sequence_media(path, cfg)?;
    let fps = media
        .tracks_of(TrackKind::Video)
        .find(|t| !t.is_cover_art)
        .map(|t| t.fps)
        .filter(|f| f.is_finite() && *f > 1.0);
    Some(FileInfo {
        fps: fps.unwrap_or(25.0),
        timecode: timecode
            .as_deref()
            .zip(fps)
            .and_then(|(tc, rate)| crate::engine::audio_alignment::timecode_frames(tc, rate))
            .unwrap_or(0),
        duration: media.duration,
        video: media.has_video(),
        audio: media.tracks_of(TrackKind::Audio).next().is_some(),
    })
}

/// An OTIO time range of `duration` frames from `start`, at `fps`.
pub fn range_json(start: i64, duration: i64, fps: f64) -> Value {
    let time = |value: i64| json!({"OTIO_SCHEMA": "RationalTime.1", "value": value, "rate": fps});
    json!({"OTIO_SCHEMA": "TimeRange.1", "start_time": time(start), "duration": time(duration)})
}

/// The clip of `source` from `start` to `end` (seconds in the file), in
/// its own frames. `link`: Resolve's link group, tying a clip's pictures
/// to its sound.
pub fn file_clip(source: &Path, (start, end): (f64, f64), info: &FileInfo, link: Option<u32>) -> Value {
    let fps = info.fps;
    let frames = |s: f64| (s * fps).round() as i64;
    let file = source.file_name().unwrap_or(source.as_os_str()).to_string_lossy().into_owned();
    let duration = frames(end - start).max(1);
    let mut metadata = json!({"navp": {}});
    if let Some(link) = link {
        metadata["Resolve_OTIO"] = json!({"Link Group ID": link});
    }
    json!({"OTIO_SCHEMA": "Clip.2", "name": file, "metadata": metadata,
        "source_range": range_json(info.timecode + frames(start), duration, fps),
        "effects": [], "markers": [], "enabled": true,
        "media_references": {"DEFAULT_MEDIA": {
            "OTIO_SCHEMA": "ExternalReference.1", "name": file, "metadata": {},
            "target_url": source.to_string_lossy(),
            "available_range": range_json(info.timecode, frames(info.duration).max(duration), fps),
            "available_image_bounds": null}},
        "active_media_reference_key": "DEFAULT_MEDIA"})
}

/// Writes a subclip of the sequence in `source` (an .otio) from `start` to
/// `end` (timeline seconds): the timeline cut to the range, every track and
/// what each clip refers to kept as it was, the markers in it moved along.
/// `markers`: the sequence's markers as shown (those NAVP keeps beside a
/// file it doesn't write included). Returns its path.
pub fn write_sequence(
    source: &Path,
    (start, end): (f64, f64),
    title: Option<&str>,
    markers: &[crate::sequence::Marker],
    fps: f64,
) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(end > start, "Out must be after In");
    let mut json: Value = serde_json::from_str(&std::fs::read_to_string(source)?)?;
    let path = next_path(source)?;
    let title = title.map(str::to_owned).unwrap_or_else(|| stem_of(&path));
    cut_timeline(&mut json, start, end);
    json["tracks"]["markers"] = Value::Array(
        markers
            .iter()
            .filter(|m| m.start >= start && m.start < end)
            .map(|m| {
                crate::sequence::marker_json(&crate::sequence::Marker { start: m.start - start, ..m.clone() }, fps)
            })
            .collect(),
    );
    json["name"] = json!(title);
    if !json["metadata"].is_object() {
        json["metadata"] = json!({});
    }
    if !json["metadata"]["navp"].is_object() {
        json["metadata"]["navp"] = json!({});
    }
    let navp = &mut json["metadata"]["navp"];
    if let Some(wall) = navp["wall_clock_start"].as_str().and_then(crate::sequence::parse_wall_clock) {
        navp["wall_clock_start"] = json!(crate::sequence::format_wall_clock(wall + start.round() as i64));
    }
    navp["subclip"] = json!({"kind": "sequence", "source": source.to_string_lossy(), "in": start, "out": end,
        "title": title});
    write_new(&path, &json)?;
    Ok(path)
}

/// Cuts every track of an OTIO timeline to `start`..`end` (seconds).
fn cut_timeline(json: &mut Value, start: f64, end: f64) {
    if let Some(gst) = json["global_start_time"].as_object_mut()
        && let (Some(v), Some(r)) = (gst["value"].as_f64(), gst["rate"].as_f64())
    {
        gst.insert("value".into(), json!((v + (start * r).round()) as i64));
    }
    if let Some(timeline) = json.as_object_mut() {
        timeline.remove("markers");
    }
    for track in json["tracks"]["children"].as_array_mut().into_iter().flatten() {
        let children = track["children"].as_array_mut().map(std::mem::take).unwrap_or_default();
        track["children"] = Value::Array(crate::sequence::cut_children(children, start, end));
    }
}

fn stem_of(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

fn counters_path() -> PathBuf {
    // Tests never write into the user's own config folder.
    #[cfg(test)]
    return std::env::temp_dir().join(format!("navp-test-subclips-{}.json", std::process::id()));
    #[cfg(not(test))]
    crate::data_dir::data_dir().join("subclips.json")
}

/// `<source name> - N.otio` in the folder for `source`'s subclips
/// (`crate::navp_files`), N one more than any used before for it, wherever
/// earlier ones went.
fn next_path(source: &Path) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(source.parent().is_some(), "No folder");
    let dir = crate::navp_files::dir_for_writing(source, crate::navp_files::Kind::Subclips)?;
    let stem = stem_of(source);
    let mut counters: BTreeMap<PathBuf, u32> = crate::settings::read_json(&counters_path()).unwrap_or_default();
    let prefix = format!("{stem} - ");
    let on_disk = crate::navp_files::all_dirs(source, crate::navp_files::Kind::Subclips)
        .iter()
        .flat_map(|dir| std::fs::read_dir(dir).into_iter().flatten().flatten())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_prefix(&prefix)?.strip_suffix(".otio")?.parse::<u32>().ok()
        })
        .max()
        .unwrap_or(0);
    let mut n = counters.get(source).copied().unwrap_or(0).max(on_disk) + 1;
    while dir.join(format!("{prefix}{n}.otio")).exists() {
        n += 1;
    }
    counters.insert(source.to_path_buf(), n);
    crate::settings::write_json(&counters_path(), &counters)?;
    Ok(dir.join(format!("{prefix}{n}.otio")))
}

/// Writes `json` to `path`, which must not exist yet.
fn write_new(path: &Path, json: &Value) -> anyhow::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(&serde_json::to_vec_pretty(json)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subclips_go_into_the_store_never_beside_the_media() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-subclip-place-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("media"))?;
        let source = root.join("media/clip.mp4");
        std::fs::write(&source, "")?;
        let info = FileInfo { fps: 25.0, timecode: 0, duration: 10.0, video: true, audio: false };
        // One an earlier version wrote beside the media: numbers go on from it.
        std::fs::create_dir_all(root.join("media/NAVP/subclips"))?;
        std::fs::write(root.join("media/NAVP/subclips/clip - 1.otio"), "{}")?;
        let kept = write_file(&source, (1.0, 2.0), None, &info, &[])?;
        // The store mirrors the folders.
        assert!(kept.starts_with(crate::navp_files::store()), "{}", kept.display());
        assert!(kept.ends_with("media/subclips/clip - 2.otio"), "{}", kept.display());
        assert_eq!(read(&kept).map(|s| s.source), Some(source.clone()));
        assert_eq!(std::fs::read_dir(root.join("media/NAVP/subclips"))?.count(), 1);
        std::fs::remove_dir_all(&root)?;
        let _ = std::fs::remove_dir_all(crate::navp_files::store());
        Ok(())
    }

    #[test]
    fn sequence_cut_keeps_what_is_in_range() {
        let t = |v: i64| json!({"OTIO_SCHEMA": "RationalTime.1", "value": v, "rate": 25.0});
        let item = |schema: &str, start: i64, dur: i64| json!({"OTIO_SCHEMA": schema, "source_range": {"start_time": t(start), "duration": t(dur)}, "markers": []});
        let mut json = json!({"OTIO_SCHEMA": "Timeline.1", "global_start_time": t(90000),
            "tracks": {"children": [{"children": [item("Gap.1", 0, 250), item("Clip.2", 1000, 500), item("Clip.2", 0, 250)]}]}});
        // 10 s .. 30 s (frames 250..750): the gap goes, the first clip from 0 s in for 20 s.
        cut_timeline(&mut json, 10.0, 30.0);
        let kids = json["tracks"]["children"][0]["children"].as_array().unwrap();
        assert_eq!(kids.len(), 1);
        assert_eq!(kids[0]["source_range"]["start_time"]["value"], 1000);
        assert_eq!(kids[0]["source_range"]["duration"]["value"], 500);
        assert_eq!(json["global_start_time"]["value"], 90250);
        let mut json2 =
            json!({"tracks": {"children": [{"children": [item("Gap.1", 0, 250), item("Clip.2", 1000, 500)]}]}});
        cut_timeline(&mut json2, 5.0, 15.0);
        let kids = json2["tracks"]["children"][0]["children"].as_array().unwrap();
        assert_eq!(kids.len(), 2);
        assert_eq!(kids[0]["source_range"]["duration"]["value"], 125);
        assert_eq!(
            (
                kids[1]["source_range"]["start_time"]["value"].as_i64(),
                kids[1]["source_range"]["duration"]["value"].as_i64()
            ),
            (Some(1000), Some(125))
        );
    }
}
