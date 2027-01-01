//! Multicam sequences: OpenTimelineIO timelines, as NAVP exports them after
//! synchronizing recordings (and as editors write them), read for playback.
//!
//! Times on the timeline are seconds from its first frame. A sequence placed
//! by the cameras' clock also knows the date and time of that frame
//! (`wall_clock`), so the UI can show and navigate it as time of day.
use serde_json::Value;
use std::path::{Path, PathBuf};

/// A timeline played as a multicam sequence: an `.otio` file, except one
/// that is only a run of numbered pictures (`image_sequence`), which plays
/// as a video.
pub fn is_sequence_path(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("otio"))
        && !crate::image_sequence::is_image_sequence_file(path)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sequence {
    pub name: String,
    pub fps: f64,
    /// The recorders' wall-clock time at timeline time 0, in seconds counted
    /// as if UTC (no time zone: the cameras' own clock).
    pub wall_clock: Option<i64>,
    /// The timecode of timeline time 0, in seconds (a timeline may start at 01:00:00:00).
    pub start_timecode: f64,
    pub tracks: Vec<Track>,
    pub markers: Vec<Marker>,
    /// The recording NAVP synchronized everything to, if it says.
    pub reference: Option<PathBuf>,
    /// NAVP wrote the file (it carries NAVP's metadata), so NAVP may change
    /// it; anyone else's file is never written.
    pub navp_made: bool,
    /// The edited version made in NAVP (a rough multicam cut): where each
    /// camera (by name) takes over, in timeline seconds.
    pub program: Vec<(f64, String)>,
    /// Each track's location (`metadata.navp.location`), by track index,
    /// when synchronizing went location by location.
    pub locations: Vec<Option<String>>,
    /// Each location's own reference recording (its sound).
    pub location_references: Vec<(String, PathBuf)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub name: String,
    pub video: bool,
    /// Off in the editor (guide audio of a second camera).
    pub enabled: bool,
    pub clips: Vec<Clip>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    pub path: PathBuf,
    pub name: String,
    /// Where it starts on the timeline.
    pub start: f64,
    pub duration: f64,
    /// Where in the file the timeline's part starts.
    pub source_start: f64,
    /// The color NAVP gave it (a Resolve clip color name), if any.
    pub color: Option<String>,
    /// How NAVP placed it: "audio", "recording_timestamp", "file_name_time",
    /// "island" (in step only with its island, after the end), "unmatched",
    /// "camera_clock" (not synchronized, in order by its camera's clock).
    pub timing: Option<String>,
    /// Its island's number (from 1), when `timing` is "island".
    pub island: Option<usize>,
    /// How sure NAVP was of its sound's match, 0 to 1.
    pub confidence: Option<f64>,
    /// How fast its clock runs against the reference's, in parts per
    /// million, and how far off that puts its ends (seconds; it is placed so
    /// that its middle is right).
    pub drift: Option<(f64, f64)>,
    /// Only this channel of the file's sound is the clip's (an applause
    /// track made from one channel, `navp.audio_channel`).
    pub channel: Option<AudioChannel>,
    /// Only the larger part of it matched (cut together from more than one
    /// moment).
    pub edited: bool,
    /// Placed by its device's clock, with others found by sound from it.
    pub clock_anchor: bool,
    /// Found by sound from a clip placed by its clock.
    pub via_clock: bool,
}

impl Clip {
    pub fn end(&self) -> f64 {
        self.start + self.duration
    }

