//! Serialize the aligned sequence using the OpenTimelineIO JSON schema.
use super::{ExportOptions, Sequence, SequenceClip, SequenceTrack, SourceTimecode};
use crate::engine::waveform::SYNC_RATE;
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn write(sequence: &Sequence, destination: &Path, options: &ExportOptions) -> anyhow::Result<()> {
    let data = serde_json::to_vec_pretty(&timeline(sequence, options)?)?;
    crate::playlist::collections::storage::write_atomic(destination, &data)?;
    Ok(())
}

fn file_url(path: &Path) -> anyhow::Result<url::Url> {
    url::Url::from_file_path(path)
        .map_err(|()| anyhow::anyhow!("Cannot represent {} as an OTIO media URL", path.display()))
}

fn timeline(sequence: &Sequence, options: &ExportOptions) -> anyhow::Result<Value> {
    let mut tracks = Vec::new();
    // Editors number the video and audio tracks of the stack separately.
    // Every lane with pictures keeps an audio track, even an empty one, so
    // the sound of the camera on V2 lands on A2.
    for video in [true, false] {
        let mut first_group = 1;
        for track in &sequence.tracks {
            let keep = !video && track.clips.iter().any(|clip| clip.video.is_some());
            if let Some(json) = track_json(track, sequence.fps, video, first_group, keep, options)? {
                tracks.push(json);
            }
            first_group += track.clips.len();
        }
    }
    // A reference only when the sound placed the clips: a sequence laid out
    // by file-name times has none (its first file isn't one).
    let by_sound = sequence.tracks.iter().flat_map(|t| &t.clips).any(|c| c.confidence.is_some() && !c.file_name_time);
    let mut navp = if by_sound { json!({"reference": file_url(&sequence.reference)?.as_str()}) } else { json!({}) };
    // Each location's own reference: the clip its synchronization started from.
    let mut references = serde_json::Map::new();
    for clip in sequence.tracks.iter().flat_map(|t| &t.clips) {
        if let Some(location) = &clip.location
            && clip.location_reference
            && !references.contains_key(location)
        {
            references.insert(location.clone(), json!(file_url(&clip.path)?.as_str()));
        }
    }
    if !references.is_empty() {
        navp["location_references"] = Value::Object(references);
    }
    if let Some(wall_clock) = sequence.wall_clock {
        // Our viewer reads the date and time of day from here; timecode alone has no date.
        navp["wall_clock_start"] = json!(super::names::format_wall_clock(wall_clock));
    }
    let start = (sequence.start_samples() as f64 * sequence.fps / SYNC_RATE as f64).round() as i64;
    Ok(json!({
        "OTIO_SCHEMA": "Timeline.1", "name": sequence.name,
        "metadata": {"navp": navp,
            "Resolve_OTIO": {"Resolve OTIO Meta Version": "1.0"}},
        "global_start_time": time(start, sequence.fps),
        "tracks": {"OTIO_SCHEMA": "Stack.1", "name": "tracks", "metadata": {},
            "source_range": null, "effects": [], "markers": markers(sequence), "enabled": true, "children": tracks}
    }))
}

fn track_json(
    track: &SequenceTrack,
    fps: f64,
    video: bool,
    first_group: usize,
    keep_empty: bool,
    options: &ExportOptions,
) -> anyhow::Result<Option<Value>> {
    let frame = |sample| (sample as f64 * fps / SYNC_RATE as f64).round() as i64;
    let mut head = 0;
    let mut children = Vec::new();
    for (index, clip) in track.clips.iter().enumerate() {
        let Some(stream) = (if video { clip.video } else { clip.audio }) else { continue };
        let start = frame(clip.start);
        let source = clip.source_timecode.unwrap_or(SourceTimecode { frame: 0, rate: fps });
        let available = ((clip.duration as f64 + 0.5) * source.rate / SYNC_RATE as f64).floor().max(1.0) as i64;
        let available_on_timeline = (available as f64 * fps / source.rate + 1e-8).floor().max(1.0) as i64;
        // The difference between rounded timeline endpoints can exceed the
        // actual media by one frame. Preserve the next clip's start with a gap.
        let until_next = track.clips.get(index + 1).map_or(i64::MAX, |next| frame(next.start) - start);
        let duration = (frame(clip.start + clip.duration) - start).min(until_next).clamp(1, available_on_timeline);
        anyhow::ensure!(start >= head, "Clips overlap on OTIO track {}", track.name);
        if start > head {
            children.push(json!({"OTIO_SCHEMA": "Gap.1", "name": "", "metadata": {},
                "source_range": range(start - head, fps), "effects": [], "markers": [], "enabled": true}));
        }
        children.push(clip_json(clip, time(duration, fps), source, available, stream, first_group + index, options)?);
        head = start + duration;
    }
    if children.is_empty() && !keep_empty {
        return Ok(None);
    }
    Ok(Some(json!({
        "OTIO_SCHEMA": "Track.1", "name": track.name,
        "metadata": match track.location() { Some(location) => json!({"navp": {"location": location}}), None => json!({}) },
        "source_range": null, "effects": [], "markers": [], "enabled": video || !track.guide_audio,
        "children": children, "kind": if video { "Video" } else { "Audio" },
    })))
}

