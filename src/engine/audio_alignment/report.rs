//! A plain-text account of a synchronized sequence, written next to the
//! exported timeline: what was placed how, and what needs checking.
use super::{Sequence, SequenceClip, SequenceTrack};
use crate::engine::waveform::SYNC_RATE;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// `sequence.otio` → `sequence.txt`.
pub(super) fn path_for(timeline: &Path) -> PathBuf {
    timeline.with_extension("txt")
}

const TITLE: &str = "NAVP audio synchronization report";

/// `preferred`, unless another program's file is there: never overwrite a
/// file that this export did not write before (one starting with `marker`).
pub(super) fn ours_or_free(preferred: PathBuf, marker: &str) -> PathBuf {
    let is_ours = |path: &Path| {
        let mut head = [0; 512];
        std::fs::File::open(path)
            .and_then(|mut f| std::io::Read::read(&mut f, &mut head))
            .is_ok_and(|n| String::from_utf8_lossy(&head[..n]).contains(marker))
    };
    let stem = preferred.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let extension = preferred.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    std::iter::once(preferred.clone())
        .chain((2..).map(|n| preferred.with_file_name(format!("{stem} ({n}).{extension}"))))
        .find(|path| !path.exists() || is_ours(path))
        .unwrap_or(preferred)
}

pub(super) fn write(sequence: &Sequence, timeline: &Path) -> anyhow::Result<PathBuf> {
    let path = ours_or_free(path_for(timeline), TITLE);
    crate::playlist::collections::storage::write_atomic(&path, render(sequence, timeline).as_bytes())?;
    Ok(path)
}

/// Editors number video and audio tracks separately: a lane with pictures
/// is Vn/An, and the audio-only lanes follow on the audio tracks after them.
pub(super) fn track_labels(tracks: &[SequenceTrack]) -> Vec<String> {
    let has_video = |track: &SequenceTrack| track.clips.iter().any(|clip| clip.video.is_some());
    let video = tracks.iter().filter(|track| has_video(track)).count();
    let mut next_video = 0;
    let mut next_audio = video;
    tracks
        .iter()
        .map(|track| {
            if has_video(track) {
                next_video += 1;
                format!("V{next_video}/A{next_video}")
            } else {
                next_audio += 1;
                format!("A{next_audio}")
            }
        })
        .collect()
}

fn status(clip: &SequenceClip) -> &'static str {
    if clip.clock_only {
        "not synchronized: in order by its camera's clock"
    } else if !clip.placed() {
        "not synchronized"
    } else if clip.island.is_some() {
        "audio, only with its island"
    } else if clip.file_name_time {
        "file-name time"
    } else if clip.timestamp_aligned && clip.clock_anchor {
        "approximate: recording time, anchor"
    } else if clip.timestamp_aligned {
        "approximate: recording time"
    } else if clip.edited {
        "approximate: edited clip"
    } else if clip.via_clock {
        "audio, from a clip placed by its clock"
    } else {
        "audio"
    }
}