    /// The file position that plays at timeline time `t`.
    pub fn file_time(&self, t: f64) -> f64 {
        self.source_start + (t - self.start).max(0.0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Marker {
    pub start: f64,
    pub duration: f64,
    pub name: String,
    /// A Resolve marker color name ("Blue", "Red", …).
    pub color: String,
    /// The marker's note (OTIO's comment).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// The location it belongs to (a sequence synchronized by locations:
    /// each has its own program), or none: the whole sequence's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

/// A surveillance camera's detections and their marker colors (Reolink's).
pub const EVENT_KINDS: &[(&str, &str)] =
    &[("Person", "Red"), ("Vehicle", "Blue"), ("Animal", "Green"), ("Motion", "Yellow")];

impl Marker {
    /// What kind of mark it is, for a timeline's legend: a camera's
    /// detection by its name ("Person"), any other marker by its color
    /// ("Red markers"), so hiding one never hides the other.
    pub fn kind(&self) -> String {
        if EVENT_KINDS.iter().any(|(kind, color)| *kind == self.name && *color == self.color) {
            self.name.clone()
        } else {
            format!("{} markers", self.color)
        }
    }
}

/// A camera's clips that share a file: the video track and the audio track
/// that carry the same recording.
#[derive(Clone, Debug, PartialEq)]
pub struct Camera {
    pub name: String,
    /// Index into `Sequence::tracks` of the pictures, if any.
    pub video: Option<usize>,
    /// Index of the track with its sound, if any.
    pub audio: Option<usize>,
    /// Where it stood (its track's location).
    pub location: Option<String>,
}

/// The location of tracks that stood at none, when others did.
pub const OTHER_LOCATION: &str = "Other";

/// Tolerance for "the next clip starts right where this one ends".
pub const JOIN: f64 = 0.25;

impl Sequence {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let json: Value = serde_json::from_str(&text)?;
        Self::parse(&json, path.parent().unwrap_or(Path::new(".")))
    }

    pub fn parse(json: &Value, base: &Path) -> anyhow::Result<Self> {
        anyhow::ensure!(
            json["OTIO_SCHEMA"].as_str().is_some_and(|s| s.starts_with("Timeline.")),
            "Not an OpenTimelineIO timeline"
        );
        let stack = &json["tracks"];
        let mut fps = rate_of(&json["global_start_time"]);
        let mut tracks = Vec::new();
        let mut locations = Vec::new();
        for track in stack["children"].as_array().into_iter().flatten() {
            if !track["OTIO_SCHEMA"].as_str().is_some_and(|s| s.starts_with("Track.")) {
                continue;
            }
            // The program NAVP writes from its cuts is no camera.
            if track["metadata"]["navp"]["program"].as_bool() == Some(true) {
                continue;
            }
            let video = track["kind"].as_str() != Some("Audio");
            let mut head = 0.0;
            let mut clips = Vec::new();
            for child in track["children"].as_array().into_iter().flatten() {
                let schema = child["OTIO_SCHEMA"].as_str().unwrap_or("");
                // Transitions overlap their neighbours and take no time of their own.
                if schema.starts_with("Transition.") {
                    continue;
                }
                let range = &child["source_range"];
                let duration = seconds(&range["duration"]).unwrap_or(0.0);
                if fps.is_none() {
                    fps = rate_of(&range["duration"]);
                }
                if schema.starts_with("Clip.")
                    && child["enabled"].as_bool() != Some(false)
                    && let Some(media) = media_reference(child)
                    && let Some(path) = media_path(media, base)
                {
                    let available = seconds(&media["available_range"]["start_time"]).unwrap_or(0.0);
                    let source_start = (seconds(&range["start_time"]).unwrap_or(available) - available).max(0.0);
                    let navp = &child["metadata"]["navp"];
                    clips.push(Clip {
                        name: child["name"].as_str().map(str::to_owned).unwrap_or_else(|| file_name(&path)),
                        path,
                        start: head,
                        duration,
                        source_start,
                        color: navp["color"].as_str().map(str::to_owned),
                        timing: navp["timing"].as_str().map(str::to_owned),
                        island: navp["island"].as_u64().map(|n| n as usize),
                        confidence: navp["audio_match"].as_f64(),
                        drift: navp["drift_ppm"]
                            .as_f64()
                            .map(|ppm| (ppm, navp["drift_error_seconds"].as_f64().unwrap_or(0.0))),
                        channel: serde_json::from_value(navp["audio_channel"].clone()).ok(),
                        edited: navp["edited"].as_bool().unwrap_or(false),
                        clock_anchor: navp["clock_anchor"].as_bool().unwrap_or(false),
                        via_clock: navp["via_clock"].as_bool().unwrap_or(false),
                    });
                }
                head += duration;
            }
            locations.push(track["metadata"]["navp"]["location"].as_str().map(str::to_owned));
            tracks.push(Track {
                name: track["name"].as_str().unwrap_or("").to_owned(),
                video,
                enabled: track["enabled"].as_bool() != Some(false),
                clips,
            });
        }
        let fps = fps.unwrap_or(25.0);
        let mut markers: Vec<Marker> = stack["markers"]
            .as_array()
            .into_iter()
            .chain(json["markers"].as_array())
            .flatten()
            .filter_map(|marker| {
                let range = &marker["marked_range"];
                Some(Marker {
                    start: seconds(&range["start_time"])?,
                    duration: seconds(&range["duration"]).unwrap_or(0.0),
                    name: marker["name"].as_str().unwrap_or("").to_owned(),
                    color: marker["metadata"]["navp"]["color"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| marker["color"].as_str().map(title_case))
                        .unwrap_or_else(|| "Blue".to_owned()),
                    note: marker["comment"].as_str().unwrap_or("").to_owned(),
                    location: marker["metadata"]["navp"]["location"].as_str().map(str::to_owned),
                })
            })
            .collect();
        markers.sort_by(|a, b| a.start.total_cmp(&b.start));
        let wall_clock = json["metadata"]["navp"]["wall_clock_start"].as_str().and_then(parse_wall_clock);
        let reference = json["metadata"]["navp"]["reference"]
            .as_str()
            .and_then(|target| media_path(&serde_json::json!({ "target_url": target }), base));
        let placed_by_sound =
            tracks.iter().flat_map(|t: &Track| &t.clips).any(|c| c.timing.as_deref() == Some("audio"));
        // Earlier exports by file-name times named their first file the reference.
        let reference = reference.filter(|_| placed_by_sound);
        let mut sequence = Sequence {
            name: json["name"].as_str().unwrap_or("Sequence").to_owned(),
            fps,
            wall_clock,
            start_timecode: seconds(&json["global_start_time"]).unwrap_or(0.0),
            tracks,
            markers,
            reference,
            navp_made: json["metadata"]["navp"].is_object(),
            program: json["metadata"]["navp"]["program"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|cut| Some((cut["at"].as_f64()?, cut["camera"].as_str().unwrap_or("").to_owned())))
                .collect(),
            locations,
            location_references: json["metadata"]["navp"]["location_references"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(location, target)| {
                    let path = media_path(&serde_json::json!({ "target_url": target.as_str()? }), base)?;
                    Some((location.clone(), path))
                })
                .collect(),
        };
        if json["metadata"]["navp"]["joined"].is_object() {
            sequence.play_sound_only_clips();
        }
        Ok(sequence)
    }

    /// A joined sequence's sound-only items sit on the audio track with a gap
    /// on the video track (as editors expect). A camera plays what its video
    /// track holds, so here the gap gets the sound's clip: it is played, and
    /// not skipped as a gap. Only in memory; the file stays as it is.
    fn play_sound_only_clips(&mut self) {
        for camera in self.cameras() {
            let (Some(video), Some(audio)) = (camera.video, camera.audio) else { continue };
            let sound_only: Vec<Clip> = self.tracks[audio]
                .clips
                .iter()
                .filter(|clip| {
                    !self.tracks[video].clips.iter().any(|v| v.start < clip.end() - 1e-6 && clip.start < v.end() - 1e-6)
                })
                .cloned()
                .collect();
            let clips = &mut self.tracks[video].clips;
            clips.extend(sound_only);
            clips.sort_by(|a, b| a.start.total_cmp(&b.start));
        }
    }

    pub fn duration(&self) -> f64 {
        self.tracks.iter().flat_map(|t| &t.clips).map(Clip::end).fold(0.0, f64::max)
    }

    /// Cameras: each video track with the audio track that holds the same
    /// files (where both have a clip, the same file at the same time; a
    /// joined sequence's sound-only items and silent ones leave gaps in the
    /// other), then the audio tracks no picture claimed (recorders).
    pub fn cameras(&self) -> Vec<Camera> {
        let same_recordings = |video: &Track, audio: &Track| {
            let mut shared = false;
            for clip in &audio.clips {
                for other in video.clips.iter().filter(|v| v.start < clip.end() - 1e-6 && clip.start < v.end() - 1e-6) {
                    if other.path != clip.path || (other.start - clip.start).abs() > 1e-3 {
                        return false;
                    }
                    shared = true;
                }
            }
            shared
        };
        let mut taken = vec![false; self.tracks.len()];
        let mut cameras = Vec::new();
        for (index, track) in self.tracks.iter().enumerate().filter(|(_, t)| t.video) {
            let audio =
                self.tracks.iter().enumerate().position(|(i, t)| !t.video && !taken[i] && same_recordings(track, t));
            if let Some(a) = audio {
                taken[a] = true;
            }
            let location = self.location_of(index).or_else(|| audio.and_then(|a| self.location_of(a)));
            cameras.push(Camera { name: track.name.clone(), video: Some(index), audio, location });
        }
        for (index, track) in self.tracks.iter().enumerate() {
            if !track.video && !taken[index] && !track.clips.is_empty() {
                let location = self.location_of(index);
                cameras.push(Camera { name: track.name.clone(), video: None, audio: Some(index), location });
            }
        }
        cameras
    }

    fn location_of(&self, track: usize) -> Option<String> {
        self.locations.get(track).cloned().flatten()
    }

    /// The locations the tracks stood at, in the tracks' order; "Other" last
    /// for tracks of none (when any track has one).
    pub fn location_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for location in self.locations.iter().flatten() {
            if !names.contains(location) {
                names.push(location.clone());
            }
        }
        let other = self.tracks.iter().enumerate().any(|(i, t)| !t.clips.is_empty() && self.location_of(i).is_none());
        if !names.is_empty() && other {
            names.push(OTHER_LOCATION.to_owned());
        }
        names
    }

    /// The reference of `location` (its own), or the sequence's.
    pub fn reference_at(&self, location: Option<&str>) -> Option<&PathBuf> {
        match location {
            Some(location) => self.location_references.iter().find(|(name, _)| name == location).map(|(_, path)| path),
            None => self.reference.as_ref(),
        }
    }

    /// The camera whose recordings include the reference, else the first
    /// recorder without pictures.
    pub fn reference_camera(&self, cameras: &[Camera]) -> Option<usize> {
        let holds = |track: Option<usize>| {
            track.is_some_and(|t| self.tracks[t].clips.iter().any(|c| Some(&c.path) == self.reference.as_ref()))
        };
        cameras
            .iter()
            .position(|c| holds(c.audio) || holds(c.video))
            .or_else(|| cameras.iter().position(|c| c.video.is_none()))
    }

    /// The clip of `track` playing at `t`, if any.
    pub fn clip_at(&self, track: usize, t: f64) -> Option<usize> {
        let clips = &self.tracks.get(track)?.clips;
        // Clips are in order; the last one starting at or before t.
        let i = clips.partition_point(|c| c.start <= t + 1e-6).checked_sub(1)?;
        (t < clips[i].end() - 1e-6).then_some(i)
    }

    pub fn clip_at_opt(&self, track: Option<usize>, t: f64) -> Option<usize> {
        self.clip_at(track?, t)
    }

    /// The first clip of `track` that starts after `t`.
    pub fn next_clip(&self, track: usize, t: f64) -> Option<usize> {
        let clips = &self.tracks.get(track)?.clips;
        let i = clips.partition_point(|c| c.start <= t + 1e-6);
        (i < clips.len()).then_some(i)
    }

    /// The last clip of `track` that ends at or before `t`.
    pub fn previous_clip(&self, track: usize, t: f64) -> Option<usize> {
        let clips = &self.tracks.get(track)?.clips;
        clips.iter().rposition(|c| c.end() <= t + 1e-6)
    }

    /// Where anything is recorded next, on any of `tracks`, after `t`.
    pub fn next_recording(&self, tracks: &[usize], t: f64) -> Option<f64> {
        tracks
            .iter()
            .filter_map(|&track| {
                if self.clip_at(track, t).is_some() {
                    return Some(t);
                }
                self.next_clip(track, t).map(|i| self.tracks[track].clips[i].start)
            })
            .min_by(f64::total_cmp)
    }

    /// Wall-clock seconds of timeline time `t`, when the sequence is dated.
    pub fn wall_time(&self, t: f64) -> Option<f64> {
        self.wall_clock.map(|w| w as f64 + t)
    }

    /// `14:07:06` (time of day) for a dated sequence, otherwise the
    /// timeline's timecode as `01:02:03`.
    pub fn clock_label(&self, t: f64) -> String {
        let s = self.wall_time(t).unwrap_or(self.start_timecode + t);
        let s = s.floor() as i64;
        let day = s.rem_euclid(86_400);
        format!("{:02}:{:02}:{:02}", day / 3600, day / 60 % 60, day % 60)
    }

    /// `Sun 5 Jul 2026` for a dated sequence.
    pub fn date_label(&self, t: f64) -> Option<String> {
        let s = self.wall_time(t)?.floor() as i64;
        let days = s.div_euclid(86_400);
        let (y, m, d) = civil_from_days(days);
        const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
        Some(format!("{} {d} {} {y}", WEEKDAYS[days.rem_euclid(7) as usize], MONTHS[(m - 1) as usize]))
    }
}

fn rate_of(time: &Value) -> Option<f64> {
    time["rate"].as_f64().filter(|r| r.is_finite() && *r > 0.0)
}

fn seconds(time: &Value) -> Option<f64> {
    Some(time["value"].as_f64()? / rate_of(time)?)
}

fn media_reference(clip: &Value) -> Option<&Value> {
    let references = &clip["media_references"];
    if references.is_object() {
        let key = clip["active_media_reference_key"].as_str().unwrap_or("DEFAULT_MEDIA");
        return references.get(key).or_else(|| references.as_object()?.values().next());
    }
    clip.get("media_reference").filter(|r| r.is_object())
}

fn media_path(media: &Value, base: &Path) -> Option<PathBuf> {
    let target = media["target_url"].as_str()?;
    let path = if let Some(rest) = target.strip_prefix("file://") {
        // file:///home/... or file://localhost/home/...
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        PathBuf::from(percent_decode(rest))
    } else {
        PathBuf::from(target)
    };
    Some(if path.is_relative() { base.join(path) } else { path })
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn title_case(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut chars = lower.chars();
    chars.next().map(|c| c.to_ascii_uppercase().to_string() + chars.as_str()).unwrap_or_default()
}

pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// A track's children (clips and gaps, OTIO JSON) cut to `start`..`end`
/// (seconds from the track's start): what lies outside goes, the clips at
/// the edges are trimmed, transitions dropped.
pub fn cut_children(children: Vec<Value>, start: f64, end: f64) -> Vec<Value> {
    let seconds = |t: &Value| -> Option<f64> { Some(t["value"].as_f64()? / t["rate"].as_f64()?) };
    let mut head = 0.0;
    let mut kept = Vec::new();
    for mut child in children {
        if child["OTIO_SCHEMA"].as_str().unwrap_or("").starts_with("Transition.") {
            continue;
        }
        let duration = &child["source_range"]["duration"];
        let (Some(length), Some(rate)) = (seconds(duration), duration["rate"].as_f64()) else { continue };
        let (from, to) = (head, head + length);
        head = to;
        let (a, b) = (from.max(start), to.min(end));
        if b - a < 0.5 / rate {
            continue;
        }
        let range = &mut child["source_range"];
        let first = range["start_time"]["value"].as_f64().unwrap_or(0.0);
        range["start_time"]["value"] = serde_json::json!((first + ((a - from) * rate).round()) as i64);
        range["duration"]["value"] = serde_json::json!(((b - a) * rate).round().max(1.0) as i64);
        // Clip markers outside what is left go.
        if let Some(markers) = child["markers"].as_array_mut() {
            let lo = first / rate + (a - from);
            markers.retain(|m| {
                let at = seconds(&m["marked_range"]["start_time"]).unwrap_or(0.0);
                at >= lo && at < lo + (b - a)
            });
        }
        kept.push(child);
    }
    kept
}

/// One channel of a file's sound: of its stream `stream` (the file's own
/// stream index), channel `channel` (from 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct AudioChannel {
    pub stream: usize,
    pub channel: usize,
}

/// Adds (or replaces) an audience track to the timeline in `path`: the
/// audio of the sequence's track `track` (an index into `Sequence::tracks`)
/// only over `spans` (timeline seconds), each faded in and out over `fade`
/// seconds (in NAVP's clip metadata; the Resolve script applies it).
/// From one channel of the track's sound (`channel`, with its label), each
/// clip says which (`navp.audio_channel`), and the track's name ends in
/// the label. Written into the file if NAVP made it, else into NAVP's copy of it
/// (`NAVP/sequences/<name> - NAVP.otio`, see `navp_copy`). Returns the file written.
pub fn add_applause_track(
    path: &Path,
    track: usize,
    camera: &str,
    channel: Option<(AudioChannel, &str)>,
    spans: &[(f64, f64)],
    fade: f64,
) -> anyhow::Result<PathBuf> {
    use serde_json::json;
    let mut timeline: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let ours = timeline["metadata"]["navp"].is_object();
    let stack = timeline["tracks"]["children"].as_array_mut().ok_or_else(|| anyhow::anyhow!("No tracks"))?;
    // Counted as `Sequence::load` counts them: the program is no camera.
    let source = stack
        .iter()
        .filter(|t| t["OTIO_SCHEMA"].as_str().is_some_and(|s| s.starts_with("Track.")))
        .filter(|t| t["metadata"]["navp"]["program"].as_bool() != Some(true))
        .nth(track)
        .ok_or_else(|| anyhow::anyhow!("No such track"))?
        .clone();
    let children = source["children"].as_array().cloned().unwrap_or_default();
    let rate = children
        .iter()
        .find_map(|c| c["source_range"]["duration"]["rate"].as_f64())
        .ok_or_else(|| anyhow::anyhow!("The track is empty"))?;
    let gap = |seconds: f64| {
        let time = |v: i64| json!({"OTIO_SCHEMA": "RationalTime.1", "value": v, "rate": rate});
        json!({"OTIO_SCHEMA": "Gap.1", "name": "", "metadata": {}, "effects": [], "markers": [], "enabled": true,
            "source_range": {"OTIO_SCHEMA": "TimeRange.1", "start_time": time(0), "duration": time((seconds * rate).round() as i64)}})
    };
    let mut out = Vec::new();
    let mut head = 0.0;
    for &(a, b) in spans {
        let a = (a * rate).round() / rate;
        let b = (b * rate).round() / rate;
        if b <= a || a < head {
            continue;
        }
        let mut pieces = cut_children(children.clone(), a, b);
        pieces.retain(|p| p["OTIO_SCHEMA"].as_str().is_some_and(|s| s.starts_with("Clip.")));
        if pieces.is_empty() {
            continue;
        }
        // Each span is whole clips only where the camera recorded.
        let length: f64 =
            pieces.iter().map(|p| p["source_range"]["duration"]["value"].as_f64().unwrap_or(0.0) / rate).sum();
        if a > head {
            out.push(gap(a - head));
        }
        let last = pieces.len() - 1;
        for (i, piece) in pieces.iter_mut().enumerate() {
            let navp = &mut piece["metadata"]["navp"];
            if !navp.is_object() {
                *navp = json!({});
            }
            navp["fade_in"] = json!(if i == 0 { fade } else { 0.0 });
            navp["fade_out"] = json!(if i == last { fade } else { 0.0 });
            if let Some((c, _)) = channel {
                navp["audio_channel"] = json!(c);
            }
            if let Some(m) = piece["metadata"].as_object_mut() {
                m.remove("Resolve_OTIO");
            }
        }
        out.extend(pieces);
        head = a + length;
    }
    anyhow::ensure!(!out.is_empty(), "No applause was found");
    // At the camera's location, with that location's tracks.
    let location = source["metadata"]["navp"]["location"].clone();
    let mut navp = json!({"applause": {"camera": camera, "fade": fade}});
    if location.is_string() {
        navp["location"] = location.clone();
    }
    let name = match channel {
        Some((c, label)) => {
            navp["applause"]["channel"] = json!(c);
            format!("Applause · {camera} · {label}")
        }
        None => format!("Applause · {camera}"),
    };
    let channel_json = navp["applause"]["channel"].clone();
    let new_track = json!({"OTIO_SCHEMA": "Track.1", "name": name,
        "metadata": {"navp": navp},
        "source_range": null, "effects": [], "markers": [], "enabled": true, "kind": "Audio", "children": out});
    // The camera's earlier applause track from the same sound goes.
    stack.retain(|t| {
        let applause = &t["metadata"]["navp"]["applause"];
        applause["camera"].as_str() != Some(camera) || applause["channel"] != channel_json
    });
    let after = location
        .is_string()
        .then(|| stack.iter().rposition(|t| t["metadata"]["navp"]["location"] == location))
        .flatten();
    match after {
        Some(last) => stack.insert(last + 1, new_track),
        None => stack.push(new_track),
    }
    let target = if ours {
        path.to_path_buf()
    } else {
        if !timeline["metadata"].is_object() {
            timeline["metadata"] = json!({});
        }
        timeline["metadata"]["navp"] = json!({"copy_of": path.to_string_lossy()});
        navp_copy(path)?
    };
    crate::playlist::collections::storage::write_atomic(&target, &serde_json::to_vec_pretty(&timeline)?)?;
    Ok(target)
}

/// Takes the applause track named `name` (one `add_applause_track` made)
/// out of the timeline in `path`, a file NAVP made or its copy.
pub fn remove_applause_track(path: &Path, name: &str) -> anyhow::Result<()> {
    let mut timeline: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    anyhow::ensure!(timeline["metadata"]["navp"].is_object(), "Not a timeline NAVP wrote");
    let stack = timeline["tracks"]["children"].as_array_mut().ok_or_else(|| anyhow::anyhow!("No tracks"))?;
    let before = stack.len();
    stack.retain(|t| !(t["metadata"]["navp"]["applause"].is_object() && t["name"].as_str() == Some(name)));
    anyhow::ensure!(stack.len() < before, "No such applause track");
    crate::playlist::collections::storage::write_atomic(path, &serde_json::to_vec_pretty(&timeline)?)?;
    Ok(())
}

/// Writes the program (rough cut) into the timeline in `path`: its cuts in
/// NAVP's metadata, and a video track "Program" above the cameras made of
/// the cameras' own clips over each part (nothing re-encoded), for editors.
/// `cuts`: where each part starts, the index of its camera's video track
/// (into `Sequence::tracks`) and the camera's name; `end`: where the last
/// part ends. Into the file if NAVP made it, else into NAVP's copy of it
/// (`navp_copy`). Returns the file written.
pub fn write_program(path: &Path, cuts: &[(f64, Option<usize>, String)], end: f64) -> anyhow::Result<PathBuf> {
    use serde_json::json;
    let mut timeline: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let ours = timeline["metadata"]["navp"].is_object();
    let stack = timeline["tracks"]["children"].as_array_mut().ok_or_else(|| anyhow::anyhow!("No tracks"))?;
    stack.retain(|t| t["metadata"]["navp"]["program"].as_bool() != Some(true));
    let tracks: Vec<&Value> =
        stack.iter().filter(|t| t["OTIO_SCHEMA"].as_str().is_some_and(|s| s.starts_with("Track."))).collect();
    let rate = tracks
        .iter()
        .flat_map(|t| t["children"].as_array().into_iter().flatten())
        .find_map(|c| c["source_range"]["duration"]["rate"].as_f64())
        .unwrap_or(25.0);
    let gap = |seconds: f64| {
        let time = |v: i64| json!({"OTIO_SCHEMA": "RationalTime.1", "value": v, "rate": rate});
        json!({"OTIO_SCHEMA": "Gap.1", "name": "", "metadata": {}, "effects": [], "markers": [], "enabled": true,
            "source_range": {"OTIO_SCHEMA": "TimeRange.1", "start_time": time(0), "duration": time((seconds * rate).round() as i64)}})
    };
    let snap = |t: f64| (t * rate).round() / rate;
    let mut children = Vec::new();
    let mut head = 0.0;
    for (i, (at, track, _)) in cuts.iter().enumerate() {
        let a = snap(*at).max(head);
        let b = snap(cuts.get(i + 1).map_or(end, |c| c.0)).min(snap(end));
        if b <= a {
            continue;
        }
        // No camera here: the program is a gap until the next part.
        let Some(source) = track.and_then(|t| tracks.get(t)) else { continue };
        if a > head {
            children.push(gap(a - head));
            head = a;
        }
        let pieces = cut_children(source["children"].as_array().cloned().unwrap_or_default(), a, b);
        for mut piece in pieces {
            let length = piece["source_range"]["duration"]["value"].as_f64().unwrap_or(0.0) / rate;
            // Unlinked: the program has no sound of its own.
            if let Some(m) = piece["metadata"].as_object_mut() {
                m.remove("Resolve_OTIO");
            }
            children.push(piece);
            head += length;
        }
        if b > head + 0.5 / rate {
            children.push(gap(b - head));
            head = b;
        }
    }
    let program = json!({"OTIO_SCHEMA": "Track.1", "name": "Program",
        "metadata": {"navp": {"program": true}}, "source_range": null, "effects": [], "markers": [],
        "enabled": true, "kind": "Video", "children": children});
    // Above the cameras: after the last video track.
    let last_video = stack.iter().rposition(|t| t["kind"].as_str() == Some("Video")).map_or(0, |i| i + 1);
    stack.insert(last_video, program);
    if !timeline["metadata"].is_object() {
        timeline["metadata"] = json!({});
    }
    if !ours {
        timeline["metadata"]["navp"] = json!({"copy_of": path.to_string_lossy()});
    }
    timeline["metadata"]["navp"]["program"] =
        Value::Array(cuts.iter().map(|(at, track, name)| {
            json!({"at": snap(*at), "camera": if track.is_some() { json!(name) } else { Value::Null }})
        }).collect());
    let target = if ours { path.to_path_buf() } else { navp_copy(path)? };
    crate::playlist::collections::storage::write_atomic(&target, &serde_json::to_vec_pretty(&timeline)?)?;
    Ok(target)
}

/// Writes each video clip's color transform (`engine::color`) into NAVP's
/// own timeline in `path` (`metadata.navp.color_transform`: what it is and
/// NAVP's LUT, which its Resolve script puts on a node), or takes it out
/// where `transforms` has `None` for the clip's file. Files not in
/// `transforms` are left as they are. Writes only when something changed;
/// returns whether it did.
/// What a clip's colors go through in Resolve: the color transform, a
/// creative look after it (its label and LUT), and both in one LUT.
#[derive(Clone, Debug, Default)]
pub struct ClipColor {
    pub transform: Option<crate::engine::color::Resolved>,
    pub look: Option<(String, PathBuf)>,
    pub combined: Option<PathBuf>,
}

pub fn write_color_transforms(
    path: &Path,
    transforms: &std::collections::HashMap<PathBuf, ClipColor>,
    last_node: bool,
    managed: bool,
) -> anyhow::Result<bool> {
    use serde_json::json;
    let mut timeline: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    anyhow::ensure!(timeline["metadata"]["navp"].is_object(), "Not NAVP's timeline");
    let base = path.parent().unwrap_or(Path::new("."));
    // Where the Resolve script puts the LUT: the clip's last node or its first.
    let node = json!(if last_node { "last" } else { "first" });
    // Or the clip's Input Color Space, by Resolve's color management.
    let mode = json!(if managed { "managed" } else { "lut" });
    let mut changed =
        timeline["metadata"]["navp"]["lut_node"] != node || timeline["metadata"]["navp"]["resolve_color"] != mode;
    timeline["metadata"]["navp"]["lut_node"] = node;
    timeline["metadata"]["navp"]["resolve_color"] = mode;
    // The program's clips too: they are the cameras' clips, cut.
    for track in timeline["tracks"]["children"].as_array_mut().into_iter().flatten() {
        if track["kind"].as_str() != Some("Video") {
            continue;
        }
        for clip in track["children"].as_array_mut().into_iter().flatten() {
            if !clip["OTIO_SCHEMA"].as_str().is_some_and(|s| s.starts_with("Clip.")) {
                continue;
            }
            let Some(file) = media_reference(clip).and_then(|m| media_path(m, base)) else { continue };
            let Some(wanted) = transforms.get(&file) else { continue };
            let look = wanted.look.as_ref().map(|(label, lut)| {
                let mut v = json!({"label": label, "lut": lut.to_string_lossy()});
                if let Some(both) = &wanted.combined {
                    v["combined"] = json!(both.to_string_lossy());
                }
                v
            });
            let value = wanted.transform.as_ref().map(|r| {
                let mut v = json!({"label": r.label, "lut": r.lut.to_string_lossy()});
                if let Some((curve, gamut)) = r.log {
                    v["curve"] = json!(crate::engine::color::id(&curve));
                    v["gamut"] = json!(crate::engine::color::id(&gamut));
                }
                v
            });
            let navp = &mut clip["metadata"]["navp"];
            if !navp.is_object() {
                *navp = json!({});
            }
            for (key, value) in [("color_transform", value), ("look", look)] {
                if navp.get(key).cloned() != value {
                    changed = true;
                    match value {
                        Some(v) => navp[key] = v,
                        None => {
                            navp.as_object_mut().map(|o| o.remove(key));
                        }
                    }
                }
            }
        }
    }
    if changed {
        crate::playlist::collections::storage::write_atomic(path, &serde_json::to_vec_pretty(&timeline)?)?;
    }
    Ok(changed)
}

/// `<name> - NAVP.otio` in NAVP's store (`crate::navp_files`): NAVP's own copy of someone else's timeline
/// (another number if a file of that name isn't NAVP's).
fn navp_copy(path: &Path) -> anyhow::Result<PathBuf> {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = crate::navp_files::dir_for_writing(path, crate::navp_files::Kind::Sequences)?;
    let dir = dir.as_path();
    for n in 1.. {
        let name = if n == 1 { format!("{stem} - NAVP.otio") } else { format!("{stem} - NAVP {n}.otio") };
        let candidate = dir.join(name);
        let ours = || -> Option<bool> {
            let json: Value = serde_json::from_str(&std::fs::read_to_string(&candidate).ok()?).ok()?;
            Some(json["metadata"]["navp"].is_object())
        };
        if !candidate.exists() || ours() == Some(true) {
            return Ok(candidate);
        }
    }
    unreachable!()
}

/// Puts `markers` into the timeline file at `path` (one NAVP made: see
/// `Sequence::navp_made`), on its stack, leaving the rest as it was.
pub fn write_markers(path: &Path, markers: &[Marker], fps: f64) -> anyhow::Result<()> {
    let mut json: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    anyhow::ensure!(json["metadata"]["navp"].is_object(), "Not a timeline NAVP made");
    json["tracks"]["markers"] = Value::Array(markers.iter().map(|m| marker_json(m, fps)).collect());
    if let Some(timeline) = json.as_object_mut() {
        timeline.remove("markers");
    }
    crate::playlist::collections::storage::write_atomic(path, &serde_json::to_vec_pretty(&json)?)?;
    Ok(())
}

/// A marker as OTIO writes it, with the Resolve color name kept in NAVP's metadata.
pub fn marker_json(marker: &Marker, fps: f64) -> Value {
    let frames = |s: f64| (s * fps).round() as i64;
    let time = |value: i64| serde_json::json!({"OTIO_SCHEMA": "RationalTime.1", "value": value, "rate": fps});
    let mut navp = serde_json::json!({"color": marker.color});
    if let Some(location) = &marker.location {
        navp["location"] = serde_json::json!(location);
    }
    serde_json::json!({"OTIO_SCHEMA": "Marker.2", "name": marker.name, "comment": marker.note,
        "metadata": {"navp": navp},
        "color": marker.color.to_ascii_uppercase(),
        "marked_range": {"OTIO_SCHEMA": "TimeRange.1",
            "start_time": time(frames(marker.start)), "duration": time(frames(marker.duration).max(1))}})
}

/// `2026-07-05 14:06:58` for wall-clock seconds.
pub fn format_wall_clock(seconds: i64) -> String {
    let (y, m, d) = civil_from_days(seconds.div_euclid(86_400));
    let time = seconds.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", time / 3600, time / 60 % 60, time % 60)
}

pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// `2026-07-05 14:06:58` (or with a `T`) to wall-clock seconds.
pub fn parse_wall_clock(text: &str) -> Option<i64> {
    let digits: Vec<i64> =
        text.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect();
    let [y, mo, d, h, mi, s, ..] = digits[..] else { return None };
    ((1..=12).contains(&mo) && (1..=31).contains(&d) && h < 24 && mi < 60 && s < 61)
        .then(|| days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn time(value: f64, rate: f64) -> Value {
        json!({"OTIO_SCHEMA": "RationalTime.1", "value": value, "rate": rate})
    }

    fn clip(name: &str, start: f64, duration: f64, available: f64) -> Value {
        json!({"OTIO_SCHEMA": "Clip.2", "name": name, "metadata": {"navp": {"color": "Orange", "timing": "audio"}},
            "source_range": {"start_time": time(start, 25.0), "duration": time(duration, 25.0)},
            "media_references": {"DEFAULT_MEDIA": {"OTIO_SCHEMA": "ExternalReference.1",
                "target_url": format!("file:///cams/{}", name.replace(' ', "%20")),
                "available_range": {"start_time": time(available, 25.0), "duration": time(10_000.0, 25.0)}}}})
    }

    fn gap(duration: f64) -> Value {
        json!({"OTIO_SCHEMA": "Gap.1", "source_range": {"start_time": time(0.0, 25.0), "duration": time(duration, 25.0)}})
    }

    fn sample() -> Sequence {
        let timeline = json!({"OTIO_SCHEMA": "Timeline.1", "name": "Garden",
            "metadata": {"navp": {"wall_clock_start": "2026-07-05 23:59:50"}},
            "global_start_time": time(0.0, 25.0),
            "tracks": {"OTIO_SCHEMA": "Stack.1", "children": [
                {"OTIO_SCHEMA": "Track.1", "name": "Lens 1", "kind": "Video",
                    "children": [clip("a 1.mp4", 250.0, 250.0, 0.0), gap(500.0), clip("b.mp4", 100.0, 250.0, 100.0)]},
                {"OTIO_SCHEMA": "Track.1", "name": "Lens 2", "kind": "Video",
                    "children": [gap(375.0), clip("c.mp4", 0.0, 1000.0, 0.0)]},
                {"OTIO_SCHEMA": "Track.1", "name": "Lens 1", "kind": "Audio",
                    "children": [clip("a 1.mp4", 250.0, 250.0, 0.0), gap(500.0), clip("b.mp4", 100.0, 250.0, 100.0)]},
                {"OTIO_SCHEMA": "Track.1", "name": "Lens 2", "kind": "Audio", "children": []},
                {"OTIO_SCHEMA": "Track.1", "name": "Mixer", "kind": "Audio", "enabled": false,
                    "children": [clip("mix.wav", 0.0, 2000.0, 0.0)]}],
                "markers": [{"OTIO_SCHEMA": "Marker.2", "name": "Person", "color": "RED",
                    "marked_range": {"start_time": time(50.0, 25.0), "duration": time(25.0, 25.0)}}]}});
        Sequence::parse(&timeline, Path::new("/")).unwrap()
    }

    #[test]
    fn an_applause_track_stands_at_its_cameras_location_and_can_go() -> anyhow::Result<()> {
        let hall = |name: &str, place: &str| {
            json!({"OTIO_SCHEMA": "Track.1", "name": name, "kind": "Audio",
                "metadata": {"navp": {"location": place}}, "children": [clip("a 1.mp4", 0.0, 1000.0, 0.0)]})
        };
        let timeline = json!({"OTIO_SCHEMA": "Timeline.1", "name": "Day", "metadata": {"navp": {}},
            "global_start_time": time(0.0, 25.0),
            "tracks": {"OTIO_SCHEMA": "Stack.1", "children": [
                hall("Main · cam", "Main"), hall("Main · desk", "Main"), hall("Small · cam", "Small")]}});
        let path = std::env::temp_dir().join(format!("navp-applause-{}.otio", uuid::Uuid::new_v4()));
        std::fs::write(&path, serde_json::to_vec(&timeline)?)?;
        let result = (|| {
            add_applause_track(&path, 0, "Main · cam", None, &[(2.0, 6.0)], 0.5)?;
            let s = Sequence::load(&path)?;
            let names: Vec<&str> = s.tracks.iter().map(|t| t.name.as_str()).collect();
            assert_eq!(names, ["Main · cam", "Main · desk", "Applause · Main · cam", "Small · cam"]);
            assert_eq!(s.locations[2].as_deref(), Some("Main"));
            remove_applause_track(&path, "Applause · Main · cam")?;
            assert_eq!(Sequence::load(&path)?.tracks.len(), 3);
            assert!(remove_applause_track(&path, "Applause · Main · cam").is_err());
            anyhow::Ok(())
        })();
        let _ = std::fs::remove_file(&path);
        result
    }

    #[test]
    fn sequence_reads_clips_gaps_and_markers() {
        let s = sample();
        assert_eq!(s.fps, 25.0);
        let a = &s.tracks[0].clips[0];
        assert_eq!(
            (a.path.as_path(), a.start, a.duration, a.source_start),
            (Path::new("/cams/a 1.mp4"), 0.0, 10.0, 10.0)
        );
        let b = &s.tracks[0].clips[1];
        assert_eq!((b.start, b.source_start), (30.0, 0.0));
        assert_eq!(s.tracks[1].clips[0].start, 15.0);
        assert!(!s.tracks[4].enabled);
        assert_eq!(
            s.markers,
            [Marker {
                start: 2.0,
                duration: 1.0,
                name: "Person".into(),
                color: "Red".into(),
                note: String::new(),
                location: None,
            }]
        );
        assert_eq!(s.duration(), 80.0);
        let cameras = s.cameras();
        assert_eq!(cameras.len(), 3);
        assert_eq!((cameras[0].video, cameras[0].audio), (Some(0), Some(2)));
        assert_eq!((cameras[1].video, cameras[1].audio), (Some(1), None));
        assert_eq!((cameras[2].video, cameras[2].audio), (None, Some(4)));
    }

    #[test]
    fn sequence_finds_clips_and_the_next_recording() {
        let s = sample();
        assert_eq!(s.clip_at(0, 0.0), Some(0));
        assert_eq!(s.clip_at(0, 9.99), Some(0));
        assert_eq!(s.clip_at(0, 10.0), None);
        assert_eq!(s.next_clip(0, 10.0), Some(1));
        assert_eq!(s.previous_clip(0, 20.0), Some(0));
        assert_eq!(s.next_recording(&[0], 12.0), Some(30.0));
        assert_eq!(s.next_recording(&[0, 1], 12.0), Some(15.0));
        assert_eq!(s.next_recording(&[0], 41.0), None);
        assert!((s.tracks[0].clips[1].file_time(32.5) - 2.5).abs() < 1e-9);
    }

    #[test]
    fn sequence_shows_the_cameras_clock_across_midnight() {
        let s = sample();
        assert_eq!(s.clock_label(0.0), "23:59:50");
        assert_eq!(s.clock_label(15.0), "00:00:05");
        assert_eq!(s.date_label(0.0).as_deref(), Some("Sun 5 Jul 2026"));
        assert_eq!(s.date_label(15.0).as_deref(), Some("Mon 6 Jul 2026"));
    }

    /// NAVP_SEQUENCE=/path/to.otio cargo test sequence_reads_a_real -- --ignored --nocapture
    #[test]
    #[ignore]
    fn sequence_reads_a_real_timeline() {
        let path = std::env::var("NAVP_SEQUENCE").expect("NAVP_SEQUENCE");
        let s = Sequence::load(Path::new(&path)).unwrap();
        eprintln!("{} · {} fps · {:.0} s · starts {:?}", s.name, s.fps, s.duration(), s.date_label(0.0));
        for track in &s.tracks {
            eprintln!("  {} {} · {} clips", if track.video { "V" } else { "A" }, track.name, track.clips.len());
        }
        for camera in s.cameras() {
            eprintln!("  camera {} {:?} {:?}", camera.name, camera.video, camera.audio);
        }
        eprintln!("  {} markers; first clip {:?}", s.markers.len(), s.tracks[0].clips.first());
    }
}