fn clip_json(
    clip: &SequenceClip,
    duration: Value,
    source: SourceTimecode,
    available: i64,
    stream: usize,
    group: usize,
    options: &ExportOptions,
) -> anyhow::Result<Value> {
    let url = file_url(&clip.path)?;
    // Match Resolve's own OTIO exporter on normal filesystem paths. The URI
    // retains path bytes when the original name is not valid UTF-8.
    let target = clip.path.to_str().unwrap_or(url.as_str());
    let file = clip.path.file_name().unwrap_or(clip.path.as_os_str()).to_string_lossy();
    // OTIO carries no clip color that Resolve reads, so the name shows
    // how the clip was placed: "*" approximately, "~" only with the others
    // of its island (after the timeline's end), "x" not at all.
    let name = if !options.mark_names {
        file.to_string()
    } else if !clip.placed() {
        format!("x {file}")
    } else if let Some(island) = clip.island {
        format!("~{island} {file}")
    } else if clip.approximate() {
        format!("* {file}")
    } else {
        file.to_string()
    };
    let source_range = |duration| {
        json!({"OTIO_SCHEMA": "TimeRange.1",
        "start_time": time(source.frame, source.rate), "duration": duration})
    };
    let trim = source_range(duration);
    let available = source_range(time(available, source.rate));
    let timing = if clip.island.is_some() {
        "island"
    } else if clip.file_name_time {
        "file_name_time"
    } else if clip.timestamp_aligned {
        "recording_timestamp"
    } else if clip.confidence.is_some() {
        "audio"
    } else if clip.clock_only {
        "camera_clock"
    } else {
        "unmatched"
    };
    let mut metadata = json!({"navp": {"audio_match": clip.confidence, "stream_index": stream, "timing": timing,
        "edited": clip.edited, "clock_anchor": clip.clock_anchor, "via_clock": clip.via_clock, "island": clip.island, "location": clip.location, "drift_ppm": clip.drift_ppm, "drift_error_seconds": clip.drift_error(),
        "color": options.colors.of(clip).map(|color| color.name())}});
    // A recorder's take: the file named here is its lead; its other files
    // hold the rest of the channels (for Resolve, which opens files alone).
    if let Some(take) = crate::engine::take::read(&clip.path) {
        let files: Vec<_> =
            take.members.iter().map(|m| json!({"file": m.path.to_string_lossy(), "suffix": m.suffix})).collect();
        metadata["navp"]["take"] = json!({"name": take.name, "files": files, "channels": take.channel_names()});
    }
    if clip.video.is_some() && clip.audio.is_some() {
        metadata["Resolve_OTIO"] = json!({"Link Group ID": group});
    }
    Ok(json!({
        "OTIO_SCHEMA": "Clip.2", "name": name,
        "metadata": metadata,
        "source_range": trim, "effects": [], "markers": [], "enabled": true,
        "media_references": {"DEFAULT_MEDIA": {
            "OTIO_SCHEMA": "ExternalReference.1", "name": file, "metadata": {},
            "target_url": target, "available_range": available, "available_image_bounds": null,
        }},
        "active_media_reference_key": "DEFAULT_MEDIA",
    }))
}

/// Timeline markers, on the stack that holds the tracks.
fn markers(sequence: &Sequence) -> Vec<Value> {
    let frame = |sample: i64| (sample as f64 * sequence.fps / SYNC_RATE as f64).round() as i64;
    sequence
        .markers
        .iter()
        .map(|marker| {
            json!({"OTIO_SCHEMA": "Marker.2", "name": marker.name, "comment": "",
                "metadata": {"navp": match &marker.location {
                    Some(location) => json!({"color": marker.color, "location": location}),
                    None => json!({"color": marker.color}),
                }},
                "color": marker.color.to_ascii_uppercase(),
                "marked_range": {"OTIO_SCHEMA": "TimeRange.1",
                    "start_time": time(frame(marker.start), sequence.fps),
                    "duration": time(frame(marker.duration).max(1), sequence.fps)}})
        })
        .collect()
}

fn range(duration: i64, rate: f64) -> Value {
    json!({"OTIO_SCHEMA": "TimeRange.1", "start_time": time(0, rate), "duration": time(duration, rate)})
}

