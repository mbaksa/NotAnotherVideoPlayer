//! Joined sequences: playlist items one after another on one timeline, as an
//! OpenTimelineIO file in NAVP's store (`crate::navp_files`). Whole files and
//! file subclips (their In–Out); a picture track and a sound track, a gap
//! where an item has no pictures or no sound, so they stay in step. Each
//! clip keeps its own frame rate; the timeline takes the first picture's.
//! Cuts only: no transitions yet.

use crate::subclips::{FileInfo, file_clip, range_json};
use serde_json::{Value, json};
use std::path::PathBuf;

/// One item of a joined sequence: `source` from `start` to `end` (seconds).
pub struct Part {
    pub source: PathBuf,
    pub start: f64,
    pub end: f64,
    pub info: FileInfo,
}

/// The name new joined sequences get (a number follows if it is taken).
pub const NAME: &str = "Joined sequence";

/// Writes `parts` as a new sequence in the store, beside the first part's
/// other files there. Returns its path.
pub fn write(parts: &[Part], name: Option<&str>) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(!parts.is_empty(), "Nothing to join");
    let dir = crate::navp_files::dir_for_writing(&parts[0].source, crate::navp_files::Kind::Sequences)?;
    let path = crate::navp_files::new_file(&dir, name.unwrap_or(NAME));
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let json = timeline(parts, &name);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    std::io::Write::write_all(&mut file, &serde_json::to_vec_pretty(&json)?)?;
    Ok(path)
}

fn timeline(parts: &[Part], name: &str) -> Value {
    let fps = parts.iter().find(|p| p.info.video).unwrap_or(&parts[0]).info.fps;
    let gap = |part: &Part| {
        let frames = ((part.end - part.start) * part.info.fps).round().max(1.0) as i64;
        json!({"OTIO_SCHEMA": "Gap.1", "name": "", "metadata": {}, "source_range": range_json(0, frames, part.info.fps),
            "effects": [], "markers": [], "enabled": true})
    };
    let track = |kind: &str, has: fn(&FileInfo) -> bool| {
        let children: Vec<Value> = parts
            .iter()
            .enumerate()
            .map(|(i, part)| {
                if has(&part.info) {
                    let link = (part.info.video && part.info.audio).then_some(i as u32 + 1);
                    file_clip(&part.source, (part.start, part.end), &part.info, link)
                } else {
                    gap(part)
                }
            })
            .collect();
        json!({"OTIO_SCHEMA": "Track.1", "name": format!("{kind} 1"), "metadata": {}, "source_range": null,
            "effects": [], "markers": [], "enabled": true, "children": children, "kind": kind})
    };
    let mut tracks = Vec::new();
    if parts.iter().any(|p| p.info.video) {
        tracks.push(track("Video", |i| i.video));
    }
    if parts.iter().any(|p| p.info.audio) {
        tracks.push(track("Audio", |i| i.audio));
    }
    json!({"OTIO_SCHEMA": "Timeline.1", "name": name,
        "metadata": {"navp": {"joined": {"items": parts.len()}}},
        "global_start_time": {"OTIO_SCHEMA": "RationalTime.1", "value": 0, "rate": fps},
        "tracks": {"OTIO_SCHEMA": "Stack.1", "name": "tracks", "metadata": {}, "source_range": null,
            "effects": [], "markers": [], "enabled": true, "children": tracks}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn info(fps: f64, video: bool, audio: bool) -> FileInfo {
        FileInfo { fps, timecode: 0, duration: 60.0, video, audio }
    }

    #[test]
    fn items_follow_each_other_and_stay_in_step() -> anyhow::Result<()> {
        let parts = [
            Part { source: "/v/a.mp4".into(), start: 0.0, end: 10.0, info: info(25.0, true, true) },
            Part { source: "/v/song.flac".into(), start: 0.0, end: 4.0, info: info(25.0, false, true) },
            Part { source: "/v/b.mov".into(), start: 2.0, end: 5.0, info: info(50.0, true, true) },
        ];
        let json = timeline(&parts, "Joined sequence");
        let seq = crate::sequence::Sequence::parse(&json, Path::new("/"))?;
        assert_eq!(seq.fps, 25.0);
        assert!(seq.navp_made);
        let video = &seq.tracks[0];
        let audio = &seq.tracks[1];
        assert!(video.video && !audio.video);
        // The sound-only item leaves a gap in the pictures in the file; NAVP
        // plays its sound there.
        let in_file = &json["tracks"]["children"][0]["children"];
        assert_eq!(in_file[1]["OTIO_SCHEMA"], "Gap.1");
        assert_eq!(
            video.clips.iter().map(|c| c.path.to_string_lossy().into_owned()).collect::<Vec<_>>(),
            ["/v/a.mp4", "/v/song.flac", "/v/b.mov"]
        );
        assert_eq!((video.clips[2].start, video.clips[2].duration, video.clips[2].source_start), (14.0, 3.0, 2.0));
        assert_eq!(audio.clips.iter().map(|c| c.start).collect::<Vec<_>>(), vec![0.0, 10.0, 14.0]);
        assert!((seq.duration() - 17.0).abs() < 1e-9);
        // Pictures and sound play as one camera.
        let cameras = seq.cameras();
        assert_eq!(cameras.len(), 1, "{cameras:?}");
        assert_eq!((cameras[0].video, cameras[0].audio), (Some(0), Some(1)));
        Ok(())
    }
}