fn timecode(samples: i64, fps: f64) -> String {
    let nominal = fps.round().max(1.0) as i64;
    let frames = (samples as f64 * fps / SYNC_RATE as f64).round() as i64;
    let sign = if frames < 0 { "-" } else { "" };
    let frames = frames.abs();
    let seconds = frames / nominal;
    format!("{sign}{:02}:{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60, frames % nominal)
}

fn seconds(samples: i64) -> String {
    format!("{:+.3} s", samples as f64 / SYNC_RATE as f64)
}

fn render(sequence: &Sequence, timeline: &Path) -> String {
    let labels = track_labels(&sequence.tracks);
    let placed: Vec<_> = sequence
        .tracks
        .iter()
        .zip(&labels)
        .flat_map(|(track, label)| track.clips.iter().map(move |c| (label, c)))
        .collect();
    let reference = placed.iter().find(|(_, clip)| clip.path == sequence.reference).map_or(0, |(_, clip)| clip.start);
    let count = |pick: fn(&SequenceClip) -> bool| placed.iter().filter(|(_, clip)| pick(clip)).count();
    let mut out = String::new();
    let _ = writeln!(out, "{TITLE}");
    let _ = writeln!(out, "Sequence: {}", sequence.name);
    let _ = writeln!(out, "Timeline: {}", timeline.display());
    let _ = writeln!(out, "Reference: {}", sequence.reference.display());
    let _ = writeln!(out, "Frame rate: {} fps", sequence.fps);
    if let Some(wall_clock) = sequence.wall_clock {
        let _ = writeln!(
            out,
            "Starts: {} (timecode is the cameras' time of day; past midnight it counts on from 24:00)",
            super::names::format_wall_clock(wall_clock)
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "Summary");
    let by_name = count(|c| c.file_name_time);
    if by_name > 0 {
        let _ = writeln!(out, "  Placed by file-name time: {by_name} (to the second the recorder wrote)");
    }
    let audio = count(|c| c.confidence.is_some() && !c.edited && c.island.is_none());
    let islands = count(|c| c.island.is_some());
    let approximate = count(|c| c.placed() && c.approximate());
    let lost = count(|c| !c.placed());
    if by_name == 0 || audio + approximate > 0 {
        let _ = writeln!(out, "  Synchronized by audio:  {audio}");
        let _ = writeln!(out, "  Approximate (*):        {approximate}");
    }
    if islands > 0 {
        let _ = writeln!(out, "  Only with their island (~): {islands}");
    }
    let _ = writeln!(out, "  Not synchronized (x):   {lost}");
    let _ = writeln!(out);
    let _ = writeln!(out, "Tracks");
    for (track, label) in sequence.tracks.iter().zip(&labels) {
        let disabled = if track.guide_audio { " (audio track off)" } else { "" };
        let clips = match track.clips.len() {
            1 => "1 clip".to_owned(),
            n => format!("{n} clips"),
        };
        let _ = writeln!(out, "  {label:<8} {} · {clips}{disabled}", track.name);
    }
    let section = |out: &mut String, title: &str, note: &str, pick: &dyn Fn(&SequenceClip) -> bool| {
        let clips: Vec<_> = placed.iter().filter(|(_, clip)| pick(clip)).collect();
        if clips.is_empty() {
            return;
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "{title}");
        let _ = writeln!(out, "  {note}");
        for (label, clip) in clips {
            let _ = writeln!(
                out,
                "  {label:<8} {}  {}  {}",
                timecode(sequence.start_samples() + clip.start, sequence.fps),
                status(clip),
                clip.path.display()
            );
        }
    };
    section(
        &mut out,
        "Approximate (*): check these",
        "Placed by the camera clock (to about a second), or only the larger part of an edited clip matches.",
        &|clip| clip.placed() && clip.approximate(),
    );
    section(
        &mut out,
        "Islands (~n): synchronized only among themselves",
        "They share sound with each other but not with the timeline: each island's clips are in step, \
         the island itself after the end of the sequence or where its sync target was. ~1, ~2… number the islands.",
        &|clip| clip.island.is_some(),
    );
    section(
        &mut out,
        "Not synchronized (x)",
        "No shared audio was found; these are parked after the end of the sequence (in order by their \
         camera's clock, where a clip of theirs was chosen for that).",
        &|clip| !clip.placed(),
    );
    if !sequence.markers.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "Events ({})", sequence.markers.len());
        let _ = writeln!(out, "  Detections from the camera's log, as timeline markers.");
        for marker in &sequence.markers {
            let _ = writeln!(
                out,
                "  {}  {:<8} {:>5.0} s",
                timecode(sequence.start_samples() + marker.start, sequence.fps),
                marker.name,
                marker.duration as f64 / SYNC_RATE as f64
            );
        }
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "All clips");
    let _ = writeln!(
        out,
        "  Drift is the clip clock against the reference. Clips are placed so that their middle is right;\n  \
         \"at ends\" is how far their ends stray because of it."
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "  {:<8} {:<12} {:<13} {:<12} {:<28} {:>6} {:>9} {:>8}  File",
        "Track", "Timeline", "To reference", "Duration", "Status", "Match", "Drift", "At ends"
    );
    for (label, clip) in &placed {
        let offset = if clip.placed() { seconds(clip.start - reference) } else { "-".into() };
        let matched = clip.confidence.map_or("-".into(), |c| format!("{c:.2}"));
        let drift = clip.drift_ppm.map_or("-".into(), |ppm| format!("{ppm:+.1} ppm"));
        let error =
            if clip.drift_ppm.is_some() { format!("{:.0} ms", clip.drift_error() * 1000.0) } else { "-".into() };
        let _ = writeln!(
            out,
            "  {label:<8} {:<12} {offset:<13} {:<12} {:<28} {matched:>6} {drift:>9} {error:>8}  {}",
            timecode(sequence.start_samples() + clip.start, sequence.fps),
            timecode(clip.duration, sequence.fps),
            status(clip),
            clip.path.display()
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(name: &str, video: bool, start: i64) -> SequenceClip {
        SequenceClip {
            path: PathBuf::from(format!("/shoot/{name}")),
            start,
            duration: 60 * SYNC_RATE as i64,
            video: video.then_some(0),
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
        }
    }

    #[test]
    fn alignment_report_numbers_tracks_and_lists_what_to_check() {
        let mut approximate = clip("B.MP4", true, 10 * SYNC_RATE as i64);
        approximate.confidence = None;
        approximate.timestamp_aligned = true;
        let mut missing = clip("song.mp3", false, 900 * SYNC_RATE as i64);
        missing.confidence = None;
        let mut drifting = clip("mix.wav", false, 0);
        drifting.drift_ppm = Some(20.0);
        let track = |name: &str, clips| SequenceTrack { name: name.into(), clips, guide_audio: false };
        let sequence = Sequence {
            name: "Concert".into(),
            fps: 25.0,
            reference: PathBuf::from("/shoot/A.MP4"),
            markers: Vec::new(),
            wall_clock: None,
            tracks: vec![
                track("Camera A", vec![clip("A.MP4", true, 0)]),
                track("Camera B", vec![approximate]),
                track("Desk", vec![drifting, missing]),
            ],
        };
        assert_eq!(track_labels(&sequence.tracks), ["V1/A1", "V2/A2", "A3"]);
        let text = render(&sequence, Path::new("/shoot/Concert.otio"));
        assert!(text.contains("Approximate (*):        1"), "{text}");
        assert!(text.contains("V2/A2    00:00:10:00  approximate: recording time  /shoot/B.MP4"), "{text}");
        assert!(text.contains("A3       00:15:00:00  not synchronized  /shoot/song.mp3"), "{text}");
        assert!(text.contains("+20.0 ppm"), "{text}");
        assert!(text.contains("   0 ms") || text.contains("  1 ms"), "{text}");
        assert_eq!(path_for(Path::new("/shoot/Concert.otio")), Path::new("/shoot/Concert.txt"));
    }

    #[test]
    fn alignment_report_never_overwrites_someone_elses_file() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("navp-report-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let notes = root.join("Concert.txt");
        std::fs::write(&notes, "my own notes")?;
        assert_eq!(ours_or_free(notes.clone(), TITLE), root.join("Concert (2).txt"));
        std::fs::write(root.join("Concert (2).txt"), format!("{TITLE}\nold"))?;
        assert_eq!(ours_or_free(notes.clone(), TITLE), root.join("Concert (2).txt"));
        std::fs::write(&notes, format!("{TITLE}\nold"))?;
        assert_eq!(ours_or_free(notes.clone(), TITLE), notes);
        std::fs::remove_dir_all(&root)
    }
}