fn time(value: i64, rate: f64) -> Value {
    json!({"OTIO_SCHEMA": "RationalTime.1", "value": value, "rate": rate})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_otio_does_not_trim_past_the_end_of_media() {
        let clip = SequenceClip {
            path: std::env::temp_dir().join("recording.mp3"),
            start: 130,
            duration: (881.328 * SYNC_RATE as f64).round() as i64,
            video: None,
            audio: Some(0),
            confidence: None,
            source_timecode: None,
            timestamp_aligned: false,
            drift_ppm: None,
            edited: false,
            file_name_time: false,
            island: None,
            clock_only: false,
            location: None,
            location_reference: false,
            clock_anchor: false,
            via_clock: false,
        };
        let mut next = clip.clone();
        next.start = 881 * SYNC_RATE as i64 + 7_000;
        let track = SequenceTrack { name: "Audio".into(), clips: vec![clip, next], guide_audio: false };
        let output = track_json(&track, 25.0, false, 1, false, &ExportOptions::default()).unwrap().unwrap();
        let clips = output["children"].as_array().unwrap();
        assert_eq!(clips[0]["source_range"]["duration"]["value"], 22033);
        assert_eq!(clips[1]["OTIO_SCHEMA"], "Gap.1");
        assert_eq!(clips[1]["source_range"]["duration"]["value"], 14);
    }

    #[test]
    fn alignment_otio_keeps_the_next_start_when_trimming_a_small_overlap() {
        let clip = SequenceClip {
            path: std::env::temp_dir().join("take.mov"),
            start: 0,
            duration: 4 * SYNC_RATE as i64,
            video: Some(0),
            audio: Some(1),
            confidence: Some(0.9),
            source_timecode: None,
            timestamp_aligned: false,
            drift_ppm: None,
            edited: false,
            file_name_time: false,
            island: None,
            clock_only: false,
            location: None,
            location_reference: false,
            clock_anchor: false,
            via_clock: false,
        };
        let mut next = clip.clone();
        next.start = 98 * (SYNC_RATE as i64 / 25);
        let track = SequenceTrack { name: "Camera".into(), clips: vec![clip, next], guide_audio: true };
        for video in [true, false] {
            let output = track_json(&track, 25.0, video, 1, false, &ExportOptions::default()).unwrap().unwrap();
            let clips = output["children"].as_array().unwrap();
            assert_eq!(clips.len(), 2);
            assert_eq!(clips[0]["source_range"]["duration"]["value"], 98);
            assert_eq!(clips[0]["media_references"]["DEFAULT_MEDIA"]["available_range"]["duration"]["value"], 100);
            assert_eq!(clips[1]["source_range"]["duration"]["value"], 100);
        }
    }

    #[test]
    fn alignment_otio_preserves_track_offsets_and_original_paths() {
        let root = std::env::temp_dir();
        let reference = root.join("field recorder.wav");
        let duration = 6 * SYNC_RATE as i64;
        let sequence = Sequence {
            name: "Shoot".into(),
            fps: 25.0,
            reference: reference.clone(),
            markers: Vec::new(),
            wall_clock: None,
            tracks: vec![
                SequenceTrack {
                    name: "Recorder".into(),
                    guide_audio: false,
                    clips: vec![SequenceClip {
                        path: reference,
                        start: 0,
                        duration,
                        video: None,
                        audio: Some(0),
                        confidence: Some(1.0),
                        source_timecode: None,
                        timestamp_aligned: false,
                        drift_ppm: None,
                        edited: false,
                        file_name_time: false,
                        island: None,
                        clock_only: false,
                        location: None,
                        location_reference: false,
                        clock_anchor: false,
                        via_clock: false,
                    }],
                },
                SequenceTrack {
                    name: "Camera A".into(),
                    guide_audio: true,
                    clips: vec![SequenceClip {
                        path: root.join("Camera A.mov"),
                        start: SYNC_RATE as i64 * 2,
                        duration,
                        video: Some(0),
                        audio: Some(1),
                        confidence: Some(0.9),
                        source_timecode: SourceTimecode::parse("04:29:13:11", 25.0),
                        timestamp_aligned: false,
                        drift_ppm: None,
                        edited: false,
                        file_name_time: false,
                        island: None,
                        clock_only: false,
                        location: None,
                        location_reference: false,
                        clock_anchor: false,
                        via_clock: false,
                    }],
                },
            ],
        };
        let value = timeline(&sequence, &ExportOptions::default()).unwrap();
        let tracks = value["tracks"]["children"].as_array().unwrap();
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[0]["kind"], "Video");
        assert_eq!(tracks[1]["kind"], "Audio");
        assert_eq!(tracks[1]["name"], "Recorder");
        assert_eq!(tracks[2]["enabled"], false);
        let children = &tracks[0]["children"];
        let audio = &tracks[2]["children"][1];
        let video = &children[1];
        assert_eq!(video["source_range"]["start_time"]["value"], 403836);
        assert_eq!(video["source_range"], audio["source_range"]);
        assert_eq!(video["metadata"]["Resolve_OTIO"]["Link Group ID"], 2);
        assert_eq!(video["metadata"]["Resolve_OTIO"], audio["metadata"]["Resolve_OTIO"]);
        assert!(tracks[1]["children"][0]["metadata"]["Resolve_OTIO"].is_null());
        assert_eq!(children[0]["source_range"]["duration"]["value"], 50);
        assert_eq!(children[1]["source_range"]["duration"]["value"], 150);
        assert_eq!(
            children[1]["media_references"]["DEFAULT_MEDIA"]["target_url"],
            root.join("Camera A.mov").to_str().unwrap()
        );
    }
}
